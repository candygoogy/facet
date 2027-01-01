//! What one frame of editing costs on the editor's thread, at 4K and in a 3840 x 30,000
//! picture: pen strokes at 1000 Hz and 125 Hz, shapes, blurs, text, moving and resizing,
//! undo and redo with many objects, zoom and scroll. The window is never shown, so each
//! message paints and presents at once, and the time of a message is what it holds the
//! thread for. Run by hand on the graphics card, release; numbers are provisional.

use std::time::Instant;

use snip_draw::{Blur, BlurLook, Color, Object, Shape, ShapeKind, Stroke};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_CHAR, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

use super::*;
use crate::win_input::hold_keys_for_tests;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::GetCurrentThread;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

fn picture(w: u32, h: u32) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 7) as u8, (i >> 5) as u8, (i >> 11) as u8, 255]);
    }
    Arc::new(b)
}

fn hidden(picture: Arc<Bitmap>) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap()
}

fn lp(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

/// What one message cost: the time it held the thread less the present's wait for the
/// display (a window never shown waits there; a shown one is paced and does not), and the
/// frames' paint time alone, in ms.
#[derive(Clone, Copy)]
struct Cost {
    held: f64,
    paint: f64,
    /// The thread's own processor time (its cycles), which no wait counts in.
    cpu: f64,
    /// How long the graphics card took after the message to finish what it was given.
    gpu: f64,
}

/// The thread's cycles so far.
fn cycles() -> u64 {
    let mut c = 0u64;
    // SAFETY: the current thread's pseudo handle and a live local.
    let _ = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

/// The thread's cycles per millisecond, from a 40 ms spin.
fn cycles_per_ms() -> f64 {
    use std::sync::OnceLock;
    static PER_MS: OnceLock<f64> = OnceLock::new();
    *PER_MS.get_or_init(|| {
        let (t, c) = (Instant::now(), cycles());
        while t.elapsed() < std::time::Duration::from_millis(40) {
            std::hint::spin_loop();
        }
        (cycles() - c) as f64 / (t.elapsed().as_secs_f64() * 1000.0)
    })
}

/// Sends `msg` and gives what it cost.
fn timed(e: &Editor, msg: u32, wp: usize, l: LPARAM) -> Cost {
    let hwnd = e.state.borrow().hwnd;
    // As a shown window paints: on the display's signal, never into a full queue.
    if let Some(h) = e.frame_waits() {
        // SAFETY: the swap chain's own waitable handle, alive with the editor.
        unsafe { WaitForSingleObject(h, 100) };
    }
    e.state.borrow_mut().frame_ms.clear();
    let per_ms = cycles_per_ms();
    let (t, c) = (Instant::now(), cycles());
    // SAFETY: our own window, on its thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(l)) };
    let all = t.elapsed().as_secs_f64() * 1000.0;
    let cpu = (cycles() - c) as f64 / per_ms;
    let s = e.state.borrow();
    let paint: f64 = s.frame_ms.iter().map(|f| f.0).sum();
    let present: f64 = s.frame_ms.iter().map(|f| f.1).sum();
    let g = Instant::now();
    if let Some(target) = &s.target {
        target.wait_for_gpu(std::time::Duration::from_secs(2));
    }
    Cost {
        held: all - present,
        paint,
        cpu,
        gpu: g.elapsed().as_secs_f64() * 1000.0,
    }
}

fn at(e: &Editor, x: f32, y: f32) -> Point {
    e.window_point(PointF { x, y }).unwrap()
}

fn click(e: &Editor, id: ControlId) {
    let r = e.control_rect(id).unwrap();
    let p = Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    timed(e, WM_LBUTTONDOWN, MK_LBUTTON, lp(p));
    timed(e, WM_LBUTTONUP, 0, lp(p));
}

/// Median, 95th percentile and longest of `v`.
fn summary(mut s: Vec<f64>) -> (f64, f64, f64) {
    if s.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    s.sort_by(f64::total_cmp);
    let p95 = s[((s.len() as f64 * 0.95) as usize).min(s.len() - 1)];
    (s[s.len() / 2], p95, s[s.len() - 1])
}

fn report(label: &str, moves: &[Cost], end: Cost) {
    let (med, p95, max) = summary(moves.iter().map(|c| c.held).collect());
    let (pmed, pp95, pmax) = summary(moves.iter().map(|c| c.paint).collect());
    let (cmed, cp95, cmax) = summary(moves.iter().map(|c| c.cpu).collect());
    let (gmed, gp95, gmax) = summary(moves.iter().map(|c| c.gpu).collect());
    let sum: f64 = moves.iter().map(|c| c.held).sum();
    let worst = moves
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.held.total_cmp(&b.1.held))
        .map_or(0, |(i, _)| i);
    let over = moves.iter().filter(|c| c.held > 8.0).count();
    eprintln!(
        "MEASURE draw {label} n={} med_ms={med:.3} p95_ms={p95:.3} max_ms={max:.3} \
         paint_med_ms={pmed:.3} paint_p95_ms={pp95:.3} paint_max_ms={pmax:.3} \
         cpu_med_ms={cmed:.3} cpu_p95_ms={cp95:.3} cpu_max_ms={cmax:.3} \
         gpu_med_ms={gmed:.3} gpu_p95_ms={gp95:.3} gpu_max_ms={gmax:.3} \
         sum_ms={sum:.1} end_ms={:.3} worst_at={worst} over8={over}",
        moves.len(),
        end.held
    );
}

const NONE: Cost = Cost {
    held: 0.0,
    paint: 0.0,
    cpu: 0.0,
    gpu: 0.0,
};

/// A drag of the main button through window points `path`: each move's time, and the
/// release's.
fn drag(e: &Editor, path: &[Point]) -> (Vec<Cost>, Cost) {
    timed(e, WM_LBUTTONDOWN, MK_LBUTTON, lp(path[0]));
    let moves: Vec<Cost> = path[1..]
        .iter()
        .map(|p| timed(e, WM_MOUSEMOVE, MK_LBUTTON, lp(*p)))
        .collect();
    let end = timed(e, WM_LBUTTONUP, 0, lp(*path.last().unwrap()));
    (moves, end)
}

/// A scribble in window pixels from `from`: `n` moves of `step` pixels, turning as a hand
/// does, within `area`.
fn scribble(from: Point, n: usize, step: f32, area: Rect) -> Vec<Point> {
    let mut p = (from.x as f32, from.y as f32);
    let mut out = vec![from];
    let mut angle = 0.3f32;
    for i in 0..n {
        angle += 0.08 * ((i as f32) * 0.05).sin() + 0.02;
        p.0 += step * angle.cos();
        p.1 += step * angle.sin();
        if p.0 < area.left as f32 + 10.0 || p.0 > area.right as f32 - 10.0 {
            angle = std::f32::consts::PI - angle;
            p.0 = p.0.clamp(area.left as f32 + 10.0, area.right as f32 - 10.0);
        }
        if p.1 < area.top as f32 + 10.0 || p.1 > area.bottom as f32 - 10.0 {
            angle = -angle;
            p.1 = p.1.clamp(area.top as f32 + 10.0, area.bottom as f32 - 10.0);
        }
        out.push(Point {
            x: p.0.round() as i32,
            y: p.1.round() as i32,
        });
    }
    out
}

/// A straight line of `n` moves of `step` window pixels.
fn line(from: Point, n: usize, dx: f32, dy: f32) -> Vec<Point> {
    (0..=n)
        .map(|i| Point {
            x: from.x + (dx * i as f32).round() as i32,
            y: from.y + (dy * i as f32).round() as i32,
        })
        .collect()
}

const RED: Color = Color {
    r: 230,
    g: 30,
    b: 40,
    a: 255,
};

/// `n` objects over the picture: strokes of 300 points, shapes and blurs, as a busy
/// drawing has.
fn busy(e: &Editor, n: usize) {
    let mut s = e.state.borrow_mut();
    let size = s.picture.size;
    let (w, h) = (size.w as f32, size.h.min(2160) as f32);
    let mut objects = Vec::new();
    for k in 0..n {
        let fx = (k * 37 % 100) as f32 / 100.0;
        let fy = (k * 61 % 100) as f32 / 100.0;
        let (x, y) = (fx * (w - 400.0) + 50.0, fy * (h - 400.0) + 50.0);
        objects.push(match k % 4 {
            0 | 1 => Object::Stroke(Stroke {
                points: (0..300)
                    .map(|i| {
                        let t = i as f32 * 0.07;
                        PointF {
                            x: x + i as f32 + 20.0 * t.sin(),
                            y: y + 60.0 * (t * 0.5).cos(),
                        }
                    })
                    .collect::<Vec<_>>()
                    .into(),
                color: RED,
                width: 4.0,
                highlighter: k % 8 == 1,
            }),
            2 => Object::Shape(Shape {
                kind: if k % 3 == 0 {
                    ShapeKind::Arrow
                } else {
                    ShapeKind::Rectangle
                },
                a: PointF { x, y },
                b: PointF {
                    x: x + 250.0,
                    y: y + 150.0,
                },
                outline: RED,
                width: 4.0,
                fill: None,
                angle: 0.0,
            }),
            _ => Object::Blur(Blur {
                rect: RectF {
                    left: x,
                    top: y,
                    right: x + 160.0,
                    bottom: y + 90.0,
                },
                look: if k % 8 == 3 {
                    BlurLook::Blur
                } else {
                    BlurLook::Pixelate
                },
                strength: 5,
            }),
        });
    }
    // One undo step each, as drawn by hand.
    for o in objects {
        s.markup.doc.add(o);
    }
    s.whole = true;
    s.paint_now().unwrap();
}

fn canvas(e: &Editor) -> Rect {
    e.state.borrow().canvas()
}

/// One round of every scenario on `label`'s picture.
fn round(label: &str, w: u32, h: u32) {
    let pic = picture(w, h);
    let tall = h > 16_384;

    // Pen, 1000 Hz (about 1.5 window pixels a message) and 125 Hz (12).
    for (name, n, step) in [("pen1000", 1500, 1.5f32), ("pen125", 400, 12.0)] {
        let e = hidden(Arc::clone(&pic));
        click(&e, ControlId::Pen);
        let c = canvas(&e);
        let from = at(&e, w as f32 / 2.0, (h.min(2160) / 2) as f32);
        let from = Point {
            x: from.x.clamp(c.left + 20, c.right - 20),
            y: from.y.clamp(c.top + 20, c.bottom - 20),
        };
        let (moves, end) = drag(&e, &scribble(from, n, step, c));
        report(&format!("{label} {name}"), &moves, end);
        // A straight stroke too, with realised chunks.
        let from = at(&e, 30.0, (h.min(2160) / 2 + 40) as f32);
        let len = (at(&e, w as f32 - 30.0, 0.0).x - from.x) as f32;
        let (moves, end) = drag(&e, &line(from, n, len / n as f32, 0.0));
        report(&format!("{label} {name}-line"), &moves, end);
    }

    // Shapes and blurs, on an empty drawing and on 200 objects.
    for objects in [0, 200] {
        let e = hidden(Arc::clone(&pic));
        if objects > 0 {
            busy(&e, objects);
        }
        let c = canvas(&e);
        // A pen scribble at 125 Hz over them.
        click(&e, ControlId::Pen);
        let start = at(&e, w as f32 / 3.0, (h.min(2160) / 3) as f32);
        let (moves, end) = drag(&e, &scribble(start, 300, 12.0, c));
        report(&format!("{label} pen125 objs={objects}"), &moves, end);
        // The picture's top 2160 rows, where the drawing is, in picture pixels.
        let hh = h.min(2160) as f32;
        let w = w as f32;
        let path = |e: &Editor, a: (f32, f32), b: (f32, f32)| {
            let (p, q) = (at(e, w * a.0, hh * a.1), at(e, w * b.0, hh * b.1));
            line(
                p,
                300,
                (q.x - p.x) as f32 / 300.0,
                (q.y - p.y) as f32 / 300.0,
            )
        };
        click(&e, ControlId::Shapes);
        let (moves, end) = drag(&e, &path(&e, (0.25, 0.25), (0.6, 0.6)));
        report(&format!("{label} rect objs={objects}"), &moves, end);
        e.state.borrow_mut().key(EditorKey::Blur);
        let (moves, end) = drag(&e, &path(&e, (0.3, 0.3), (0.65, 0.65)));
        report(&format!("{label} blur objs={objects}"), &moves, end);
        // Moving the blur just drawn by its middle, with the Select tool.
        e.state.borrow_mut().key(EditorKey::Select);
        let (moves, end) = drag(&e, &path(&e, (0.475, 0.475), (0.4, 0.55)));
        report(&format!("{label} move-blur objs={objects}"), &moves, end);
        // Resize by the moved blur's far corner.
        let (moves, end) = drag(&e, &path(&e, (0.575, 0.725), (0.7, 0.8)));
        report(&format!("{label} resize objs={objects}"), &moves, end);
        // Undo and redo, 40 each.
        hold_keys_for_tests(&[VK_CONTROL.0]);
        let undo: Vec<Cost> = (0..40)
            .map(|_| timed(&e, WM_KEYDOWN, 0x5A, LPARAM(0)))
            .collect();
        report(&format!("{label} undo objs={objects}"), &undo, NONE);
        let redo: Vec<Cost> = (0..40)
            .map(|_| timed(&e, WM_KEYDOWN, 0x59, LPARAM(0)))
            .collect();
        hold_keys_for_tests(&[]);
        report(&format!("{label} redo objs={objects}"), &redo, NONE);
        // Zoom in 12 notches and out again round the canvas's middle, then scroll.
        let middle = Point {
            x: (c.left + c.right) / 2,
            y: (c.top + c.bottom) / 2,
        };
        let mut screen = POINT {
            x: middle.x,
            y: middle.y,
        };
        let hwnd = e.state.borrow().hwnd;
        // SAFETY: our window; `screen` is a live local.
        let _ = unsafe { ClientToScreen(hwnd, &mut screen) };
        let sp = Point {
            x: screen.x,
            y: screen.y,
        };
        let notch = |up: bool, ctrl: bool| {
            let delta: i16 = if up { 120 } else { -120 };
            ((delta as u16 as usize) << 16) | if ctrl { 0x8 } else { 0 }
        };
        let mut zoom = Vec::new();
        for up in [true, false] {
            for _ in 0..12 {
                zoom.push(timed(&e, WM_MOUSEWHEEL, notch(up, true), lp(sp)));
            }
        }
        report(&format!("{label} zoom objs={objects}"), &zoom, NONE);
        for _ in 0..6 {
            timed(&e, WM_MOUSEWHEEL, notch(true, true), lp(sp));
        }
        let scroll: Vec<Cost> = (0..60)
            .map(|i| timed(&e, WM_MOUSEWHEEL, notch(i >= 30, false), lp(sp)))
            .collect();
        report(&format!("{label} scroll objs={objects}"), &scroll, NONE);
    }

    // Text: a box, then 120 characters typed.
    {
        let e = hidden(Arc::clone(&pic));
        click(&e, ControlId::AddText);
        let p = at(&e, w as f32 * 0.2, (h.min(2160) as f32) * 0.2);
        timed(&e, WM_LBUTTONDOWN, MK_LBUTTON, lp(p));
        timed(&e, WM_LBUTTONUP, 0, lp(p));
        let typed: Vec<Cost> = (0..120)
            .map(|i| {
                let ch = if i % 7 == 6 {
                    b' '
                } else {
                    b'a' + (i % 26) as u8
                };
                timed(&e, WM_CHAR, ch as usize, LPARAM(1))
            })
            .collect();
        report(&format!("{label} text"), &typed, NONE);
    }

    // A tall picture: scrolling down its whole length at the opening zoom and at 50 %.
    if tall {
        let e = hidden(Arc::clone(&pic));
        let hwnd = e.state.borrow().hwnd;
        let c = canvas(&e);
        let mut screen = POINT {
            x: (c.left + c.right) / 2,
            y: (c.top + c.bottom) / 2,
        };
        // SAFETY: our window; `screen` is a live local.
        let _ = unsafe { ClientToScreen(hwnd, &mut screen) };
        let sp = Point {
            x: screen.x,
            y: screen.y,
        };
        let down = ((-120i16) as u16 as usize) << 16;
        let scroll: Vec<Cost> = (0..150)
            .map(|_| timed(&e, WM_MOUSEWHEEL, down, lp(sp)))
            .collect();
        report(&format!("{label} tall-scroll-open"), &scroll, NONE);
        let up = (120i16 as u16 as usize) << 16 | 0x8;
        for _ in 0..8 {
            timed(&e, WM_MOUSEWHEEL, up, lp(sp));
        }
        let scroll: Vec<Cost> = (0..300)
            .map(|_| timed(&e, WM_MOUSEWHEEL, down, lp(sp)))
            .collect();
        report(
            &format!("{label} tall-scroll-zoomed zoom={:.2}", e.zoom()),
            &scroll,
            NONE,
        );
    }
}

#[test]
#[ignore = "measure: times drawing on the GPU. Run `cargo test -p snip-core --release --lib editor_window::measure::measure_drawing_frames -- --ignored --exact --nocapture`"]
fn measure_drawing_frames() {
    let rounds: usize = std::env::var("SNIP_MEASURE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let only = std::env::var("SNIP_MEASURE_ONLY").unwrap_or_default();
    for r in 0..rounds {
        eprintln!("MEASURE round {r}");
        if only.is_empty() || only == "4k" {
            round("4k", 3840, 2160);
        }
        if only.is_empty() || only == "tall" {
            round("tall", 3840, 30_000);
        }
    }
}

/// Adds `strokes` freehand strokes and `blurs` blurs over the visible area of `e`,
/// each as its own undo step, then paints once.
fn populate_for_trace(e: &Editor, strokes: usize, blurs: usize) {
    let mut s = e.state.borrow_mut();
    let size = s.picture.size;
    let (w, h) = (size.w as f32, size.h.min(2160) as f32);
    for k in 0..strokes {
        let fx = (k * 37 % 100) as f32 / 100.0;
        let fy = (k * 61 % 100) as f32 / 100.0;
        let (x, y) = (fx * (w - 400.0) + 50.0, fy * (h - 400.0) + 50.0);
        s.markup.doc.add(Object::Stroke(Stroke {
            points: (0..180)
                .map(|i| {
                    let t = i as f32 * 0.08;
                    PointF {
                        x: x + i as f32 * 1.5 + 16.0 * t.sin(),
                        y: y + 40.0 * (t * 0.5).cos(),
                    }
                })
                .collect::<Vec<_>>()
                .into(),
            color: RED,
            width: 4.0,
            highlighter: k % 6 == 1,
        }));
    }
    for k in 0..blurs {
        let fx = ((k * 29 + 11) % 80) as f32 / 100.0;
        let fy = ((k * 43 + 7) % 80) as f32 / 100.0;
        let (x, y) = (fx * (w - 300.0) + 60.0, fy * (h - 240.0) + 60.0);
        s.markup.doc.add(Object::Blur(Blur {
            rect: RectF {
                left: x,
                top: y,
                right: x + 200.0,
                bottom: y + 120.0,
            },
            look: if k % 2 == 0 {
                BlurLook::Blur
            } else {
                BlurLook::Pixelate
            },
            strength: 5,
        }));
    }
    s.whole = true;
    s.paint_now().unwrap();
}

/// Summary of one editor session parsed from a `SNIP_EDITOR_FRAME_TRACE` CSV.
#[derive(Debug, Clone, PartialEq)]
struct TraceSessionSummary {
    window: u32,
    frames: usize,
    paint_med_ms: f64,
    paint_p95_ms: f64,
    paint_max_ms: f64,
    over_refresh: usize,
}

/// Parses `SNIP_EDITOR_FRAME_TRACE` CSV content into per-session paint-time summaries.
fn analyse_editor_trace(csv: &str, refresh_ms: f64) -> Vec<TraceSessionSummary> {
    let mut sessions: Vec<(u32, f64, Vec<f64>)> = Vec::new();
    let mut current_freq = 10_000_000.0f64;
    for line in csv.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("window,") {
            continue;
        }
        if line.starts_with("# editor_session ") {
            let win = line
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("window=")?.parse::<u32>().ok())
                .unwrap_or(0);
            current_freq = line
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("qpc_freq=")?.parse::<f64>().ok())
                .filter(|&f| f > 0.0)
                .unwrap_or(10_000_000.0);
            sessions.push((win, current_freq, Vec::new()));
            continue;
        }
        let cols: Vec<&str> = line.split(',').collect();
        // Column 8 = paint_start_qpc, Column 9 = paint_done_qpc
        if cols.len() <= 9 {
            continue;
        }
        if let (Ok(start), Ok(done)) = (cols[8].parse::<i64>(), cols[9].parse::<i64>())
            && done >= start
        {
            let ms = (done - start) as f64 * 1000.0 / current_freq;
            if let Some(last) = sessions.last_mut() {
                last.2.push(ms);
            } else {
                sessions.push((0, current_freq, vec![ms]));
            }
        }
    }
    sessions
        .into_iter()
        .map(|(window, _freq, paints)| {
            let frames = paints.len();
            let over_refresh = paints.iter().filter(|&&m| m > refresh_ms).count();
            let (paint_med_ms, paint_p95_ms, paint_max_ms) = summary(paints);
            TraceSessionSummary {
                window,
                frames,
                paint_med_ms,
                paint_p95_ms,
                paint_max_ms,
                over_refresh,
            }
        })
        .collect()
}

/// Pumps queued Win32 messages for this thread's windows.
fn pump_messages() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let mut msg = MSG::default();
    // SAFETY: `msg` is a live local; pumps only this thread's queue.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Sends one message to visible editor `e`, then paints the frame it asks for on the
/// display's signal, as Core's loop does.
fn drive_visible(e: &Editor, msg: u32, wp: usize, l: LPARAM) {
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: our own editor window on this thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(l)) };
    pump_messages();
    if let Some(h) = e.frame_waits() {
        // SAFETY: `h` is the editor's live frame handle.
        let signalled = unsafe { WaitForSingleObject(h, 50) } == WAIT_OBJECT_0;
        e.on_frame(signalled.then_some(h));
    }
}

/// Part 1 item 7 on-screen editor trace:
/// 1. 4K picture with 200 strokes and 12 blurs: Ctrl+wheel zoom in/out and Ctrl+Z held down.
/// 2. 3840 x 30,000 tall picture: pan, long blur, auto-copy, background Save (PNG + JPEG)
///    while continuing to draw/pan, and Pin to screen.
///
/// Optional settings include `SNIP_PIN_FRAME_TRACE` and `SNIP_TRACE_DIR`. Never touches the registry.
#[test]
#[ignore = "desktop: traces the editor on screen and uses the clipboard. When the user is away, run `SNIP_EDITOR_FRAME_TRACE=../../target/editor-frames.csv cargo test -p snip-core --release --lib editor_window::measure::trace_editor_on_screen -- --ignored --exact --nocapture`"]
fn trace_editor_on_screen() {
    use crate::pin::{PinManager, PinOptions};

    struct Cleanup {
        png: std::path::PathBuf,
        jpg: std::path::PathBuf,
        clear_clipboard: bool,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.png);
            let _ = std::fs::remove_file(&self.jpg);
            if self.clear_clipboard {
                let _ = snip_output::copy_text("");
            }
        }
    }

    // `SNIP_TRACE_NO_CLIPBOARD=1` lets this trace run on the hidden desktop (`hidden.exe`),
    // which shares the user's real clipboard and must never modify it.
    let no_clipboard = std::env::var_os("SNIP_TRACE_NO_CLIPBOARD")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    snip_win::set_dpi_awareness().unwrap();
    let trace_dir = std::env::var_os("SNIP_TRACE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                r"\..\..\target\snip-editor-trace"
            ))
        });
    std::fs::create_dir_all(&trace_dir).unwrap();
    let png_path = trace_dir.join("tall-trace.png");
    let jpg_path = trace_dir.join("tall-trace.jpg");
    let _cleanup = Cleanup {
        png: png_path.clone(),
        jpg: jpg_path.clone(),
        clear_clipboard: !no_clipboard,
    };
    let _ = std::fs::remove_file(&png_path);
    let _ = std::fs::remove_file(&jpg_path);

    let notch = |up: bool, ctrl: bool| -> usize {
        let delta: i16 = if up { 120 } else { -120 };
        ((delta as u16 as usize) << 16) | if ctrl { 0x8 } else { 0 }
    };

    // Part A: 4K picture, 200 strokes + 12 blurs, Ctrl+wheel zoom in/out, Ctrl+Z held down.
    {
        let pic = picture(3840, 2160);
        let e = Editor::open_with(
            pic,
            None,
            EditorOptions {
                show: true,
                auto_copy: false,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        populate_for_trace(&e, 200, 12);
        pump_messages();
        let c = canvas(&e);
        let mut screen = POINT {
            x: (c.left + c.right) / 2,
            y: (c.top + c.bottom) / 2,
        };
        let hwnd = e.state.borrow().hwnd;
        // SAFETY: our own editor window; `screen` is a live local.
        let _ = unsafe { ClientToScreen(hwnd, &mut screen) };
        let sp = Point {
            x: screen.x,
            y: screen.y,
        };

        // Zoom in and out repeatedly across power-of-two boundaries (~60 notches total).
        for _cycle in 0..2 {
            for up in [true, false] {
                for _ in 0..15 {
                    drive_visible(&e, WM_MOUSEWHEEL, notch(up, true), lp(sp));
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            }
        }

        // Undo held down (repeating Ctrl+Z across 60 objects).
        hold_keys_for_tests(&[VK_CONTROL.0]);
        for _ in 0..60 {
            drive_visible(&e, WM_KEYDOWN, 0x5A, LPARAM(0));
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        hold_keys_for_tests(&[]);
        pump_messages();
    }

    // Part B: 3840 x 30,000 tall picture: pan, long blur, auto-copy, PNG+JPEG save, pin.
    {
        let pic = picture(3840, 30_000);
        let e = Editor::open_with(
            pic,
            Some(png_path.clone()),
            EditorOptions {
                show: true,
                auto_copy: !no_clipboard,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        pump_messages();
        let c = canvas(&e);
        let mut screen = POINT {
            x: (c.left + c.right) / 2,
            y: (c.top + c.bottom) / 2,
        };
        let hwnd = e.state.borrow().hwnd;
        // SAFETY: our own editor window; `screen` is a live local.
        let _ = unsafe { ClientToScreen(hwnd, &mut screen) };
        let sp = Point {
            x: screen.x,
            y: screen.y,
        };

        // Pan down across the tall picture.
        for _ in 0..80 {
            drive_visible(&e, WM_MOUSEWHEEL, notch(false, false), lp(sp));
            std::thread::sleep(std::time::Duration::from_millis(4));
        }

        // Draw a long blur across the visible canvas.
        e.state.borrow_mut().key(EditorKey::Blur);
        let start = Point {
            x: c.left + (c.width() as i32) / 4,
            y: c.top + (c.height() as i32) / 4,
        };
        let end = Point {
            x: c.left + (c.width() as i32) * 3 / 4,
            y: c.top + (c.height() as i32) * 3 / 4,
        };
        let blur_path = line(
            start,
            80,
            (end.x - start.x) as f32 / 80.0,
            (end.y - start.y) as f32 / 80.0,
        );
        drive_visible(&e, WM_LBUTTONDOWN, MK_LBUTTON, lp(blur_path[0]));
        for &pt in &blur_path[1..] {
            drive_visible(&e, WM_MOUSEMOVE, MK_LBUTTON, lp(pt));
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        drive_visible(&e, WM_LBUTTONUP, 0, lp(*blur_path.last().unwrap()));

        if no_clipboard {
            // Hidden-desktop mode: exercise band-by-band flattening without touching the clipboard.
            let src = e.pin_source().expect("editor pin_source");
            // The editor's own device, as the app has it: the picture lives there.
            let renderer = Rc::clone(&e.state.borrow().renderer);
            let mut work = snip_render::start_flatten_image(
                &renderer,
                &src.picture,
                &src.image,
                &src.drawing,
                Point { x: 0, y: 0 },
                &Region::Rect(src.part),
                None,
            )
            .unwrap();
            let mut flat = None;
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while Instant::now() < deadline {
                pump_messages();
                if let Some(b) = work.poll().unwrap() {
                    flat = Some(b);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(
                flat.is_some_and(|b| b.size == Size { w: 3840, h: 30_000 }),
                "tall picture band-by-band flattening did not finish"
            );
        } else {
            // Wait for auto-copy while pumping frames so band-by-band flattening progresses.
            let copy_deadline = Instant::now() + std::time::Duration::from_secs(10);
            let mut copied = false;
            while Instant::now() < copy_deadline {
                pump_messages();
                if snip_output::read_image().is_some_and(|b| b.size == Size { w: 3840, h: 30_000 })
                {
                    copied = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(copied, "tall picture auto-copy did not land on clipboard");
        }

        // Trigger background PNG save and immediately pan while it writes.
        assert!(e.state.borrow_mut().save_to(
            png_path.clone(),
            ImageFormat::Png,
            Saving::Background
        ));
        for _ in 0..20 {
            drive_visible(&e, WM_MOUSEWHEEL, notch(true, false), lp(sp));
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        let save_deadline = Instant::now() + std::time::Duration::from_secs(15);
        while Instant::now() < save_deadline && !png_path.exists() {
            pump_messages();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(png_path.exists(), "tall PNG save did not finish");

        // Trigger background JPEG save and immediately pan while it writes.
        assert!(e.state.borrow_mut().save_to(
            jpg_path.clone(),
            ImageFormat::Jpg,
            Saving::Background
        ));
        for _ in 0..20 {
            drive_visible(&e, WM_MOUSEWHEEL, notch(false, false), lp(sp));
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        let save_deadline = Instant::now() + std::time::Duration::from_secs(15);
        while Instant::now() < save_deadline && !jpg_path.exists() {
            pump_messages();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(jpg_path.exists(), "tall JPEG save did not finish");

        // Pin the tall picture (scaled down to fit the graphics card, as App::pin_large_from_editor does).
        let src = e.pin_source().expect("editor pin_source");
        let renderer = Rc::clone(&e.state.borrow().renderer);
        let flat = snip_render::flatten_image(
            &renderer,
            &src.picture,
            &src.image,
            &src.drawing,
            Point { x: 0, y: 0 },
            &Region::Rect(src.part),
        )
        .unwrap();
        let fitted = snip_render::thumbnail(
            &flat,
            Size {
                w: 16_384,
                h: 16_384,
            },
        );
        let mut pins = PinManager::new(PinOptions {
            show: true,
            animate: Some(true),
        });
        let pin_id = pins
            .pin_bitmap_zoomed(&renderer, &fitted, Point { x: 160, y: 120 }, 0.1)
            .unwrap();
        let pin_hwnd = HWND(pins.hwnd(pin_id).unwrap() as *mut core::ffi::c_void);
        for _ in 0..8 {
            // SAFETY: our own pin window on this thread.
            unsafe {
                SendMessageW(
                    pin_hwnd,
                    WM_MOUSEWHEEL,
                    Some(WPARAM(notch(true, true))),
                    Some(lp(Point { x: 200, y: 200 })),
                );
            }
            pump_messages();
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        drop(pins);
    }

    // Clean up temporary files and clear clipboard immediately before reading trace CSV.
    drop(_cleanup);

    // Analyse the written editor trace CSV if SNIP_EDITOR_FRAME_TRACE was set.
    if let Ok(trace_path) = std::env::var(crate::frame_trace::EDITOR_TRACE_VAR)
        && let Ok(csv) = std::fs::read_to_string(&trace_path)
    {
        // Nominal 240 Hz refresh = 4.17 ms; allow known power-of-two zoom crossings + tall tile steps.
        let summaries = analyse_editor_trace(&csv, 4.17);
        for s in &summaries {
            println!(
                "TRACE_SUMMARY window={} frames={} paint_med_ms={:.2} paint_p95_ms={:.2} paint_max_ms={:.2} over_refresh={}",
                s.window, s.frames, s.paint_med_ms, s.paint_p95_ms, s.paint_max_ms, s.over_refresh
            );
        }
        // Each window gets more than a hundred moves: a handful of frames measures nothing.
        assert!(
            summaries.len() == 2 && summaries.iter().all(|s| s.frames >= 50),
            "too few traced frames in {trace_path}"
        );
        // Median paint time must stay well inside one 240 Hz refresh (4.17 ms).
        for s in &summaries {
            assert!(
                s.paint_med_ms <= 4.17,
                "editor window {} median paint {:.2} ms exceeded one 240 Hz refresh",
                s.window,
                s.paint_med_ms
            );
        }
    }
}

#[test]
fn analyse_editor_trace_summarizes_paint_times_and_over_refresh_counts() {
    let csv = "\
window,frame,kind,trigger,input_count,first_input_qpc,last_input_qpc,woke_qpc,paint_start_qpc,paint_done_qpc,present_done_qpc
# editor_session window=1 qpc_freq=10000000
1,0,zoom,wheel,1,0,0,0,10000,25000,30000
1,1,zoom,wheel,1,0,0,0,40000,60000,65000
1,2,zoom,wheel,1,0,0,0,80000,140000,145000
";
    let got = analyse_editor_trace(csv, 4.17);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].window, 1);
    assert_eq!(got[0].frames, 3);
    assert_eq!(got[0].over_refresh, 1);
    assert!((got[0].paint_med_ms - 2.0).abs() < 0.01);
    assert!((got[0].paint_max_ms - 6.0).abs() < 0.01);
}
