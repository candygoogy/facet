//! Each take's GIF, made from its MP4 by Facet's own exporter (`snip_media::export_gif`:
//! a palette per frame, looping forever): 800 pixels wide at 24 frames a second (a narrower
//! take keeps its width), narrower or at 12 frames a second only when it would be over
//! [`GIF_CAP_BYTES`].

use std::path::Path;

use snip_media::{GifOptions, GifQuality, export_gif};

/// The most a README GIF should weigh.
pub const GIF_CAP_BYTES: u64 = 6 * 1024 * 1024;

/// The tries, in order: 800, 640, then 480 pixels wide at 24 frames a second, then 480 at
/// 12. The first under the cap is kept.
pub fn tries() -> [GifOptions; 4] {
    let at = |width, quality| GifOptions {
        quality,
        width,
        max_seconds: 30,
    };
    [
        at(800, GifQuality::High),
        at(640, GifQuality::High),
        at(480, GifQuality::High),
        at(480, GifQuality::Low),
    ]
}

/// What [`make_gif`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made {
    /// The try that was kept.
    pub options: GifOptions,
    /// Its size in bytes.
    pub bytes: u64,
    /// Still over the cap at the last try (kept anyway, to look at).
    pub over_cap: bool,
}

/// Makes `gif` from the clip `mp4`: the first of [`tries`] that weighs at most `cap` bytes;
/// the last one, marked over the cap, when none does.
pub fn make_gif(mp4: &Path, gif: &Path, cap: u64) -> Result<Made, String> {
    let all = tries();
    let mut last = None;
    for options in all {
        export_gif(mp4, None, options, gif, |_| true)
            .map_err(|e| format!("GIF of {}: {e}", mp4.display()))?;
        let bytes = std::fs::metadata(gif)
            .map_err(|e| format!("{}: {e}", gif.display()))?
            .len();
        if bytes <= cap {
            return Ok(Made {
                options,
                bytes,
                over_cap: false,
            });
        }
        last = Some((options, bytes));
    }
    let (options, bytes) = last.ok_or("no GIF try")?;
    Ok(Made {
        options,
        bytes,
        over_cap: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A short clip of the test pattern's marks, made with Facet's own encoder.
    fn clip(dir: &Path, w: u32, h: u32) -> std::path::PathBuf {
        let path = dir.join(format!("clip-{w}x{h}.mp4"));
        let device = snip_media::GraphicsDevice::new().unwrap();
        snip_media::write_pattern_clip(&path, snip_geometry::Size { w, h }, 30, 15, &device)
            .unwrap();
        path
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/demo-gif-test")
            .join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The GIF's width, height, frame count and whether it loops forever.
    fn read(gif: &Path) -> (u16, u16, usize, bool) {
        let mut o = ::gif::DecodeOptions::new();
        o.set_color_output(::gif::ColorOutput::Indexed);
        let mut d = o.read_info(std::fs::File::open(gif).unwrap()).unwrap();
        let (w, h) = (d.width(), d.height());
        let mut frames = 0;
        while d.read_next_frame().unwrap().is_some() {
            frames += 1;
        }
        (w, h, frames, d.repeat() == ::gif::Repeat::Infinite)
    }

    #[test]
    fn frames_in_a_looping_gif_out_within_the_cap() {
        let dir = scratch("cap");
        let mp4 = clip(&dir, 1000, 560);
        let gif = dir.join("take.gif");
        let made = make_gif(&mp4, &gif, GIF_CAP_BYTES).unwrap();
        assert!(!made.over_cap && made.bytes <= GIF_CAP_BYTES);
        assert_eq!(made.options.width, 800);
        let (w, h, frames, loops) = read(&gif);
        assert_eq!((w, h), (800, 448));
        // Half a second at 24 frames a second.
        assert!((11..=13).contains(&frames), "{frames}");
        assert!(loops);
        // A cap the first tries miss: narrower, then fewer frames; a cap nothing meets
        // keeps the last try, marked.
        let first = made.bytes;
        let narrower = make_gif(&mp4, &gif, first - 1).unwrap();
        assert!(narrower.options.width < 800 && narrower.bytes < first);
        assert_eq!(read(&gif).0, narrower.options.width as u16);
        let none = make_gif(&mp4, &gif, 1).unwrap();
        assert!(none.over_cap);
        assert_eq!(none.options, tries()[3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_narrow_take_keeps_its_width() {
        let dir = scratch("narrow");
        let mp4 = clip(&dir, 480, 270);
        let gif = dir.join("take.gif");
        let made = make_gif(&mp4, &gif, GIF_CAP_BYTES).unwrap();
        let (w, h, _, loops) = read(&gif);
        assert_eq!((w, h), (480, 270));
        assert!(loops && !made.over_cap);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
