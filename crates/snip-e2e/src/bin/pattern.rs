//! `pattern.exe [--menu] [--tooltip] [--windows] [--text] [--full-screen-foreground] [--video ...]`: a
//! borderless topmost window over every monitor that paints `pattern_pixel`, counted from the
//! virtual desktop's top-left corner.
//!
//! The foreground goes to a small window of its own (class [`PATTERN_FOCUS_CLASS`], 8 by 8
//! pixels at the primary monitor's top-left corner, painting the pattern for its place), and
//! the main window never takes it (`WS_EX_NOACTIVATE`: neither a click nor a closing window
//! hands it over). A borderless window over a whole monitor in the foreground counts as a
//! full-screen program, over which snip opens its overlay without the focus (its game rule);
//! with the small window in front the overlay opens focused, as over the desktop in real use.
//! `--full-screen-foreground` gives the foreground to the main window instead, as before:
//! the overlay then opens as over a full-screen program.
//!
//! `--menu` opens a popup menu at (200,200), owned by the window in the foreground;
//! `--tooltip` shows a tooltip at (600,200); both in screen coordinates (the primary
//! monitor's top-left is 0,0). `--windows` adds four more top-level windows (class
//! `snip-e2e-pattern-part`) in a row across the middle of the primary monitor, above the main
//! one, for Window mode: each paints the pattern for its own place, so the screen looks the
//! same with or without them. `--zones` instead adds one window with a native child,
//! both painting the pattern too. `--text` paints a white patch on
//! the primary monitor with three made-up lines and a QR code, as
//! `snip_e2e::text_patch::text_patch` lays them out. Once all of it is painted and on the
//! screen, the main window's title becomes [`PATTERN_READY_TITLE`]. `--video` adds the
//! animated video pattern above it (`snip_e2e::video_pattern`: `--size WxH`, `--interval N`,
//! `--stripe-frames N`, `--no-tone`, `--log <path>`, `--seconds N`). `--demo` paints the
//! demo backdrop instead of the pattern (`snip_e2e::demo::backdrop`, for `cargo xtask
//! demo`), its "Live visitors" card moving gently. With `--demo --windows`, the notes and
//! their parts are child windows for the zones take instead of the four in a row.
//! Close the window, or end the process, to stop.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test program: failing loudly is how it reports"
)]

use std::cell::{Cell, RefCell};

use snip_e2e::demo::backdrop::{self, Canvas, DemoLayout};
use snip_e2e::text_patch::{TextPatch, line_font, text_patch};
use snip_e2e::{
    FULL_SCREEN_FOREGROUND, PATTERN_COVER_CLASS, PATTERN_FOCUS_CLASS, PATTERN_GRANT_FOREGROUND,
    PATTERN_READY_TITLE, PATTERN_WINDOW_CLASS, PATTERN_WINDOW_MENU_COUNT,
    PATTERN_WINDOW_RESET_MENU, PATTERN_WINDOW_SET_AFFINITY, PATTERN_WINDOW_SET_STATE,
    WINDOW_STATE_MAXIMIZED, WINDOW_STATE_NORMAL_COVER, WINDOW_STATE_NORMAL_PLAIN,
    WINDOW_STATE_OFFSCREEN, pattern_cover_pixel, pattern_pixel,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, ClientToScreen, DIB_RGB_COLORS, DeleteObject,
    EndPaint, HDC, InvalidateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetDIBitsToDevice,
    SetTextColor, TRANSPARENT, TextOutW, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TOOLTIPS_CLASSW, TTF_ABSOLUTE,
    TTF_TRACK, TTM_ADDTOOLW, TTM_TRACKACTIVATE, TTM_TRACKPOSITION, TTS_ALWAYSTIP, TTS_NOPREFIX,
    TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreateMenu, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, GetWindowRect, HWND_TOPMOST,
    IDC_ARROW, LoadCursorW, MF_POPUP, MF_STRING, MSG, MSGF_MENU, PM_NOREMOVE, PeekMessageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SC_KEYMENU, SW_HIDE, SW_MAXIMIZE, SW_RESTORE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetForegroundWindow,
    SetMenu, SetTimer, SetWindowDisplayAffinity, SetWindowPos, SetWindowTextW, ShowWindow,
    TPM_LEFTALIGN, TPM_TOPALIGN, TrackPopupMenu, TranslateMessage, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WINDOW_DISPLAY_AFFINITY, WINDOW_STYLE, WM_APP, WM_DESTROY, WM_ENTERIDLE,
    WM_ENTERMENULOOP, WM_INITMENUPOPUP, WM_PAINT, WM_SYSCOMMAND, WM_TIMER, WNDCLASSW, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

/// Posted once the window is up, to open the menu from inside the message loop.
const WM_OPEN_MENU: u32 = WM_APP + 1;

thread_local! {
    /// The pixels (top-down BGRA) and the size.
    static PIXELS: RefCell<(Vec<u8>, i32, i32)> = const { RefCell::new((Vec::new(), 0, 0)) };
    /// The virtual desktop's top-left corner, where the pattern is counted from.
    static ORIGIN: RefCell<(i32, i32)> = const { RefCell::new((0, 0)) };
    /// The layout of `--text`, when it is on; its lines are drawn after the pixels.
    static TEXT: RefCell<Option<TextPatch>> = const { RefCell::new(None) };
    /// Whether the title already says the pattern is on the screen.
    static READY: Cell<bool> = const { Cell::new(false) };
    /// The main window, whose title [`mark_ready`] sets (the menu's owner may be another).
    static MAIN: Cell<isize> = const { Cell::new(0) };
    /// `--demo`: the backdrop's layout, and when it started (its card moves with the time).
    static DEMO: RefCell<Option<(DemoLayout, std::time::Instant)>> = const { RefCell::new(None) };
    /// `--window-target`: primary monitor bounds for normal / off-screen / maximised positions.
    static PRIMARY: Cell<[i32; 4]> = const { Cell::new([0, 0, 0, 0]) };
    /// `--window-target`: the owned covering corner window.
    static COVER: Cell<isize> = const { Cell::new(0) };
    /// `--window-target`: how many times the menu bar or menu loop was activated.
    static MENU_OPENED: Cell<usize> = const { Cell::new(0) };
}

/// `--demo`: the timer that moves the card, and its interval (about 30 frames a second).
const DEMO_TIMER: usize = 1;
const DEMO_TIMER_MS: u32 = 33;

/// The class of the extra windows of `--windows`.
const PART_CLASS: windows::core::PCWSTR = w!("snip-e2e-pattern-part");

/// The side of the small window that holds the foreground, in pixels.
const FOCUS_SIDE: i32 = 8;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let menu = args.iter().any(|a| a == "--menu");
    let tooltip = args.iter().any(|a| a == "--tooltip");
    let parts = args.iter().any(|a| a == "--windows");
    let zones = args.iter().any(|a| a == "--zones");
    let window_target = args.iter().any(|a| a == "--window-target");
    let text = args.iter().any(|a| a == "--text");
    let video = args.iter().any(|a| a == "--video");
    let demo = args.iter().any(|a| a == "--demo");
    let full_screen_foreground = args.iter().any(|a| a == FULL_SCREEN_FOREGROUND);
    // Started by the harness: the console's Ctrl+C or Ctrl+Break must not take the pattern
    // away while a recording may still run; the harness ends it.
    if args.iter().any(|a| a == snip_e2e::PATTERN_NO_ESC) && !snip_e2e::sys::ignore_console_breaks()
    {
        eprintln!("pattern: the console's Ctrl+C could not be ignored");
    }
    snip_win::set_dpi_awareness().unwrap();
    let layout = snip_win::monitors().unwrap();
    let bounds = layout.virtual_bounds();
    ORIGIN.with(|o| *o.borrow_mut() = (bounds.left, bounds.top));
    let (w, h) = (bounds.width(), bounds.height());
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    if demo {
        let primary = layout.nearest(snip_geometry::Point { x: 0, y: 0 });
        let l = DemoLayout::new(primary.bounds, primary.scale_percent);
        let mut canvas = Canvas::new(bounds).unwrap();
        backdrop::paint(&mut canvas, &l, 0.0);
        pixels.extend_from_slice(canvas.pixels());
        DEMO.with(|d| *d.borrow_mut() = Some((l, std::time::Instant::now())));
    } else {
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&pattern_pixel(x, y));
            }
        }
    }
    if text {
        let primary = layout.nearest(snip_geometry::Point { x: 0, y: 0 }).bounds;
        let patch = text_patch(primary).unwrap();
        paint_patch(&mut pixels, w as i32, (bounds.left, bounds.top), &patch);
        TEXT.with(|t| *t.borrow_mut() = Some(patch));
    }
    PIXELS.with(|p| *p.borrow_mut() = (pixels, w as i32, h as i32));

    // SAFETY: the class name is static; the window procedure is below.
    let hwnd = unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: w!("snip-e2e-pattern"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // Never activated by a click or by another window closing, unless asked to be.
        let ex = if full_screen_foreground {
            WS_EX_TOPMOST
        } else {
            WS_EX_TOPMOST | WS_EX_NOACTIVATE
        };
        CreateWindowExW(
            ex,
            w!("snip-e2e-pattern"),
            w!("snip-e2e-pattern"),
            WS_POPUP | WS_VISIBLE,
            bounds.left,
            bounds.top,
            w as i32,
            h as i32,
            None,
            None,
            Some(module.into()),
            None,
        )
        .unwrap()
    };
    MAIN.with(|m| m.set(hwnd.0 as isize));
    if demo {
        // SAFETY: our own window; the timer is killed with it.
        unsafe { SetTimer(Some(hwnd), DEMO_TIMER, DEMO_TIMER_MS, None) };
    }
    let primary = layout.nearest(snip_geometry::Point { x: 0, y: 0 }).bounds;
    PRIMARY.with(|p| p.set([primary.left, primary.top, primary.right, primary.bottom]));
    if parts || zones {
        show_parts(hwnd, primary, zones);
    }
    let focus = show_focus(primary);
    let front = if window_target {
        show_window_target(primary)
    } else if full_screen_foreground {
        hwnd
    } else {
        focus
    };
    // SAFETY: our own window.
    unsafe {
        let _ = SetForegroundWindow(front);
    }
    if tooltip {
        show_tooltip(hwnd);
    }
    if menu {
        // SAFETY: our own window.
        unsafe { PostMessageW(Some(front), WM_OPEN_MENU, WPARAM(0), LPARAM(0)) }.unwrap();
    }
    if video {
        // The video loop pumps this thread's messages too, so the static windows stay alive.
        let args = snip_e2e::video_pattern::parse_video_args(&args).unwrap();
        // Keep the animation above the still pattern even when the harness brings
        // that pattern back to the foreground for a quiet recording.
        let owner = full_screen_foreground.then_some(hwnd);
        if let Err(e) = snip_e2e::video_pattern::run(&args, primary, owner, mark_ready) {
            eprintln!("video pattern: {e}");
            std::process::exit(3);
        }
        return;
    }
    let mut msg = MSG::default();
    // SAFETY: a plain message loop; it ends on WM_QUIT.
    unsafe {
        loop {
            // Nothing left to handle means every window is painted (a window with something
            // to paint has WM_PAINT waiting). With `--menu` the menu's own loop says so.
            if !PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE).as_bool() {
                mark_ready();
            }
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Once everything is painted: waits for the compositor to show it, then sets the title the
/// harness waits for ([`PATTERN_READY_TITLE`]).
fn mark_ready() {
    if READY.with(|r| r.replace(true)) {
        return;
    }
    let hwnd = HWND(MAIN.with(Cell::get) as *mut _);
    // SAFETY: plain calls on our own window. Each flush returns after the compositor's next
    // frame; the second makes sure a frame begun before the paint is not the one waited for.
    unsafe {
        let _ = DwmFlush();
        let _ = DwmFlush();
        let _ = SetWindowTextW(hwnd, &HSTRING::from(PATTERN_READY_TITLE));
    }
}

/// `--demo`: repaints the backdrop's "Live visitors" card at the time now into the pixels,
/// and has that part of the main window `h` painted again.
fn move_demo_card(h: HWND) {
    let Some((l, started)) = DEMO.with(|d| *d.borrow()) else {
        return;
    };
    let Ok(mut card) = Canvas::new(l.widget) else {
        return;
    };
    backdrop::paint(&mut card, &l, started.elapsed().as_secs_f64());
    let (ox, oy) = ORIGIN.with(|o| *o.borrow());
    let cw = (l.widget.right - l.widget.left) as usize * 4;
    PIXELS.with(|p| {
        let (all, w, _) = &mut *p.borrow_mut();
        let rows = card.pixels();
        for (y, row) in rows.chunks_exact(cw).enumerate() {
            let at =
                ((l.widget.top - oy) as usize + y) * *w as usize + (l.widget.left - ox) as usize;
            all[at * 4..at * 4 + cw].copy_from_slice(row);
        }
    });
    let r = RECT {
        left: l.widget.left - ox,
        top: l.widget.top - oy,
        right: l.widget.right - ox,
        bottom: l.widget.bottom - oy,
    };
    // SAFETY: our own window; `r` is a live local.
    let _ = unsafe { InvalidateRect(Some(h), Some(&r), false) };
}

/// Fills the patch white and the QR code's dark modules black in `pixels` (top-down BGRA,
/// `width` wide, counted from the screen point `origin`).
fn paint_patch(pixels: &mut [u8], width: i32, origin: (i32, i32), patch: &TextPatch) {
    let mut fill = |r: &snip_geometry::Rect, bgra: [u8; 4]| {
        for y in r.top..r.bottom {
            let row = (y - origin.1) * width;
            for x in r.left..r.right {
                let i = (row + x - origin.0) as usize * 4;
                pixels[i..i + 4].copy_from_slice(&bgra);
            }
        }
    };
    fill(&patch.patch, [255, 255, 255, 255]);
    for module in &patch.qr_dark {
        fill(module, [0, 0, 0, 255]);
    }
}

/// Draws the lines of `patch` in black on `dc`, whose (0,0) is the screen point `origin`.
fn draw_lines(dc: HDC, origin: (i32, i32), patch: &TextPatch) {
    // SAFETY: `dc` is the painting DC of our window; the font is selected out again before
    // it is deleted.
    unsafe {
        let font = line_font();
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0));
        for line in &patch.lines {
            let text: Vec<u16> = line.text.encode_utf16().collect();
            let _ = TextOutW(
                dc,
                line.origin.x - origin.0,
                line.origin.y - origin.1,
                &text,
            );
        }
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
    }
}

/// The demo's notes and their parts, or four windows owned by `owner` (so always above it), in a row across the middle of
/// `monitor`: each 16 % of its width and 20 % of its height, 5 % apart, from 10 % in.
/// With `zones`, one larger window instead, with a child big enough to light at high DPI.
fn show_parts(owner: HWND, monitor: snip_geometry::Rect, zones: bool) {
    let (w, h) = (monitor.width() as i32, monitor.height() as i32);
    // SAFETY: the class name is static; the window procedure is below; the windows are
    // ours. The corner preference is one u32 whose size is passed.
    unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW {
            lpfnWndProc: Some(part_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: PART_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        if let Some((l, _)) = DEMO.with(|d| *d.borrow()) {
            // The same pixels as the backdrop, now in real child windows. Each origin
            // is relative to its parent, including on a desktop extending left or up.
            let child = |parent, r: snip_geometry::Rect| {
                CreateWindowExW(
                    Default::default(),
                    PART_CLASS,
                    None,
                    WS_CHILD | WS_VISIBLE,
                    r.left,
                    r.top,
                    r.width() as i32,
                    r.height() as i32,
                    Some(parent),
                    None,
                    Some(module.into()),
                    None,
                )
                .unwrap()
            };
            let (ox, oy) = ORIGIN.with(|o| *o.borrow());
            let notes = child(owner, l.notes.translate(-ox, -oy));
            for r in l.note_parts() {
                child(notes, r.translate(-l.notes.left, -l.notes.top));
            }
            return;
        }
        for k in 0..if zones { 1 } else { 4 } {
            let (x, y, width, height) = if zones {
                (w / 4, h / 3, w / 2, h / 3)
            } else {
                (
                    w * (10 + 21 * k) / 100,
                    h * 42 / 100,
                    w * 16 / 100,
                    h * 20 / 100,
                )
            };
            let part = CreateWindowExW(
                WS_EX_TOPMOST,
                PART_CLASS,
                PART_CLASS,
                WS_POPUP | WS_VISIBLE,
                monitor.left + x,
                monitor.top + y,
                width,
                height,
                Some(owner),
                None,
                Some(module.into()),
                None,
            )
            .unwrap();
            let square = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                part,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const square).cast(),
                size_of_val(&square) as u32,
            );
            if zones {
                let child = snip_e2e::centred_half(snip_geometry::Rect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                });
                CreateWindowExW(
                    Default::default(),
                    PART_CLASS,
                    PART_CLASS,
                    WS_CHILD | WS_VISIBLE,
                    child.left,
                    child.top,
                    child.width() as i32,
                    child.height() as i32,
                    Some(part),
                    None,
                    Some(module.into()),
                    None,
                )
                .unwrap();
            }
        }
    }
}

/// The small window that holds the foreground, at the top-left corner of `monitor`,
/// painting the pattern for its place as the extra windows do. It covers no monitor, so
/// with it in front no full-screen program is. Made after the main window, it starts above
/// it. Owned by no window: Windows hands the foreground back to it when a focused overlay
/// closes, and activating an owned window raises its owner too, which would put the main
/// window, over the whole screen, above snip's corner card (a desktop's own windows are not
/// topmost). A tool window, so the taskbar shows no button for it.
fn show_focus(monitor: snip_geometry::Rect) -> HWND {
    let class_name = HSTRING::from(PATTERN_FOCUS_CLASS);
    // SAFETY: the class name outlives the calls that read it; the window procedure is
    // below; the window is ours. The corner preference is one u32 whose size is passed.
    unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW {
            lpfnWndProc: Some(focus_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&class);
        let focus = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            &class_name,
            &class_name,
            WS_POPUP | WS_VISIBLE,
            monitor.left,
            monitor.top,
            FOCUS_SIDE,
            FOCUS_SIDE,
            None,
            None,
            Some(module.into()),
            None,
        )
        .unwrap();
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            focus,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const square).cast(),
            size_of_val(&square) as u32,
        );
        focus
    }
}

fn show_tooltip(owner: HWND) {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_WIN95_CLASSES,
    };
    let mut text: Vec<u16> = "Pattern tooltip".encode_utf16().chain([0]).collect();
    // SAFETY: `icc` is complete; the tooltip window is owned by our window; `text` outlives
    // the calls that read it (the control copies it on TTM_ADDTOOLW).
    unsafe {
        let _ = InitCommonControlsEx(&icc);
        let tip = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            None,
            WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            None,
            None,
        )
        .unwrap();
        let info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_TRACK | TTF_ABSOLUTE,
            hwnd: owner,
            uId: 1,
            rect: RECT::default(),
            lpszText: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        let info_ptr = LPARAM(&raw const info as isize);
        SendMessageW(tip, TTM_ADDTOOLW, Some(WPARAM(0)), Some(info_ptr));
        let at = (200u32 << 16) | 600u32;
        SendMessageW(
            tip,
            TTM_TRACKPOSITION,
            Some(WPARAM(0)),
            Some(LPARAM(at as isize)),
        );
        SendMessageW(tip, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(info_ptr));
    }
}

fn open_menu(owner: HWND) {
    // SAFETY: the menu and its strings live through TrackPopupMenu, which returns when the
    // menu closes.
    unsafe {
        let menu = CreatePopupMenu().unwrap();
        for (id, label) in [
            (1, w!("Pattern menu item one")),
            (2, w!("Pattern menu item two")),
        ] {
            AppendMenuW(menu, MF_STRING, id, label).unwrap();
        }
        let _ = SetForegroundWindow(owner);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN,
            200,
            200,
            None,
            owner,
            None,
        );
    }
}

/// The window holding the foreground: the pattern for its place, as an extra window; the
/// menu of `--menu` when it is in front.
unsafe extern "system" fn focus_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_OPEN_MENU => {
            open_menu(h);
            LRESULT(0)
        }
        // The harness, before a key press: this process holds the foreground, so it may
        // hand the right to take it to the process in `wp`.
        PATTERN_GRANT_FOREGROUND => {
            // SAFETY: a plain call with a process id.
            LRESULT(isize::from(
                unsafe { AllowSetForegroundWindow(wp.0 as u32) }.is_ok(),
            ))
        }
        // The menu's loop has nothing left to handle: the menu and the windows are painted.
        WM_ENTERIDLE if wp.0 == MSGF_MENU as usize => {
            mark_ready();
            LRESULT(0)
        }
        // SAFETY: the extra windows' procedure, for a window of the same kind.
        _ => unsafe { part_proc(h, msg, wp, lp) },
    }
}

/// Default rectangle of `--window-target`'s framed window on `monitor`.
fn window_target_rect(monitor: snip_geometry::Rect) -> [i32; 4] {
    let w = (monitor.width() as i32).clamp(400, 900);
    let h = (monitor.height() as i32).clamp(300, 600);
    let left = monitor.left + ((monitor.width() as i32 - w) / 4).max(120);
    let top = monitor.top + ((monitor.height() as i32 - h) / 4).max(120);
    [left, top, w, h]
}

/// Rectangle of `--window-target`'s owned corner window covering the target's bottom-right
/// corner, overlapping inside the target's visible frame.
fn cover_rect_for(target: HWND) -> [i32; 4] {
    let mut r = RECT::default();
    // SAFETY: our own window; `r` is a live local.
    let _ = unsafe { GetWindowRect(target, &mut r) };
    let w = 220;
    let h = 180;
    [r.right - 160, r.bottom - 140, w, h]
}

/// `--window-target`: creates a real framed `WS_OVERLAPPEDWINDOW` with a menu bar (so
/// invisible resize borders and Alt menu-bar activation are real) and an owned topmost
/// corner window (`PATTERN_COVER_CLASS`) covering its bottom-right corner.
fn show_window_target(monitor: snip_geometry::Rect) -> HWND {
    let target_class = HSTRING::from(PATTERN_WINDOW_CLASS);
    let cover_class = HSTRING::from(PATTERN_COVER_CLASS);
    let [x, y, w, h] = window_target_rect(monitor);
    // SAFETY: static/live class names and window procedures; windows and menus belong to us.
    unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let wc_target = WNDCLASSW {
            lpfnWndProc: Some(window_target_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: PCWSTR(target_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc_target);
        let wc_cover = WNDCLASSW {
            lpfnWndProc: Some(cover_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: PCWSTR(cover_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc_cover);

        let bar = CreateMenu().unwrap();
        let file = CreatePopupMenu().unwrap();
        AppendMenuW(file, MF_STRING, 101, w!("Item")).unwrap();
        // Keep a real menu and its activation messages, with a blank label. Windows
        // clears the bar and draws its words in two steps, so a capture between
        // them would lack the word, and a mnemonic underlines only while Alt is down.
        AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("    ")).unwrap();

        let target = CreateWindowExW(
            WS_EX_TOPMOST,
            &target_class,
            w!("Facet Pattern Target"),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            Some(bar),
            Some(module.into()),
            None,
        )
        .unwrap();
        let _ = SetMenu(target, Some(bar));
        // Two DwmFlush calls can still land in the maximise animation.
        // The themed caption also changes colour after activation.
        let no_transitions = BOOL::from(true);
        DwmSetWindowAttribute(
            target,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const no_transitions).cast(),
            size_of_val(&no_transitions) as u32,
        )
        .unwrap();
        let caption = COLORREF(0x00e0_e0e0);
        let _ = DwmSetWindowAttribute(
            target,
            DWMWA_CAPTION_COLOR,
            (&raw const caption).cast(),
            size_of_val(&caption) as u32,
        );
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            target,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const square).cast(),
            size_of_val(&square) as u32,
        );

        let _ = ShowWindow(target, SW_RESTORE);
        let [cx, cy, cw, ch] = cover_rect_for(target);
        // Owned by `target` so Windows always keeps `cover` above `target` in Z-order even
        // when `target` takes the foreground; WS_EX_NOACTIVATE keeps it from stealing focus.
        let cover = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            &cover_class,
            &cover_class,
            WS_POPUP | WS_VISIBLE,
            cx,
            cy,
            cw,
            ch,
            Some(target),
            None,
            Some(module.into()),
            None,
        )
        .unwrap();
        let _ = DwmSetWindowAttribute(
            cover,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const square).cast(),
            size_of_val(&square) as u32,
        );
        COVER.with(|c| c.set(cover.0 as isize));
        let _ = InvalidateRect(Some(target), None, false);
        let _ = UpdateWindow(target);
        let _ = InvalidateRect(Some(cover), None, false);
        let _ = UpdateWindow(cover);
        target
    }
}

fn repaint_and_flush(target: HWND, cover: Option<HWND>) {
    // SAFETY: our own windows; flushing DWM twice guarantees the repainted pixels are
    // committed to the compositor before the harness captures.
    unsafe {
        let _ = InvalidateRect(Some(target), None, false);
        let _ = UpdateWindow(target);
        if let Some(c) = cover {
            let _ = InvalidateRect(Some(c), None, false);
            let _ = UpdateWindow(c);
        }
        let _ = DwmFlush();
        let _ = DwmFlush();
    }
}

fn apply_window_state(target: HWND, state: usize) -> usize {
    let [ml, mt, mr, mb] = PRIMARY.with(Cell::get);
    let monitor = snip_geometry::Rect {
        left: ml,
        top: mt,
        right: mr,
        bottom: mb,
    };
    let cover_raw = COVER.with(Cell::get);
    let cover = (cover_raw != 0).then_some(HWND(cover_raw as *mut _));
    // SAFETY: our own windows.
    unsafe {
        match state {
            WINDOW_STATE_NORMAL_COVER | WINDOW_STATE_NORMAL_PLAIN => {
                let _ = ShowWindow(target, SW_RESTORE);
                let [x, y, w, h] = window_target_rect(monitor);
                let _ = SetWindowPos(target, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
                if let Some(c) = cover {
                    if state == WINDOW_STATE_NORMAL_COVER {
                        let [cx, cy, cw, ch] = cover_rect_for(target);
                        let _ = SetWindowPos(c, Some(HWND_TOPMOST), cx, cy, cw, ch, SWP_NOACTIVATE);
                        let _ = ShowWindow(c, SW_SHOWNOACTIVATE);
                    } else {
                        let _ = ShowWindow(c, SW_HIDE);
                    }
                }
            }
            WINDOW_STATE_OFFSCREEN => {
                if let Some(c) = cover {
                    let _ = ShowWindow(c, SW_HIDE);
                }
                let _ = ShowWindow(target, SW_RESTORE);
                let [_, _, w, h] = window_target_rect(monitor);
                // Extend well past both the right and bottom edges of the primary monitor.
                let x = monitor.right - (w / 2);
                let y = monitor.bottom - (h / 2);
                let _ = SetWindowPos(target, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            WINDOW_STATE_MAXIMIZED => {
                if let Some(c) = cover {
                    let _ = ShowWindow(c, SW_HIDE);
                }
                let _ = ShowWindow(target, SW_MAXIMIZE);
                let _ = SetWindowPos(
                    target,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            _ => return 0,
        }
    }
    repaint_and_flush(target, cover.filter(|_| state == WINDOW_STATE_NORMAL_COVER));
    1
}

/// Paints a client-area DC with `pattern_pixel` at each pixel's exact virtual-desktop
/// coordinate (`ClientToScreen`).
unsafe extern "system" fn window_target_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ENTERMENULOOP | WM_INITMENUPOPUP => {
            MENU_OPENED.with(|m| m.set(m.get().saturating_add(1)));
            // SAFETY: default handling.
            unsafe { DefWindowProcW(h, msg, wp, lp) }
        }
        WM_SYSCOMMAND if (wp.0 & 0xFFF0) == SC_KEYMENU as usize => {
            MENU_OPENED.with(|m| m.set(m.get().saturating_add(1)));
            // SAFETY: default handling.
            unsafe { DefWindowProcW(h, msg, wp, lp) }
        }
        PATTERN_WINDOW_SET_STATE => LRESULT(apply_window_state(h, wp.0) as isize),
        PATTERN_WINDOW_SET_AFFINITY => {
            let mode: WINDOW_DISPLAY_AFFINITY = if wp.0 != 0 {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            // SAFETY: our own top-level window.
            let ok = unsafe { SetWindowDisplayAffinity(h, mode) }.is_ok();
            // SAFETY: flush compositor so the affinity change takes effect before capture.
            unsafe {
                let _ = DwmFlush();
                let _ = DwmFlush();
            }
            LRESULT(isize::from(ok))
        }
        PATTERN_WINDOW_MENU_COUNT => LRESULT(MENU_OPENED.with(Cell::get) as isize),
        PATTERN_WINDOW_RESET_MENU => {
            MENU_OPENED.with(|m| m.set(0));
            LRESULT(1)
        }
        WM_PAINT => {
            let (ox, oy) = ORIGIN.with(|o| *o.borrow());
            let mut cr = RECT::default();
            let mut origin = POINT { x: 0, y: 0 };
            // SAFETY: our own window; `cr` and `origin` are live locals.
            unsafe {
                let _ = GetClientRect(h, &mut cr);
                let _ = ClientToScreen(h, &mut origin);
            }
            let (w, hgt) = ((cr.right - cr.left).max(1), (cr.bottom - cr.top).max(1));
            let mut pixels = Vec::with_capacity(w as usize * hgt as usize * 4);
            for dy in 0..hgt {
                for dx in 0..w {
                    let px = (origin.x + dx - ox).max(0) as u32;
                    let py = (origin.y + dy - oy).max(0) as u32;
                    pixels.extend_from_slice(&pattern_pixel(px, py));
                }
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -hgt,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: `pixels` holds w * hgt 32-bit pixels as `info` describes.
            unsafe {
                let dc = BeginPaint(h, &mut ps);
                SetDIBitsToDevice(
                    dc,
                    0,
                    0,
                    w as u32,
                    hgt as u32,
                    0,
                    0,
                    0,
                    hgt as u32,
                    pixels.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
                let _ = EndPaint(h, &ps);
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

/// Paints `--window-target`'s covering corner window with [`pattern_cover_pixel`].
unsafe extern "system" fn cover_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        // SAFETY: default handling for everything else.
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    let (ox, oy) = ORIGIN.with(|o| *o.borrow());
    let mut r = RECT::default();
    // SAFETY: our own window; `r` is a live local.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let (w, hgt) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
    let mut pixels = Vec::with_capacity(w as usize * hgt as usize * 4);
    for y in r.top..r.top + hgt {
        for x in r.left..r.left + w {
            let px = (x - ox).max(0) as u32;
            let py = (y - oy).max(0) as u32;
            pixels.extend_from_slice(&pattern_cover_pixel(px, py));
        }
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -hgt,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: `pixels` holds w * hgt 32-bit pixels as `info` describes.
    unsafe {
        let dc = BeginPaint(h, &mut ps);
        SetDIBitsToDevice(
            dc,
            0,
            0,
            w as u32,
            hgt as u32,
            0,
            0,
            0,
            hgt as u32,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
        let _ = EndPaint(h, &ps);
    }
    LRESULT(0)
}

/// Paints the pattern for the place of an extra window.
unsafe extern "system" fn part_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        // SAFETY: default handling for everything else.
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    let (ox, oy) = ORIGIN.with(|o| *o.borrow());
    let mut r = RECT::default();
    // SAFETY: our own window; `r` is a live local.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let (w, hgt) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
    let mut pixels = Vec::with_capacity(w as usize * hgt as usize * 4);
    let demo = DEMO.with(|d| d.borrow().is_some());
    for y in r.top..r.top + hgt {
        for x in r.left..r.left + w {
            let (px, py) = ((x - ox) as u32, (y - oy) as u32);
            if demo {
                // The backdrop's own pixel there, as the main window shows it.
                PIXELS.with(|p| {
                    let (all, pw, ph) = &*p.borrow();
                    let i = (py as usize * *pw as usize + px as usize) * 4;
                    if (px as i32) < *pw && (py as i32) < *ph {
                        pixels.extend_from_slice(&all[i..i + 4]);
                    } else {
                        pixels.extend_from_slice(&[0, 0, 0, 255]);
                    }
                });
            } else {
                pixels.extend_from_slice(&pattern_pixel(px, py));
            }
        }
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -hgt,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: `pixels` holds w * hgt 32-bit pixels as `info` describes.
    unsafe {
        let dc = BeginPaint(h, &mut ps);
        SetDIBitsToDevice(
            dc,
            0,
            0,
            w as u32,
            hgt as u32,
            0,
            0,
            0,
            hgt as u32,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
        let _ = EndPaint(h, &ps);
    }
    LRESULT(0)
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            PIXELS.with(|p| {
                let (pixels, w, hgt) = &*p.borrow();
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: *w,
                        biHeight: -*hgt,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: `pixels` holds w * hgt 32-bit pixels as `info` describes.
                unsafe {
                    let dc = BeginPaint(h, &mut ps);
                    SetDIBitsToDevice(
                        dc,
                        0,
                        0,
                        *w as u32,
                        *hgt as u32,
                        0,
                        0,
                        0,
                        *hgt as u32,
                        pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                    );
                    TEXT.with(|t| {
                        if let Some(patch) = &*t.borrow() {
                            draw_lines(dc, ORIGIN.with(|o| *o.borrow()), patch);
                        }
                    });
                    let _ = EndPaint(h, &ps);
                }
            });
            LRESULT(0)
        }
        WM_OPEN_MENU => {
            open_menu(h);
            LRESULT(0)
        }
        // The menu's loop has nothing left to handle: the menu and the windows are painted.
        WM_ENTERIDLE if wp.0 == MSGF_MENU as usize => {
            mark_ready();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == DEMO_TIMER => {
            move_demo_card(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain call on the window's own thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}
