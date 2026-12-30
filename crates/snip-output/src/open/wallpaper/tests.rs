use super::*;
use snip_geometry::frame::wallpaper::Position;
use snip_geometry::{Bitmap, Size};

fn fixture(file: Option<std::path::PathBuf>) -> Source {
    let monitor = Rect {
        right: 2,
        bottom: 1,
        ..Rect::default()
    };
    Source {
        monitor,
        desktop: monitor,
        position: Position::Center,
        rgb: [60, 40, 20],
        file,
    }
}

#[test]
fn the_worker_freezes_one_slide_and_refuses_bad_files() {
    // No shell query. Only the fake source can supply a file to this worker.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join(format!("frame-slide-{}", std::process::id()));
    let b = Bitmap {
        size: Size { w: 2, h: 1 },
        bgra: vec![10, 20, 30, 255, 1, 2, 3, 255],
    };
    let png = crate::encode_png(&b);
    assert!(!png.is_empty());
    std::fs::write(&path, &png).unwrap();
    let first = fixture(Some(path.clone()));
    let (tx, rx) = std::sync::mpsc::channel();
    let caller = std::thread::current().id();
    spawn(
        move || Some(first),
        move |result| {
            assert_ne!(caller, std::thread::current().id());
            tx.send(result).unwrap();
        },
    )
    .unwrap()
    .join()
    .unwrap();
    let frozen = rx.recv().unwrap().unwrap();
    std::fs::write(&path, b"broken").unwrap();
    assert_eq!(resolve(fixture(Some(path.clone()))).err(), Some("decode"));
    std::fs::remove_file(&path).unwrap();
    assert!(resolve(fixture(Some(path))).is_err());
    assert_eq!(frozen.sample(0.5, 0.5), [10, 20, 30, 255]);
    assert_eq!(
        resolve(fixture(None)).unwrap().sample(1., 1.),
        [20, 40, 60, 255]
    );
}

#[test]
fn failed_query_is_distinct_from_solid_colour() {
    let (tx, rx) = std::sync::mpsc::channel();
    spawn(|| None, move |r| tx.send(r.err()).unwrap())
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(rx.recv().unwrap(), Some("query"));
}

#[test]
fn frame_limits_agree_with_the_decoder_and_the_existing_encoders_keep_alpha_or_white() {
    for (w, h) in [
        (0, 1),
        (65536, 1),
        (65537, 1),
        (16384, 16384),
        (16385, 16384),
    ] {
        assert_eq!(
            snip_geometry::frame::byte_len(Size { w, h }).is_some(),
            super::super::openable_size(w, h)
        );
    }
    let b = Bitmap {
        size: Size { w: 32, h: 16 },
        bgra: (0..16)
            .flat_map(|_| {
                [[0, 0, 0, 0]; 16]
                    .into_iter()
                    .chain([[0, 0, 128, 128]; 16])
                    .flatten()
            })
            .collect(),
    };
    assert_eq!(
        crate::encode::decode_png(&crate::encode_png(&b)).as_ref(),
        Some(&b)
    );
    let jpg = crate::open_picture_bytes(&crate::encode_jpg(&b, 100)).unwrap();
    for (x, want) in [(4, [255, 255, 255, 255]), (28, [127, 127, 255, 255])] {
        let got = jpg.pixel(x, 8).unwrap();
        assert!(got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3));
    }
}
