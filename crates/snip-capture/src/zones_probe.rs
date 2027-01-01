//! A read-only probe of Facet's zone pipeline on the front browser window, run by hand on a
//! page whose zones misbehave (X, for one). It runs the same readers the overlay uses (the
//! page through its renderer window, then the browser's controls; and the whole window at
//! once) and writes, as JSON, only numbers: control type ids, depths, rectangles relative to
//! the window, the chain and default level at a grid of points, read times and how many
//! rectangles moved between two reads. Never a name, text, title, address or picture. It
//! opens no window and sends no input.
//!
//! The front browser window is the topmost visible, unminimised Chromium window (Edge or
//! Chrome) with one visible page; keep it visible on screen while the probe runs.
//!
//! `zone_probe_front_app` does the same for one app window with the whole-window reader
//! (see its comment); `run-app-probe.ps1` in the job's scratch folder runs it after a
//! countdown on the window in front.

use std::fmt::Write as _;

use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, IsIconic};

use snip_geometry::ZoneLevel;

use super::*;
use crate::uia::{Client, ProbePart};

/// The visible frame of top-level window `hwnd`, or `None` when it is gone or cloaked.
pub(super) fn top_level_bounds(hwnd: HWND) -> Option<Rect> {
    let raw = window_rect(hwnd)?;
    if snip_win::is_cloaked(hwnd) {
        return None;
    }
    let bounds = snip_win::extended_frame(hwnd).unwrap_or(raw);
    (!bounds.is_empty()).then_some(bounds)
}

const OUT_ENV: &str = "SNIP_ZONE_PROBE_OUT";
/// Grid step in DIP.
const STEP_DIP: i32 = 16;

#[test]
#[ignore = "desktop: reads the front browser window's UI Automation tree. When the user is away, run `SNIP_ZONE_PROBE_OUT=../../target/zone_probe_front_browser.json cargo test -p snip-capture --lib zones::probe::zone_probe_front_browser -- --ignored --exact --nocapture`"]
fn zone_probe_front_browser() {
    let out = std::env::var(OUT_ENV).expect("SNIP_ZONE_PROBE_OUT names the file to write");
    let json = snip_win::with_mta(run).expect("a visible Chromium window with one page");
    if let Some(dir) = std::path::Path::new(&out).parent() {
        std::fs::create_dir_all(dir).expect("output folder");
    }
    std::fs::write(&out, json).expect("write the probe output");
    println!("zone probe written to {out}");
}

unsafe extern "system" fn collect_top(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HWND>` `front_browser` passed, alive during the call.
    let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    list.push(h);
    BOOL(1)
}

/// The topmost visible Chromium window with exactly one visible renderer.
fn front_browser() -> Option<(HWND, Rect)> {
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes to the vector passed by pointer, alive for the call.
    unsafe { EnumWindows(Some(collect_top), LPARAM(&raw mut list as isize)) }.ok()?;
    list.into_iter().find_map(|h| {
        // SAFETY: read-only queries on an enumerated handle.
        let shown = unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() };
        if !shown || window_kind(h) != WindowKind::Chromium {
            return None;
        }
        let bounds = top_level_bounds(h)?;
        // SAFETY: read-only child lookup with a static class name.
        let renderer =
            unsafe { FindWindowExW(Some(h), None, w!("Chrome_RenderWidgetHostHWND"), None) };
        renderer.ok().map(|_| (h, bounds))
    })
}

fn renderer_of(hwnd: HWND) -> Option<HWND> {
    let mut previous = None;
    let mut found = None;
    // SAFETY: as in `browser_page`.
    while let Ok(child) = unsafe {
        FindWindowExW(
            Some(hwnd),
            previous,
            w!("Chrome_RenderWidgetHostHWND"),
            None,
        )
    } {
        previous = Some(child);
        // SAFETY: a read-only visibility query.
        if unsafe { IsWindowVisible(child) }.as_bool() {
            found = Some(child);
        }
    }
    found
}

struct Reader {
    name: &'static str,
    micros: u128,
    error: Option<String>,
    tree: Option<ZoneTree>,
    parts: usize,
    /// Whether a budget cut the read short; `None` where the reader does not say.
    truncated: Option<bool>,
}

fn page_reader(client: &Client, hwnd: HWND, window: Rect, clip: Rect) -> (Reader, Reader) {
    let job = Job {
        frame: None,
        reads: Arc::default(),
        stage: Stage::Parts,
        pointer: None,
        session: 0,
        id: hwnd.0 as usize as u64,
        window,
        wake: None,
        picture: None,
        recompose: None,
        ahead: true,
    };
    let start = Instant::now();
    let page = browser_page(client, hwnd, &job, clip, start + crate::uia::DEADLINE);
    let micros = start.elapsed().as_micros();
    let (tree, inputs, error) = match page {
        Ok((tree, _, inputs)) => (Some(tree), Some(inputs), None),
        Err(e) => (None, None, Some(format!("{e:?}"))),
    };
    let parts = inputs.as_ref().map_or(0, |p| p.zones.len());
    let page = Reader {
        name: "page",
        micros,
        error,
        tree: tree.clone(),
        parts,
        truncated: None,
    };
    // The browser stage: the controls outside the page join the page's tree.
    let start = Instant::now();
    let (tree, error, truncated, parts) = match &inputs {
        Some(inputs) => match client.snapshot(
            hwnd,
            clip,
            inputs.native(),
            inputs.placement.scale,
            View::Browser(inputs.bounds),
            start + crate::uia::DEADLINE,
        ) {
            Ok(s) => {
                let (truncated, n) = (s.truncated, s.parts.len());
                (
                    inputs.with_controls(window, s.parts).or(tree),
                    None,
                    truncated,
                    n,
                )
            }
            Err(e) => (tree, Some(format!("{e:?}")), false, 0),
        },
        None => (None, Some("no page".into()), false, 0),
    };
    let browser = Reader {
        name: "page+controls",
        micros: start.elapsed().as_micros(),
        error,
        tree,
        parts,
        truncated: Some(truncated),
    };
    (page, browser)
}

fn window_reader(
    client: &Client,
    hwnd: HWND,
    window: Rect,
    clip: Rect,
    kind: WindowKind,
) -> Reader {
    let start = Instant::now();
    let placement = Placement::live(window);
    let scale = placement.scale;
    let mut zones = child_zones_in(hwnd, window);
    let mut error = None;
    let mut truncated = false;
    let mut parts = 0;
    let snap = snapshot_window_parts(
        kind,
        window,
        clip,
        placement,
        &mut zones,
        &[],
        start,
        start + crate::uia::DEADLINE,
        || false,
        |target, area, children, view, deadline| {
            let res = client.snapshot(
                target.unwrap_or(hwnd),
                area,
                children,
                scale,
                view,
                deadline,
            );
            match &res {
                Ok(s) => {
                    truncated |= s.truncated;
                    parts += s.parts.len();
                }
                Err(e) => error = Some(format!("{e:?}")),
            }
            (res, Instant::now())
        },
    );
    let tree = match snap {
        WindowSnapshot::Done { tree, .. } => Some(tree),
        _ => None,
    };
    Reader {
        name: "window",
        micros: start.elapsed().as_micros(),
        error,
        tree,
        parts,
        truncated: Some(truncated),
    }
}

fn rect_json(out: &mut String, r: Rect, origin: Rect) {
    let _ = write!(
        out,
        "[{},{},{},{}]",
        r.left - origin.left,
        r.top - origin.top,
        r.right - origin.left,
        r.bottom - origin.top
    );
}

fn reader_json(out: &mut String, reader: &Reader, window: Rect, scale: u32) {
    let _ = write!(
        out,
        "{{\"name\":\"{}\",\"micros\":{},\"parts\":{},\"truncated\":{},\"error\":{}",
        reader.name,
        reader.micros,
        reader.parts,
        reader
            .truncated
            .map_or_else(|| "null".to_owned(), |t| t.to_string()),
        reader
            .error
            .as_ref()
            .map_or("null".to_owned(), |e| format!("\"{e}\""))
    );
    let Some(tree) = &reader.tree else {
        out.push('}');
        return;
    };
    // Zones in placement order; a chain refers to them by index.
    let zones: Vec<Zone> = tree.zones().collect();
    let index: HashMap<(Rect, u16, u16), usize> = zones
        .iter()
        .enumerate()
        .map(|(i, z)| ((z.rect, z.control, z.depth), i))
        .collect();
    out.push_str(",\"zones\":[");
    for (i, z) in zones.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('[');
        rect_json(out, z.rect, window);
        let _ = write!(out, ",{},{},{}]", z.kind as u8, z.control, z.depth);
    }
    // Each point: x, y (relative), the chain's zone indices after the level rules (-1 for a
    // level the rules made, such as a merged one), and the default's position in it.
    out.push_str("],\"points\":[");
    let rules = ZoneScale::new(scale);
    let step = (STEP_DIP * scale as i32 / 100).max(1);
    let mut first = true;
    let mut chain = Vec::new();
    let mut y = window.top + step / 2;
    while y < window.bottom {
        let mut x = window.left + step / 2;
        while x < window.right {
            tree.chain_into(Point { x, y }, &mut chain);
            let raw: Vec<i64> = chain
                .iter()
                .map(|z| {
                    index
                        .get(&(z.rect, z.control, z.depth))
                        .map_or(-1, |&i| i as i64)
                })
                .collect();
            let pick = ZoneLevel::default().build(&mut chain, rules);
            let levels: Vec<i64> = chain
                .iter()
                .map(|z| {
                    index
                        .get(&(z.rect, z.control, z.depth))
                        .map_or(-1, |&i| i as i64)
                })
                .collect();
            let default = pick
                .and_then(|p| chain.iter().position(|z| *z == p))
                .map_or(-1, |i| i as i64);
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(
                out,
                "[{},{},{:?},{:?},{},",
                x - window.left,
                y - window.top,
                raw,
                levels,
                default
            );
            match pick {
                Some(p) => rect_json(out, p.rect, window),
                None => out.push_str("null"),
            }
            out.push(']');
            x += step;
        }
        y += step;
    }
    out.push_str("]}");
}

fn probe_json(out: &mut String, parts: &[ProbePart], window: Rect) {
    out.push('[');
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "[{},{},", p.parent.map_or(-1, |p| p as i64), p.control);
        rect_json(out, p.rect, window);
        let _ = write!(
            out,
            ",{},{},{},{},{}]",
            u8::from(p.offscreen),
            u8::from(p.is_control),
            u8::from(p.focusable),
            p.landmark,
            p.role
        );
    }
    out.push(']');
}

fn moved(a: Option<&ZoneTree>, b: Option<&ZoneTree>) -> (usize, usize) {
    let (Some(a), Some(b)) = (a, b) else {
        return (0, 0);
    };
    let later: HashSet<Rect> = b.zones().map(|z| z.rect).collect();
    let total = a.zones().count();
    (
        a.zones().filter(|z| !later.contains(&z.rect)).count(),
        total,
    )
}

fn median(v: &[u128]) -> u128 {
    let mut v = v.to_vec();
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

fn run() -> Option<String> {
    let client = Client::new().ok()?;
    let (hwnd, window) = front_browser()?;
    let clip = virtual_screen_bounds()
        .and_then(|vs| window.intersect(&vs))
        .unwrap_or(window);
    let scale = Placement::live(window).scale;
    let (page, browser) = page_reader(&client, hwnd, window, clip);
    let whole = window_reader(&client, hwnd, window, clip, WindowKind::Chromium);
    // The same page read again a moment later: zones that moved meanwhile with no input.
    std::thread::sleep(Duration::from_millis(400));
    let (again, _) = page_reader(&client, hwnd, window, clip);
    let (moved_count, moved_of) = moved(page.tree.as_ref(), again.tree.as_ref());
    let renderer = renderer_of(hwnd);
    let renderer_rect = renderer.and_then(window_rect).unwrap_or_default();
    let raw = renderer
        .and_then(|r| client.probe_parts(r).ok())
        .unwrap_or_default();
    let (base, view) = renderer.map_or((Vec::new(), Vec::new()), |r| client.probe_read_times(r, 7));
    let mut out = String::with_capacity(1 << 20);
    let _ = write!(
        out,
        "{{\"version\":1,\"scale\":{scale},\"window\":[{},{}],\"renderer\":",
        window.width(),
        window.height()
    );
    rect_json(&mut out, renderer_rect, window);
    let _ = write!(
        out,
        ",\"step_dip\":{STEP_DIP},\"moved\":[{moved_count},{moved_of}],\"read_micros\":{{\"base\":{:?},\"with_control_view\":{:?},\"base_median\":{},\"with_control_view_median\":{}}}",
        base,
        view,
        median(&base),
        median(&view)
    );
    out.push_str(",\"roles\":[");
    for (i, r) in crate::uia::PROBE_ROLES.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{r}\"");
    }
    out.push_str("],\"raw_columns\":[\"parent\",\"control\",\"rect\",\"offscreen\",\"is_control\",\"focusable\",\"landmark\",\"role\"],\"raw\":");
    probe_json(&mut out, &raw, window);
    out.push_str(",\"zone_columns\":[\"rect\",\"kind\",\"control\",\"depth\"],\"point_columns\":[\"x\",\"y\",\"chain\",\"levels\",\"default\",\"pick\"],\"readers\":[");
    for (i, reader) in [&page, &browser, &whole].into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        reader_json(&mut out, reader, window, scale);
    }
    out.push_str("]}");
    Some(out)
}

const PID_ENV: &str = "SNIP_ZONE_PROBE_PID";
const DELAY_ENV: &str = "SNIP_ZONE_PROBE_DELAY";

/// The same probe on one app window, for the modelled app layouts in the scorecard: the
/// whole window read at once, twice, with the raw parts, as numbers only. The window is
/// the first visible, unminimised top-level window of the process `SNIP_ZONE_PROBE_PID`
/// names, or else the foreground window `SNIP_ZONE_PROBE_DELAY` seconds (default 5) after
/// the start, so there is time to bring the app to the front. Facet's own windows and
/// the taskbar are refused.
#[test]
#[ignore = "desktop: reads one app window's UI Automation tree. When the user is away, run `SNIP_ZONE_PROBE_OUT=../../target/zone_probe_front_app.json cargo test -p snip-capture --lib zones::probe::zone_probe_front_app -- --ignored --exact --nocapture`"]
fn zone_probe_front_app() {
    let out = std::env::var(OUT_ENV).expect("SNIP_ZONE_PROBE_OUT names the file to write");
    let json = snip_win::with_mta(run_app).expect("a visible app window");
    if let Some(dir) = std::path::Path::new(&out).parent() {
        std::fs::create_dir_all(dir).expect("output folder");
    }
    std::fs::write(&out, json).expect("write the probe output");
    println!("zone probe written to {out}");
}

/// The window `zone_probe_front_app` reads.
fn front_app() -> Option<(HWND, Rect)> {
    let pid_of = |h: HWND| {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out pointer for this read-only query.
        unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
        pid
    };
    // SAFETY: read-only queries on a window handle.
    let shown = |h: HWND| unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() };
    let hwnd = match std::env::var(PID_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
    {
        Some(pid) => {
            let mut list: Vec<HWND> = Vec::new();
            // SAFETY: the callback only pushes to the vector passed by pointer.
            unsafe { EnumWindows(Some(collect_top), LPARAM(&raw mut list as isize)) }.ok()?;
            list.into_iter()
                .find(|&h| pid_of(h) == pid && shown(h) && top_level_bounds(h).is_some())?
        }
        None => {
            let secs = std::env::var(DELAY_ENV)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(5);
            std::thread::sleep(Duration::from_secs(secs));
            // SAFETY: a read-only query.
            unsafe { GetForegroundWindow() }
        }
    };
    if hwnd.is_invalid()
        || !shown(hwnd)
        || pid_of(hwnd) == std::process::id()
        || window_kind(hwnd) == WindowKind::Taskbar
    {
        return None;
    }
    Some((hwnd, top_level_bounds(hwnd)?))
}

fn run_app() -> Option<String> {
    let client = Client::new().ok()?;
    let (hwnd, window) = front_app()?;
    let clip = virtual_screen_bounds()
        .and_then(|vs| window.intersect(&vs))
        .unwrap_or(window);
    let scale = Placement::live(window).scale;
    let kind = window_kind(hwnd);
    let whole = window_reader(&client, hwnd, window, clip, kind);
    // The same window read again a moment later: zones that moved meanwhile with no input.
    std::thread::sleep(Duration::from_millis(400));
    let again = window_reader(&client, hwnd, window, clip, kind);
    let (moved_count, moved_of) = moved(whole.tree.as_ref(), again.tree.as_ref());
    let raw = client.probe_parts(hwnd).unwrap_or_default();
    let mut out = String::with_capacity(1 << 20);
    let kind = match kind {
        WindowKind::Chromium => 0,
        WindowKind::Taskbar => 1,
        WindowKind::Other => 2,
    };
    let _ = write!(
        out,
        "{{\"version\":1,\"scale\":{scale},\"window\":[{},{}],\"kind\":{kind},\"step_dip\":{STEP_DIP},\"moved\":[{moved_count},{moved_of}],\"read_micros\":[{},{}]",
        window.width(),
        window.height(),
        whole.micros,
        again.micros
    );
    out.push_str(",\"roles\":[");
    for (i, r) in crate::uia::PROBE_ROLES.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{r}\"");
    }
    out.push_str("],\"raw_columns\":[\"parent\",\"control\",\"rect\",\"offscreen\",\"is_control\",\"focusable\",\"landmark\",\"role\"],\"raw\":");
    probe_json(&mut out, &raw, window);
    out.push_str(",\"zone_columns\":[\"rect\",\"kind\",\"control\",\"depth\"],\"point_columns\":[\"x\",\"y\",\"chain\",\"levels\",\"default\",\"pick\"],\"readers\":[");
    reader_json(&mut out, &whole, window, scale);
    out.push_str("]}");
    Some(out)
}
