//! A list whose child windows move, but which has no vertical scroll range.
//! Only on hidden.exe's private desktop. No screen read, wheel message or input.

use super::*;
use crate::scroll_areas::{innermost, look};
use snip_geometry::Point;
use windows::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostThreadMessageW,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_QUIT, WS_CHILD, WS_EX_NOACTIVATE,
    WS_POPUP, WS_VISIBLE,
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
                let rows = (0..32)
                    .map(|i| child(list, w!("STATIC"), 30, i * 24, 450, 20).0 as isize)
                    .collect();
                for i in 0..4 {
                    child(list, w!("STATIC"), 0, i * 100, 20, 20);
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
                    30,
                    i as i32 * 24 - y,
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
    }
    // SAFETY: pairs with the successful initialization above.
    unsafe { CoUninitialize() };
}
