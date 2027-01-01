//! Picture tests: a painted bitmap must equal its stored reference exactly.
//!
//! References are `crates\snip-render\tests\pictures\<name>.png`, RGBA 8-bit, holding the
//! bitmap's premultiplied values unchanged (identical to straight alpha where opaque).
//! With `SNIP_BLESS=1` the reference is written instead of compared. On a mismatch the
//! actual picture is written to `<target dir>\picture-failures\<name>.png`.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use snip_geometry::{Bitmap, Size};

/// Compares `actual` with the reference picture `name`, and panics if any byte differs or
/// the reference is missing. With `SNIP_BLESS=1`, writes `actual` as the reference.
pub fn assert_picture(name: &str, actual: &Bitmap) {
    let path = pictures_dir().join(format!("{name}.png"));
    if std::env::var_os("SNIP_BLESS").is_some_and(|v| v == "1") {
        if let Err(e) = write_picture(&path, actual) {
            panic!("cannot write {}: {e}", path.display());
        }
        return;
    }
    let expected = match read_png(&path) {
        Ok(b) => b,
        Err(e) => panic!(
            "cannot read the reference {}: {e} (run with SNIP_BLESS=1 to make it)",
            path.display()
        ),
    };
    if expected == *actual {
        return;
    }
    let saved = failure_path(name)
        .and_then(|p| write_picture(&p, actual).ok().map(|()| p))
        .map_or_else(|| "not saved".to_string(), |p| p.display().to_string());
    if expected.size != actual.size {
        panic!(
            "picture {name} differs: size {:?}, reference {:?}; actual: {saved}",
            actual.size, expected.size
        );
    }
    let differing: Vec<(u32, u32)> = (0..actual.size.h)
        .flat_map(|y| (0..actual.size.w).map(move |x| (x, y)))
        .filter(|&(x, y)| actual.pixel(x, y) != expected.pixel(x, y))
        .collect();
    let (x, y) = differing.first().copied().unwrap_or_default();
    panic!(
        "picture {name} differs in {} pixels; first at {x},{y}: {:?}, reference {:?}; actual: {saved}",
        differing.len(),
        actual.pixel(x, y),
        expected.pixel(x, y)
    );
}

fn pictures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("pictures")
}

/// `<target dir>\picture-failures\<name>.png`: the nearest folder above the test program
/// that holds cargo's `CACHEDIR.TAG`, or else the test program's own folder.
fn failure_path(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let base = exe
        .ancestors()
        .find(|d| d.join("CACHEDIR.TAG").is_file())
        .or_else(|| exe.parent())?;
    let dir = base.join("picture-failures");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{name}.png")))
}

fn swap_red_blue(bytes: &[u8]) -> Vec<u8> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[a, g, b, alpha]| [b, g, a, alpha])
        .collect()
}

/// Writes `docs\images\<name>.png` only when `SNIP_README_STILLS=1`.
/// Regenerate the ignored stills with both commands and inspect each before committing.
///
/// `SNIP_README_STILLS=1 cargo test -p snip-render --test all readme_stills -- --ignored`
///
/// `SNIP_README_STILLS=1 cargo test -p snip-core --lib readme_stills -- --ignored`
pub fn write_readme_still(name: &str, b: &Bitmap) {
    if std::env::var_os("SNIP_README_STILLS").is_none_or(|v| v != "1") {
        return;
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/images")
        .join(format!("{name}.png"));
    if let Err(e) = write_picture(&path, b) {
        panic!("cannot write {}: {e}", path.display());
    }
}

/// Writes `b` to `path` as a PNG, for pictures a person looks at (previews).
pub(crate) fn write_picture(path: &Path, b: &Bitmap) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), b.size.w, b.size.h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer
        .write_image_data(&swap_red_blue(&b.bgra))
        .map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())
}

fn read_png(path: &Path) -> Result<Bitmap, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let len = reader
        .output_buffer_size()
        .ok_or_else(|| "picture too large".to_string())?;
    let mut buf = vec![0; len];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!(
            "expected RGBA 8-bit, found {:?} {:?}",
            info.color_type, info.bit_depth
        ));
    }
    let size = Size {
        w: info.width,
        h: info.height,
    };
    let row = size.w as usize * 4;
    let rows = buf
        .chunks_exact(info.line_size)
        .take(size.h as usize)
        .flat_map(|line| line.get(..row).unwrap_or_default());
    let rgba: Vec<u8> = rows.copied().collect();
    Ok(Bitmap {
        size,
        bgra: swap_red_blue(&rgba),
    })
}
