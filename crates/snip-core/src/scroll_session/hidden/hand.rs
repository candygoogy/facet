//! Scrolling by hand on a real page: what the session sees during a scroll, and how often
//! it loses the place. The turns are wheel messages to the page's own window.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

/// One scroll of the user's: turns of the wheel, and the time between two.
const WAYS: [(&str, usize, u64); 4] = [
    ("slow", 1, 0),
    ("ordinary", 2, 110),
    ("fast", 3, 30),
    ("flick", 2, 8),
];

/// Every frame the session takes, with the time and the position the page reports then.
struct Timed {
    frames: WindowFrames,
    reader: ScrollReader,
    owner: ScrollOwner,
    began: Instant,
    seen: Arc<std::sync::Mutex<Vec<(u128, i64)>>>,
}

impl FrameSource for Timed {
    fn frame(&mut self) -> Option<Vec<u8>> {
        let px = self.frames.frame();
        let until = Instant::now() + Duration::from_millis(250);
        let report = self.reader.read(&self.owner, until).ok();
        let at = report
            .and_then(|r| r.position())
            .map_or(-1, |p| p.round() as i64);
        let mut seen = self.seen.lock().ok()?;
        seen.push((self.began.elapsed().as_millis(), at));
        px
    }
}

/// Prints the session's own log lines.
struct Lines;

impl tracing::Subscriber for Lines {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        m.target().ends_with("scroll_session")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Said(String);
        impl tracing::field::Visit for Said {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                self.0 += &format!(" {}={v:?}", f.name());
            }
        }
        let mut said = Said(String::new());
        event.record(&mut said);
        println!("log:{}", said.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn enter() {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn middle(zone: Rect) -> Point {
    Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    }
}

fn wheel(at: Point, pid: u32) -> MessageWheel {
    let window = PartWindow::at(at, pid).expect("the page's window");
    MessageWheel::at(at, pid, window).expect("a window for the wheel")
}

/// The user scrolls a page to its end in one way (`HAND_WAY`: a name of [`WAYS`]), resting
/// 700 ms after each scroll; told that the place is lost, they turn back notch by notch until
/// it is found. Prints how often that was and what the session saw of each scroll; saves the
/// picture, and with `SCROLL_KEEP` what the session saw.
#[test]
#[ignore = "hidden desktop: starts Edge on a local page; run under hidden.exe"]
fn a_page_scrolled_by_hand() {
    enter();
    let (page, scale) = (setting("SCROLL_PAGE", "text"), setting("SCROLL_SCALE", "1"));
    let way = setting("HAND_WAY", "ordinary");
    let (_, turns, gap) = *WAYS.iter().find(|w| w.0 == way).expect("a known way");
    let name = format!("hand-{}{page}-{scale}-{way}", setting("HAND_TAG", ""));
    let edge = Edge::start(&page, &scale, &name).expect("Edge with the test page");
    let zone = edge.client().expect("the client area");
    let hwnd = edge.hwnd.0 as isize;
    let reader = ScrollReader::new().expect("a reader");
    let owner = part_at(&reader, middle(zone)).expect("the page");
    let points = wheel_points(
        zone,
        middle(zone),
        (scale.parse::<f64>().unwrap() * 100.) as u32,
    );
    let mut hand = wheel(points[0], owner.pid);
    let (bar, controls) = channel();
    let lost = Arc::new(AtomicBool::new(false));
    let told = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicBool::new(false));
    let (waiting, ready) = (Arc::clone(&lost), Arc::clone(&started));
    let user = std::thread::spawn(move || {
        while !ready.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(900));
        let at = || truth(HWND(hwnd as *mut _)).map_or(0, |t| t.sy);
        let (began, mut scrolls, mut ends) = (Instant::now(), 0, 0);
        while ends < 2 && began.elapsed() < Duration::from_secs(70) {
            let from = at();
            let back = waiting.load(Ordering::Relaxed);
            for _ in 0..if back { 1 } else { turns } {
                hand.send(if back { -1 } else { 1 }).expect("a turn");
                let _ = bar.send(Control::UserScrolled);
                std::thread::sleep(Duration::from_millis(gap));
            }
            std::thread::sleep(Duration::from_millis(900));
            scrolls += 1;
            ends = if at() == from && !back { ends + 1 } else { 0 };
        }
        let _ = bar.send(Control::Done);
        scrolls
    });
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let began = Instant::now();
    let _log = tracing::subscriber::set_default(Lines);
    let keep = std::env::var_os("SCROLL_KEEP").map(PathBuf::from);
    if let Some(dir) = &keep {
        trace::start(dir, move || truth(HWND(hwnd as *mut _)).map(|t| t.sy));
    }
    let outcome = live_with(
        zone,
        (scale.parse::<f64>().unwrap() * 100.) as u32,
        |crop| {
            let reader = ScrollReader::new().ok()?;
            Some(Timed {
                frames: WindowFrames { hwnd, crop },
                owner: part_at(&reader, middle(zone))?,
                reader,
                began,
                seen: Arc::clone(&seen),
            })
        },
        Options {
            auto: false,
            max_height: 30_000,
        },
        &controls,
        &|event| match event {
            ScrollEvent::Started { .. } => started.store(true, Ordering::Relaxed),
            ScrollEvent::Say(line) => {
                println!("{:>6} ms says: {line}", began.elapsed().as_millis());
                told.fetch_add(usize::from(line == HAND_LOST), Ordering::Relaxed);
            }
            ScrollEvent::Progress { mode, .. } => {
                lost.store(mode == Mode::Waiting, Ordering::Relaxed);
            }
            _ => {}
        },
    );
    trace::finish(keep.is_some());
    let scrolls = user.join().expect("the user");
    // Each scroll: how far, how long, and how far on each frame on the way was.
    let seen = seen.lock().unwrap();
    let mut ways: Vec<(i64, usize, i64)> = Vec::new();
    let mut from: Option<usize> = None;
    for i in 1..seen.len() {
        if seen[i].1 != seen[i - 1].1 {
            from.get_or_insert(i - 1);
        } else if let Some(f) = from.take() {
            let inside = &seen[f + 1..i - 1];
            let first = inside.first().map_or(0, |s| s.1 - seen[f].1);
            ways.push((seen[i].1 - seen[f].1, inside.len(), first));
        }
    }
    println!("{name}: each scroll (px, looks on the way, px at the first): {ways:?}");
    let picture = outcome.picture.expect("a picture");
    save(&name, &picture).expect("saved");
    println!(
        "{name}: end {:?}, {scrolls} scrolls, lost {}, {} rows of {}",
        outcome.end,
        told.load(Ordering::Relaxed),
        picture.size.h,
        truth(edge.hwnd).map_or(0, |t| t.height),
    );
}

/// One run on an Edge that is already there. `auto`: Facet scrolls to the end. Else the user
/// makes `scrolls` scrolls of `turns` turns, `gap` ms apart; told that the place is lost they
/// turn back notch by notch until it is found.
fn one_run(
    edge: &Edge,
    reader: &ScrollReader,
    auto: bool,
    scrolls: usize,
    turns: usize,
    gap: u64,
) -> String {
    let zone = edge.client().expect("the client area");
    let hwnd = edge.hwnd.0 as isize;
    let owner = part_at(reader, middle(zone)).expect("the page");
    put(reader, &owner, 0.0).expect("back at the top");
    let mut hand = wheel(wheel_points(zone, middle(zone), 100)[0], owner.pid);
    let (bar, controls) = channel();
    let waiting = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let (lost, ready) = (Arc::clone(&waiting), Arc::clone(&started));
    // Dropped with the run: a bar that is gone cancels it.
    let _held = bar.clone();
    let user = std::thread::spawn(move || {
        while !ready.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if auto {
            return (0, 0, false);
        }
        std::thread::sleep(Duration::from_millis(700));
        let mut turn = |n: i32| {
            hand.send(n).expect("a turn");
            let _ = bar.send(Control::UserScrolled);
        };
        let (mut times, mut most, mut stuck) = (0, 0, false);
        for _ in 0..scrolls {
            for _ in 0..turns {
                turn(1);
                std::thread::sleep(Duration::from_millis(gap));
            }
            std::thread::sleep(Duration::from_millis(800));
            let mut back = 0;
            while lost.load(Ordering::Relaxed) && back < 12 {
                turn(-1);
                back += 1;
                std::thread::sleep(Duration::from_millis(750));
            }
            times += usize::from(back > 0);
            most = most.max(back);
            stuck |= lost.load(Ordering::Relaxed);
        }
        let _ = bar.send(Control::Done);
        (times, most, stuck)
    });
    let began = Instant::now();
    let joined = std::cell::Cell::new((0, 0));
    let options = Options {
        auto,
        max_height: 30_000,
    };
    let outcome = live_with(
        zone,
        100,
        |crop| Some(WindowFrames { hwnd, crop }),
        options,
        &controls,
        &|event| match event {
            ScrollEvent::Started { .. } => started.store(true, Ordering::Relaxed),
            ScrollEvent::Progress {
                mode, height, top, ..
            } => {
                waiting.store(mode == Mode::Waiting, Ordering::Relaxed);
                joined.set((height, top));
            }
            _ => {}
        },
    );
    let (times, most, stuck) = user.join().expect("the user");
    if let Some(picture) = &outcome.picture {
        let page = setting("SCROLL_PAGE", "text");
        save(
            &format!("hand-over-{page}-{}", setting("HAND_TAG", "")),
            picture,
        )
        .expect("saved");
    }
    format!(
        "end {:?} says {:?} lost {times} back {most} stuck {stuck} rows {} of {} time {:.1}",
        outcome.end,
        outcome.says,
        outcome.picture.map_or(0, |p| p.size.h),
        if auto {
            truth(edge.hwnd).map_or(0, |t| t.height)
        } else {
            i64::from(joined.get().1 + zone.height())
        },
        began.elapsed().as_secs_f64(),
    )
}

/// The same page over and over in one browser (`HAND_REPS` times): `HAND_SCROLLS` scrolls of
/// `HAND_TURNS` turns, `HAND_GAP` ms apart, or Facet by itself (`HAND_AUTO`).
#[test]
#[ignore = "hidden desktop: starts Edge on a local page; run under hidden.exe"]
fn over_and_over() {
    enter();
    let page = setting("SCROLL_PAGE", "text");
    let number = |name: &str, or: &str| -> u64 { setting(name, or).parse().unwrap() };
    let edge =
        Edge::start(&page, "1", &format!("over-{page}-{}", std::process::id())).expect("Edge");
    let reader = ScrollReader::new().expect("a reader");
    let auto = setting("HAND_AUTO", "0") == "1";
    let (turns, gap) = (number("HAND_TURNS", "2") as usize, number("HAND_GAP", "8"));
    let _log = tracing::subscriber::set_default(Lines);
    for rep in 0..number("HAND_REPS", "5") {
        let scrolls = number("HAND_SCROLLS", "6") as usize;
        let said = one_run(&edge, &reader, auto, scrolls, turns, gap);
        println!(
            "RUN {page} {} rep {rep} {said}",
            if auto {
                "auto".into()
            } else {
                format!("{turns}x{gap}")
            }
        );
    }
}
