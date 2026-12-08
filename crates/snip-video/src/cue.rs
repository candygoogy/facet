//! Subtle audio cues for full-screen game recordings: a soft rising two-tone sine chime on
//! start and a matching falling chime on stop, synthesized once in memory as 44.1 kHz
//! 16-bit mono PCM WAV buffers and played asynchronously via `PlaySoundW`.

use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

/// Sample rate of the synthesized PCM buffers, in Hz.
const SAMPLE_RATE: u32 = 44_100;
/// Peak amplitude (~ -22 dBFS) so the chime stays soft and never harsh in headphones.
const PEAK_AMPLITUDE: f32 = 0.08;
/// Musical pitches of the two-note chime, in Hz (G5 and C6).
const G5_HZ: f32 = 784.0;
const C6_HZ: f32 = 1046.5;
/// First and second note durations, in milliseconds (~95 ms total).
const FIRST_NOTE_MS: u32 = 45;
const SECOND_NOTE_MS: u32 = 50;
/// Raised-cosine fade-in and fade-out durations per note, in milliseconds.
const ATTACK_MS: u32 = 6;
const RELEASE_MS: u32 = 18;

static START_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static STOP_WAV: OnceLock<Vec<u8>> = OnceLock::new();

/// Which full-screen game recording chime to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    /// Gentle rising two-tone chime (G5 -> C6) played right before recording starts.
    Start,
    /// Gentle falling two-tone chime (C6 -> G5) played once recording has stopped.
    Stop,
}

/// Plays `cue` asynchronously from its lazily synthesized static WAV buffer (best-effort).
pub(crate) fn play(cue: Cue) {
    let bytes = wav_bytes(cue);
    // SAFETY: `bytes` is a `'static` RIFF/WAVE buffer owned by a `OnceLock`, so it stays
    // alive for the full asynchronous `SND_MEMORY | SND_ASYNC` playback. With `SND_MEMORY`,
    // `PlaySoundW` treats `pszSound` as a pointer to the in-memory WAVE image rather than a
    // UTF-16 string, and no module handle is needed.
    let _ = unsafe {
        PlaySoundW(
            PCWSTR(bytes.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
}

/// Returns the lazily synthesized static WAV bytes for `cue`.
fn wav_bytes(cue: Cue) -> &'static [u8] {
    match cue {
        Cue::Start => START_WAV.get_or_init(|| encode_wav(&synthesize_samples(G5_HZ, C6_HZ))),
        Cue::Stop => STOP_WAV.get_or_init(|| encode_wav(&synthesize_samples(C6_HZ, G5_HZ))),
    }
}

/// Synthesizes a two-note mono chime in normalized `[-1.0, 1.0]` floating-point samples.
fn synthesize_samples(first_hz: f32, second_hz: f32) -> Vec<f32> {
    let first_len = samples_for_ms(FIRST_NOTE_MS);
    let second_len = samples_for_ms(SECOND_NOTE_MS);
    let mut out = Vec::with_capacity(first_len + second_len);
    append_note(&mut out, first_hz, first_len);
    append_note(&mut out, second_hz, second_len);
    out
}

fn samples_for_ms(ms: u32) -> usize {
    ((u64::from(SAMPLE_RATE) * u64::from(ms)) / 1_000) as usize
}

/// Appends one sine note with a smooth raised-cosine attack and release envelope.
fn append_note(out: &mut Vec<f32>, freq_hz: f32, len: usize) {
    if len == 0 {
        return;
    }
    let attack = samples_for_ms(ATTACK_MS).min(len / 2);
    let release = samples_for_ms(RELEASE_MS).min(len / 2);
    let sr = SAMPLE_RATE as f32;
    for i in 0..len {
        let env = envelope(i, len, attack, release);
        let phase = TAU * freq_hz * (i as f32) / sr;
        let sample = (phase.sin() * env * PEAK_AMPLITUDE).clamp(-1.0, 1.0);
        out.push(if sample.is_finite() { sample } else { 0.0 });
    }
}

/// Smooth raised-cosine attack/release envelope in `0.0..=1.0`, zero at both endpoints.
fn envelope(i: usize, len: usize, attack: usize, release: usize) -> f32 {
    let in_gain = if attack > 0 && i < attack {
        0.5 * (1.0 - (PI * (i as f32) / (attack as f32)).cos())
    } else {
        1.0
    };
    let tail = len.saturating_sub(1).saturating_sub(i);
    let out_gain = if release > 0 && tail < release {
        0.5 * (1.0 - (PI * (tail as f32) / (release as f32)).cos())
    } else {
        1.0
    };
    in_gain * out_gain
}

/// Encodes normalized mono samples as a 44.1 kHz 16-bit PCM RIFF/WAVE byte buffer.
fn encode_wav(samples: &[f32]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let riff_size = data_bytes.saturating_add(36);
    let byte_rate = SAMPLE_RATE * 2;
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    let scale = f32::from(i16::MAX);
    for &s in samples {
        let clamped = if s.is_finite() {
            (s * scale)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
        } else {
            0
        };
        wav.extend_from_slice(&clamped.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_u16_le(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn parse_u32_le(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn synthesized_wav_buffers_have_valid_headers_duration_and_bounded_amplitude() {
        let min_samples = (SAMPLE_RATE as usize) * 90 / 1_000;
        let max_samples = (SAMPLE_RATE as usize) * 100 / 1_000;

        for cue in [Cue::Start, Cue::Stop] {
            let wav = wav_bytes(cue);
            assert!(wav.len() > 44, "wav buffer too short for {cue:?}");
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(parse_u32_le(wav, 4) as usize, wav.len() - 8);
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(parse_u32_le(wav, 16), 16);
            assert_eq!(parse_u16_le(wav, 20), 1, "PCM format");
            assert_eq!(parse_u16_le(wav, 22), 1, "mono");
            assert_eq!(parse_u32_le(wav, 24), SAMPLE_RATE);
            assert_eq!(parse_u32_le(wav, 28), SAMPLE_RATE * 2);
            assert_eq!(parse_u16_le(wav, 32), 2);
            assert_eq!(parse_u16_le(wav, 34), 16);
            assert_eq!(&wav[36..40], b"data");

            let data_bytes = parse_u32_le(wav, 40) as usize;
            assert_eq!(data_bytes, wav.len() - 44);
            assert_eq!(data_bytes % 2, 0);
            let sample_count = data_bytes / 2;
            assert!(
                (min_samples..=max_samples).contains(&sample_count),
                "expected 90-100 ms ({min_samples}..={max_samples} samples), got {sample_count}"
            );

            let mut max_abs = 0.0f32;
            let (chunks, rem) = wav[44..].as_chunks::<2>();
            assert!(rem.is_empty());
            for &chunk in chunks {
                let sample = i16::from_le_bytes(chunk);
                let norm = (f32::from(sample) / f32::from(i16::MAX)).abs();
                max_abs = max_abs.max(norm);
            }
            assert!(
                max_abs > 0.01 && max_abs <= 0.12,
                "peak amplitude out of soft bounds for {cue:?}: {max_abs}"
            );
        }

        assert_ne!(
            wav_bytes(Cue::Start),
            wav_bytes(Cue::Stop),
            "start and stop chimes must be distinct"
        );
    }

    #[test]
    fn raw_samples_have_no_nan_overflow_or_endpoint_clicks() {
        for (a, b) in [(G5_HZ, C6_HZ), (C6_HZ, G5_HZ)] {
            let samples = synthesize_samples(a, b);
            assert!(!samples.is_empty());
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.12));
            assert_eq!(samples[0], 0.0, "starts silently with zero click");
            assert_eq!(
                samples[samples.len() - 1],
                0.0,
                "ends silently with zero click"
            );
        }
    }
}
