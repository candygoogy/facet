//! A single request at a time over the child's inherited pipes. No named
//! endpoint, file names, or image decoder. All lengths are little-endian u32.

use snip_geometry::{Bitmap, RectF, Size};
use snip_text::{Line, Recognised, Word};
use std::io::{self, Read, Write};

use crate::model::{MAX_LINES, eligible};

fn number(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn request_id(input: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn check(valid: bool) -> io::Result<()> {
    if valid {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

pub(super) fn receive_picture(input: &mut impl Read) -> io::Result<(u64, Bitmap)> {
    let id = request_id(input)?;
    let size = Size {
        w: number(input)?,
        h: number(input)?,
    };
    check(eligible(size))?;
    let mut b = Bitmap::new(size);
    input.read_exact(&mut b.bgra)?;
    Ok((id, b))
}

pub(super) fn send_picture(out: &mut impl Write, id: u64, b: &Bitmap) -> io::Result<()> {
    out.write_all(&id.to_le_bytes())?;
    let dimensions = [b.size.w.to_le_bytes(), b.size.h.to_le_bytes()];
    out.write_all(dimensions.as_flattened())?;
    out.write_all(&b.bgra)?;
    out.flush()
}

pub(super) fn send_words(out: &mut impl Write, id: u64, found: &Recognised) -> io::Result<()> {
    out.write_all(&id.to_le_bytes())?;
    out.write_all(&(found.lines.len() as u32).to_le_bytes())?;
    for l in &found.lines {
        out.write_all(&(l.words.len() as u32).to_le_bytes())?;
        for w in &l.words {
            let r = w.rect;
            for n in [r.left, r.top, r.right, r.bottom, w.height.unwrap_or(0.)] {
                out.write_all(&n.to_le_bytes())?;
            }
            out.write_all(&(w.text.len() as u32).to_le_bytes())?;
            out.write_all(w.text.as_bytes())?;
        }
    }
    out.flush()
}

pub(super) fn receive_words(
    input: &mut impl Read,
    expected_id: u64,
    size: Size,
) -> io::Result<Recognised> {
    check(request_id(input)? == expected_id)?;
    let n = number(input)? as usize;
    check(n <= MAX_LINES)?;
    // At most one four-byte Unicode scalar per step, 32768 reader pixels
    // total and eight pixels per step, with room for rounding up.
    let mut remaining = 20_000;
    let mut result = Recognised {
        lines: Vec::with_capacity(n),
    };
    for _ in 0..n {
        let count = number(input)? as usize;
        check((1..=remaining).contains(&count))?;
        // Avoid growing the vector once per doubling, but do not reserve
        // a whole reply for a single untrusted length.
        let mut line = Line {
            words: Vec::with_capacity(count.min(32)),
        };
        for _ in 0..count {
            let mut bounds = [[0; 4]; 5];
            input.read_exact(bounds.as_flattened_mut())?;
            let [left, top, right, bottom, h] = bounds.map(f32::from_le_bytes);
            let r = RectF {
                left,
                top,
                right,
                bottom,
            };
            check(
                r.left >= 0.
                    && r.left < r.right
                    && r.right <= size.w as f32
                    && r.top >= 0.
                    && r.top < r.bottom
                    && r.bottom <= size.h as f32
                    && (0.0..=4096.).contains(&h),
            )?;
            let len = number(input)? as usize;
            check((1..=remaining).contains(&len))?;
            remaining -= len;
            let mut bytes = vec![0; len];
            input.read_exact(&mut bytes)?;
            let text = String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
            check(!text.contains(char::is_control))?;
            line.words.push(Word {
                text,
                rect: r,
                height: (h > 0.).then_some(h),
            });
        }
        result.lines.push(line);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_starts_with_request_id_and_two_little_endian_dimensions() {
        let mut picture = Bitmap::new(Size { w: 257, h: 9 });
        picture.bgra[0] = 13;
        let mut bytes = Vec::new();
        send_picture(&mut bytes, 42, &picture).unwrap();
        assert_eq!(&bytes[..8], &42u64.to_le_bytes());
        assert_eq!(&bytes[8..16], &[1, 1, 0, 0, 9, 0, 0, 0]);
        assert_eq!(&bytes[16..], picture.bgra);
        assert_eq!(
            receive_picture(&mut bytes.as_slice()).unwrap(),
            (42, picture)
        );
    }

    #[test]
    fn a_long_line_can_grow_past_the_initial_word_reservation() {
        let size = Size { w: 200, h: 20 };
        let words = (0..65)
            .map(|x| Word {
                text: x.to_string(),
                rect: RectF {
                    left: x as f32,
                    top: 0.,
                    right: (x + 1) as f32,
                    bottom: 10.,
                },
                height: None,
            })
            .collect();
        let reply = Recognised {
            lines: vec![Line { words }],
        };
        let mut bytes = Vec::new();
        send_words(&mut bytes, 7, &reply).unwrap();
        assert_eq!(
            receive_words(&mut bytes.as_slice(), 7, size).unwrap(),
            reply
        );
    }

    #[test]
    fn replies_round_trip_and_truncated_or_invalid_data_fails_closed() {
        let size = Size { w: 200, h: 100 };
        for height in [None, Some(12.)] {
            for text in ["A", "è", "電車", "🚀"] {
                let w = Word {
                    text: text.into(),
                    height,
                    rect: RectF {
                        left: 1.,
                        top: 0.,
                        right: 100.,
                        bottom: 20.,
                    },
                };
                let expected = Recognised {
                    lines: vec![Line {
                        words: vec![w.clone(), w],
                    }],
                };
                let mut out = Vec::new();
                send_words(&mut out, 3, &expected).unwrap();
                assert_eq!(
                    receive_words(&mut out.as_slice(), 3, size).unwrap(),
                    expected
                );
                for len in 0..out.len() {
                    assert!(receive_words(&mut &out[..len], 3, size).is_err());
                }
                for at in (0..=36).step_by(4) {
                    let mut malformed = out.clone();
                    malformed[at..at + 4].fill(0xff);
                    assert!(receive_words(&mut malformed.as_slice(), 3, size).is_err());
                }
            }
        }
        assert!(receive_picture(&mut &[255; 16][..]).is_err());
    }

    #[test]
    fn a_late_reply_cannot_be_read_as_the_next_picture() {
        let size = Size { w: 100, h: 40 };
        let one = Recognised {
            lines: vec![Line {
                words: vec![Word {
                    text: "stale".into(),
                    rect: RectF {
                        left: 1.,
                        top: 1.,
                        right: 30.,
                        bottom: 12.,
                    },
                    height: None,
                }],
            }],
        };
        let mut bytes = Vec::new();
        // Worker sends two replies tagged for request 1; request 2 must reject the leftover one.
        send_words(&mut bytes, 1, &one).unwrap();
        send_words(&mut bytes, 1, &one).unwrap();
        let mut stream = bytes.as_slice();
        assert_eq!(receive_words(&mut stream, 1, size).unwrap(), one);
        assert!(
            receive_words(&mut stream, 2, size).is_err(),
            "a late or extra reply for an earlier request ID must be rejected"
        );
    }
}
