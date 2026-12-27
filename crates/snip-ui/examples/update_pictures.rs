//! Pictures of every state of "Allow Facet to go online", in Home and in Settings > About,
//! from the real windows with a stand-in for the updater. On a desktop nobody sees only:
//! `hidden -- update_pictures <folder> dark|light|contrast 100|150|200 [version]`. Starts no program,
//! goes online nowhere, and reads and writes only a settings file in `<folder>`.

// A tool: it stops with a message where it can't go on.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AnyView, App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render,
    Styled as _, TitlebarOptions, Window, WindowBounds, WindowOptions, div, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use snip_ipc::{Always, IpcError, Reply, Request};
use snip_ui::client::{CoreLink, SettingsStore, Tell};
use snip_ui::main_window::{MainWindow, View};
use snip_ui::theme::{self, Theme};
use snip_ui::updates::{self, Consent, Helper, Running};
use snip_ui::{Open, Page};
use snip_update::{Failure, Job, State};
use snip_win::HighContrastColors;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SendMessageW, WM_DPICHANGED};

/// What the stand-in says: of a running job, of the last one, and how a started one ends.
#[derive(Clone, Default)]
struct Says {
    live: Option<State>,
    last: Option<State>,
    exit: Option<i32>,
}

#[derive(Clone)]
struct Updater(Arc<Mutex<Says>>);

impl Running for Updater {
    fn exit(&mut self) -> Option<Option<i32>> {
        self.0.lock().unwrap().exit.map(Some)
    }

    fn kill(&mut self) {}
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Helper for Updater {
    fn start(&self, _: Job, _: Consent) -> io::Result<Box<dyn Running>> {
        Ok(Box::new(self.clone()))
    }

    fn status(&self) -> Option<State> {
        self.0.lock().unwrap().live.clone()
    }

    fn cancel(&self) -> Option<State> {
        None
    }

    fn last(&self) -> Option<State> {
        self.0.lock().unwrap().last.clone()
    }

    fn last_checked(&self) -> Option<u64> {
        Some(unix_now() - 60)
    }

    fn now(&self) -> u64 {
        unix_now()
    }

    fn open(&self, _: &str) {}
}

/// A Core that is set up and has nothing to say.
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

/// The window's content on a plain colour near Mica's, which this desktop doesn't draw.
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

/// What to do once the window shows, to reach a state no start finds.
#[derive(Clone, Copy, PartialEq)]
enum Do {
    Nothing,
    Check,
    Download,
}

/// Every state: its file name, the switch's word, what the updater says, and the click.
fn states(version: &str) -> Vec<(&'static str, &'static str, Says, Do)> {
    let v = || version.to_owned();
    let last = |state| Says {
        last: Some(state),
        ..Says::default()
    };
    let live = |state| Says {
        live: Some(state),
        ..Says::default()
    };
    let available = || State::Available {
        version: v(),
        size: 22 << 20,
    };
    let fails = |reason| Says {
        last: Some(available()),
        live: Some(State::Failed { reason }),
        exit: Some(1),
    };
    vec![
        ("01-question", "ask", Says::default(), Do::Nothing),
        ("02-off", "off", Says::default(), Do::Nothing),
        ("03-unknown", "on", Says::default(), Do::Nothing),
        (
            "04-up-to-date",
            "on",
            last(State::UpToDate { checked: 0 }),
            Do::Nothing,
        ),
        ("05-checking", "on", live(State::Checking), Do::Check),
        ("06-new", "on", last(available()), Do::Nothing),
        (
            "07-downloading",
            "on",
            live(State::Downloading {
                version: v(),
                received: 8 << 20,
                size: 22 << 20,
            }),
            Do::Nothing,
        ),
        (
            "08-ready",
            "on",
            last(State::Ready { version: v() }),
            Do::Nothing,
        ),
        (
            "09-recording",
            "on",
            live(State::WaitingForRecording { version: v() }),
            Do::Nothing,
        ),
        (
            "10-picture",
            "on",
            live(State::WaitingForPicture { version: v() }),
            Do::Nothing,
        ),
        (
            "11-installing",
            "on",
            live(State::Installing { version: v() }),
            Do::Nothing,
        ),
        ("12-stopped", "on", fails(Failure::Network), Do::Download),
        ("13-disk", "on", fails(Failure::Disk), Do::Download),
        ("14-damaged", "on", fails(Failure::Hash), Do::Download),
        ("15-no-check", "on", fails(Failure::Network), Do::Check),
        (
            "16-not-installed",
            "on",
            fails(Failure::Install),
            Do::Download,
        ),
    ]
}

fn main() {
    if std::env::var_os("SNIP_HIDDEN_DESKTOP").is_none() {
        eprintln!("only on a hidden desktop: hidden -- update_pictures ...");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = PathBuf::from(args.first().expect("a folder"));
    let look = args.get(1).map_or("light", String::as_str);
    let theme = theme_of(look);
    let percent: u32 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(100);
    let version = args.get(3).cloned().unwrap_or_else(|| "0.7.1".into());
    let tag = format!("{look}-{percent}");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("settings-{tag}.toml"));
    gpui_platform::application().run(move |cx: &mut App| {
        snip_ui::init_keyboard(cx);
        theme::apply(theme, cx);
        cx.spawn(async move |cx| {
            for (name, word, says, click) in states(&version) {
                for (view, open) in [
                    ("home", Open::Home),
                    ("about", Open::Settings(Some(Page::About))),
                ] {
                    std::fs::write(&file, format!("[general]\nonline = \"{word}\"\n")).unwrap();
                    let started = Says {
                        // Found as the program starts, but for what follows a click.
                        live: says.live.clone().filter(|_| click == Do::Nothing),
                        ..says.clone()
                    };
                    let script = Arc::new(Mutex::new(started));
                    let helper = Arc::new(Updater(Arc::clone(&script)));
                    let hwnd = cx.update(|cx| {
                        updates::share(helper, cx);
                        show(&file, open, cx)
                    });
                    scale(hwnd, View::of(open), percent);
                    let wait = |ms| cx.background_executor().timer(Duration::from_millis(ms));
                    wait(350).await;
                    if click != Do::Nothing {
                        {
                            let mut s = script.lock().unwrap();
                            s.live.clone_from(&says.live);
                            s.last.clone_from(&says.live);
                        }
                        cx.update(|cx| {
                            updates::shared(cx).update(cx, |u, cx| match click {
                                Do::Check => u.check(cx),
                                _ => u.download(cx),
                            });
                        });
                    }
                    wait(650).await;
                    let picture = folder.join(format!("{name}-{view}-{tag}.bmp"));
                    std::fs::write(picture, picture_of(hwnd)).unwrap();
                }
            }
            let _ = std::fs::remove_file(&file);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

/// The colours of `look`: the mock-up's accent, or Windows' contrast theme "Night sky".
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

/// Opens the program's main window with `open`, closing the one before.
fn show(file: &Path, open: Open, cx: &mut App) -> HWND {
    let before = cx.windows();
    let bounds = Bounds {
        origin: gpui::point(px(20.0), px(20.0)),
        size: View::of(open).design_size(),
    };
    let mut hwnd = HWND::default();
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
            let main =
                cx.new(|cx| MainWindow::new(Arc::new(Core), store(), store, open, window, cx));
            cx.new(|_| Shell(main.into()))
        },
    )
    .unwrap();
    for window in before {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    hwnd
}

/// Has the window draw at `percent`, as Windows does when it comes to a screen with that scale.
fn scale(hwnd: HWND, view: View, percent: u32) {
    let dpi = 96 * percent / 100;
    let size = view.design_size();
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

/// The window as the compositor has it, as a BMP file.
fn picture_of(hwnd: HWND) -> Vec<u8> {
    let mut rect = RECT::default();
    // SAFETY: the window is this program's own; every GDI object made here is freed here, and
    // `GetDIBits` writes at most the `pixels` it is given.
    let (w, h, pixels) = unsafe {
        GetWindowRect(hwnd, &mut rect).unwrap();
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(memory, bitmap.into());
        // PW_RENDERFULLCONTENT: what DirectComposition drew too.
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
