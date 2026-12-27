//! Pictures of every state of "Open a picture" in Home, from the real window on a hidden
//! desktop: `hidden -- open_pictures <folder> dark|light|contrast 100|150|200`.
//! Follows `update_pictures.rs`: starts no program, goes online nowhere, touches no real
//! files or clipboard.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyView, App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, TitlebarOptions, Window, WindowBounds, WindowOptions, div, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use snip_ipc::{Always, IpcError, Reply, Request};
use snip_ui::Open;
use snip_ui::client::{CoreLink, SettingsStore, Tell};
use snip_ui::main_window::{MainWindow, View};
use snip_ui::open_picture::{DragKind, OpenProblem};
use snip_ui::theme::{self, Theme};
use snip_win::HighContrastColors;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, PostMessageW, SendMessageW, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP,
};

struct Core;

impl CoreLink for Core {
    fn send(&self, _: Request) -> Result<Reply, IpcError> {
        Ok(Reply::Status {
            audio: None,
            paused: false,
            recording: false,
            hook_alive: true,
            version: String::new(),
            always: Always::Off,
            failed_shortcuts: vec![],
            first_run_done: true,
        })
    }

    fn start_if_needed(&self) -> bool {
        true
    }
}

struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

struct Shell(AnyView);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::palette(cx);
        div()
            .size_full()
            .bg(gpui::rgb(if p.high_contrast {
                0
            } else if p.dark {
                0x1f1f1f
            } else {
                0xe9eef2
            }))
            .font_family(theme::FONT_TEXT)
            .child(self.0.clone())
    }
}

#[derive(Clone)]
enum State {
    Rest,
    Menu,
    DragGood,
    DragWrong,
    Opening,
    Problem(OpenProblem),
}

fn states() -> Vec<(&'static str, State)> {
    vec![
        ("01-rest", State::Rest),
        ("02-menu", State::Menu),
        ("03-drag-good", State::DragGood),
        ("04-drag-wrong", State::DragWrong),
        ("05-opening", State::Opening),
        (
            "06-broken",
            State::Problem(OpenProblem::Broken("Cut off.jpg".into())),
        ),
        (
            "07-kind",
            State::Problem(OpenProblem::UnsupportedKind("Notes.txt".into())),
        ),
        (
            "08-too-large",
            State::Problem(OpenProblem::TooLarge {
                name: "Poster.webp".into(),
                width: 30_000,
                height: 20_000,
            }),
        ),
        ("09-many", State::Problem(OpenProblem::ManyFiles)),
        (
            "10-no-clipboard",
            State::Problem(OpenProblem::NoClipboardPicture),
        ),
    ]
}

fn main() {
    if std::env::var_os("SNIP_HIDDEN_DESKTOP").is_none() {
        eprintln!("only on a hidden desktop: hidden -- open_pictures ...");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = PathBuf::from(args.first().expect("a folder"));
    let look = args.get(1).map_or("light", String::as_str);
    let theme = theme_of(look);
    let percent: u32 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(100);
    let tag = format!("{look}-{percent}");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("settings-{tag}.toml"));
    std::fs::write(&file, "[general]\nonline = \"off\"\n").unwrap();

    gpui_platform::application().run(move |cx: &mut App| {
        snip_ui::init_keyboard(cx);
        theme::apply(theme, cx);
        cx.spawn(async move |cx| {
            let wait = |ms| cx.background_executor().timer(Duration::from_millis(ms));
            for (name, state) in states() {
                let (hwnd, main) = cx.update(|cx| show(&file, cx));
                scale(hwnd, percent);
                wait(350).await;
                match state {
                    State::Rest => {}
                    State::Menu => {
                        // Click New's chevron in Home's command bar (DIP ~104, 54).
                        let x = (104 * percent / 100) as isize;
                        let y = (54 * percent / 100) as isize;
                        let lp = LPARAM((y << 16) | (x & 0xFFFF));
                        // SAFETY: our own hidden window.
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lp);
                            let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lp);
                        }
                    }
                    State::DragGood => {
                        cx.update(|cx| {
                            if let Some(home) = main.read(cx).home_view() {
                                home.update(cx, |h, cx| {
                                    h.set_drag_preview(Some(DragKind::Good), cx);
                                });
                            }
                        });
                    }
                    State::DragWrong => {
                        cx.update(|cx| {
                            if let Some(home) = main.read(cx).home_view() {
                                home.update(cx, |h, cx| {
                                    h.set_drag_preview(Some(DragKind::Wrong), cx);
                                });
                            }
                        });
                    }
                    State::Opening => {
                        cx.update(|cx| {
                            if let Some(home) = main.read(cx).home_view() {
                                home.update(cx, |h, cx| {
                                    h.set_opening_preview(Some("Panorama.png".into()), cx);
                                });
                            }
                        });
                    }
                    State::Problem(problem) => {
                        cx.update(|cx| {
                            if let Some(home) = main.read(cx).home_view() {
                                home.update(cx, |h, cx| {
                                    h.set_open_problem_preview(Some(problem), cx);
                                });
                            }
                        });
                    }
                }
                wait(450).await;
                let picture = folder.join(format!("{name}-home-{tag}.bmp"));
                std::fs::write(picture, picture_of(hwnd)).unwrap();
            }
            let _ = std::fs::remove_file(&file);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

fn theme_of(look: &str) -> Theme {
    let dark = look != "light";
    let accent = if dark {
        [111, 196, 213]
    } else {
        [38, 108, 136]
    };
    let mut theme = Theme::standard(dark, accent);
    theme.high_contrast = (look == "contrast").then_some(HighContrastColors {
        window: [0, 0, 0],
        window_text: [255, 255, 255],
        highlight: [214, 180, 253],
        highlight_text: [43, 43, 43],
        gray_text: [166, 166, 166],
        hotlight: [128, 128, 255],
        btn_face: [0, 0, 0],
        btn_text: [255, 238, 50],
        face_3d: [0, 0, 0],
    });
    theme
}

fn show(file: &Path, cx: &mut App) -> (HWND, Entity<MainWindow>) {
    let before = cx.windows();
    let bounds = Bounds {
        origin: gpui::point(px(20.0), px(20.0)),
        size: View::Home.design_size(),
    };
    let mut hwnd = HWND::default();
    let mut main_out: Option<Entity<MainWindow>> = None;
    let file = file.to_owned();
    let store = move || SettingsStore::open(Some(file.clone()), Box::new(Quiet));
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Facet pictures".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            if let Ok(RawWindowHandle::Win32(h)) =
                HasWindowHandle::window_handle(window).map(|h| h.as_raw())
            {
                hwnd = HWND(h.hwnd.get() as *mut _);
            }
            let main = cx
                .new(|cx| MainWindow::new(Arc::new(Core), store(), store, Open::Home, window, cx));
            main_out = Some(main.clone());
            cx.new(|_| Shell(main.into()))
        },
    )
    .unwrap();
    for window in before {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    (hwnd, main_out.unwrap())
}

fn scale(hwnd: HWND, percent: u32) {
    let dpi = 96 * percent / 100;
    let size = View::Home.design_size();
    let at = |v: gpui::Pixels| (f32::from(v) * percent as f32 / 100.0).round() as i32;
    let rect = RECT {
        left: 20,
        top: 20,
        right: 20 + at(size.width),
        bottom: 20 + at(size.height),
    };
    // SAFETY: this program's own window, told on its own thread; `rect` outlives the call.
    unsafe {
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM((dpi | (dpi << 16)) as usize)),
            Some(LPARAM(&raw const rect as isize)),
        );
    }
}

fn picture_of(hwnd: HWND) -> Vec<u8> {
    let mut rect = RECT::default();
    // SAFETY: our own window; every GDI object made here is freed here.
    let (w, h, pixels) = unsafe {
        GetWindowRect(hwnd, &mut rect).unwrap();
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(memory, bitmap.into());
        assert!(PrintWindow(hwnd, memory, PRINT_WINDOW_FLAGS(2)).as_bool());
        SelectObject(memory, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0_u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            memory,
            bitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        assert_eq!(lines, h);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        (w, h, pixels)
    };
    let mut bmp = Vec::with_capacity(54 + pixels.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54_u32.to_le_bytes());
    bmp.extend_from_slice(&40_u32.to_le_bytes());
    bmp.extend_from_slice(&w.to_le_bytes());
    bmp.extend_from_slice(&h.to_le_bytes());
    bmp.extend_from_slice(&1_u16.to_le_bytes());
    bmp.extend_from_slice(&32_u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    bmp.extend_from_slice(&pixels);
    bmp
}
