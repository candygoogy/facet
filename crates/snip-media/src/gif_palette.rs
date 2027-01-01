//! A 256-colour palette for GIF frames with more colours than that: the NeuQuant network of
//! the `color_quant` crate (what `gif::Frame::from_rgba_speed` runs), giving the same bytes in
//! a fraction of the time. The network's 256 neurons are compared and moved several at a time
//! (AVX2 where the processor has it), and a colour looked up before is remembered.
//!
//! The order of every rounding step follows `color_quant` 1.1.0, whose notice is below.

// NeuQuant Neural-Net Quantization Algorithm by Anthony Dekker, 1994.
// See "Kohonen neural networks for optimal colour quantization"
// in "Network: Computation in Neural Systems" Vol. 5 (1994) pp 351-367.
// for a discussion of the algorithm.
// See also http://members.ozemail.com.au/~dekker/NEUQUANT.HTML
//
// Incorporated bugfixes and alpha channel handling from pngnq
// http://pngnq.sourceforge.net
//
// Copyright (c) 2014 The Piston Developers
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.
//
// NeuQuant Neural-Net Quantization Algorithm
// ------------------------------------------
//
// Copyright (c) 1994 Anthony Dekker
//
// NEUQUANT Neural-Net quantization algorithm by Anthony Dekker, 1994.
// See "Kohonen neural networks for optimal colour quantization"
// in "Network: Computation in Neural Systems" Vol. 5 (1994) pp 351-367.
// for a discussion of the algorithm.
// See also  http://members.ozemail.com.au/~dekker/NEUQUANT.HTML
//
// Any party obtaining a copy of these files from the author, directly or
// indirectly, is granted, free of charge, a full and unrestricted irrevocable,
// world-wide, paid up, royalty-free, nonexclusive right and license to deal
// in this software and documentation files (the "Software"), including without
// limitation the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons who receive
// copies from any such party to do so, with the only requirement being
// that this copyright notice remain intact.

#![cfg_attr(
    target_arch = "x86_64",
    expect(unsafe_code, reason = "AVX2 support is checked at runtime")
)]

/// Neurons, and colours of the palette.
const N: usize = 256;
/// One pixel in this many trains the network (1 best and slowest, 30 fastest); 10 is the gif
/// crate's own advice.
pub(crate) const SAMPLE: usize = 10;
/// How much a neuron's share of the samples changes with each one.
const BETA: f64 = 1.0 / 1024.0;
/// Two biased distances nearer than this may compare the other way round once rounded.
const CLOSE: f64 = 1e-6;
/// Colours remembered while looking up a frame's pixels.
const MEMO: usize = 4096;

/// The network while it learns: each neuron's colour, how often it won (`freq`) and its
/// handicap for that (`bias`), one array each so that several are worked on at once.
struct Net {
    b: [f64; N],
    g: [f64; N],
    r: [f64; N],
    a: [f64; N],
    freq: [f64; N],
    bias: [f64; N],
}

/// The palette sorted by green, and for each green value where to start looking.
struct Palette {
    colours: [[i32; 4]; N],
    start: [usize; 256],
}

/// The palette (RGB) and each pixel's place in it, for BGRA `pixels` taken as opaque.
pub(crate) fn quantise(pixels: &[[u8; 4]]) -> (Vec<u8>, Vec<u8>) {
    let palette = Palette::new(&learned(pixels));
    let rgb = palette.colours.iter();
    let rgb = rgb.flat_map(|&[b, g, r, _]| [r as u8, g as u8, b as u8]);
    (rgb.collect(), palette.indices(pixels))
}

fn learned(pixels: &[[u8; 4]]) -> Net {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2, checked above.
        return unsafe { learn_avx2(pixels) };
    }
    learn(pixels)
}

/// [`learn`] compiled for AVX2: its loops over the neurons then take four at a time.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn learn_avx2(pixels: &[[u8; 4]]) -> Net {
    learn(pixels)
}

#[inline(always)]
fn learn(pixels: &[[u8; 4]]) -> Net {
    let mut net = Net::new();
    let samples = pixels.len() / SAMPLE;
    // Four primes near 500: a step that visits the whole picture.
    let step = [499, 491, 478, 503]
        .into_iter()
        .find(|p| !pixels.len().is_multiple_of(*p))
        .unwrap_or(503);
    let slower_after = (samples / (N / 2)).max(1);
    let mut alpha = 1024i32;
    let mut radius = (N as i32 / 8) << 6;
    let mut pull = Pull::new(alpha, radius);
    let mut at = 0;
    for i in 1..=samples {
        let [b, g, r, _] = pixels[at].map(f64::from);
        let colour = [b, g, r, 255.0];
        let won = net.contest(colour);
        net.pull(won, colour, &pull);
        at += step;
        while at >= pixels.len() {
            at -= pixels.len();
        }
        if i % slower_after == 0 {
            alpha -= alpha / (30 + (SAMPLE as i32 - 1) / 3);
            radius -= radius / 30;
            pull = Pull::new(alpha, radius);
        }
    }
    net
}

/// How strongly a sample pulls the winner, and the neurons `q + 1` places from it on
/// either side, for one stretch of the learning.
struct Pull {
    winner: f64,
    /// Neighbours reached on each side.
    reach: usize,
    /// For the neurons after the winner, nearest first.
    after: [f64; N / 8],
    /// The same strengths for those before it, nearest last, ending the array.
    before: [f64; N / 8],
}

impl Pull {
    fn new(alpha: i32, radius: i32) -> Pull {
        let winner = f64::from(alpha) / 1024.0;
        let radius = radius >> 6;
        let radius = if radius <= 1 { 0 } else { radius };
        let square = f64::from(radius) * f64::from(radius);
        let mut p = Pull {
            winner,
            reach: usize::try_from(radius - 1).unwrap_or(0),
            after: [0.0; N / 8],
            before: [0.0; N / 8],
        };
        for q in 0..p.reach {
            let strength = (winner * (square - q as f64 * q as f64)) / square;
            p.after[q] = strength;
            p.before[N / 8 - 1 - q] = strength;
        }
        p
    }
}

impl Net {
    fn new() -> Net {
        let grey = std::array::from_fn(|i| i as f64);
        Net {
            b: grey,
            g: grey,
            r: grey,
            a: std::array::from_fn(|i| if i < 16 { i as f64 * 16.0 } else { 255.0 }),
            freq: [1.0 / N as f64; N],
            bias: [0.0; N],
        }
    }

    /// The neuron nearest to the colour once each one's handicap is counted; the nearest
    /// without it is noted as a winner.
    #[inline(always)]
    fn contest(&mut self, [b, g, r, a]: [f64; 4]) -> usize {
        let (mut part, mut dist, mut biased) = ([0.0; N], [0.0; N], [0.0; N]);
        for i in 0..N {
            // Blue and red first: the sum's rounding depends on the order.
            part[i] = (self.b[i] - b).abs() + (self.r[i] - r).abs();
            dist[i] = part[i] + (self.g[i] - g).abs() + (self.a[i] - a).abs();
            biased[i] = dist[i] - self.bias[i];
        }
        let nearest = first_at_most(&dist, least(&dist));
        let low = least(&biased);
        let mut won = first_at_most(&biased, low);
        let close = biased.iter().filter(|&&d| d <= low + CLOSE).count();
        if close > 1 {
            won = self.contest_in_order(&part, &dist);
        }
        for (freq, bias) in self.freq.iter_mut().zip(&mut self.bias) {
            *freq -= BETA * *freq;
            *bias += *freq;
        }
        self.freq[nearest] += BETA;
        self.bias[nearest] -= 1.0;
        won
    }

    /// The winner by `color_quant`'s own order of comparisons, which decides between
    /// distances that differ by no more than their rounding.
    #[cold]
    fn contest_in_order(&self, part: &[f64; N], dist: &[f64; N]) -> usize {
        let (mut nearest, mut low, mut won) = (f64::MAX, f64::MAX, 0);
        for i in 0..N {
            if part[i] < nearest || part[i] < low + self.bias[i] {
                nearest = nearest.min(dist[i]);
                let biased = dist[i] - self.bias[i];
                if biased < low {
                    (low, won) = (biased, i);
                }
            }
        }
        won
    }

    /// Moves the winner and its neighbours towards the colour. The first neuron moves only
    /// when it wins, as in `color_quant`.
    #[inline(always)]
    fn pull(&mut self, won: usize, colour: [f64; 4], p: &Pull) {
        let after = p.reach.min(N - 1 - won);
        let before = p.reach.min(won.saturating_sub(1));
        for (row, to) in [&mut self.b, &mut self.g, &mut self.r, &mut self.a]
            .into_iter()
            .zip(colour)
        {
            row[won] -= p.winner * (row[won] - to);
            for (v, s) in row[won + 1..][..after].iter_mut().zip(&p.after) {
                *v -= s * (*v - to);
            }
            let near = &p.before[N / 8 - before..];
            for (v, s) in row[won - before..won].iter_mut().zip(near) {
                *v -= s * (*v - to);
            }
        }
    }
}

#[inline(always)]
fn least(v: &[f64; N]) -> f64 {
    let mut low = [f64::MAX; 8];
    for eight in v.as_chunks::<8>().0 {
        for (l, &x) in low.iter_mut().zip(eight) {
            *l = if x < *l { x } else { *l };
        }
    }
    low.into_iter().fold(f64::MAX, f64::min)
}

#[inline(always)]
fn first_at_most(v: &[f64; N], low: f64) -> usize {
    for (k, eight) in v.as_chunks::<8>().0.iter().enumerate() {
        let hits = eight.iter().fold(false, |any, &x| any | (x <= low));
        if hits {
            return k * 8 + eight.iter().position(|&x| x <= low).unwrap_or(0);
        }
    }
    0
}

impl Palette {
    fn new(net: &Net) -> Palette {
        let whole = |v: f64| (v.round() as i32).clamp(0, 255);
        let mut colours: [[i32; 4]; N] =
            std::array::from_fn(|i| [net.b[i], net.g[i], net.r[i], net.a[i]].map(whole));
        let mut start = [0; 256];
        let (mut green, mut from) = (0, 0);
        for i in 0..N {
            // Not a stable sort: the first smallest swaps places, which decides the palette's
            // order.
            let small = (i..N).min_by_key(|&j| colours[j][1]).unwrap_or(i);
            colours.swap(i, small);
            let g = colours[i][1] as usize;
            if g != green {
                start[green] = (from + i) >> 1;
                start[green + 1..g].fill(i);
                (green, from) = (g, i);
            }
        }
        start[green] = (from + N - 1) >> 1;
        start[green + 1..].fill(N - 1);
        Palette { colours, start }
    }

    fn indices(&self, pixels: &[[u8; 4]]) -> Vec<u8> {
        // The key has its top byte set, so an empty place matches no colour.
        let mut memo = vec![(0u32, 0u8); MEMO];
        let mut last = (0, 0);
        let look = |&[b, g, r, _]: &[u8; 4]| {
            let key = u32::from_le_bytes([b, g, r, 255]);
            if key != last.0 {
                let place = &mut memo[(key.wrapping_mul(0x9e37_79b1) >> 20) as usize];
                if place.0 != key {
                    *place = (key, self.index_of([b, g, r, 255].map(i32::from)));
                }
                last = *place;
            }
            last.1
        };
        pixels.iter().map(look).collect()
    }

    /// The nearest colour found going outwards from the green value, both ways in turn, until
    /// green alone is further on either side.
    fn index_of(&self, colour: [i32; 4]) -> u8 {
        let mut best = (1 << 30, 0);
        let mut nearer = |k: usize| {
            let off = |c: usize| (self.colours[k][c] - colour[c]).pow(2);
            if off(1) >= best.0 {
                return false;
            }
            let dist = off(0) + off(1) + off(2) + off(3);
            if dist < best.0 {
                best = (dist, k);
            }
            true
        };
        let mut up = self.start[colour[1] as usize];
        let mut down = up.saturating_sub(1);
        while up < N || down > 0 {
            if up < N {
                if !nearer(up) {
                    break;
                }
                up += 1;
            }
            if down > 0 {
                if !nearer(down) {
                    break;
                }
                down -= 1;
            }
        }
        best.1 as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// Neurons whose biased distances differ by their rounding only: the winner is the one
    /// `color_quant`'s order of comparisons gives, not simply the least.
    #[test]
    fn a_near_tie_is_won_as_in_the_library() {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let mut told = 0;
        for _ in 0..2000 {
            let mut n = || random(&mut seed).wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32;
            let colour = [
                (n() % 256) as f64,
                (n() % 256) as f64,
                (n() % 256) as f64,
                255.0,
            ];
            let mut net = Net::new();
            let (mut part, mut dist, mut biased) = ([0.0; N], [0.0; N], [0.0; N]);
            for i in 0..N {
                net.b[i] = n() as f64 / 1.7e7;
                net.r[i] = n() as f64 / 1.7e7;
                net.g[i] = colour[1];
                net.a[i] = 255.0;
                part[i] = (net.b[i] - colour[0]).abs() + (net.r[i] - colour[2]).abs();
                dist[i] = part[i];
                let bias = dist[i] - 10.0;
                net.bias[i] = [bias, bias.next_up(), bias.next_down()][(n() % 3) as usize];
                biased[i] = dist[i] - net.bias[i];
            }
            let theirs = net.contest_in_order(&part, &dist);
            told += usize::from(theirs != first_at_most(&biased, least(&biased)));
            assert_eq!(net.contest(colour), theirs);
        }
        assert!(told > 0, "no tie that the order decides");
    }

    /// Every kind of picture must come out byte for byte as from the library, also without
    /// AVX2: noise, soft gradients, text edges over flat colours, a dark picture (where the
    /// handicaps tie) and sizes the first prime steps divide.
    #[test]
    fn the_palette_and_every_pixel_match_the_library() {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        for (w, h) in [(61, 43), (499, 7), (491, 9), (320, 180)] {
            for kind in 0..5 {
                let bgra: Vec<[u8; 4]> = (0..w * h)
                    .map(|i| {
                        let (x, y, n) = (i % w, i / w, random(&mut seed));
                        let [n0, n1, n2, ..] = n.to_le_bytes();
                        match kind {
                            0 => [n0, n1, n2, 255],
                            1 => [
                                (x * 255 / w) as u8,
                                (y * 255 / h) as u8,
                                ((x + y) / 3) as u8,
                                255,
                            ],
                            2 if n0 < 200 => [240, 240, 240, 0],
                            2 => [n1, n1 / 2 + 90, n2 / 4, 255],
                            3 => [n0 & 15, n1 & 7, n2 & 15, 255],
                            _ => [
                                n0 / 8 + (x / 4) as u8,
                                40 + (y / 3) as u8,
                                200 - n1 / 16,
                                255,
                            ],
                        }
                    })
                    .collect();
                let mut rgba: Vec<u8> = bgra
                    .iter()
                    .flat_map(|&[b, g, r, _]| [r, g, b, 255])
                    .collect();
                let theirs =
                    gif::Frame::from_rgba_speed(w as u16, h as u16, &mut rgba, SAMPLE as i32);
                let colours: std::collections::BTreeSet<_> = bgra.iter().map(|p| &p[..3]).collect();
                assert!(colours.len() > N, "{w}x{h} kind {kind}: an exact palette");
                let (palette, indices) = quantise(&bgra);
                assert!(
                    theirs.palette.as_ref() == Some(&palette),
                    "{w}x{h} kind {kind}"
                );
                assert!(theirs.buffer == indices, "{w}x{h} kind {kind}");
                let plain = Palette::new(&learn(&bgra));
                assert!(
                    plain.indices(&bgra) == indices,
                    "{w}x{h} kind {kind}, plain"
                );
            }
        }
    }
}
