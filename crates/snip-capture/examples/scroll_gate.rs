//! The scrolling capture's gate, for the hidden desktop only: full Chromium in its own new
//! profile shows a local test page; UI Automation reports and scrolls it (`SetScrollPercent`,
//! no input), `PrintWindow` takes the frames, and `snip-stitch` joins them. A second pass on
//! the page's reference mode (no sticky or fixed parts, title = true position) gives the
//! picture to compare with.
//!
//! GATE_DUMP saves frames and guides. GATE_RECORD saves just the live pass
//! for offline comparisons, without claiming a reference-image verdict.
//! GATE_PLAIN opts a known text fixture into the shorter settle and half step.
//! GATE_NOTCHES posts a fixed wheel distance to this test window instead of
//! setting a percent. GATE_READS compares cache filters with test-support.
//! Set SCROLL_CHROMIUM to the full Playwright Chromium chrome.exe.
//! Run it only under `hidden.exe`: it refuses to start when its desktop is the input desktop.
//! `scroll_gate <page.html> <out-dir> --scale <s> [--point <fx>,<fy>]`
#![allow(missing_docs, clippy::too_many_lines)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_capture::scroll_areas::{innermost, scroll_areas};
use snip_capture::scroll_report::{ReportError, ScrollOwner, ScrollReader, ScrollReport};
use snip_geometry::{Point, Rect};
use snip_stitch::{Step, Stitcher};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentThreadId, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, IsWindowVisible,
    PW_RENDERFULLCONTENT, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

const LIMIT: usize = 30_000;
/// Policy: three matching captures 50 ms apart, 250 ms after the last move, up to 2 s.
const CAPTURE_GAP: Duration = Duration::from_millis(50);
const QUIET: Duration = Duration::from_millis(250);
const PLAIN_QUIET: Duration = Duration::from_millis(150);
const SETTLE_MAX: Duration = Duration::from_secs(2);
const PENDING_MAX: Duration = Duration::from_secs(2);
const SLOW_PAGE: &str = "the app took too long to report the page";

type R<T> = Result<T, String>;

fn main() {
    if let Err(e) = run() {
        eprintln!("scroll_gate: {e}");
        std::process::exit(1);
    }
}

struct Args {
    page: PathBuf,
    out: PathBuf,
    scale: f64,
    point: (f64, f64),
    edge: String,
}

fn args() -> R<Args> {
    let mut it = std::env::args().skip(1);
    let page = PathBuf::from(it.next().ok_or("page")?);
    let out = PathBuf::from(it.next().ok_or("out dir")?);
    let (mut scale, mut point) = (1.0, (0.5, 0.5));
    let edge = std::env::var("SCROLL_CHROMIUM")
        .map_err(|_| "set SCROLL_CHROMIUM to the full Playwright Chromium chrome.exe")?;
    let executable = Path::new(&edge);
    if !executable.is_absolute() || !executable.is_file() || !executable.ends_with("chrome.exe") {
        return Err("SCROLL_CHROMIUM must point to the full Playwright Chromium chrome.exe".into());
    }
    while let Some(a) = it.next() {
        let v = it.next().ok_or(format!("{a} needs a value"))?;
        match a.as_str() {
            "--scale" => scale = v.parse().map_err(|_| "scale")?,
            "--point" => {
                let (x, y) = v.split_once(',').ok_or("point")?;
                point = (x.parse().map_err(|_| "px")?, y.parse().map_err(|_| "py")?);
            }
            _ => return Err(format!("unknown {a}")),
        }
    }
    Ok(Args {
        page,
        out,
        scale,
        point,
        edge,
    })
}

fn run() -> R<()> {
    let a = args()?;
    safe_desktop()?;
    // SAFETY: plain calls at start-up on the main thread.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            .map_err(|e| format!("dpi: {e}"))?;
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| format!("com: {e}"))?;
    }
    std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    let reader = ScrollReader::new().map_err(|e| format!("uia: {e}"))?;
    let mut log = String::new();
    let run = {
        let edge = Chromium::start(&a, false, &mut log)?;
        let recording = std::env::var_os("GATE_RECORD").is_some();
        let r = auto_pass(&a, &edge, &reader, &mut log);
        edge.close();
        if recording {
            std::fs::write(a.out.join("log.txt"), &log).map_err(|e| e.to_string())?;
            let captured = r?;
            if !captured.rows.is_empty() {
                write_png(&a.out.join("live.png"), captured.width, &captured.rows)?;
            }
            return if captured.outcome == "end" {
                Ok(())
            } else {
                Err(captured.outcome)
            };
        }
        if r.is_err() {
            let _ = std::fs::write(a.out.join("log.txt"), &log);
        }
        r?
    };
    let reference = {
        let edge = Chromium::start(&a, true, &mut log)?;
        let r = reference_pass(&a, &edge, &reader, &mut log);
        edge.close();
        if let Err(e) = &r {
            let _ = writeln!(log, "reference failed: {e}");
            let _ = std::fs::write(a.out.join("log.txt"), &log);
        }
        r?
    };
    let r = compare(&a, &run, &reference, &mut log);
    std::fs::write(a.out.join("log.txt"), &log).map_err(|e| e.to_string())?;
    r
}

/// The control types and Scroll patterns from the element under `point` up to the root:
/// types and numbers only, never names.
fn chain(point: Point) -> String {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Accessibility::{
        CUIAutomation8, IUIAutomation, IUIAutomationScrollPattern, UIA_ScrollPatternId,
    };
    let mut out = String::new();
    // SAFETY: plain COM calls on this MTA thread.
    unsafe {
        let Ok(uia) =
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        else {
            return "no uia".into();
        };
        let Ok(walker) = uia.RawViewWalker() else {
            return "no walker".into();
        };
        let mut e = uia.ElementFromPoint(POINT {
            x: point.x,
            y: point.y,
        });
        for _ in 0..40 {
            let el = match e {
                Ok(el) => el,
                Err(err) => {
                    let _ = writeln!(out, "  end: {err}");
                    break;
                }
            };
            let ct = el.CurrentControlType().map(|c| c.0).unwrap_or(-1);
            let r = el.CurrentBoundingRectangle().unwrap_or_default();
            let sp = el
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .ok()
                .map(|s| {
                    (
                        s.CurrentVerticallyScrollable().map(|b| b.as_bool()).ok(),
                        s.CurrentVerticalScrollPercent().ok(),
                        s.CurrentVerticalViewSize().ok(),
                    )
                });
            let _ = writeln!(
                out,
                "  type {ct} rect {},{} {}x{} scroll {sp:?}",
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top
            );
            e = walker.GetParentElement(&el);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// The desktop and the browser.

fn object_name(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is writable for its whole length in bytes.
    unsafe {
        GetUserObjectInformationW(
            h,
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            None,
        )
    }
    .ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// This process must run on a desktop of its own, never the one on the screen.
fn safe_desktop() -> R<String> {
    let var = std::env::var("SNIP_HIDDEN_DESKTOP").map_err(|_| "not under hidden.exe")?;
    // SAFETY: neither handle may be closed.
    let own = unsafe {
        let station = GetProcessWindowStation().map_err(|e| e.to_string())?;
        let desk = GetThreadDesktop(GetCurrentThreadId()).map_err(|e| e.to_string())?;
        format!(
            "{}\\{}",
            object_name(HANDLE(station.0)).unwrap_or_default(),
            object_name(HANDLE(desk.0)).unwrap_or_default()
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
    .and_then(|d| {
        let n = object_name(HANDLE(d.0));
        // SAFETY: opened above.
        let _ = unsafe { CloseDesktop(d) };
        n
    });
    let own_desk = own.rsplit('\\').next().unwrap_or("");
    if own != var || !own_desk.starts_with("snip-hidden-") || input.as_deref() == Some(own_desk) {
        return Err(format!(
            "unsafe desktop: own {own}, var {var}, input {input:?}"
        ));
    }
    Ok(own)
}

struct Chromium {
    process: HANDLE,
    pid: u32,
    hwnd: HWND,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

impl Chromium {
    fn start(a: &Args, reference: bool, log: &mut String) -> R<Chromium> {
        let desktop = safe_desktop()?;
        let name = a.out.file_name().and_then(|n| n.to_str()).unwrap_or("case");
        let profile = std::path::absolute(&a.out)
            .map_err(|e| e.to_string())?
            .join("profiles")
            .join(format!("{name}-{}", if reference { "ref" } else { "run" }));
        std::fs::create_dir_all(profile.parent().ok_or("profile root")?)
            .map_err(|e| e.to_string())?;
        std::fs::create_dir(&profile).map_err(|e| format!("fresh profile: {e}"))?;
        let page = std::fs::canonicalize(&a.page).map_err(|e| e.to_string())?;
        let url = format!(
            "file:///{}{}",
            page.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .replace('\\', "/"),
            if reference { "?ref" } else { "" }
        );
        let flags = [
            format!("--user-data-dir={}", profile.display()),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-background-networking".into(),
            "--disable-component-update".into(),
            "--disable-sync".into(),
            "--disable-extensions".into(),
            "--disable-default-apps".into(),
            "--disable-domain-reliability".into(),
            "--disable-client-side-phishing-detection".into(),
            "--disable-breakpad".into(),
            "--no-pings".into(),
            // A window on a desktop that is not shown counts as occluded, and Chromium stops
            // drawing it. On the user's screen the page is visible: say so.
            "--disable-features=CalculateNativeWinOcclusion".into(),
            "--disable-backgrounding-occluded-windows".into(),
            "--disable-renderer-backgrounding".into(),
            "--disable-background-timer-throttling".into(),
            // Nothing may leave the machine: every name fails and the proxy is closed.
            "--proxy-server=127.0.0.1:9".into(),
            "--host-resolver-rules=MAP * ~NOTFOUND".into(),
            format!("--force-device-scale-factor={}", a.scale),
            "--window-position=0,0".into(),
            "--window-size=1280,900".into(),
            format!("--app={url}"),
        ];
        let mut line = format!("\"{}\"", a.edge);
        for f in &flags {
            let _ = write!(line, " \"{f}\"");
        }
        let mut line = wide(&line);
        let mut desk = wide(&desktop);
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desk.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: every pointer refers to a live, NUL-terminated buffer of this frame.
        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        }
        .map_err(|e| format!("CreateProcessW: {e}"))?;
        // SAFETY: the thread handle is ours and unused.
        let _ = unsafe { CloseHandle(pi.hThread) };
        let t0 = Instant::now();
        let mut edge = Chromium {
            process: pi.hProcess,
            pid: pi.dwProcessId,
            hwnd: HWND::default(),
        };
        while t0.elapsed() < Duration::from_secs(20) {
            if let Some(h) = browser_window() {
                edge.hwnd = h;
                if title(h).is_some_and(|t| t.starts_with("sy=")) {
                    let _ = writeln!(
                        log,
                        "edge {} up in {} ms ({})",
                        if reference { "ref" } else { "run" },
                        t0.elapsed().as_millis(),
                        edge.pid
                    );
                    // Let first paints and image loads finish.
                    std::thread::sleep(Duration::from_millis(1500));
                    return Ok(edge);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        edge.close();
        Err("no Chromium window with the test page".into())
    }

    fn close(&self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: plain call; a gone window fails.
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        // SAFETY: our process handle, closed after.
        unsafe {
            if WaitForSingleObject(self.process, 8000).0 != 0 {
                let _ = TerminateProcess(self.process, 1);
                let _ = WaitForSingleObject(self.process, 4000);
            }
            let _ = CloseHandle(self.process);
        }
        let _ = self.pid;
    }
}

/// The browser's largest visible top-level window on this (hidden) desktop.
fn browser_window() -> Option<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the address of the vector below, alive during EnumWindows.
        let found = unsafe { &mut *(l.0 as *mut Vec<(i64, HWND)>) };
        let mut class = [0u16; 64];
        // SAFETY: plain reads of a window that may vanish (then they fail).
        unsafe {
            let n = GetClassNameW(h, &mut class) as usize;
            if IsWindowVisible(h).as_bool()
                && String::from_utf16_lossy(&class[..n]) == "Chrome_WidgetWin_1"
            {
                let mut r = RECT::default();
                if GetWindowRect(h, &mut r).is_ok() {
                    let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
                    if area > 300 * 300 {
                        found.push((area, h));
                    }
                }
            }
        }
        BOOL(1)
    }
    let mut found: Vec<(i64, HWND)> = Vec::new();
    // SAFETY: the callback only touches `found`, alive for the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
    found.into_iter().max_by_key(|f| f.0).map(|f| f.1)
}

/// The window's title: only ever our own test page's, which reports its true position.
fn title(h: HWND) -> Option<String> {
    let mut buf = vec![0u16; 4096];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// What the test page says about itself: true scroll position, scrollbar width, content
/// height (device pixels) and its moving boxes (document coordinates).
#[derive(Clone, Debug, Default)]
struct Truth {
    sy: i64,
    sb: i64,
    height: i64,
    moving: Vec<(i64, i64, i64, i64)>,
    placeholders: i64,
}

fn truth(h: HWND) -> Option<Truth> {
    let t = title(h)?;
    let mut out = Truth::default();
    for kv in t.split(';') {
        let (k, v) = kv.split_once('=')?;
        match k {
            "sy" => out.sy = v.parse().ok()?,
            "sb" => out.sb = v.parse().ok()?,
            "h" => out.height = v.parse().ok()?,
            "ph" => out.placeholders = v.parse().ok()?,
            "v" => {
                for b in v.split(',') {
                    let n: Vec<i64> = b.split(':').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 4 {
                        out.moving.push((n[0], n[1], n[2], n[3]));
                    }
                }
            }
            _ => {}
        }
    }
    Some(out)
}

/// The whole window as packed BGRA through `PrintWindow(PW_RENDERFULLCONTENT)`, and its rect.
fn grab_window(h: HWND) -> R<(Rect, Vec<u8>)> {
    let mut r = RECT::default();
    // SAFETY: plain read.
    unsafe { GetWindowRect(h, &mut r) }.map_err(|e| e.to_string())?;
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
        let out = match dib {
            Err(e) => Err(e.to_string()),
            Ok(bitmap) => {
                let old = SelectObject(memory, bitmap.into());
                let ok = PrintWindow(h, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT));
                let _ = GdiFlush();
                let len = (w as usize) * (hh as usize) * 4;
                let out = if ok.as_bool() && !bits.is_null() {
                    let mut px = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
                    for p in px.as_chunks_mut::<4>().0 {
                        p[3] = 255;
                    }
                    Ok(px)
                } else {
                    Err("PrintWindow failed".to_string())
                };
                SelectObject(memory, old);
                let _ = DeleteObject(bitmap.into());
                out
            }
        };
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
fn crop_frame(win: Rect, px: &[u8], crop: Rect) -> R<Vec<u8>> {
    let ww = win.width() as usize;
    let (x0, y0) = (crop.left - win.left, crop.top - win.top);
    if x0 < 0 || y0 < 0 || crop.right > win.right || crop.bottom > win.bottom {
        return Err(format!("crop {crop:?} outside window {win:?}"));
    }
    let (cw, ch) = (crop.width() as usize, crop.height() as usize);
    let mut out = Vec::with_capacity(cw * ch * 4);
    for y in 0..ch {
        let s = ((y0 as usize + y) * ww + x0 as usize) * 4;
        out.extend_from_slice(&px[s..s + cw * 4]);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// The automatic pass, following the stitcher author's policy.

/// The innermost scrolling part of the window `hwnd` at `point`.
fn owner_at(reader: &ScrollReader, hwnd: HWND, point: Point) -> Option<ScrollOwner> {
    let areas = scroll_areas(hwnd.0 as isize).ok()?;
    reader.owner(innermost(&areas, point)?).ok()
}

/// Moves the page on a thread of its own: a `SetScrollPercent` call can block.
struct Mover {
    tx: std::sync::mpsc::Sender<f64>,
    done: std::sync::mpsc::Receiver<(f64, Duration)>,
}

impl Mover {
    fn spawn(hwnd: HWND, point: Point) -> Mover {
        let hwnd = hwnd.0 as isize;
        let (tx, rx) = std::sync::mpsc::channel::<f64>();
        let (dtx, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: COM on this new thread.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let Ok(reader) = ScrollReader::new() else {
                return;
            };
            let t = Instant::now();
            let mut owner = owner_at(&reader, HWND(hwnd as *mut _), point);
            while owner.is_none() && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(100));
                owner = owner_at(&reader, HWND(hwnd as *mut _), point);
            }
            let Some(owner) = owner else {
                return;
            };
            for target in rx {
                let t = Instant::now();
                let _ = reader.scroll_to(&owner, target);
                let _ = dtx.send((target, t.elapsed()));
            }
        });
        Mover { tx, done }
    }

    /// Sends the command; returns at once.
    fn go(&self, target: f64) -> R<Instant> {
        while self.done.try_recv().is_ok() {}
        let t = Instant::now();
        self.tx.send(target).map_err(|_| "mover gone")?;
        Ok(t)
    }

    /// How long the last command's call took, if it has returned.
    fn call_ms(&self) -> Option<u128> {
        self.done.try_recv().ok().map(|d| d.1.as_millis())
    }
}

struct Session<'a> {
    edge: &'a Chromium,
    reader: &'a ScrollReader,
    owner: ScrollOwner,
    crop: Rect,
    t0: Instant,
    read_ms: Vec<f64>,
    timeouts: usize,
    plain: bool,
}

struct Settled {
    report: ScrollReport,
    frame: Vec<u8>,
    truth: Truth,
    /// From the move to the settled capture.
    waited: Duration,
}

impl Session<'_> {
    /// Retry a slow report once. The reader caps each attempt at 250 ms.
    fn read(&mut self) -> R<ScrollReport> {
        let mut last = String::new();
        for _ in 0..2 {
            let t = Instant::now();
            let r = self
                .reader
                .read(&self.owner, Instant::now() + Duration::from_millis(250));
            self.read_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            match r {
                Ok(r) => return Ok(r),
                Err(e) => {
                    self.timeouts += 1;
                    last = match e {
                        ReportError::TimedOut => SLOW_PAGE.into(),
                        _ => format!("read: {e:?}"),
                    };
                }
            }
        }
        Err(last)
    }

    fn frame(&self) -> R<Vec<u8>> {
        let (win, px) = grab_window(self.edge.hwnd)?;
        crop_frame(win, &px, self.crop)
    }

    /// Waits until the reported position leaves `from`, or the call returned 300 ms ago, or
    /// 4 s. Returns when the move was first seen (or the give-up time) and the call's length.
    fn wait_for_move(
        &mut self,
        mover: &Mover,
        sent: Instant,
        from: f64,
    ) -> R<(Instant, Option<u128>)> {
        let mut call = None;
        let mut returned: Option<Instant> = None;
        loop {
            if call.is_none()
                && let Some(ms) = mover.call_ms()
            {
                call = Some(ms);
                returned = Some(Instant::now());
            }
            let r = self.read()?;
            if r.position() != Some(from) {
                return Ok((Instant::now(), call));
            }
            if returned.is_some_and(|t| t.elapsed() > Duration::from_millis(300))
                || sent.elapsed() > Duration::from_secs(4)
            {
                return Ok((Instant::now(), call));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Policy step 2: equal reads on both sides of the capture, three matching captures
    /// 50 ms apart outside media plus the quiet interval for this page.
    fn settle(&mut self, st: &Stitcher, moved: Instant, trace: &mut String) -> R<Option<Settled>> {
        let mut last_change = moved;
        let mut prev_pos = None;
        let mut frames: Vec<Vec<u8>> = Vec::new();
        loop {
            let before = self.read()?;
            let pos = before.position();
            if pos != prev_pos {
                last_change = Instant::now();
                prev_pos = pos;
                frames.clear();
            }
            let tg = Instant::now();
            let frame = self.frame()?;
            let grab_ms = tg.elapsed().as_millis();
            let after = self.read()?;
            let truth = truth(self.edge.hwnd).unwrap_or_default();
            let _ = writeln!(
                trace,
                "  t={:>5} grab={grab_ms}ms pos={:?} sy={} same={} parts={}/{} frames={}",
                moved.elapsed().as_millis(),
                pos.map(|p| p.round()),
                truth.sy,
                before.same_as(&after),
                before.parts.len(),
                after.parts.len(),
                frames.len()
            );
            if !before.same_as(&after) {
                frames.clear();
            } else {
                let guide = after.guide(self.crop).ok_or("guide")?;
                if frames
                    .last()
                    .is_some_and(|f| !st.same_content(f, &frame, &guide))
                {
                    frames.clear();
                }
                frames.push(frame);
                let quiet = if self.plain
                    && st.pending_media().is_empty()
                    && !after.parts.iter().any(|p| p.media)
                {
                    PLAIN_QUIET
                } else {
                    QUIET
                };
                if frames.len() >= 3 && last_change.elapsed() >= quiet {
                    let frame = frames.pop().unwrap_or_default();
                    return Ok(Some(Settled {
                        report: after,
                        frame,
                        truth,
                        waited: moved.elapsed(),
                    }));
                }
            }
            if last_change.elapsed() > SETTLE_MAX + QUIET {
                return Ok(None);
            }
            std::thread::sleep(CAPTURE_GAP);
        }
    }
}

fn equal_outside(a: &[u8], b: &[u8], w: usize, masks: &[(i32, i32, i32, i32)]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let h = a.len() / (w * 4);
    for y in 0..h {
        let s = y * w * 4;
        let (ra, rb) = (&a[s..s + w * 4], &b[s..s + w * 4]);
        if ra == rb {
            continue;
        }
        for x in 0..w {
            if ra[x * 4..x * 4 + 4] != rb[x * 4..x * 4 + 4]
                && !masks
                    .iter()
                    .any(|m| (m.0..m.1).contains(&(y as i32)) && (m.2..m.3).contains(&(x as i32)))
            {
                return false;
            }
        }
    }
    true
}

struct RunOut {
    rows: Vec<Box<[u8]>>,
    width: usize,
    /// The page's true position of output row 0.
    origin: i64,
    outcome: String,
}

fn auto_pass(a: &Args, edge: &Chromium, reader: &ScrollReader, log: &mut String) -> R<RunOut> {
    let mut win = RECT::default();
    // SAFETY: plain read.
    unsafe { GetWindowRect(edge.hwnd, &mut win) }.map_err(|e| e.to_string())?;
    let point = Point {
        x: win.left + ((win.right - win.left) as f64 * a.point.0) as i32,
        y: win.top + ((win.bottom - win.top) as f64 * a.point.1) as i32,
    };
    let t_owner = Instant::now();
    let mut owner = owner_at(reader, edge.hwnd, point);
    if owner.is_none() {
        let _ = writeln!(log, "no owner at first try:\n{}", chain(point));
    }
    while owner.is_none() && t_owner.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(200));
        owner = owner_at(reader, edge.hwnd, point);
    }
    let Some(owner) = owner else {
        let _ = writeln!(
            log,
            "RESULT refuse: nothing scrolls under {point:?}\n{}",
            chain(point)
        );
        return Err("no scroll owner".into());
    };
    let _ = writeln!(
        log,
        "owner found after {} ms",
        t_owner.elapsed().as_millis()
    );
    #[cfg(feature = "test-support")]
    if std::env::var_os("GATE_READS").is_some() {
        let baseline = ScrollReader::unfiltered().map_err(|e| e.to_string())?;
        for i in 0..8 {
            let pair = if i % 2 == 0 {
                [("raw", &baseline), ("visible", reader)]
            } else {
                [("visible", reader), ("raw", &baseline)]
            };
            let mut last = None;
            for (method, r) in pair {
                let t = Instant::now();
                let result = r.read(&owner, t + Duration::from_millis(250));
                let ms = t.elapsed().as_secs_f64() * 1000.;
                let _ = writeln!(
                    log,
                    "timing {i} {method} {ms:.3} {:?}",
                    result.as_ref().map(|r| r.parts.len())
                );
                if let Ok(report) = result {
                    if let Some(prev) = last {
                        let _ = writeln!(log, "paired {i} identical={}", report.same_as(&prev));
                    }
                    last = Some(report);
                }
            }
        }
    }
    let first = read_retry(reader, &owner).map_err(|e| format!("first read: {e:?}"))?;
    let t = truth(edge.hwnd).unwrap_or_default();
    let strip = (t.sb).max((16.0 * a.scale).ceil() as i64) as i32;
    // GATE_TRIM=1: leave out the bottom row (an experiment: above 100% Chromium draws a row there
    // that never scrolls and that no report covers).
    let trim = i32::from(std::env::var_os("GATE_TRIM").is_some());
    let crop = Rect {
        right: first.rect.right - strip,
        bottom: first.rect.bottom - trim,
        ..first.rect
    };
    let _ = writeln!(
        log,
        "trim {trim}; owner rect {:?} (window clip {:?}, pid match {}), scrollbar strip {strip} (page says {}), crop {}x{}",
        first.rect,
        owner.clip,
        owner.pid == edge.pid,
        t.sb,
        crop.width(),
        crop.height()
    );
    describe_parts(&first, log);
    let mut s = Session {
        edge,
        reader,
        owner,
        crop,
        t0: Instant::now(),
        read_ms: Vec::new(),
        timeouts: 0,
        plain: std::env::var_os("GATE_PLAIN").is_some(),
    };
    let (w, h) = (crop.width() as usize, crop.height() as usize);
    let mover = Mover::spawn(edge.hwnd, point);
    let mut st = Stitcher::new(w, h, LIMIT).ok_or("stitcher")?;
    let mut trace = String::new();
    let Some(cur) = s.settle(&st, Instant::now(), &mut trace)? else {
        let _ = writeln!(log, "RESULT refuse: the first frame never settled\n{trace}");
        return Err("unsettled".into());
    };
    let origin = cur.truth.sy;
    if std::env::var_os("GATE_DUMP").is_some() {
        record_frame(a, log, 0, crop, &cur)?;
        let _ = write!(log, "first settle:\n{trace}");
    }
    let step0 = st.push(&cur.frame, cur.report.guide(crop));
    let _ = writeln!(log, "frame 0 sy={} -> {step0:?}", cur.truth.sy);
    let outcome = match collect_steps(a, &mut s, &mover, &mut st, cur, log) {
        Ok(outcome) => outcome,
        Err(e) if e == SLOW_PAGE => format!("stop: {e}"),
        Err(e) => return Err(e),
    };
    let mut ms = s.read_ms.clone();
    ms.sort_by(f64::total_cmp);
    let _ = writeln!(
        log,
        "report read: n={} failed={} median={:.2} ms p95={:.2} ms max={:.2} ms; run {:.1} s",
        ms.len(),
        s.timeouts,
        ms.get(ms.len() / 2).copied().unwrap_or(0.0),
        ms.get(ms.len() * 95 / 100).copied().unwrap_or(0.0),
        ms.last().copied().unwrap_or(0.0),
        s.t0.elapsed().as_secs_f64()
    );
    let rows = st.finish();
    let _ = writeln!(log, "RESULT {outcome}: {} rows", rows.len());
    Ok(RunOut {
        rows,
        width: w,
        origin,
        outcome,
    })
}

// Test-only route to our own isolated page. A posted message reaches this
// window alone. It never uses the pointer or the system input stream.
fn issue(s: &Session<'_>, mover: &Mover, target: f64) -> R<Instant> {
    let Some(n) = std::env::var_os("GATE_NOTCHES") else {
        return mover.go(target);
    };
    let n = n
        .to_str()
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|v| (1..=4).contains(v))
        .ok_or("notches")?;
    let hwnd = s.edge.hwnd;
    let mut pid = 0;
    // SAFETY: the PID is written into a local and the message has no pointers.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        if pid != s.edge.pid || pid != s.owner.pid || truth(hwnd).is_none() {
            return Err("wrong test window".into());
        }
        let x = (s.crop.left + s.crop.right) / 2;
        let y = (s.crop.top + s.crop.bottom) / 2;
        let t = Instant::now();
        PostMessageW(
            Some(hwnd),
            windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL,
            WPARAM(((-120 * n) as u16 as usize) << 16),
            LPARAM(((y << 16) | (x & 0xffff)) as isize),
        )
        .map_err(|e| e.to_string())?;
        Ok(t)
    }
}

fn collect_steps(
    a: &Args,
    s: &mut Session<'_>,
    mover: &Mover,
    st: &mut Stitcher,
    mut cur: Settled,
    log: &mut String,
) -> R<String> {
    let crop = s.crop;
    let (w, h) = (crop.width() as usize, crop.height() as usize);
    let first_extent = cur.report.extent();
    let mut trace = String::new();
    let mut outcome = String::from("end");
    let mut frame_no = 0;
    let mut prev_report = cur.report.clone();
    let mut prev_settled_frame = cur.frame.clone();
    loop {
        if cur.report.at_end() {
            break;
        }
        let pos = cur.report.position().ok_or("no position")?;
        let plain =
            s.plain && st.pending_media().is_empty() && !cur.report.parts.iter().any(|p| p.media);
        let step = (h as f64 / if plain { 2. } else { 3. }).floor();
        let target = cur.report.percent_for(pos + step).ok_or("percent")?;
        let sent = issue(s, mover, target)?;
        let (moved, call) = s.wait_for_move(mover, sent, pos)?;
        let _ = writeln!(
            log,
            "  move seen after {} ms, call {:?} ms",
            moved.duration_since(sent).as_millis(),
            call
        );
        trace.clear();
        let Some(mut next) = s.settle(st, moved, &mut trace)? else {
            outcome = format!("stop: unsettled after frame {frame_no}");
            let _ = write!(log, "{trace}");
            break;
        };
        // A command that moved nothing is repeated, at most twice.
        let mut repeats = 0;
        while next.report.position() == Some(pos) && repeats < 2 {
            repeats += 1;
            let _ = writeln!(
                log,
                "  no movement after {} ms: command repeated",
                next.waited.as_millis()
            );
            let sent = issue(s, mover, target)?;
            let (moved, call) = s.wait_for_move(mover, sent, pos)?;
            let _ = writeln!(
                log,
                "  repeat: move seen after {} ms, call {:?} ms",
                moved.duration_since(sent).as_millis(),
                call
            );
            trace.clear();
            match s.settle(st, moved, &mut trace)? {
                Some(n) => next = n,
                None => break,
            }
        }
        // The provider can move before the window paints. Do not start a
        // dispute about a new page row using pixels from the previous view.
        let prior = prev_report.guide(crop).ok_or("guide")?;
        while next.report.position() != Some(pos)
            && st.same_content(&prev_settled_frame, &next.frame, &prior)
        {
            if moved.elapsed() >= SETTLE_MAX {
                break;
            }
            let Some(repainted) = s.settle(st, Instant::now(), &mut trace)? else {
                break;
            };
            next = repainted;
        }
        if next.report.position() != Some(pos)
            && st.same_content(&prev_settled_frame, &next.frame, &prior)
        {
            outcome = format!("stop: no new paint after frame {frame_no}");
            break;
        }
        if next.waited > Duration::from_millis(1000) || frame_no < 3 {
            let _ = write!(log, "{trace}");
        }
        frame_no += 1;
        let _ = writeln!(log, "  call {:?} ms", mover.call_ms());
        let npos = next.report.position().unwrap_or(f64::NAN);
        let shift = pixel_shift(
            &prev_settled_frame,
            &next.frame,
            w,
            (npos - pos).round() as i64,
        );
        let ids = identity(&prev_report, &next.report, (npos - pos).round() as i32);
        let _ = writeln!(log, "  ids {ids}");
        if frame_no <= 2 {
            let delta = (npos - pos).round() as i32;
            for p in &next.report.parts {
                let how = match prev_report.parts.iter().find(|q| q.id == p.id) {
                    None => "new".to_string(),
                    Some(q) if q.rect == p.rect.translate(0, delta) => "moved".into(),
                    Some(q) if q.rect == p.rect => "still".into(),
                    Some(q) => format!(
                        "other(was {},{})",
                        q.rect.left - crop.left,
                        q.rect.top - crop.top
                    ),
                };
                let _ = writeln!(
                    log,
                    "    {how} type {} {}x{} at {},{}",
                    p.control,
                    p.rect.width(),
                    p.rect.height(),
                    p.rect.left - crop.left,
                    p.rect.top - crop.top
                );
            }
        }
        let mut result = st.push(&next.frame, next.report.guide(crop));
        let _ = writeln!(
            log,
            "frame {frame_no} uia={npos:.2} sy={} err={:+.2} settled={}ms parts={} media={} pixel-shift={shift:?} report-delta={:.0} -> {result:?}",
            next.truth.sy,
            npos - next.truth.sy as f64,
            next.waited.as_millis(),
            next.report.parts.len(),
            next.report.parts.iter().filter(|p| p.media).count(),
            npos - pos
        );
        if matches!(result, Step::Lost | Step::Wait) {
            // Policy step 4: reread and resubmit a settled frame once.
            if let Some(again) = s.settle(st, Instant::now(), &mut trace)? {
                st.stood(snip_stitch::Stood::Long);
                result = st.push(&again.frame, again.report.guide(crop));
                next = again;
                let _ = writeln!(log, "  resubmitted -> {result:?}");
            }
        }
        if std::env::var_os("GATE_DUMP").is_some() {
            record_frame(a, log, frame_no, crop, &next)?;
        }
        match result {
            Step::Accepted(_) => {}
            Step::Lost | Step::Wait => {
                outcome = format!("stop: lost at frame {frame_no}");
                break;
            }
            Step::Invalid => {
                let mut ids: Vec<u64> = next.report.parts.iter().map(|p| p.id).collect();
                ids.sort_unstable();
                let n = ids.len();
                ids.dedup();
                let _ = writeln!(
                    log,
                    "  invalid: extent {:?} (first {:?}), duplicate ids in the report {}",
                    next.report.extent(),
                    first_extent,
                    n - ids.len()
                );
                outcome = format!("stop: invalid at frame {frame_no}");
                break;
            }
            Step::Limit => {
                outcome = "stop: height limit".into();
                break;
            }
        }
        // Policy step 4: wait for unresolved media before moving on.
        let waited = Instant::now();
        // A box that runs below the viewport needs a move, not a wait.
        while st.pending_media().iter().any(|&(id, _)| {
            next.report
                .parts
                .iter()
                .any(|p| p.id == id && p.rect.bottom <= crop.bottom)
        }) && waited.elapsed() < PENDING_MAX
        {
            std::thread::sleep(Duration::from_millis(150));
            if let Some(again) = s.settle(st, Instant::now(), &mut trace)? {
                let r = st.push(&again.frame, again.report.guide(crop));
                let _ = writeln!(log, "  pending {:?} refresh -> {r:?}", st.pending_media());
            }
        }
        prev_report = next.report.clone();
        prev_settled_frame = next.frame.clone();
        cur = next;
    }
    // Policy: at the end confirm unchanged position and extent with two settled reads.
    if outcome == "end" {
        let a1 = s.read()?;
        std::thread::sleep(Duration::from_millis(100));
        let a2 = s.read()?;
        if !(a1.at_end() && a2.at_end() && a1.extent() == prev_report.extent()) {
            outcome = "stop: end not confirmed".into();
        }
    }
    Ok(outcome)
}

/// Keep the exact report used for each saved frame. Replay can compare
/// two crops of one exposure without a second, differently timed paint.
fn record_frame(a: &Args, log: &mut String, n: usize, crop: Rect, sample: &Settled) -> R<()> {
    let w = crop.width() as usize;
    let guide = sample.report.guide(crop).ok_or("guide")?;
    let tr = &sample.truth;
    let _ = writeln!(
        log,
        "sample {n} sy={} ph={} height={} motion={:?}",
        tr.sy, tr.placeholders, tr.height, tr.moving
    );
    let _ = write!(log, "guide {} {}", guide.position, guide.extent);
    for p in &guide.parts {
        let _ = write!(
            log,
            " {},{},{},{},{},{}",
            p.id,
            u8::from(p.media),
            p.x.start,
            p.y.start,
            p.x.end,
            p.y.end
        );
    }
    log.push('\n');
    let rows: Vec<_> = sample.frame.chunks_exact(w * 4).map(Box::from).collect();
    write_png(&a.out.join(format!("f{n:03}.png")), w, &rows)
}

/// Same initial and retry budgets as a live report.
fn read_retry(
    reader: &ScrollReader,
    owner: &ScrollOwner,
) -> Result<ScrollReport, snip_capture::scroll_report::ReportError> {
    let mut r = reader.read(owner, Instant::now() + Duration::from_millis(250));
    if r.is_err() {
        r = reader.read(owner, Instant::now() + Duration::from_millis(250));
    }
    r
}

/// The exact shift between two frames, searched near `hint` over the middle columns and rows.
fn pixel_shift(a: &[u8], b: &[u8], w: usize, hint: i64) -> Option<i64> {
    let h = a.len() / (w * 4);
    let (x0, x1) = (w * 2 / 5, w * 3 / 5);
    let (y0, y1) = (h * 2 / 5, h * 3 / 5);
    let mut found = None;
    for d in (hint - 8)..=(hint + 8) {
        if d <= 0 || d as usize >= y0 {
            continue;
        }
        let d = d as usize;
        let ok = (y0..y1).all(|y| {
            let ra = &a[(y * w + x0) * 4..(y * w + x1) * 4];
            let rb = &b[((y - d) * w + x0) * 4..((y - d) * w + x1) * 4];
            ra == rb
        });
        if ok && found.is_none_or(|f: i64| (f - hint).abs() > (d as i64 - hint).abs()) {
            found = Some(d as i64);
        }
    }
    found
}

/// How the parts of two reports relate: same identity moved by exactly the scroll delta,
/// same identity unmoved (sticky or fixed), same identity moved otherwise, new and gone.
fn identity(a: &ScrollReport, b: &ScrollReport, delta: i32) -> String {
    let (mut moved, mut still, mut other, mut new) = (0, 0, 0, 0);
    let (mut media_moved, mut media_other) = (0, 0);
    for p in &b.parts {
        match a.parts.iter().find(|q| q.id == p.id) {
            None => new += 1,
            Some(q) if q.rect == p.rect.translate(0, delta) => {
                moved += 1;
                media_moved += usize::from(p.media);
            }
            Some(q) if q.rect == p.rect => still += 1,
            Some(_) => {
                other += 1;
                media_other += usize::from(p.media);
            }
        }
    }
    let gone = a
        .parts
        .iter()
        .filter(|q| !b.parts.iter().any(|p| p.id == q.id))
        .count();
    format!(
        "moved-exact {moved} (media {media_moved}) still {still} other {other} (media {media_other}) new {new} gone {gone}"
    )
}

fn describe_parts(r: &ScrollReport, log: &mut String) {
    let media = r.parts.iter().filter(|p| p.media).count();
    let _ = writeln!(
        log,
        "first report: percent {:.4} view {:.4} extent {:?} parts {} (media {media}) truncated {}",
        r.percent,
        r.view,
        r.extent(),
        r.parts.len(),
        r.truncated
    );
    for p in r.parts.iter().take(150) {
        let _ = writeln!(
            log,
            "  part{} type {} {}x{} at {},{}",
            if p.media { " media" } else { "" },
            p.control,
            p.rect.width(),
            p.rect.height(),
            p.rect.left - r.rect.left,
            p.rect.top - r.rect.top
        );
    }
    for p in r.parts.iter().filter(|p| p.media).take(0) {
        let _ = writeln!(
            log,
            "  media {:016x} {}x{} at {},{}",
            p.id,
            p.rect.width(),
            p.rect.height(),
            p.rect.left - r.rect.left,
            p.rect.top - r.rect.top
        );
    }
}

// ---------------------------------------------------------------------------------------
// The reference pass and the comparison.

struct RefOut {
    /// Every render seen of each page row: at a fractional scale the same row can draw
    /// two ways depending on where it sits in the view, and both are right.
    rows: Vec<Vec<Vec<u8>>>,
    moving: Vec<(i64, i64, i64, i64)>,
    width: usize,
    conflicts: usize,
}

fn reference_pass(a: &Args, edge: &Chromium, reader: &ScrollReader, log: &mut String) -> R<RefOut> {
    let mut win = RECT::default();
    // SAFETY: plain read.
    unsafe { GetWindowRect(edge.hwnd, &mut win) }.map_err(|e| e.to_string())?;
    let point = Point {
        x: win.left + ((win.right - win.left) as f64 * a.point.0) as i32,
        y: win.top + ((win.bottom - win.top) as f64 * a.point.1) as i32,
    };
    let t_owner = Instant::now();
    let mut owner = owner_at(reader, edge.hwnd, point);
    while owner.is_none() && t_owner.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(200));
        owner = owner_at(reader, edge.hwnd, point);
    }
    let owner = owner.ok_or("ref: no owner")?;
    let first = read_retry(reader, &owner).map_err(|e| format!("ref read: {e:?}"))?;
    let t = truth(edge.hwnd).ok_or("ref truth")?;
    let strip = (t.sb).max((16.0 * a.scale).ceil() as i64) as i32;
    let trim = i32::from(std::env::var_os("GATE_TRIM").is_some());
    let crop = Rect {
        right: first.rect.right - strip,
        bottom: first.rect.bottom - trim,
        ..first.rect
    };
    let (w, h) = (crop.width() as usize, crop.height() as usize);
    let mut rows: Vec<Vec<Vec<u8>>> = vec![Vec::new(); t.height.max(1) as usize];
    let mut conflicts = 0;
    let mut moving = t.moving.clone();
    let mut target = 0.0f64;
    loop {
        reader
            .scroll_to(&owner, target)
            .map_err(|e| format!("ref scroll: {e:?}"))?;
        // Generous: the reference must be fully loaded and still.
        std::thread::sleep(Duration::from_millis(700));
        let mut prev: Option<(i64, Vec<u8>)> = None;
        let mut got = None;
        for _ in 0..30 {
            let tr = truth(edge.hwnd).ok_or("ref truth")?;
            let (wr, px) = grab_window(edge.hwnd)?;
            let f = crop_frame(wr, &px, crop)?;
            let masks: Vec<_> = tr
                .moving
                .iter()
                .map(|m| {
                    (
                        (m.0 - tr.sy) as i32,
                        (m.1 - tr.sy) as i32,
                        m.2 as i32,
                        m.3 as i32,
                    )
                })
                .collect();
            if let Some((psy, pf)) = &prev
                && *psy == tr.sy
                && tr.placeholders == 0
                && equal_outside(pf, &f, w, &masks)
            {
                got = Some((tr, f));
                break;
            }
            prev = Some((tr.sy, f));
            std::thread::sleep(Duration::from_millis(100));
        }
        let (tr, f) = got.ok_or("reference never settled")?;
        moving.extend(tr.moving.iter().copied());
        for y in 0..h {
            let page_y = tr.sy as usize + y;
            if page_y >= rows.len() {
                break;
            }
            let row = &f[y * w * 4..(y + 1) * w * 4];
            let alts = &mut rows[page_y];
            if !alts.is_empty() && !alts.iter().any(|old| old.as_slice() == row) {
                let masked = tr
                    .moving
                    .iter()
                    .any(|m| (m.0..m.1).contains(&(page_y as i64)));
                if !masked {
                    conflicts += 1;
                }
                alts.push(row.to_vec());
            } else if alts.is_empty() {
                alts.push(row.to_vec());
            }
        }
        let r = read_retry(reader, &owner).map_err(|e| format!("ref read: {e:?}"))?;
        if r.at_end() || tr.sy as usize + h >= rows.len() {
            break;
        }
        let pos = r.position().ok_or("ref pos")?;
        target = r
            .percent_for(pos + (h as f64 / 2.0).floor())
            .ok_or("ref pct")?;
    }
    let missing = rows.iter().filter(|r| r.is_empty()).count();
    let _ = writeln!(
        log,
        "reference: {} rows, {missing} missing, {conflicts} rows drawn two ways between reference frames",
        rows.len()
    );
    moving.sort_unstable();
    moving.dedup();
    Ok(RefOut {
        rows,
        moving,
        width: w,
        conflicts,
    })
}

fn compare(a: &Args, run: &RunOut, re: &RefOut, log: &mut String) -> R<()> {
    let mut diff_rows = Vec::new();
    let mut media_rows = 0;
    if run.width != re.width {
        let _ = writeln!(
            log,
            "COMPARE width differs: run {} ref {}",
            run.width, re.width
        );
    }
    let w = run.width.min(re.width);
    for (y, row) in run.rows.iter().enumerate() {
        let page_y = run.origin + y as i64;
        let alts = re
            .rows
            .get(page_y as usize)
            .map_or(&[][..], |a| a.as_slice());
        if alts.is_empty() {
            diff_rows.push((y, usize::MAX, 0, 0));
            continue;
        }
        // A row is right when it matches any render the reference saw of it.
        let (mut n, mut x0, mut x1, mut masked_only) = (usize::MAX, usize::MAX, 0, true);
        for r in alts {
            let (mut an, mut ax0, mut ax1, mut amasked) = (0, usize::MAX, 0, true);
            for x in 0..w {
                if row[x * 4..x * 4 + 3] != r[x * 4..x * 4 + 3] {
                    let masked = re
                        .moving
                        .iter()
                        .any(|m| (m.0..m.1).contains(&page_y) && (m.2..m.3).contains(&(x as i64)));
                    if !masked {
                        amasked = false;
                        an += 1;
                        ax0 = ax0.min(x);
                        ax1 = ax1.max(x);
                    }
                }
            }
            if an < n {
                (n, x0, x1, masked_only) = (an, ax0, ax1, amasked);
            }
        }
        if n > 0 {
            diff_rows.push((y, n, x0, x1));
        } else if !masked_only {
            media_rows += 1;
        }
    }
    let _ = media_rows;
    let _ = writeln!(
        log,
        "COMPARE {} output rows ({}), {} rows matching no reference render outside moving boxes, reference rows with two renders {}",
        run.rows.len(),
        run.outcome,
        diff_rows.len(),
        re.conflicts
    );
    // Runs of differing rows.
    let mut i = 0;
    while i < diff_rows.len() {
        let start = diff_rows[i];
        let mut j = i;
        let (mut n, mut x0, mut x1) = (0usize, usize::MAX, 0usize);
        while j < diff_rows.len() && diff_rows[j].0 == start.0 + (j - i) {
            n = n.saturating_add(diff_rows[j].1);
            x0 = x0.min(diff_rows[j].2);
            x1 = x1.max(diff_rows[j].3);
            j += 1;
        }
        let _ = writeln!(
            log,
            "  rows {}..{} ({} px, x {}..{})",
            start.0,
            diff_rows[j - 1].0 + 1,
            n,
            x0,
            x1
        );
        i = j;
    }
    write_png(&a.out.join("stitched.png"), run.width, &run.rows)?;
    let refrows: Vec<Box<[u8]>> = re
        .rows
        .iter()
        .map(|r| {
            r.first()
                .cloned()
                .unwrap_or_else(|| vec![255; re.width * 4])
                .into_boxed_slice()
        })
        .collect();
    write_png(&a.out.join("reference.png"), re.width, &refrows)?;
    Ok(())
}

fn write_png(path: &Path, w: usize, rows: &[Box<[u8]>]) -> R<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, rows.len() as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    let mut data = Vec::with_capacity(w * 4 * rows.len());
    for r in rows {
        for p in r.as_chunks::<4>().0 {
            data.extend_from_slice(&[p[2], p[1], p[0], 255]);
        }
    }
    wr.write_image_data(&data).map_err(|e| e.to_string())
}
