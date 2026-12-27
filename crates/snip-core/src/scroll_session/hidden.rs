//! The session against a real page, and Facet's own windows of a run, on the hidden desktop
//! only: nothing here shows on the user's screen, takes input or captures a monitor.
//!
//! Full Chromium (its own throwaway profile, the network blocked, a local test page) is
//! scrolled by the real session: UI Automation's reports, the mover's routes and the
//! stitcher, with the frames taken from the window itself (`PrintWindow`) instead of the
//! monitor, which a hidden desktop cannot give. The picture is then checked against the
//! page at places the run never stood on.
//!
//! Every test refuses to run unless its desktop is one of `hidden.exe`'s. Build the test
//! binary, then run it there:
//! `hidden.exe -- <snip_core test binary> --ignored --exact --nocapture scroll_session::hidden::<name>`
//! (through `agent_run.py browser`). Pictures go to
//! the e2e folder under SCROLL_SCRATCH.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;

use snip_capture::scroll_areas::{innermost, look};
use snip_capture::scroll_report::{ScrollOwner, ScrollReader};
use snip_geometry::Point;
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
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, FindWindowW, GetClassNameW, GetClientRect, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, HWND_TOP, IsWindowVisible, MSG, PM_REMOVE,
    PW_RENDERFULLCONTENT, PeekMessageW, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, TranslateMessage, WM_CLOSE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WindowFromPoint,
};
use windows::core::{BOOL, PCWSTR, w};

use super::*;

/// Full Playwright Chromium, never the default or signed-in system browser.
fn chromium() -> PathBuf {
    let path = std::env::var_os("SCROLL_CHROMIUM")
        .map(PathBuf::from)
        .expect("set SCROLL_CHROMIUM to the full Playwright Chromium chrome.exe");
    assert!(
        path.is_absolute() && path.is_file() && path.ends_with("chrome.exe"),
        "SCROLL_CHROMIUM must point to the full Playwright Chromium chrome.exe"
    );
    path
}

fn scratch() -> PathBuf {
    std::env::var_os("SCROLL_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/scroll"))
}
fn page_url(page: &str, suffix: &str) -> String {
    let file = format!("{page}.html");
    let path = std::env::var_os("SCROLL_PAGES_DIR")
        .map(|dir| PathBuf::from(dir).join(&file))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| scratch().join("pages").join(&file));
    assert!(
        path.is_file(),
        "set SCROLL_PAGES_DIR to the local fixtures containing {file}"
    );
    let path = std::path::absolute(path).expect("absolute fixture path");
    format!(
        "file:///{}{suffix}",
        path.to_string_lossy().replace('\\', "/")
    )
}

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

/// [`WindowFrames`] that also keeps what a run saw: with a name, every frame that differs
/// from the one before is written under the scratch folder's `e2e/frames` (the first 120),
/// to look at afterwards (`SCROLL_DUMP=1`).
struct Kept {
    frames: WindowFrames,
    name: Option<String>,
    last: Vec<u8>,
    written: usize,
}

impl FrameSource for Kept {
    fn frame(&mut self) -> Option<Vec<u8>> {
        let px = self.frames.frame()?;
        if let Some(name) = &self.name
            && self.written < 120
            && px != self.last
        {
            self.written += 1;
            let crop = self.frames.crop;
            let dir = scratch().join("e2e").join("frames");
            let picture = Bitmap {
                size: Size {
                    w: crop.width(),
                    h: crop.height(),
                },
                bgra: px.clone(),
            };
            if std::fs::create_dir_all(&dir).is_ok() {
                let _ = std::fs::write(
                    dir.join(format!("{name}-{:03}.png", self.written)),
                    snip_output::encode_png(&picture),
                );
            }
            self.last.clone_from(&px);
        }
        Some(px)
    }
}

/// Writes `picture` as a PNG under the scratch folder's `e2e`.
fn save(name: &str, picture: &Bitmap) -> Result<PathBuf, String> {
    let dir = scratch().join("e2e");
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

/// What our own test page says about itself in its title:
/// `sy=<px>;sx=<px>;h=<px>;v=<top>:<bottom>:<left>:<right>,...;fx=<left>:<top>:<right>:<bottom>,...`.
#[derive(Debug, Clone, Default)]
struct Truth {
    /// Its true position, device pixels.
    sy: i64,
    /// Its true sideways position (pages that say it).
    sx: Option<i64>,
    /// Its content's height.
    height: i64,
    /// What keeps moving on it (videos, spinners), in the content's own coordinates:
    /// top, bottom, left, right.
    moving: Vec<(i64, i64, i64, i64)>,
    /// What stays in place while it scrolls (pages that say it), in the view's own
    /// coordinates, device pixels: left, top, right, bottom.
    fixed: Vec<(i64, i64, i64, i64)>,
}

fn truth(h: HWND) -> Option<Truth> {
    let mut buf = vec![0u16; 4096];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    let text = String::from_utf16_lossy(&buf[..n]);
    let field = |key: &str| text.split(';').find_map(|kv| kv.strip_prefix(key));
    let number = |key: &str| field(key).and_then(|v| v.parse::<i64>().ok());
    let boxes = |key: &str| -> Vec<(i64, i64, i64, i64)> {
        field(key)
            .map(|v| {
                v.split(',')
                    .filter_map(|b| {
                        let n: Vec<i64> = b.split(':').filter_map(|x| x.parse().ok()).collect();
                        (n.len() == 4).then(|| (n[0], n[1], n[2], n[3]))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(Truth {
        sy: number("sy=")?,
        sx: number("sx="),
        height: number("h=")?,
        moving: boxes("v="),
        fixed: boxes("fx="),
    })
}

/// Full Chromium on a local page, in a profile of its own, with the network blocked. Closed
/// and its profile deleted when dropped.
struct Chromium {
    child: Child,
    hwnd: HWND,
    profile: PathBuf,
}

impl Chromium {
    fn start(page: &str, scale: &str, name: &str) -> Result<Chromium, String> {
        Chromium::start_at(page, "", scale, name)
    }

    /// [`Chromium::start`] with `suffix` after the page's address (`#ref`: our pages then hide
    /// their fixed parts).
    fn start_at(page: &str, suffix: &str, scale: &str, name: &str) -> Result<Chromium, String> {
        safe_desktop()?;
        let profiles = scratch().join("profiles");
        std::fs::create_dir_all(&profiles).map_err(|e| e.to_string())?;
        let profile = profiles.join(format!("{}-{name}", std::process::id()));
        std::fs::create_dir(&profile).map_err(|e| e.to_string())?;
        let url = page_url(page, suffix);
        // A child started without a desktop of its own gets this process's: the hidden one.
        let child = Command::new(chromium())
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
                // A window on a desktop that is not shown counts as covered, and Chromium
                // stops drawing it.
                "--disable-features=CalculateNativeWinOcclusion",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
                "--disable-background-timer-throttling",
                // Nothing may leave the machine.
                "--proxy-server=127.0.0.1:9",
                "--host-resolver-rules=MAP * ~NOTFOUND",
            ])
            .arg(format!(
                "--window-size={}",
                setting("SCROLL_WINDOW", "1280,900")
            ))
            .arg(format!(
                "--window-position={}",
                setting("SCROLL_WINDOW_AT", "0,0")
            ))
            .arg(format!("--force-device-scale-factor={scale}"))
            .arg(format!("--app={url}"))
            .spawn()
            .map_err(|e| format!("Chromium did not start: {e}"))?;
        let mut browser = Chromium {
            child,
            hwnd: HWND::default(),
            profile,
        };
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(20) {
            if let Some(h) = browser_window()
                && truth(h).is_some()
            {
                browser.hwnd = h;
                // First paints and image loads.
                std::thread::sleep(Duration::from_millis(1500));
                return Ok(browser);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("no Chromium window with the test page".into())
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

impl Drop for Chromium {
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

/// Puts the page at `position` with the exact route (slow here, two seconds inside UI
/// Automation, but exact) and waits until it rests there. The position it rests at.
fn put(reader: &ScrollReader, owner: &ScrollOwner, position: f64) -> Option<f64> {
    let read = || {
        reader
            .read(owner, Instant::now() + Duration::from_millis(250))
            .ok()
    };
    let percent = read()?.percent_for(position)?;
    reader.scroll_to(owner, percent).ok()?;
    let mut at = None;
    let waited = Instant::now();
    while waited.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(400));
        let now = read().and_then(|r| r.position());
        if now.is_some() && now == at {
            break;
        }
        at = now;
    }
    std::thread::sleep(Duration::from_millis(500));
    at
}

/// The innermost area at `at` of the window `hwnd`, asked for until the browser lists it.
fn area_at(hwnd: HWND, at: Point, scale_percent: u32) -> Option<ScrollArea> {
    let looking = Instant::now();
    loop {
        let look = look(hwnd.0 as isize, scale_percent);
        if let Ok(areas) = &look.areas
            && let Some(area) = innermost(areas, at)
        {
            return Some(*area);
        }
        if looking.elapsed() > Duration::from_secs(5) {
            println!("no area at {at:?}: {look:?}");
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// [`area_at`] with its live reference.
fn part_at(reader: &ScrollReader, hwnd: HWND, at: Point) -> Option<(ScrollArea, ScrollOwner)> {
    let area = area_at(hwnd, at, 100)?;
    Some((area, reader.owner(&area).ok()?))
}

/// A real page, scrolled by the real session to its end: the run ends at the bottom, the
/// picture is as tall as the page from where the run began, and its rows are the page's at
/// three places the page is put on afterwards. `SCROLL_PAGE`, `SCROLL_SCALE`,
/// `SCROLL_START` (a share of the way down to begin at), `SCROLL_WINDOW_AT` (the window's
/// corner, to push it over a monitor's edge), `SCROLL_EXPECT=any` (only that the run ends,
/// says something plain or gives a right picture) and `SCROLL_LIMIT_S` choose the case.
///
/// Compared are the columns that scroll (a column that shows the same at two places is a
/// side panel or blank) outside what the page says keeps moving, in the middle half of the
/// view (clear of bars at its top and bottom).
///
/// `SCROLL_FIXED=1` (pages that say where their fixed parts are and hide them when opened
/// with `#ref`): the whole picture is then compared, every row and column, with the page's
/// own rows without its fixed parts. Left out are only the places a fixed part may show
/// once (where the first view had it, or where the last view has it) and the columns of a
/// fixed side panel. A fixed picture pasted anywhere else, or page rows hidden under one,
/// differ. `SCROLL_COVER=1`: a window of another program comes over the part for three
/// seconds during the run; the run waits for it, says so and still gives the page.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_real_page_scrolls_into_one_picture() {
    safe_desktop().expect("a hidden desktop");
    let (page, scale) = (setting("SCROLL_PAGE", "text"), setting("SCROLL_SCALE", "1"));
    let start = setting("SCROLL_START", "0")
        .parse::<f64>()
        .expect("a share");
    let any = setting("SCROLL_EXPECT", "bottom") == "any";
    let name = format!(
        "e2e-{page}-{scale}{}{}",
        if start > 0.0 { "-midway" } else { "" },
        if setting("SCROLL_WINDOW_AT", "0,0") == "0,0" {
            ""
        } else {
            "-edge"
        }
    );
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let browser = Chromium::start(&page, &scale, &name).expect("Chromium with the test page");
    let client = browser.client().expect("the window's client area");
    // As the product does: only what the monitor shows is picked.
    let monitor = snip_win::monitors()
        .expect("the monitors")
        .nearest(Point {
            x: client.left + 20,
            y: client.top + 20,
        })
        .clone();
    let zone = client.intersect(&monitor.bounds).expect("on a monitor");
    let scale_percent = (scale.parse::<f64>().expect("a scale") * 100.0).round() as u32;
    let hwnd = browser.hwnd.0 as isize;
    let middle = Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    };
    println!(
        "{name}: zone {zone:?} of client {client:?} on monitor {:?}",
        monitor.bounds
    );

    // Where the run begins.
    let reader = ScrollReader::new().expect("a reader");
    let area = area_at(browser.hwnd, middle, scale_percent);
    let owner = area.and_then(|area| reader.owner(&area).ok());
    let mut origin = 0.0;
    if let Some(owner) = &owner {
        let before = reader
            .read(owner, Instant::now() + Duration::from_millis(250))
            .ok();
        origin = before.as_ref().and_then(|r| r.position()).unwrap_or(0.0);
        if start > 0.0 {
            let extent = before.and_then(|r| r.extent()).expect("a range");
            origin = put(&reader, owner, (extent * start).round()).expect("a start");
        }
    }
    println!("{name}: starts at {origin} px");

    let began = Instant::now();
    let heights: RefCell<Vec<(Duration, u32)>> = RefCell::new(Vec::new());
    let said: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
    let crop_seen: RefCell<Option<Rect>> = RefCell::new(None);
    let (bar, controls) = channel();
    // Bound a stalled test and report what was joined.
    let limit = Duration::from_secs(setting("SCROLL_LIMIT_S", "90").parse().unwrap_or(90));
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        let _ = bar.send(Control::Done);
    });
    // A pointer resting on a link as the run starts (`SCROLL_HOVER`). `start`: it leaves
    // when the run has its part, which is what the page hears when the shield comes up.
    // `stay`: it never leaves, as without a shield.
    let hover = setting("SCROLL_HOVER", "");
    let resting = Arc::new(std::sync::atomic::AtomicBool::new(!hover.is_empty()));
    let pointer = (!hover.is_empty()).then(|| {
        let pointer = rest_pointer(browser.hwnd, Arc::clone(&resting));
        // Time for the address bubble to show.
        std::thread::sleep(Duration::from_millis(1500));
        pointer
    });
    // Another program's window over the part, from about two seconds in, for three.
    let cover = (setting("SCROLL_COVER", "0") == "1").then(|| {
        let (x, y) = (zone.left + 200, zone.top + 150);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            let script = format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 $f = New-Object Windows.Forms.Form; $f.Text = 'cover'; \
                 $f.StartPosition = 'Manual'; $f.Left = {x}; $f.Top = {y}; \
                 $f.Width = 500; $f.Height = 300; $f.TopMost = $true; \
                 $t = New-Object Windows.Forms.Timer; $t.Interval = 3000; \
                 $t.add_Tick({{ $f.Close() }}); $t.Start(); \
                 [Windows.Forms.Application]::Run($f)"
            );
            let child = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .spawn();
            if let Ok(mut child) = child {
                let _ = child.wait();
            }
        })
    });
    // `SCROLL_KEEP=<folder>`: what the run saw, kept there when it does not reach the end.
    let keep = std::env::var_os("SCROLL_KEEP").map(PathBuf::from);
    if let Some(dir) = &keep {
        trace::start(dir, move || truth(HWND(hwnd as *mut _)).map(|said| said.sy));
    }
    let Some(area) = area else {
        assert!(any, "nothing scrolls at the middle");
        return;
    };
    let outcome = guarded(|| {
        live_with(
            area,
            zone,
            scale_percent,
            |crop| {
                Some(Kept {
                    frames: WindowFrames { hwnd, crop },
                    name: (setting("SCROLL_DUMP", "0") == "1").then(|| name.clone()),
                    last: Vec::new(),
                    written: 0,
                })
            },
            (Options { max_height: 30_000 }, None),
            &controls,
            &|event| match event {
                ScrollEvent::Started { crop } => {
                    println!(
                        "{:>6} ms started, crop {crop:?}",
                        began.elapsed().as_millis()
                    );
                    *crop_seen.borrow_mut() = Some(crop);
                    if hover == "start" {
                        resting.store(false, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                ScrollEvent::Progress { height, top, .. } => {
                    if setting("SCROLL_DUMP", "0") == "1" {
                        println!(
                            "{:>6} ms . {height} px joined, view at {top}",
                            began.elapsed().as_millis()
                        );
                    }
                    let mut h = heights.borrow_mut();
                    if h.last().is_none_or(|l| l.1 != height) {
                        println!(
                            "{:>6} ms {height} px joined, view at {top}",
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
        )
    });
    let took = began.elapsed();
    if keep.is_some() {
        trace::finish(outcome.end != End::Bottom);
    }
    resting.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Some(pointer) = pointer {
        let _ = pointer.join();
    }
    if let Some(cover) = cover {
        let _ = cover.join();
        assert!(
            said.borrow().contains(&COVER_WAITING),
            "the run never saw the window over its part: {:?}",
            said.borrow()
        );
    }
    let heights = heights.into_inner();
    let mut steps: Vec<u128> = heights
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).as_millis())
        .collect();
    steps.sort_unstable();
    let median = steps.get(steps.len() / 2).copied().unwrap_or(0);
    println!(
        "{name}: end {:?}, says {:?}, said {:?}; {} steps, median {median} ms a step, {:.2} s in all",
        outcome.end,
        outcome.says,
        said.into_inner(),
        steps.len(),
        took.as_secs_f64(),
    );
    assert!(
        took < limit + Duration::from_secs(20),
        "the run did not end"
    );
    let Some(picture) = outcome.picture else {
        // Nothing kept: a plain line must say why, and only where that was allowed.
        assert!(outcome.says.is_some(), "no picture and no word");
        assert!(any, "no picture: {:?}", outcome.says);
        return;
    };
    let crop = crop_seen.borrow().expect("the run found its part");
    let (width, frame_h) = (crop.width() as usize, crop.height() as usize);
    let saved = save(&name, &picture).expect("the picture saved");
    let screens = f64::from(picture.size.h) / frame_h as f64 - 1.0;
    println!(
        "{name}: picture {} x {} ({}); crop {width} x {frame_h}; {:.2} s a screen",
        picture.size.w,
        picture.size.h,
        saved.display(),
        took.as_secs_f64() / screens.max(0.01),
    );
    assert_eq!(picture.size.w as usize, width);
    if !any {
        assert_eq!(outcome.end, End::Bottom);
    }

    // The page against the picture, at places the run did not choose.
    let owner = owner.expect("the page");
    let last = reader
        .read(&owner, Instant::now() + Duration::from_millis(250))
        .expect("a report");
    let extent = last.extent().expect("a range");
    if outcome.end == End::Bottom {
        let whole = (extent - origin).round() as usize + frame_h;
        assert_eq!(
            picture.size.h as usize, whole,
            "the picture is as tall as the page from where the run began"
        );
    }
    let said_by_page = truth(browser.hwnd).expect("the page's own word");
    println!(
        "{name}: the page says it is {} px tall, with {} moving boxes",
        said_by_page.height,
        said_by_page.moving.len()
    );
    // What UI Automation gives for the larger parts at chosen places of the page
    // (`SCROLL_RECTS=<position>,...`), relative to the crop: for a part that a run stops at.
    for position in setting("SCROLL_RECTS", "")
        .split(',')
        .filter_map(|p| p.trim().parse::<f64>().ok())
    {
        let at = put(&reader, &owner, position).expect("a position");
        let report = reader
            .read(&owner, Instant::now() + Duration::from_millis(250))
            .expect("a report");
        println!(
            "{name}: rectangles at {at} px (crop {} x {}), parts of 100 px and taller:",
            crop.width(),
            crop.height()
        );
        for part in report.parts.iter().filter(|p| p.rect.height() >= 100) {
            println!(
                "{name}:   id {:016x} type {} media {}: left {} top {} right {} bottom {}",
                part.id,
                part.control,
                part.media,
                part.rect.left - crop.left,
                part.rect.top - crop.top,
                part.rect.right - crop.left,
                part.rect.bottom - crop.top,
            );
        }
    }
    let mut frames = WindowFrames { hwnd, crop };
    let stride = width * 4;
    let reach = f64::from(picture.size.h) - frame_h as f64;
    let mut views: Vec<(usize, Vec<u8>)> = Vec::new();
    for share in [0.23, 0.5, 0.77] {
        let target = (origin + reach * share).round();
        let position = put(&reader, &owner, target).expect("a position").round() as usize;
        views.push((position, frames.frame().expect("a frame")));
    }
    let band = frame_h / 4..frame_h * 3 / 4;
    // A column scrolls when it shows something else at another place.
    let scrolls: Vec<bool> = (0..width)
        .map(|x| {
            band.clone().any(|y| {
                let at = y * stride + x * 4;
                views
                    .windows(2)
                    .any(|w| w[0].1[at..at + 4] != w[1].1[at..at + 4])
            })
        })
        .collect();
    let columns = scrolls.iter().filter(|c| **c).count();
    let mut wrong_rows = 0usize;
    for (position, frame) in &views {
        let offset = position - origin.round() as usize;
        let differ = band
            .clone()
            .filter(|y| {
                let content_y = (position + y) as i64;
                (0..width).any(|x| {
                    let moving = said_by_page.moving.iter().any(|m| {
                        (m.0..m.1).contains(&content_y) && (m.2..m.3).contains(&(x as i64))
                    });
                    let (in_frame, in_picture) =
                        (y * stride + x * 4, (offset + y) * stride + x * 4);
                    scrolls[x]
                        && !moving
                        && frame[in_frame..in_frame + 4] != picture.bgra[in_picture..in_picture + 4]
                })
            })
            .count();
        println!(
            "{name}: at {position} px, {differ} of {} rows differ ({columns} of {width} columns scroll)",
            band.len()
        );
        wrong_rows += differ;
    }
    // A run that ended within its first screen has no second place to compare with.
    assert!(
        columns * 4 > width || reach < frame_h as f64,
        "too few columns compared: {columns} of {width}"
    );
    assert_eq!(wrong_rows, 0, "rows of the picture differ from the page");
    if setting("SCROLL_FIXED", "0") != "1" {
        return;
    }

    // The page's own rows without its fixed parts, against the whole picture.
    // The page's view begins at the part's top left corner, which is the crop's when the
    // whole window is picked, as here: the page's own numbers are the crop's.
    // A box's shadow reaches past the box the page reports (`SCROLL_SHADOW=<px>`): it may
    // show where the box may, and nowhere else.
    let shadow: i64 = setting("SCROLL_SHADOW", "0").parse().expect("pixels");
    let fixed: Vec<_> = said_by_page
        .fixed
        .iter()
        .map(|b| (b.0 - shadow, b.1 - shadow, b.2 + shadow, b.3 + shadow))
        .collect();
    println!("{name}: fixed parts, in the crop: {fixed:?}");
    drop(browser);
    let reference =
        Chromium::start_at(&page, "#ref", &scale, &format!("{name}-ref")).expect("the reference");
    let (_, owner) = part_at(&reader, reference.hwnd, middle).expect("the reference page");
    let mut frames = WindowFrames {
        hwnd: reference.hwnd.0 as isize,
        crop,
    };
    let rows = picture.size.h as usize;
    let last_view = (rows - frame_h) as i64;
    // Where a fixed part may show: in a side panel's columns anywhere, else once where the
    // first view had it or where the last view has it.
    let may_show = |x: i64, row: i64| {
        fixed.iter().any(|b| {
            (b.0..b.2).contains(&x)
                && ((b.3 - b.1) * 2 >= frame_h as i64
                    || (b.1..b.3).contains(&row)
                    || (b.1..b.3).contains(&(row - last_view)))
        })
    };
    // A fixed side panel shows as the first view had it; below that its columns carry on
    // unchanged row after row. Anything that comes again there (a logo pasted at every
    // step) changes from one row to the next. The last view is left out: a panel's own
    // lower edge may show there.
    let panels: Vec<(i64, i64)> = fixed
        .iter()
        .filter(|b| (b.3 - b.1) * 2 >= frame_h as i64)
        .map(|b| (b.0.max(0), b.2.min(width as i64)))
        .collect();
    let repeats = (frame_h + 1..rows.saturating_sub(frame_h))
        .filter(|row| {
            panels.iter().any(|(left, right)| {
                let (from, to) = (*left as usize * 4, *right as usize * 4);
                picture.bgra[row * stride + from..row * stride + to]
                    != picture.bgra[(row - 1) * stride + from..(row - 1) * stride + to]
            })
        })
        .count();
    println!("{name}: {repeats} rows of a fixed side panel change below the first view");
    assert_eq!(repeats, 0, "something of a fixed side panel comes again");
    let (mut compared, mut differ, mut first_wrong) = (0usize, 0usize, None);
    let mut at = 0usize;
    while at < rows {
        let target = origin + at as f64;
        let position = put(&reader, &owner, target).expect("a position").round() as usize;
        let frame = frames.frame().expect("a frame");
        let offset = position - origin.round() as usize;
        for y in 0..frame_h {
            let row = offset + y;
            if row < at || row >= rows {
                continue;
            }
            compared += 1;
            let wrong = (0..width).any(|x| {
                let (in_frame, in_picture) = (y * stride + x * 4, row * stride + x * 4);
                !may_show(x as i64, row as i64)
                    && frame[in_frame..in_frame + 4] != picture.bgra[in_picture..in_picture + 4]
            });
            if wrong {
                differ += 1;
                first_wrong.get_or_insert(row);
            }
        }
        if offset + frame_h <= at {
            // The page did not go on: the count below tells.
            break;
        }
        at = offset + frame_h;
    }
    println!(
        "{name}: against the page without its fixed parts, {differ} of {compared} rows differ (first {first_wrong:?}); picture {rows} rows"
    );
    assert_eq!(compared, rows, "every row of the picture is compared");
    assert_eq!(
        differ, 0,
        "the picture differs from the page's own rows outside its fixed parts"
    );
}

/// A page that is scrolled sideways keeps its sideways place through a vertical move with
/// the exact route. (With "no scroll" for that axis the browser threw it back to the left edge.)
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_vertical_move_keeps_a_page_where_it_is_sideways() {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let browser =
        Chromium::start("wide", "1", "e2e-wide-move").expect("Chromium with the wide page");
    let zone = browser.client().expect("the window's client area");
    let middle = Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    };
    let reader = ScrollReader::new().expect("a reader");
    let (_, owner) = part_at(&reader, browser.hwnd, middle).expect("the page");
    let before = truth(browser.hwnd).expect("the page's own word");
    assert_eq!(before.sx, Some(400), "the page scrolled itself sideways");
    let extent = reader
        .read(&owner, Instant::now() + Duration::from_millis(250))
        .ok()
        .and_then(|r| r.extent())
        .expect("a range");
    for share in [0.3, 0.6] {
        put(&reader, &owner, (extent * share).round()).expect("a position");
        let now = truth(browser.hwnd).expect("the page's own word");
        println!("wide: at {} px down, {:?} px sideways", now.sy, now.sx);
        assert!(now.sy > before.sy, "the page moved down");
        assert_eq!(now.sx, Some(400), "and stayed where it was sideways");
    }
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

/// Real live-frame windows over a disposable target. No screen read, input or browser.
#[test]
#[ignore = "hidden desktop: shows the start frame and a target window"]
fn scrolling_frame_leaves_the_page_live_and_notices_window_changes() {
    use crate::scroll_bar_window::{BarAction, ScrollBar};
    use crate::scroll_border_window::ScrollBorder;
    use crate::scroll_pick::{Frame, middle, window_stamp};
    use crate::scroll_shield_window::ScrollShield;
    use snip_capture::scroll_areas::ScrollArea;
    use snip_geometry::Handle;
    use snip_render::{Backend, Renderer};

    safe_desktop().expect("a hidden desktop");
    // SAFETY: this test process runs alone on the hidden desktop.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let renderer = Renderer::new(Backend::Hardware).expect("renderer");
    let monitor = snip_win::monitors().unwrap().monitors()[0].clone();
    let bounds = monitor.bounds;
    let page = ScrollShield::new(bounds, || {}).unwrap();
    // A shield normally floats above other programs. A page must stay
    // below the topmost grips even when we give it the foreground.
    // SAFETY: this test owns the stand-in on its private desktop.
    unsafe {
        SetWindowPos(
            page.hwnd(),
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
        .unwrap();
    }
    page.show();
    let window = page.hwnd().0 as isize;
    let area = ScrollArea {
        window,
        pid: std::process::id().wrapping_add(1), // A child process owns the content.
        owner: 7,
        rect: bounds,
        percent: 10.,
        view: 30.,
        depth: 1,
    };
    let frame = Frame::new(
        area,
        window_stamp(window).unwrap(),
        snip_capture::scroll_areas::min_frame_height(monitor.scale_percent),
        &monitor,
        None,
    )
    .unwrap();
    assert!(frame.still_there());
    let mut zone = frame.zone;
    zone.left += 80;
    zone.right -= 80;
    let mut grip = zone;
    grip.right = zone.left + 8;
    let edge = ScrollShield::edge(grip, Handle::W, |_| {}).unwrap();
    edge.show();
    let mut border =
        ScrollBorder::before_start(&renderer, zone, bounds, monitor.scale_percent).unwrap();
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, VK_ESCAPE, VK_RETURN, VK_TAB};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_KEYDOWN, WM_KEYUP};
    let overlay = ScrollShield::new(grip, || {}).unwrap();
    overlay.show();
    let focus = |window| {
        crate::overlay_window::set_no_activate(window, false);
        // SAFETY: disposable stand-ins for the overlay and page, on this desktop.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(window));
        }
    };
    // SAFETY: query this thread's input queue only.
    let focused = || unsafe { GetFocus() };
    focus(overlay.hwnd());
    assert_eq!(focused(), overlay.hwnd());
    let (send, recv) = std::sync::mpsc::channel();
    let bar =
        ScrollBar::before_start(&renderer, zone, move |action| send.send(action).unwrap()).unwrap();
    let start = focused();
    assert_eq!(start, bar.hwnd());
    assert_ne!(start, overlay.hwnd());
    assert!(!start.is_invalid());
    drop(overlay);
    // SAFETY: query only, on our hidden desktop.
    let under = |p: Point| unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) };
    assert_eq!(under(middle(grip)), edge.hwnd());
    let key = |vk: u16, held: bool| {
        // SAFETY: ordinary window messages sent only to our focused test window.
        unsafe {
            let _ = SendMessageW(
                focused(),
                WM_KEYDOWN,
                Some(WPARAM(vk.into())),
                Some(LPARAM((held as isize) << 30)),
            );
            let _ = SendMessageW(
                focused(),
                WM_KEYUP,
                Some(WPARAM(vk.into())),
                Some(LPARAM(1 << 30)),
            );
        }
    };
    key(VK_RETURN.0, true);
    assert!(recv.try_recv().is_err());
    key(VK_TAB.0, false);
    key(VK_RETURN.0, false);
    assert_eq!(recv.try_recv(), Ok(BarAction::Cancel));
    key(VK_ESCAPE.0, false);
    assert_eq!(recv.try_recv(), Ok(BarAction::Cancel));
    focus(page.hwnd());
    key(VK_RETURN.0, false);
    assert!(recv.try_recv().is_err());
    focus(start);
    key(VK_RETURN.0, false);
    assert_eq!(recv.try_recv(), Ok(BarAction::Start));
    crate::overlay_window::restore_foreground_window(window);
    assert_eq!(focused(), page.hwnd());
    pump(550, &bar, &mut border);
    assert!(recv.try_iter().any(|a| a == BarAction::CheckFrame));
    assert_eq!(under(middle(zone)), page.hwnd());
    assert_eq!(under(middle(grip)), edge.hwnd());
    zone.left += 50;
    grip = grip.translate(50, 0);
    edge.follow(grip).unwrap();
    border.follow(zone);
    bar.follow(zone).unwrap();
    pump(300, &bar, &mut border);
    assert_eq!(under(middle(grip)), edge.hwnd());
    assert_eq!(under(middle(grip.translate(-50, 0))), page.hwnd());
    page.follow(bounds.translate(5, 0)).unwrap();
    assert!(!frame.still_there());
    page.follow(Rect {
        right: bounds.right - 20,
        ..bounds
    })
    .unwrap();
    assert!(!frame.still_there());
    drop(page);
    assert!(!frame.still_there());
    bar.leave();
    border.leave();
    pump(600, &bar, &mut border);
    assert!(!bar.is_open() && !border.is_open());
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
        bar.on_frame(signalled, None);
        border.on_frame(signalled);
    }
}

/// The bar, border and rail during a capture.
#[test]
#[ignore = "hidden desktop: shows Facet's own windows; run under hidden.exe"]
fn the_bar_border_and_rail_show() {
    use crate::scroll_bar_window::ScrollBar;
    use crate::scroll_border_window::ScrollBorder;
    use snip_render::{Backend, Renderer, ScrollBarState, ScrollRail};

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
    let state = |height| ScrollBarState {
        height,
        max_height: 30_000,
    };
    let bar = ScrollBar::show(&renderer, zone, state(0), |_| {}).expect("the bar");
    let mut border = ScrollBorder::show(&renderer, zone, monitor.bounds, monitor.scale_percent)
        .expect("the border");
    let rail = |joined, view_top| ScrollRail {
        total: 9_000,
        from: 0,
        joined,
        view_top,
        view_height: 600,
    };
    let name = format!("auto-{}", std::process::id());
    bar.update(state(3_480));
    border.set_rail(rail(3_480, 2_880));
    pump(900, &bar, &mut border);
    // SAFETY: plain lookups of this thread's own windows by their class.
    let (bar_window, border_window) = unsafe {
        (
            FindWindowW(w!("snip.scrollbar"), w!("Scrolling capture toolbar"))
                .expect("the bar's window"),
            FindWindowW(w!("snip.scrolllayer"), w!("Scrolling capture border"))
                .expect("the border's window"),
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

/// A pointer resting on a link of the page, at (300, 300) of the browser's window, as far
/// as a desktop without a pointer can have one: mouse moves posted to the window for as
/// long as `resting` holds. Then the pointer is off the links (moves posted at (1000, 300),
/// where our links page has none) and the window is told that it has left: what the page
/// hears when Facet's shield comes up under a real pointer.
fn rest_pointer(
    hwnd: HWND,
    resting: Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let target = hwnd.0 as isize;
    let post = move |msg: u32, x: isize, y: isize| {
        // SAFETY: posts to the test's own browser window on the hidden desktop.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(target as *mut _)),
                msg,
                WPARAM(0),
                LPARAM((y << 16) | x),
            );
        }
    };
    std::thread::spawn(move || {
        let mut i = 0isize;
        while resting.load(std::sync::atomic::Ordering::Relaxed) {
            post(WM_MOUSEMOVE, 300 + i % 3, 300);
            i += 1;
            std::thread::sleep(Duration::from_millis(60));
        }
        for i in 0..5 {
            post(WM_MOUSEMOVE, 1000 + i % 3, 300);
            std::thread::sleep(Duration::from_millis(60));
        }
        post(WM_MOUSELEAVE, 0, 0);
    })
}

/// The top-level windows in front of `picked` that show, as lines to print: class, place,
/// whether the pointer goes through them, and how see-through a layered one is.
fn windows_in_front(picked: HWND) -> Vec<String> {
    let mut lines = Vec::new();
    let mut after = HWND::default();
    for _ in 0..500 {
        // SAFETY: a plain walk of this desktop's top-level windows from the front.
        let Ok(h) = (unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowExW(
                None,
                Some(after),
                PCWSTR::null(),
                PCWSTR::null(),
            )
        }) else {
            break;
        };
        if h.is_invalid() || h == picked {
            break;
        }
        after = h;
        // SAFETY: plain queries of a window that may vanish (then they fail).
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                continue;
            }
            let mut class = [0u16; 64];
            let n = GetClassNameW(h, &mut class) as usize;
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                h,
                windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
            ) as u32;
            let (mut alpha, mut flags) = (0u8, Default::default());
            let layered = windows::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(
                h,
                None,
                Some(&raw mut alpha),
                Some(&raw mut flags),
            )
            .is_ok();
            lines.push(format!(
                "{} at {},{} {}x{} through {} layered alpha {}",
                String::from_utf16_lossy(&class[..n]),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                style & 0x20 != 0,
                if layered {
                    alpha.to_string()
                } else {
                    "none".into()
                },
            ));
        }
    }
    lines
}

/// Looks every 50 ms until `what` holds, for at most `ms`. Whether it came to hold.
fn within(ms: u64, mut what: impl FnMut() -> bool) -> bool {
    let began = Instant::now();
    loop {
        if what() {
            return true;
        }
        if began.elapsed() >= Duration::from_millis(ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The third look's T3, the safety net. A link under the resting pointer brings up the
/// browser's address bubble and a tooltip: windows the pointer goes through, which the
/// picked window owns and which show. While they show the part counts as covered, half-way
/// down the page and in its last view alike, and no longer once the pointer has left.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_browsers_address_bubble_is_a_cover_while_it_shows() {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let browser =
        Chromium::start("links", "1", "e2e-link-bubble").expect("Chromium with the links page");
    let client = browser.client().expect("the window's client area");
    let at = Point {
        x: client.left + 300,
        y: client.top + 300,
    };
    let reader = ScrollReader::new().expect("a reader");
    let (_, owner) = part_at(&reader, browser.hwnd, at).expect("the page");
    let window = PartWindow::of(browser.hwnd.0 as isize).expect("the picked window");
    let extent = reader
        .read(&owner, Instant::now() + Duration::from_millis(250))
        .ok()
        .and_then(|r| r.extent())
        .expect("a range");
    assert!(!window.covered(client), "covered before any pointer");
    for (place, position) in [
        ("half-way down", (extent / 2.0).round()),
        ("the last view", extent),
    ] {
        let stands = put(&reader, &owner, position).expect("a position");
        let resting = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let pointer = rest_pointer(browser.hwnd, Arc::clone(&resting));
        let shows = within(5000, || window.covered(client));
        println!("link bubble, {place} (at {stands} px): counted as a cover {shows}");
        for line in windows_in_front(browser.hwnd) {
            println!("link bubble, {place}: in front: {line}");
        }
        resting.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = pointer.join();
        let gone = within(5000, || !window.covered(client));
        println!("link bubble, {place}: gone once the pointer has left {gone}");
        for line in windows_in_front(browser.hwnd) {
            println!("link bubble, {place}: still in front: {line}");
        }
        assert!(shows, "{place}: the bubble shows and is no cover");
        assert!(
            gone,
            "{place}: the pointer has left and the part still counts as covered"
        );
    }
}

/// The third look's T3, the shield. Over a real page, the window Windows finds at a place
/// inside the part is the shield, not the page: the page gets none of the pointer's
/// messages while it is up. A wheel turn that reaches the shield takes it down, tells the
/// run and is handed on: the page scrolls by that turn. Taken down, the place is the
/// page's again.
#[test]
#[ignore = "hidden desktop: starts Chromium and shows Facet's shield; run under hidden.exe"]
fn the_shield_takes_the_pointers_place_and_hands_a_wheel_turn_on() {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let browser = Chromium::start("text", "1", "e2e-shield").expect("Chromium with the test page");
    let client = browser.client().expect("the window's client area");
    let at = POINT {
        x: client.left + (client.width() / 2) as i32,
        y: client.top + (client.height() / 2) as i32,
    };
    // SAFETY: a plain query.
    let under = || unsafe { WindowFromPoint(at) };
    let page = under();
    let told = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let shield = {
        let told = std::rc::Rc::clone(&told);
        crate::scroll_shield_window::ScrollShield::new(client, move || told.set(told.get() + 1))
            .expect("the shield")
    };
    assert_eq!(under(), page, "hidden, the shield takes nothing");
    shield.show();
    assert_eq!(under(), shield.hwnd(), "up, the place is the shield's");
    let run = |ms: u64| {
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
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let before = truth(browser.hwnd).expect("the page's own word").sy;
    // One notch towards the user, with the pointer's place on the screen, as Windows
    // sends it to the window under the pointer.
    let turn = WPARAM((((-120i16) as u16 as u32) << 16) as usize);
    let place = LPARAM((((at.y as u16 as u32) << 16) | (at.x as u16 as u32)) as isize);
    let sent = Instant::now();
    // SAFETY: posts to the test's own window.
    unsafe {
        PostMessageW(Some(shield.hwnd()), WM_MOUSEWHEEL, turn, place)
            .expect("the turn to the shield");
    }
    // Waited for, not looked at after a fixed time: on a busy PC the page was once seen to
    // move only 1.5 s after it had the turn. A turn that is lost still fails below.
    while truth(browser.hwnd).is_some_and(|t| t.sy <= before)
        && sent.elapsed() < Duration::from_secs(10)
    {
        run(20);
    }
    let took = sent.elapsed().as_millis();
    let after = truth(browser.hwnd).expect("the page's own word").sy;
    println!(
        "shield: told {} time(s); the page went from {before} to {after} px, seen after {took} ms",
        told.get()
    );
    let (at, to, posted) = crate::scroll_shield_window::tests::HANDED_ON
        .get()
        .expect("the shield got the turn and handed it on");
    println!(
        "shield: handed on after {} ms, taken: {posted}",
        at.duration_since(sent).as_millis()
    );
    assert_eq!(to, page, "the turn goes to the page's window");
    assert!(posted, "Windows took the turn for the page");
    assert_eq!(told.get(), 1, "the run is told once");
    assert_eq!(under(), page, "taken down, the place is the page's again");
    assert!(after > before, "the user's turn did not reach the page");
}

/// With a window of Facet's own over the whole page (the overlay, a run's shield) the list
/// is the same, the area is found again by its identity, and the call that times the exact
/// route finds it too.
#[test]
#[ignore = "hidden desktop: starts Chromium and shows Facet's shield; run under hidden.exe"]
fn a_window_of_facets_over_the_page_changes_nothing_that_is_found() {
    enter();
    let browser = Chromium::start("text", "1", "e2e-timing").expect("Chromium with the test page");
    let client = browser.client().expect("the window's client area");
    let reader = ScrollReader::new().expect("a reader");
    let (area, _) = part_at(&reader, browser.hwnd, middle(client)).expect("the page");
    let list = || look(browser.hwnd.0 as isize, 100).areas;
    let before = list();
    let shield = crate::scroll_shield_window::ScrollShield::new(client, || {}).expect("the shield");
    shield.show();
    assert_eq!(list(), before, "covered, the same list");
    assert!(reader.owner(&area).is_ok(), "covered, the same area");
    let timing = timed_scroll(area);
    let began = Instant::now();
    let mut took = None;
    while began.elapsed() < Duration::from_secs(6) && took.is_none() {
        let mut msg = MSG::default();
        // SAFETY: the standard message loop of this thread's own windows.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        match timing.recv_timeout(Duration::from_millis(10)) {
            Ok(d) => took = Some(d),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    println!("timing: the call took {took:?}");
    assert!(took.is_some(), "the timing thread did not find its area");
}

/// The browser's visible top-level windows on this desktop that show one of our pages.
fn page_windows() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the address of the vector below, alive during EnumWindows.
        let found = unsafe { &mut *(l.0 as *mut Vec<isize>) };
        let mut class = [0u16; 64];
        // SAFETY: plain reads of a window that may vanish (then they fail).
        unsafe {
            let n = GetClassNameW(h, &mut class) as usize;
            if IsWindowVisible(h).as_bool()
                && String::from_utf16_lossy(&class[..n]) == "Chrome_WidgetWin_1"
            {
                found.push(h.0 as isize);
            }
        }
        BOOL(1)
    }
    let mut found: Vec<isize> = Vec::new();
    // SAFETY: the callback only touches `found`, alive for the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
    found
        .into_iter()
        .map(|h| HWND(h as *mut _))
        .filter(|h| truth(*h).is_some())
        .collect()
}

/// Two windows of the same browser, the second (700 x 700 at 1100, 100) in front of the
/// first and over its scroll bar. The run picks the first window's part as far as `right`
/// (screen pixels), or all of it. What the run ended with and said, and how far each page
/// was scrolled by it: the picked one, the other one.
fn with_a_second_window(
    name: &str,
    right: Option<i32>,
    stays: bool,
) -> (Outcome, Vec<&'static str>, i64, i64) {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let browser = Chromium::start("text", "1", name).expect("Chromium with the test page");
    // The same profile: the browser that runs opens the window and this launch ends.
    let url = page_url("text", "");
    let _ = Command::new(chromium())
        .arg(format!("--user-data-dir={}", browser.profile.display()))
        .args([
            "--no-first-run",
            "--proxy-server=127.0.0.1:9",
            "--host-resolver-rules=MAP * ~NOTFOUND",
            "--window-size=700,700",
            "--window-position=1100,100",
        ])
        .arg(format!("--app={url}"))
        .spawn()
        .expect("the second window's launch")
        .wait();
    let waited = Instant::now();
    let other = loop {
        if let Some(h) = page_windows().into_iter().find(|h| h.0 != browser.hwnd.0) {
            break h;
        }
        assert!(
            waited.elapsed() < Duration::from_secs(15),
            "no second window"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    // SAFETY: moves a window of the test's own browser to the front, without the focus.
    unsafe {
        let _ = SetWindowPos(other, Some(HWND_TOP), 1100, 100, 700, 700, SWP_NOACTIVATE);
    }
    std::thread::sleep(Duration::from_millis(1500));
    let process = |h: HWND| {
        let mut pid = 0u32;
        // SAFETY: a plain query of a live window.
        unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
        pid
    };
    assert_eq!(
        process(browser.hwnd),
        process(other),
        "one program, two windows"
    );
    let client = browser.client().expect("the window's client area");
    let zone = Rect {
        right: right.unwrap_or(client.right),
        ..client
    };
    let at = |h: HWND| truth(h).expect("the page's own word").sy;
    let before = (at(browser.hwnd), at(other));
    let (bar, controls) = channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(12));
        let _ = bar.send(Control::Done);
    });
    let hwnd = browser.hwnd.0 as isize;
    let began = Instant::now();
    // Which of the two windows is in front, told whenever it changes: the call through UI
    // Automation that times the exact route brings the picked window to the front when it
    // returns, two seconds in (seen here, r1222). With `stays` the second window is put
    // back in front each time, as a window that stays there (always on top) would be.
    let (first, second) = (hwnd, other.0 as isize);
    let watching = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watch = {
        let watching = Arc::clone(&watching);
        std::thread::spawn(move || {
            let mut in_front = None;
            while watching.load(std::sync::atomic::Ordering::Relaxed) {
                let front = page_windows()
                    .into_iter()
                    .map(|h| h.0 as isize)
                    .find(|h| *h == first || *h == second);
                if front != in_front {
                    in_front = front;
                    println!(
                        "{:>6} ms in front: the {} window",
                        began.elapsed().as_millis(),
                        if front == Some(second) {
                            "second"
                        } else {
                            "picked"
                        }
                    );
                }
                if stays && front != Some(second) {
                    // SAFETY: moves a window of the test's own browser to the front,
                    // without the focus.
                    unsafe {
                        let _ = SetWindowPos(
                            HWND(second as *mut _),
                            Some(HWND_TOP),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                        );
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })
    };
    let said: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
    let area = area_at(browser.hwnd, middle(client), 100).expect("the page");
    let outcome = guarded(|| {
        live_with(
            area,
            zone,
            100,
            |crop| Some(WindowFrames { hwnd, crop }),
            (Options { max_height: 30_000 }, None),
            &controls,
            &|event| match event {
                ScrollEvent::Progress { height, top, .. } => println!(
                    "{:>6} ms {height} px joined, view at {top}",
                    began.elapsed().as_millis()
                ),
                ScrollEvent::Say(line) => {
                    println!("{:>6} ms says: {line}", began.elapsed().as_millis());
                    said.borrow_mut().push(line);
                }
                ScrollEvent::Started { .. } | ScrollEvent::Ended(_) => {}
            },
        )
    });
    watching.store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = watch.join();
    let after = (at(browser.hwnd), at(other));
    println!(
        "{name}: end {:?}, says {:?}; the picked page went {} to {}, the other {} to {}",
        outcome.end, outcome.says, before.0, after.0, before.1, after.1
    );
    (
        outcome,
        said.into_inner(),
        after.0 - before.0,
        after.1 - before.1,
    )
}

/// The second look's S1. Another window of the same browser lies over the picked part's
/// scroll bar, where wheel messages are aimed first, and the pick is the part of the first
/// window that nothing covers: only the picked page moves. (Before, the other page was
/// scrolled by a notch and the picked one stood still for four seconds.)
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_second_window_of_the_same_program_is_never_scrolled() {
    let (outcome, _, picked, other) = with_a_second_window("e2e-second-beside", Some(1080), false);
    assert_eq!(other, 0, "a window the user did not pick was scrolled");
    assert!(picked > 1000, "the picked page was scrolled {picked} px");
    assert!(outcome.picture.is_some());
}

/// The second look's S5. The same two windows, the pick reaches under the second one, and
/// the second one stays in front: it is a cover like any other program's window. The run
/// looks at nothing, says what it waits for, ends with its line, and scrolls neither page.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_second_window_of_the_same_program_over_the_part_is_a_cover() {
    let (outcome, said, picked, other) = with_a_second_window("e2e-second-over", None, true);
    assert_eq!((picked, other), (0, 0), "a page was scrolled under a cover");
    assert_eq!(said, [COVER_WAITING]);
    assert_eq!(outcome.end, End::Early(Why::Covered));
    assert_eq!(outcome.says, Some(COVERED_NOTHING));
}

/// Minor (review finding 6): an inner scroll box (`overflow-y: auto`) without `tabindex=0`
/// must still be found and scrolled in Auto mode instead of being refused with `NOT_OFFERED`.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_scroll_box_without_tabindex_is_found_and_scrolled() {
    safe_desktop().expect("a hidden desktop");
    // SAFETY: plain calls at the start of the test, on its own thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let dir = scratch().join("nofocus-pages");
    std::fs::create_dir_all(&dir).expect("pages dir");
    let mut rows_html = String::new();
    for i in 1..=70 {
        rows_html.push_str(&format!(
            "<div style='padding:12px 16px;border-bottom:1px solid #ddd'><b>Row {i:02}</b> - \
             Inner scroll box without tabindex item {i} with unique text #{}.</div>",
            i * 37 + 11
        ));
    }
    let html = format!(
        "<!doctype html><meta charset=utf-8><style>\
         *{{box-sizing:border-box}}body{{margin:0;height:100vh;display:flex;flex-direction:column;\
         overflow:hidden;font:15px/1.45 'Segoe UI',sans-serif}}\
         #t{{height:56px;background:#0f172a;color:#fff;padding:16px;flex:none}}\
         #s{{flex:1;overflow-y:auto;background:#fff}}\
         </style><div id=t>App Header</div><div id=s>{rows_html}</div>\
         <script>const s=document.getElementById('s');\
         function tt(){{const d=devicePixelRatio;document.title='sy='+Math.round(s.scrollTop*d)+\
         ';h='+Math.round((s.scrollHeight+innerHeight-s.clientHeight)*d)+';'}}\
         s.addEventListener('scroll',tt,{{passive:true}});setInterval(tt,200);tt();</script>"
    );
    std::fs::write(dir.join("nofocus-box.html"), html).expect("write page");
    // SAFETY: single-threaded test setup before launching Chromium.
    unsafe {
        std::env::set_var("SCROLL_PAGES_DIR", &dir);
    }
    let browser = Chromium::start("nofocus-box", "1", "e2e-nofocus-box").expect("Chromium");
    let client = browser.client().expect("client area");
    let middle = Point {
        x: client.left + (client.width() / 2) as i32,
        y: client.top + (client.height() / 2) as i32,
    };
    let reader = ScrollReader::new().expect("reader");
    let (area, _) = part_at(&reader, browser.hwnd, middle)
        .expect("a scroll box that takes no focus is no control element, and is listed");
    let (bar, controls) = channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(45));
        let _ = bar.send(Control::Done);
    });
    let hwnd = browser.hwnd.0 as isize;
    let outcome = guarded(|| {
        live_with(
            area,
            client,
            100,
            |crop| Some(WindowFrames { hwnd, crop }),
            (Options { max_height: 30_000 }, None),
            &controls,
            &|_| {},
        )
    });
    println!(
        "nofocus-box: end={:?} says={:?} rows={:?}",
        outcome.end,
        outcome.says,
        outcome.picture.as_ref().map(|p| p.size.h)
    );
    assert_eq!(outcome.end, End::Bottom, "says={:?}", outcome.says);
    let pic = outcome.picture.expect("a picture");
    assert!(pic.size.h > 2500, "too short: {}", pic.size.h);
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

fn wheel(hwnd: HWND, at: Point, pid: u32) -> MessageWheel {
    let window = PartWindow::of(hwnd.0 as isize).expect("the page's window");
    MessageWheel::at(at, pid, window).expect("a window for the wheel")
}

/// Repeat a capture in one browser. With SCROLL_TURN=1 send one wheel message
/// and the corresponding input notification as soon as the picture grows.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn over_and_over() {
    enter();
    let page = setting("SCROLL_PAGE", "text");
    let browser = Chromium::start(&page, "1", &format!("over-{page}-{}", std::process::id()))
        .expect("Chromium");
    let reader = ScrollReader::new().expect("a reader");
    let _log = tracing::subscriber::set_default(Lines);
    let zone = browser.client().expect("the client area");
    let point = middle(zone);
    let (area, owner) = part_at(&reader, browser.hwnd, point).expect("the page");
    let turn = setting("SCROLL_TURN", "0") == "1";
    for rep in 0..setting("SCROLL_REPS", "5").parse::<u32>().unwrap() {
        put(&reader, &owner, 0.0).expect("back at the top");
        let (bar, controls) = channel();
        let interrupted = std::cell::Cell::new(None);
        let began = Instant::now();
        let outcome = live_with(
            area,
            zone,
            100,
            |crop| {
                Some(WindowFrames {
                    hwnd: browser.hwnd.0 as isize,
                    crop,
                })
            },
            (Options { max_height: 30_000 }, None),
            &controls,
            &|event| {
                if let ScrollEvent::Progress { height, .. } = event
                    && turn
                    && interrupted.get().is_none()
                    && height > zone.height()
                {
                    interrupted.set(Some(height));
                    wheel(browser.hwnd, point, owner.pid)
                        .send(1)
                        .expect("one turn");
                    bar.send(Control::UserScrolled).expect("wheel notification");
                }
            },
        );
        let rows = outcome.picture.as_ref().map(|p| p.size.h);
        println!(
            "RUN {page} rep {rep} end {:?} says {:?} rows {rows:?} of {} time {:.1}",
            outcome.end,
            outcome.says,
            truth(browser.hwnd).map_or(0, |t| t.height),
            began.elapsed().as_secs_f64()
        );
        if turn {
            assert_eq!(outcome.end, End::Early(Why::UserScrolled));
            assert_eq!(outcome.says, Some(USER_SCROLLED));
            assert_eq!(rows, interrupted.get());
        }
    }
}

/// One of the pages kept beside this file, opened from the scratch folder.
fn shape(name: &str, html: &str, suffix: &str, scale: &str) -> Chromium {
    let dir = scratch().join("shapes");
    std::fs::create_dir_all(&dir).expect("the pages' folder");
    std::fs::write(dir.join(format!("{name}.html")), html).expect("the page");
    // SAFETY: before Chromium starts, and no other thread of the test reads it.
    unsafe { std::env::set_var("SCROLL_PAGES_DIR", &dir) };
    let profile = format!("shape-{name}-{}", std::process::id());
    Chromium::start_at(name, suffix, scale, &profile).expect("Chromium with the page")
}

const X: &str = include_str!("pages/x-shape.html");
const D: &str = include_str!("pages/d-shape.html");

/// The areas of the window once the list has not changed for a second, with the times the
/// last looks took. The first one can be empty: that says nothing.
fn settled(browser: &Chromium, scale_percent: u32) -> Vec<ScrollArea> {
    let list = || look(browser.hwnd.0 as isize, scale_percent);
    let first = list();
    println!(
        "first look: {} boxes, {:?} areas, {:.1} ms",
        first.boxes,
        first.areas.as_ref().map(Vec::len),
        first.took.as_secs_f64() * 1000.0
    );
    let (mut last, mut same) = (first.areas, Instant::now());
    let began = Instant::now();
    while same.elapsed() < Duration::from_secs(1) && began.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
        let now = list().areas;
        if now != last {
            println!(
                "after {} ms: {:?} areas",
                began.elapsed().as_millis(),
                now.as_ref().map(Vec::len)
            );
            (last, same) = (now, Instant::now());
        }
    }
    let mut times: Vec<f64> = (0..20)
        .map(|_| list().took.as_secs_f64() * 1000.0)
        .collect();
    times.sort_by(f64::total_cmp);
    let look = list();
    println!(
        "{} boxes: {} areas, {} hidden, {} small, {} short; 20 looks: median {:.1} ms, slowest {:.1} ms",
        look.boxes,
        look.areas.as_ref().map_or(0, Vec::len),
        look.hidden,
        look.small,
        look.short,
        times[10],
        times[19]
    );
    let areas = look.areas.unwrap_or_default();
    for a in &areas {
        println!(
            "  depth {} at {},{} {} x {} percent {:.1} view {:.2}",
            a.depth,
            a.rect.left,
            a.rect.top,
            a.rect.width(),
            a.rect.height(),
            a.percent,
            a.view
        );
    }
    areas
}

/// X's shape: the page itself and the boxes in it that scroll, and none of the labels, tabs,
/// text fields and shortened posts that say they do. The one large box with
/// `overflow: hidden` is listed too: nothing in the report tells it from a scroll box.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_page_shaped_like_x_lists_the_page_and_its_scroll_boxes() {
    enter();
    let browser = shape("x-shape", X, "", "1");
    let client = browser.client().expect("the client area");
    let areas = settled(&browser, 100);
    let page = innermost(&areas, middle(client)).expect("the page");
    assert_eq!((page.depth, page.percent), (0, 0.0));
    // The browser draws the window's title bar in the client area too, above the page.
    assert_eq!(page.rect.bottom, client.bottom);
    assert_eq!(page.rect.right, client.right - 15, "without its scroll bar");
    let mut inner: Vec<(u32, u32)> = areas
        .iter()
        .filter(|a| a.depth > 0)
        .map(|a| (a.rect.width(), a.rect.height()))
        .collect();
    inner.sort_unstable();
    // The bar of links at the left, which hides its scroll bar, the list without its own and
    // its border there, and the clipped box, which has none.
    let should = [(89, page.rect.height()), (334, 302), (351, 302)];
    assert_eq!(inner, should);
}

/// Discord's shape: the lists, each by itself, and neither the page, which does not scroll,
/// nor the clipped names in them. The clipped box round them says that it scrolls, as a real
/// one would, and is listed round them: each of them comes before it.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_page_shaped_like_discord_lists_its_lists() {
    enter();
    let browser = shape("d-shape", D, "", "2");
    let client = browser.client().expect("the client area");
    let areas = settled(&browser, 200);
    let widths: Vec<u32> = areas.iter().map(|a| a.rect.width()).collect();
    // Bars of 8 px at 100%, but for the servers, which hide theirs.
    let messages = client.width() - 2 * (72 + 240 + 240) - 16;
    let side = 2 * 240 - 16;
    let should = [client.width(), 2 * 72, side, messages, side];
    assert_eq!(widths.len(), should.len(), "{widths:?}");
    // An odd window at 200%: a first or last column can be half a pixel.
    let near = |(a, b): (&u32, &u32)| a.abs_diff(*b) <= 2;
    assert!(widths.iter().zip(&should).all(near), "{widths:?}");
    let depths: Vec<u16> = areas.iter().map(|a| a.depth).collect();
    assert_eq!(depths, [0, 1, 1, 1, 1]);
    let messages = innermost(&areas, middle(client)).expect("the messages");
    assert!(messages.percent > 99.9, "a chat opens at its end");
    // An area that is not there any more is never replaced by another one.
    let reader = ScrollReader::new().expect("a reader");
    let gone = ScrollArea {
        owner: messages.owner ^ 1,
        ..*messages
    };
    assert_eq!(reader.owner(&gone).err(), Some(NoArea::Gone));
    // Started at its end: nothing is captured or moved, and the line says why.
    let hwnd = browser.hwnd.0 as isize;
    let before = truth(browser.hwnd).expect("the page's word").sy;
    let (_bar, controls) = channel();
    let outcome = live_with(
        *messages,
        messages.rect,
        200,
        |crop| Some(WindowFrames { hwnd, crop }),
        (Options { max_height: 30_000 }, None),
        &controls,
        &|event| panic!("a run began: {event:?}"),
    );
    assert_eq!(outcome.end, End::Early(Why::AtEnd));
    assert_eq!(outcome.says, Some(AT_END));
    assert!(outcome.picture.is_none());
    assert_eq!(truth(browser.hwnd).expect("the page's word").sy, before);
}

/// Discord with no chat open, as it was measured: only its list of servers scrolls, and the
/// clipped names beside it say that they do. Under the middle there is nothing to capture
/// (the user's tries 3 to 5 fit this).
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_page_with_nothing_to_scroll_in_the_middle_says_so() {
    enter();
    let page = D
        .replace("start=q.has('start')", "start=true")
        .replace("<div class=spill></div>", "");
    let browser = shape("d-start", &page, "", "2");
    let areas = settled(&browser, 200);
    let widths: Vec<u32> = areas.iter().map(|a| a.rect.width()).collect();
    assert_eq!(widths, [2 * 72], "the servers and nothing else");
    let client = browser.client().expect("the client area");
    assert_eq!(innermost(&areas, middle(client)), None);
}

/// A clipped box as large as a real part (`overflow: hidden` over taller content, with no
/// lists that fill it) is listed: nothing in the report tells it from a scroll box. Started
/// on it, the run finds that the wheel does not move it, goes no further and says so.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_large_clipped_box_is_refused_once_the_wheel_does_not_move_it() {
    enter();
    let page = D.replace("start=q.has('start')", "start=true");
    let browser = shape("d-clip", &page, "", "2");
    let client = browser.client().expect("the client area");
    let areas = settled(&browser, 200);
    let clipped = *innermost(&areas, middle(client)).expect("the clipped box");
    let _log = tracing::subscriber::set_default(Lines);
    let hwnd = browser.hwnd.0 as isize;
    let (_bar, controls) = channel();
    let began = Instant::now();
    let outcome = live_with(
        clipped,
        clipped.rect,
        200,
        |crop| Some(WindowFrames { hwnd, crop }),
        (Options { max_height: 30_000 }, None),
        &controls,
        &|_| {},
    );
    println!("ended after {} ms", began.elapsed().as_millis());
    assert!(began.elapsed() < Duration::from_secs(5), "said at once");
    assert_eq!(outcome.says, Some(NO_ROUTE));
    let one_view = |p: &Bitmap| p.size.h <= clipped.rect.height();
    assert!(outcome.picture.as_ref().is_none_or(one_view));
}

/// One notch sent to a page moves it by one notch of the user's wheel setting, so the lowest
/// frame that is offered can be scrolled.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn one_notch_is_counted_once() {
    enter();
    let browser = shape("x-shape", X, "", "1");
    let client = browser.client().expect("the client area");
    let area = area_at(browser.hwnd, middle(client), 100).expect("the page");
    wheel(browser.hwnd, middle(client), area.pid)
        .send(1)
        .expect("one notch");
    std::thread::sleep(Duration::from_millis(900));
    let moved = truth(browser.hwnd).expect("the page's word").sy;
    println!(
        "one notch moved {moved} px; the lowest frame is {} px",
        min_frame_height(100)
    );
    assert!(moved > 0);
    assert!(
        (moved as u32) * 3 / 2 <= min_frame_height(100) + 1,
        "one notch moved {moved} px"
    );
}

/// The lowest frame that is offered can be scrolled and joined: messages of a chat, for eight
/// seconds from near their start.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn the_lowest_frame_is_captured() {
    enter();
    let scale = setting("SCROLL_SCALE", "1");
    let scale_percent = (scale.parse::<f64>().expect("a scale") * 100.0).round() as u32;
    let browser = shape("d-shape", D, "", &scale);
    let at = middle(browser.client().expect("the client area"));
    let reader = ScrollReader::new().expect("a reader");
    let area = area_at(browser.hwnd, at, scale_percent).expect("the messages");
    let owner = reader.owner(&area).expect("the messages");
    put(&reader, &owner, 300.0).expect("near the start");
    let low = min_frame_height(scale_percent);
    let frame = Rect {
        top: at.y,
        bottom: at.y + low as i32,
        ..area.rect
    };
    let hwnd = browser.hwnd.0 as isize;
    let (bar, controls) = channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        let _ = bar.send(Control::Done);
    });
    let _log = tracing::subscriber::set_default(Lines);
    let outcome = live_with(
        area,
        frame,
        scale_percent,
        |crop| Some(WindowFrames { hwnd, crop }),
        (Options { max_height: 30_000 }, None),
        &controls,
        &|_| {},
    );
    assert_eq!(outcome.end, End::Done, "says {:?}", outcome.says);
    let rows = outcome.picture.expect("a picture").size.h;
    println!("a frame of {low} px gave {rows} rows in 8 s");
    assert!(rows > 4 * low, "{rows} rows from a frame of {low}");
}

const PANES: &str = include_str!("pages/panes.html");

/// How a run on one layout of `panes.html` ended, with what it captured and how far the
/// picked pane and the other one were moved.
struct Ran {
    outcome: Outcome,
    crop: Option<Rect>,
    moved: i64,
    other: i64,
    area: Rect,
    client: Rect,
}

/// Opens the layout `kind`, picks the area that `which` says, waits until the page has done
/// what it does by itself and runs a capture of the whole picked area for some seconds.
fn on_panes(kind: &str, which: impl Fn(&ScrollArea) -> bool) -> Ran {
    let browser = shape("panes", PANES, &format!("#{kind}"), "1");
    let opened = Instant::now();
    let client = browser.client().expect("the client area");
    let areas = settled(&browser, 100);
    let area = *areas.iter().find(|a| which(a)).expect("the area is listed");
    if kind == "shrinks" {
        std::thread::sleep(Duration::from_secs(6).saturating_sub(opened.elapsed()));
    }
    let hwnd = browser.hwnd.0 as isize;
    let (bar, controls) = channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        let _ = bar.send(Control::Done);
    });
    let _log = tracing::subscriber::set_default(Lines);
    let crop = std::cell::Cell::new(None);
    let outcome = live_with(
        area,
        area.rect,
        100,
        |crop| Some(WindowFrames { hwnd, crop }),
        (Options { max_height: 30_000 }, None),
        &controls,
        &|event| {
            if let ScrollEvent::Started { crop: at } = event {
                crop.set(Some(at));
            }
        },
    );
    std::thread::sleep(Duration::from_millis(400));
    let at = truth(browser.hwnd).expect("the page's word");
    println!(
        "RUN {kind}: area {:?} crop {:?} end {:?} says {:?} rows {:?} moved {} other {:?}",
        area.rect,
        crop.get(),
        outcome.end,
        outcome.says,
        outcome.picture.as_ref().map(|p| p.size.h),
        at.sy,
        at.sx
    );
    if let Some(picture) = &outcome.picture {
        let _ = save(&format!("panes-{kind}"), picture);
    }
    Ran {
        outcome,
        crop: crop.get(),
        moved: at.sy,
        other: at.sx.unwrap_or(0),
        area: area.rect,
        client,
    }
}

fn size(a: &ScrollArea) -> (u32, u32) {
    (a.rect.width(), a.rect.height())
}

/// The picked pane is cut off by the box it lies in, or has a list of its own at the right
/// and no scroll bar: every turn goes to the picked pane and none to the other one.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_wheel_turn_never_goes_to_another_pane() {
    enter();
    // 15 px at its right are the scroll bar of the box round it.
    let ran = on_panes("cut", |a| size(a) == (380 - 15, 340));
    assert_eq!(ran.other, 0, "the pane beside it");
    assert!(ran.moved > 300, "{}", ran.moved);
    assert_eq!(ran.crop, Some(ran.area));
    let ran = on_panes("floats", |a| size(a) == (800, 560));
    assert_eq!(ran.other, 0, "the list in it");
    assert!(ran.moved > 100, "{}", ran.moved);
    assert_eq!(ran.crop, Some(ran.area));
}

/// Between the pick and Start the box round the picked pane became narrower and another pane
/// came beside it: what is captured and where the wheel goes is what shows at Start.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn start_takes_the_part_as_it_shows_then() {
    enter();
    let ran = on_panes("shrinks", |a| size(a) == (800 - 15, 340));
    let crop = ran.crop.expect("a run");
    assert_eq!((crop.width(), crop.height()), (320 - 15, 340));
    assert_eq!(ran.other, 0, "the pane that came beside it");
    assert!(ran.moved > 300, "{}", ran.moved);
}

/// A pane that lies wholly under another one is not given where both are, and started all
/// the same (the listing is older than the page) it is refused before anything moves.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_covered_pane_is_refused_before_anything_moves() {
    enter();
    let ran = on_panes("stack", |a| size(a) == (360, 350));
    assert_eq!(ran.outcome.says, Some(OVERLAID));
    assert!(ran.outcome.picture.is_none() && ran.crop.is_none());
    assert_eq!((ran.moved, ran.other), (0, 0));
}

/// A list 72 px wide without a scroll bar, a real part that a list fills, and a page written
/// from right to left, whose bar is at the left: each is listed with its whole content and
/// without its bar, and captured exactly as it was listed.
#[test]
#[ignore = "hidden desktop: starts Chromium on a local page; run under hidden.exe"]
fn a_part_keeps_its_content_and_loses_only_its_bar() {
    enter();
    let ran = on_panes("rail", |a| size(a) == (72, 560));
    assert!(ran.moved > 300, "{}", ran.moved);
    assert_eq!(ran.crop, Some(ran.area));
    let ran = on_panes("filled", |a| size(a) == (800 - 15, 560));
    assert_eq!(ran.other, 0, "the list that fills it");
    assert!(ran.moved > 100, "{}", ran.moved);
    assert_eq!(ran.crop, Some(ran.area));
    let ran = on_panes("rtl", |a| size(a) == (800 - 15, 560));
    let left = ran.client.left;
    assert_eq!((ran.area.left, ran.area.right), (left + 15, left + 800));
    assert!(ran.moved > 300, "{}", ran.moved);
    assert_eq!(ran.crop, Some(ran.area));
}
