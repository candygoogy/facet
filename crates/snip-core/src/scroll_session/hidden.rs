//! The session against a real page, and Facet's own windows of a run, on the hidden desktop
//! only: nothing here shows on the user's screen, takes input or captures a monitor.
//!
//! A real Edge (its own throwaway profile, the network blocked, a local test page) is
//! scrolled by the real session: UI Automation's reports, the mover's routes and the
//! stitcher, with the frames taken from the window itself (`PrintWindow`) instead of the
//! monitor, which a hidden desktop cannot give. The picture is then checked against the
//! page at places the run never stood on.
//!
//! Every test refuses to run unless its desktop is one of `hidden.exe`'s. Build the test
//! binary, then run it there:
//! `hidden.exe -- <snip_core test binary> --ignored --exact --nocapture scroll_session::hidden::<name>`
//! (through `agent_run.py browser`). Pictures go to
//! `D:\Workspace\Agents\scratch\r1222\scrolling-feature\e2e`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;

use snip_capture::scroll_report::ScrollReader;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{GetCurrentThreadId, WaitForMultipleObjects};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, FindWindowW, GetClassNameW, GetClientRect, GetWindowRect,
    GetWindowTextW, IsWindowVisible, MSG, PM_REMOVE, PW_RENDERFULLCONTENT, PeekMessageW,
    PostMessageW, TranslateMessage, WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR, w};

use super::*;

const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
const SCRATCH: &str = r"D:\Workspace\Agents\scratch\r1222\scrolling-feature";
const PAGES: &str = r"D:\Workspace\Agents\scratch\r1222\scrolling\pages";

fn object_name(h: HANDLE) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is writable for its whole length in bytes.
    let read =
        unsafe { GetUserObjectInformationW(h, UOI_NAME, Some(buf.as_mut_ptr().cast()), 512, None) };
    if read.is_err() {
        return String::new();
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Refuses unless this process runs on a desktop of `hidden.exe`'s own that is not the
/// one on the screen.
fn safe_desktop() -> Result<(), String> {
    let var = std::env::var("SNIP_HIDDEN_DESKTOP").map_err(|_| "not under hidden.exe")?;
    // SAFETY: neither handle may be closed.
    let own = unsafe {
        let station = GetProcessWindowStation().map_err(|e| e.to_string())?;
        let desk = GetThreadDesktop(GetCurrentThreadId()).map_err(|e| e.to_string())?;
        format!(
            "{}\\{}",
            object_name(HANDLE(station.0)),
            object_name(HANDLE(desk.0))
        )
    };
    // SAFETY: plain call; closed below.
    let input = unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001),
        )
    }
    .ok()
    .map(|d| {
        let n = object_name(HANDLE(d.0));
        // SAFETY: opened above.
        let _ = unsafe { CloseDesktop(d) };
        n
    });
    let desk = own.rsplit('\\').next().unwrap_or("");
    if own != var || !desk.starts_with("snip-hidden-") || input.as_deref() == Some(desk) {
        return Err(format!("unsafe desktop: own {own}, input {input:?}"));
    }
    Ok(())
}

/// The whole window `h` as packed BGRA through `PrintWindow`, and its rectangle on screen.
fn grab(h: HWND) -> Option<(Rect, Vec<u8>)> {
    let mut r = RECT::default();
    // SAFETY: plain read into a live local.
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    let (w, hh) = (r.right - r.left, r.bottom - r.top);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -hh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: GDI objects made and freed here; the DIB holds w * hh 32-bit pixels.
    unsafe {
        let screen = GetDC(Some(h));
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let out = dib.ok().and_then(|bitmap| {
            let old = SelectObject(memory, bitmap.into());
            let ok = PrintWindow(h, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT));
            let _ = GdiFlush();
            let len = (w as usize) * (hh as usize) * 4;
            let px = (ok.as_bool() && !bits.is_null()).then(|| {
                let mut px = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
                for p in px.as_chunks_mut::<4>().0 {
                    p[3] = 255;
                }
                px
            });
            SelectObject(memory, old);
            let _ = DeleteObject(bitmap.into());
            px
        });
        let _ = DeleteDC(memory);
        ReleaseDC(Some(h), screen);
        out.map(|px| {
            (
                Rect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                },
                px,
            )
        })
    }
}

/// `crop` (screen pixels) out of a window grab.
fn cut(window: Rect, px: &[u8], crop: Rect) -> Option<Vec<u8>> {
    if window.intersect(&crop) != Some(crop) {
        return None;
    }
    let stride = window.width() as usize * 4;
    let (x0, y0) = (
        (crop.left - window.left) as usize,
        (crop.top - window.top) as usize,
    );
    let (cw, ch) = (crop.width() as usize, crop.height() as usize);
    let mut out = Vec::with_capacity(cw * ch * 4);
    for y in 0..ch {
        let at = (y0 + y) * stride + x0 * 4;
        out.extend_from_slice(&px[at..at + cw * 4]);
    }
    Some(out)
}

/// Frames of one rectangle of one window, read from the window itself.
struct WindowFrames {
    hwnd: isize,
    crop: Rect,
}

impl FrameSource for WindowFrames {
    fn frame(&mut self) -> Option<Vec<u8>> {
        let (window, px) = grab(HWND(self.hwnd as *mut _))?;
        cut(window, &px, self.crop)
    }
}

/// Writes `picture` as a PNG under the scratch folder's `e2e`.
fn save(name: &str, picture: &Bitmap) -> Result<PathBuf, String> {
    let dir = Path::new(SCRATCH).join("e2e");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{name}.png"));
    let png = snip_output::encode_png(picture);
    if png.is_empty() {
        return Err("no PNG".into());
    }
    std::fs::write(&path, png).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The browser's largest visible top-level window on this desktop.
fn browser_window() -> Option<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the address of the vector below, alive during EnumWindows.
        let found = unsafe { &mut *(l.0 as *mut Vec<(i64, isize)>) };
        let mut class = [0u16; 64];
        // SAFETY: plain reads of a window that may vanish (then they fail).
        unsafe {
            let n = GetClassNameW(h, &mut class) as usize;
            let mut r = RECT::default();
            if IsWindowVisible(h).as_bool()
                && String::from_utf16_lossy(&class[..n]) == "Chrome_WidgetWin_1"
                && GetWindowRect(h, &mut r).is_ok()
            {
                let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
                if area > 300 * 300 {
                    found.push((area, h.0 as isize));
                }
            }
        }
        BOOL(1)
    }
    let mut found: Vec<(i64, isize)> = Vec::new();
    // SAFETY: the callback only touches `found`, alive for the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
    found
        .into_iter()
        .max_by_key(|f| f.0)
        .map(|f| HWND(f.1 as *mut _))
}

/// Our own test page's title, which says its true position: `sy=<px>;...;h=<px>;...`.
fn truth(h: HWND) -> Option<(i64, i64)> {
    let mut buf = vec![0u16; 4096];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    let text = String::from_utf16_lossy(&buf[..n]);
    let value = |key: &str| {
        text.split(';')
            .find_map(|kv| kv.strip_prefix(key))
            .and_then(|v| v.parse::<i64>().ok())
    };
    Some((value("sy=")?, value("h=")?))
}

/// A real Edge on a local page, in a profile of its own, with the network blocked. Closed
/// and its profile deleted when dropped.
struct Edge {
    child: Child,
    hwnd: HWND,
    profile: PathBuf,
}

impl Edge {
    fn start(page: &str, scale: &str, name: &str) -> Result<Edge, String> {
        safe_desktop()?;
        let profile = Path::new(SCRATCH).join("profiles").join(name);
        if profile.exists() {
            std::fs::remove_dir_all(&profile).map_err(|e| e.to_string())?;
        }
        std::fs::create_dir_all(&profile).map_err(|e| e.to_string())?;
        let url = format!("file:///{}/{page}.html", PAGES.replace('\\', "/"));
        // A child started without a desktop of its own gets this process's: the hidden one.
        let child = Command::new(EDGE)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
                "--disable-extensions",
                "--disable-default-apps",
                "--disable-domain-reliability",
                "--disable-client-side-phishing-detection",
                "--disable-breakpad",
                "--no-pings",
                "--edge-skip-compat-layer-relaunch",
                // A window on a desktop that is not shown counts as covered, and Chromium
                // stops drawing it.
                "--disable-features=CalculateNativeWinOcclusion",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
                "--disable-background-timer-throttling",
                // Nothing may leave the machine.
                "--proxy-server=127.0.0.1:9",
                "--host-resolver-rules=MAP * ~NOTFOUND",
                "--window-position=0,0",
                "--window-size=1280,900",
            ])
            .arg(format!("--force-device-scale-factor={scale}"))
            .arg(format!("--app={url}"))
            .spawn()
            .map_err(|e| format!("Edge did not start: {e}"))?;
        let mut edge = Edge {
            child,
            hwnd: HWND::default(),
            profile,
        };
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(20) {
            if let Some(h) = browser_window()
                && truth(h).is_some()
            {
                edge.hwnd = h;
                // First paints and image loads.
                std::thread::sleep(Duration::from_millis(1500));
                return Ok(edge);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("no Edge window with the test page".into())
    }

    /// The window's client area on screen.
    fn client(&self) -> Option<Rect> {
        let mut r = RECT::default();
        let mut origin = POINT::default();
        // SAFETY: plain reads into live locals; a gone window fails.
        unsafe {
            GetClientRect(self.hwnd, &mut r).ok()?;
            ClientToScreen(self.hwnd, &mut origin)
                .as_bool()
                .then_some(())?;
        }
        Some(Rect {
            left: origin.x,
            top: origin.y,
            right: origin.x + r.right,
            bottom: origin.y + r.bottom,
        })
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: plain call; a gone window fails.
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(8) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

/// A real page, scrolled by the real session from its top to its end: the run ends at the
/// bottom, the picture is as tall as the page, and its rows are the page's at three places
/// the page is put on afterwards.
#[test]
#[ignore = "hidden desktop: starts Edge on a local page; run under hidden.exe"]
fn a_real_page_scrolls_into_one_picture() {
    safe_desktop().expect("a hidden desktop");
    let (page, scale) = (setting("SCROLL_PAGE", "text"), setting("SCROLL_SCALE", "1"));
    let name = format!("e2e-{page}-{scale}");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let edge = Edge::start(&page, &scale, &name).expect("Edge with the test page");
    let zone = edge.client().expect("the window's client area");
    let scale_percent = (scale.parse::<f64>().expect("a scale") * 100.0).round() as u32;
    let hwnd = edge.hwnd.0 as isize;

    let began = Instant::now();
    let heights: RefCell<Vec<(Duration, u32)>> = RefCell::new(Vec::new());
    let said: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
    let crop_seen: RefCell<Option<Rect>> = RefCell::new(None);
    let (bar, controls) = channel();
    // A run that waits for the user (by hand) would never end here: Done after a while,
    // so the test ends and says what happened.
    let limit = Duration::from_secs(setting("SCROLL_LIMIT_S", "90").parse().unwrap_or(90));
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        let _ = bar.send(Control::Done);
    });
    let outcome = live_with(
        zone,
        scale_percent,
        |crop| Some(WindowFrames { hwnd, crop }),
        Options {
            auto: true,
            max_height: 30_000,
        },
        &controls,
        &|event| match event {
            ScrollEvent::Started { crop } => {
                println!(
                    "{:>6} ms started, crop {crop:?}",
                    began.elapsed().as_millis()
                );
                *crop_seen.borrow_mut() = Some(crop);
            }
            ScrollEvent::Progress {
                height, mode, top, ..
            } => {
                let mut h = heights.borrow_mut();
                if h.last().is_none_or(|l| l.1 != height) {
                    println!(
                        "{:>6} ms {height} px joined, {mode:?}, view at {top}",
                        began.elapsed().as_millis()
                    );
                    h.push((began.elapsed(), height));
                }
            }
            ScrollEvent::Say(line) => {
                println!("{:>6} ms says: {line}", began.elapsed().as_millis());
                said.borrow_mut().push(line);
            }
            ScrollEvent::Ended(_) => {}
        },
    );
    let took = began.elapsed();
    let crop = crop_seen.borrow().expect("the run found its part");
    let (width, frame_h) = (crop.width() as usize, crop.height() as usize);
    let picture = outcome.picture.expect("a picture");
    let saved = save(&name, &picture).expect("the picture saved");
    let heights = heights.into_inner();
    let mut steps: Vec<u128> = heights
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).as_millis())
        .collect();
    steps.sort_unstable();
    let median = steps.get(steps.len() / 2).copied().unwrap_or(0);
    let screens = f64::from(picture.size.h) / frame_h as f64 - 1.0;
    println!(
        "{name}: end {:?}, says {:?}, said {:?}; picture {} x {} ({}); crop {width} x {frame_h}; \
         {} steps, median {median} ms a step, {:.2} s in all, {:.2} s a screen",
        outcome.end,
        outcome.says,
        said.into_inner(),
        picture.size.w,
        picture.size.h,
        saved.display(),
        steps.len(),
        took.as_secs_f64(),
        took.as_secs_f64() / screens.max(0.01),
    );
    assert_eq!(outcome.end, End::Bottom);
    assert_eq!(picture.size.w as usize, width);

    // The page against the picture, at places the run did not choose.
    let reader = ScrollReader::new().expect("a reader");
    let middle = Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    };
    let owner = reader.owner_at(middle).expect("the page");
    let read = || {
        reader
            .read(&owner, Instant::now() + Duration::from_millis(250))
            .ok()
    };
    let last = read().expect("a report");
    let extent = last.extent().expect("a range");
    assert_eq!(
        picture.size.h as usize,
        extent.round() as usize + frame_h,
        "the picture is as tall as the page"
    );
    let (_, page_height) = truth(edge.hwnd).expect("the page's own word");
    println!("{name}: the page says it is {page_height} px tall");
    let mut frames = WindowFrames { hwnd, crop };
    let stride = width * 4;
    let mut wrong_rows = 0usize;
    for share in [0.23, 0.5, 0.77] {
        let target = (extent * share).round();
        let percent = last.percent_for(target).expect("a percent");
        // Slow here (UI Automation waits two seconds on a hidden desktop), but exact.
        reader.scroll_to(&owner, percent).expect("the page moved");
        let mut at = None;
        let waited = Instant::now();
        while waited.elapsed() < Duration::from_secs(6) {
            std::thread::sleep(Duration::from_millis(400));
            let now = read().and_then(|r| r.position());
            if now.is_some() && now == at {
                break;
            }
            at = now;
        }
        let position = at.expect("a position").round() as usize;
        std::thread::sleep(Duration::from_millis(400));
        let frame = frames.frame().expect("a frame");
        // The middle half: clear of the page's own bars at its top and bottom.
        let differ = (frame_h / 4..frame_h * 3 / 4)
            .filter(|y| {
                let page_row = (position + y) * stride;
                frame[y * stride..(y + 1) * stride] != picture.bgra[page_row..page_row + stride]
            })
            .count();
        println!(
            "{name}: at {position} px, {differ} of {} rows differ",
            frame_h / 2
        );
        wrong_rows += differ;
    }
    assert_eq!(wrong_rows, 0, "rows of the picture differ from the page");
}

/// One window, as a picture.
fn window_picture(hwnd: HWND) -> Option<Bitmap> {
    let (r, bgra) = grab(hwnd)?;
    Some(Bitmap {
        size: Size {
            w: r.width(),
            h: r.height(),
        },
        bgra,
    })
}

/// Lets the windows of this thread run for `ms`: their messages, and their frames on the
/// compositor's clock.
fn pump(
    ms: u64,
    bar: &crate::scroll_bar_window::ScrollBar,
    border: &mut crate::scroll_border_window::ScrollBorder,
) {
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(ms) {
        let mut msg = MSG::default();
        // SAFETY: the standard message loop of this thread's own windows.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let waits = bar.frame_waits().or_else(|| border.frame_waits());
        let Some(handle) = waits.and_then(|w| w.first().copied()) else {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        // SAFETY: one live handle of the kit's frame clock.
        let woke = unsafe { WaitForMultipleObjects(&[handle], false, 50) };
        let signalled = (woke == WAIT_OBJECT_0).then_some(handle);
        bar.on_frame(signalled);
        border.on_frame(signalled);
    }
}

/// The bar, the border and the rail of a run as they show, saved as pictures to look at:
/// while Facet scrolls, and while waiting by hand.
#[test]
#[ignore = "hidden desktop: shows Facet's own windows; run under hidden.exe"]
fn the_bar_border_and_rail_show() {
    use crate::scroll_bar_window::ScrollBar;
    use crate::scroll_border_window::ScrollBorder;
    use snip_render::{Backend, Renderer, ScrollBarState, ScrollRail, ScrollWho};

    safe_desktop().expect("a hidden desktop");
    // SAFETY: a plain call at the start of the test.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let renderer = Renderer::new(Backend::Hardware).expect("a renderer");
    let layout = snip_win::monitors().expect("the monitors");
    let monitor = layout.monitors()[0].clone();
    let zone = Rect {
        left: monitor.bounds.left + 300,
        top: monitor.bounds.top + 200,
        right: monitor.bounds.left + 1100,
        bottom: monitor.bounds.top + 800,
    };
    let state = |height, who| ScrollBarState {
        height,
        who,
        max_height: 30_000,
    };
    let bar =
        ScrollBar::show(&renderer, zone, state(0, ScrollWho::Facet), |_| {}).expect("the bar");
    let mut border = ScrollBorder::show(&renderer, zone, monitor.bounds, monitor.scale_percent)
        .expect("the border");
    let rail = |joined, view_top, waiting| ScrollRail {
        total: 9_000,
        from: 0,
        joined,
        view_top,
        view_height: 600,
        waiting,
    };
    for (name, height, who, rail) in [
        ("auto", 3_480, ScrollWho::Facet, rail(3_480, 2_880, false)),
        (
            "waiting",
            4_100,
            ScrollWho::Waiting,
            rail(4_100, 5_300, true),
        ),
    ] {
        bar.update(state(height, who));
        border.set_rail(rail);
        pump(900, &bar, &mut border);
        // SAFETY: plain lookups of this thread's own windows by their class.
        let (bar_window, border_window) = unsafe {
            (
                FindWindowW(w!("snip.scrollbar"), PCWSTR::null()).expect("the bar's window"),
                FindWindowW(w!("snip.scrollborder"), PCWSTR::null()).expect("the border's window"),
            )
        };
        let bar_picture = window_picture(bar_window).expect("the bar's picture");
        let border_picture = window_picture(border_window).expect("the border's picture");
        println!(
            "{name}: bar {} x {}, border {} x {}; saved {} and {}",
            bar_picture.size.w,
            bar_picture.size.h,
            border_picture.size.w,
            border_picture.size.h,
            save(&format!("bar-{name}"), &bar_picture)
                .expect("saved")
                .display(),
            save(&format!("border-{name}"), &border_picture)
                .expect("saved")
                .display(),
        );
    }
    bar.leave();
    border.leave();
    pump(600, &bar, &mut border);
    assert!(!bar.is_open(), "the bar has left");
    assert!(!border.is_open(), "the border has left");
}

/// A tall picture in the editor as it opens: fitted to the width, its top showing. Saved
/// as a picture to look at.
#[test]
#[ignore = "hidden desktop: shows an editor window; run under hidden.exe"]
fn a_tall_picture_opens_at_the_width_with_its_top() {
    use crate::editor_window::{Editor, EditorOptions};

    safe_desktop().expect("a hidden desktop");
    // SAFETY: a plain call at the start of the test.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // Bands 100 rows tall, each darker than the one before, the first one marked.
    let (w, h) = (1280u32, 9_000u32);
    let mut tall = Bitmap::new(Size { w, h });
    for (y, row) in tall.bgra.chunks_exact_mut(w as usize * 4).enumerate() {
        let band = (y / 100) as u8;
        let shade = 255 - band.wrapping_mul(2);
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = if y < 100 && x < 400 {
                [0x00, 0x78, 0xd4, 0xff]
            } else {
                [shade, shade, shade, 0xff]
            };
        }
    }
    let editor = Editor::open_with(
        Arc::new(tall),
        None,
        EditorOptions {
            show: true,
            animations: Some(false),
            ..EditorOptions::default()
        },
    )
    .expect("an editor");
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(1200) {
        let mut msg = MSG::default();
        // SAFETY: the standard message loop of this thread's own windows.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let picture = window_picture(HWND(editor.hwnd() as *mut _)).expect("the editor's picture");
    println!(
        "editor {} x {}; saved {}",
        picture.size.w,
        picture.size.h,
        save("editor-tall", &picture).expect("saved").display()
    );
}
