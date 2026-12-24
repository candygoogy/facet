//! The check every part that moves on painted frames passes: the last frame it paints shows
//! it settled, and then it asks for no more.
//!
//! A part that stops asking for frames once its motion is over stops at the frame before
//! that, a little short of where it goes, and stays so until something else repaints it.

use std::fmt::Debug;
use std::time::{Duration, Instant};

/// Plays a part's motion at 60, 120 and 240 Hz, each from eight places between two frames,
/// and panics unless the last frame painted showed it `settled` and it wanted none after
/// `within`.
///
/// `start` begins the motion anew and says when; `frame` gives the part the display's frame
/// at a time: what it painted, or `None` when it wants no frame then. All times are made up,
/// so how fast the machine paints changes nothing.
pub fn assert_last_frame_is_settled<T, S: PartialEq + Debug>(
    part: &str,
    within: Duration,
    settled: &S,
    mut start: impl FnMut() -> (T, Instant),
    mut frame: impl FnMut(&mut T, Instant) -> Option<S>,
) {
    let mut short = Vec::new();
    for hz in [60u32, 120, 240] {
        let step = Duration::from_secs(1) / hz;
        for phase in 0..8 {
            let (mut playing, begun) = start();
            let mut at = step * phase / 8;
            let mut last = None;
            while at <= within {
                if let Some(shown) = frame(&mut playing, begun + at) {
                    last = Some((at, shown));
                }
                at += step;
            }
            assert!(
                frame(&mut playing, begun + at).is_none(),
                "{part}, {hz} Hz from {phase}/8: still wants frames after {at:?}"
            );
            match last {
                Some((_, shown)) if shown == *settled => {}
                last => short.push((hz, phase, last)),
            }
        }
    }
    assert!(
        short.is_empty(),
        "{part}: the last frame painted is not {settled:?} in {} of 24: {short:?}",
        short.len()
    );
}
