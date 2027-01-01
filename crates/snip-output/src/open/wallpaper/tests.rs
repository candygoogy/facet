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
    // A good picture, by a path that isn't known to stay on this PC.
    let detour = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(path.file_name().unwrap());
    assert!(detour.is_file());
    assert_eq!(resolve(fixture(Some(detour))).err(), Some("check source"));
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
