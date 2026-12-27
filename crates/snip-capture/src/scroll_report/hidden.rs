//! A list whose child windows move, but which has no vertical scroll range.
//! Only on hidden.exe's private desktop. No screen read, wheel message or input.

use super::*;
use crate::scroll_areas::{innermost, look};
use crate::scroll_move::{MeasuredTurns, TurnResult};
use snip_geometry::Point;
use windows::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
    PostThreadMessageW, RegisterClassW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    WM_QUIT, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

fn check_desktop() {
    let expected = std::env::var("SNIP_HIDDEN_DESKTOP").expect("run with hidden.exe");
    let mut name = [0u16; 256];
    // SAFETY: the desktop belongs to this thread and the buffer is writable.
    unsafe {
        let desk = GetThreadDesktop(GetCurrentThreadId()).unwrap();
        GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )
        .unwrap();
    }
    let n = name.iter().position(|&c| c == 0).unwrap();
    let actual = String::from_utf16(&name[..n]).unwrap();
    assert!(actual.starts_with("snip-hidden-"));
    assert_eq!(expected, format!("WinSta0\\{actual}"));
}

struct List {
    window: isize,
    rows: Vec<isize>,
    thread: u32,
}

impl List {
    fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            check_desktop();
            // SAFETY: system classes with live handles. Only this thread creates and
            // destroys these windows. The queue stays live for UI Automation.
            unsafe {
                let root = CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP | WS_VISIBLE,
                    20,
                    20,
                    700,
                    600,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let child = |parent, class, x, y, w, h| {
                    CreateWindowExW(
                        Default::default(),
                        class,
                        w!(""),
                        WS_CHILD | WS_VISIBLE,
                        x,
                        y,
                        w,
                        h,
                        Some(parent),
                        None,
                        None,
                        None,
                    )
                    .unwrap()
                };
                let list = child(root, w!("LISTBOX"), 100, 40, 550, 520);
                // 267 elements counting root and list. Five parts per moving row,
                // a fixed strip and a second column outside the picked subtree.
                let rows = (0..160)
                    .map(|i| {
                        child(list, w!("STATIC"), 30 + (i % 5) * 90, i / 5 * 24, 80, 20).0 as isize
                    })
                    .collect();
                for i in 0..15 {
                    child(list, w!("STATIC"), 0, i * 32, 20, 20);
                }
                for i in 0..90 {
                    child(root, w!("STATIC"), 10, i * 6, 60, 5);
                }
                tx.send(Self {
                    window: root.0 as isize,
                    rows,
                    thread: GetCurrentThreadId(),
                })
                .unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    DispatchMessageW(&message);
                }
                DestroyWindow(root).unwrap();
            }
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn move_to(&self, y: i32) {
        for (i, &row) in self.rows.iter().enumerate() {
            // SAFETY: a synchronous move of one of this fixture's child windows.
            unsafe {
                SetWindowPos(
                    HWND(row as *mut _),
                    None,
                    30 + (i as i32 % 5) * 90,
                    i as i32 / 5 * 24 - y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap();
            }
        }
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: this fixture's own message loop, started above.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

#[test]
#[ignore = "hidden desktop: native list with no range, run under hidden.exe"]
fn list_without_a_range() {
    check_desktop();
    snip_win::set_dpi_awareness().unwrap();
    let list = List::new();
    list.move_to(80);
    // SAFETY: COM on this test thread, released below after dropping the reader.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
    {
        let reader = ScrollReader::new().unwrap();
        assert!(
            reader
                .boxes_with(list.window, &reader.boxes)
                .unwrap()
                .is_empty()
        );
        assert!(!browser_window(list.window));
        let areas = look(list.window, 100).areas.expect("a measurable list");
        let area = innermost(&areas, Point { x: 360, y: 300 }).unwrap();
        assert!(area.needs_measurement());
        assert_eq!(area.rect.left, 120);
        assert_eq!(area.rect.width(), 550);
        assert_eq!(innermost(&areas, Point { x: 50, y: 300 }), None);
        let owner = reader.owner(area).unwrap();
        assert_eq!(owner.shows(), Some(area.rect));
        let aim = crate::scroll_aim::aim(&owner, area.rect, None, 100).unwrap();
        assert!(area.rect.contains(aim));
        let mut tracker = PartTracker::default();
        if std::env::var_os("SCROLL_MEASURE_READS").is_some() {
            time_reads(&reader, &owner, area.rect, &list);
        }
        let mut measure = |y| {
            list.move_to(y);
            let sample = tracker
                .measure(&reader, &owner, Instant::now() + READ_DEADLINE)
                .unwrap();
            assert_eq!(sample.position, Some(i64::from(y - 80)));
            assert!(sample.at <= Instant::now());
            sample
        };
        // A 160 ms animation in 20 ms frames, a pause, a reversal and a return.
        // The driver places the rows directly. No real wheel or wall-clock sleeps.
        for y in [
            80, 84, 98, 131, 167, 193, 205, 211, 213, 213, 188, 107, 50, 80,
        ] {
            let sample = measure(y);
            if y != 80 {
                assert!(sample.agreeing >= 10 && sample.agreeing <= sample.matched);
            }
        }
        // The driver only changes window geometry. Advance its clock by hand,
        // including a long pause before the first automatic turn.
        let mut clock = Instant::now();
        let mut turns = MeasuredTurns::default();
        let mut sample = |elapsed: u64, y| {
            clock += Duration::from_millis(elapsed);
            let mut s = measure(y);
            s.at = clock;
            s.took = Duration::ZERO;
            s
        };
        let idle = sample(10_000, 80);
        assert_eq!(turns.observe(idle), TurnResult::Wait);
        // A non-scrolling list or a list already at its end.
        turns.posted(idle.at, 0);
        assert_eq!(turns.observe(sample(250, 80)), TurnResult::Wait);
        let retry = sample(1300, 80);
        assert_eq!(turns.observe(retry), TurnResult::Retry);
        turns.posted(retry.at, 0);
        assert_eq!(turns.observe(sample(1550, 80)), TurnResult::Refused);

        let mut turns = MeasuredTurns::default();
        let first = sample(5, 80);
        turns.posted(first.at, 0);
        let moved = sample(100, 160);
        assert_eq!(turns.observe(moved), TurnResult::Moved);
        turns.posted(moved.at, 80);
        let retry = sample(1550, 160);
        assert_eq!(turns.observe(retry), TurnResult::Retry);
        turns.posted(retry.at, 80);
        // More content becomes available after the pause. The retry moves it.
        let more = sample(200, 220);
        assert_eq!(turns.observe(more), TurnResult::Moved);
        turns.posted(more.at, 140);
        let retry = sample(1550, 220);
        assert_eq!(turns.observe(retry), TurnResult::Retry);
        turns.posted(retry.at, 140);
        assert_eq!(turns.observe(sample(1550, 220)), TurnResult::End);
        assert!(tracker.report().unwrap().extent().is_none());
        // A renderer can appear before its range. Even a fully populated
        // native list must then stay on the normal retry path.
        let name = w!("Chrome_RenderWidgetHostHWND");
        unsafe extern "system" fn proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            // SAFETY: forward the untouched window procedure arguments.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // SAFETY: local class and child window on the verified hidden desktop.
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: name,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let child = CreateWindowExW(
                Default::default(),
                name,
                w!(""),
                WS_CHILD,
                0,
                0,
                5,
                5,
                Some(HWND(list.window as *mut _)),
                None,
                None,
                None,
            )
            .unwrap();
            assert!(browser_window(list.window));
            assert!(reader.boxes(list.window).unwrap().is_empty());
            assert_eq!(reader.owner(area).err(), Some(NoArea::Gone));
            DestroyWindow(child).unwrap();
        }
    }
    // SAFETY: pairs with the successful initialization above.
    unsafe { CoUninitialize() };
}

/// Paired reads with the same four properties. Check both produce identical visible
/// rows and measure the UIA call and cached walk, leaving window moves out.
fn time_reads(reader: &ScrollReader, owner: &ScrollOwner, clip: Rect, list: &List) {
    let request = reader.part_request().unwrap();
    let mut full = Vec::new();
    let mut selected = Vec::new();
    let whole = || {
        let start = Instant::now();
        let root = reader.listing(list.window, &request).unwrap();
        let (mut parts, cut) = walk(&root, clip, Instant::now() + READ_DEADLINE).unwrap();
        assert!(!cut);
        parts.retain(|p| p.id != owner.id);
        (parts, start.elapsed())
    };
    let picked = || {
        let start = Instant::now();
        let report = reader.read(owner, start + READ_DEADLINE).unwrap();
        assert!(!report.truncated);
        (report.parts, start.elapsed())
    };
    for i in 0..10 {
        list.move_to(80 + i * 7);
        let (a, b) = if i % 2 == 0 {
            (whole(), picked())
        } else {
            let b = picked();
            (whole(), b)
        };
        assert!(a.0 == b.0 && b.0.len() > 100);
        full.push(a.1);
        selected.push(b.1);
    }
    list.move_to(80);
    full.sort_unstable();
    selected.sort_unstable();
    eprintln!(
        "10 paired reads, median and slowest. Whole {:?} {:?}, selected {:?} {:?}",
        (full[4] + full[5]) / 2,
        full[9],
        (selected[4] + selected[5]) / 2,
        selected[9]
    );
}
