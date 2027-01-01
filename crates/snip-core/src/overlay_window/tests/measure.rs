//! What the capture screen costs while it is used: each pointer move and each frame of a
//! hidden 4K overlay, in this thread's processor cycles, heap allocations and marks pixels
//! painted. The tests print measurements without asserting thresholds.

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};

use snip_settings::MagnifierMode;

use super::*;

thread_local! {
    static MADE: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call goes to the system allocator unchanged; it is only counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        let _ = MADE.try_with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: AllocLayout) -> *mut u8 {
        let _ = MADE.try_with(|n| n.set(n.get() + 1));
        // SAFETY: as in `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        let _ = MADE.try_with(|n| n.set(n.get() + 1));
        // SAFETY: as in `alloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        // SAFETY: as in `alloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> usize {
    MADE.with(Cell::get)
}

windows_core::link!("kernel32.dll" "system" fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> windows_core::BOOL);

/// This thread's processor cycles so far.
fn cycles() -> u64 {
    let mut c = 0u64;
    // SAFETY: the pseudo handle of this thread; `c` is a live local.
    unsafe {
        let _ = QueryThreadCycleTime(
            windows::Win32::System::Threading::GetCurrentThread(),
            &mut c,
        );
    }
    c
}

#[derive(Default)]
struct Costs {
    move_kcyc: Vec<f64>,
    frame_kcyc: Vec<f64>,
    move_us: Vec<f64>,
    frame_us: Vec<f64>,
    allocs: Vec<usize>,
    px: Vec<u64>,
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

impl Costs {
    fn print(&self, name: &str) {
        let a: Vec<f64> = self.allocs.iter().map(|&a| a as f64).collect();
        let px: Vec<f64> = self.px.iter().map(|&a| a as f64).collect();
        eprintln!(
            "MEASURE {name:<26} n={:>3} move_kcyc p50={:>7.1} p95={:>7.1} max={:>7.1} | \
             frame_kcyc p50={:>7.1} p95={:>7.1} max={:>7.1} | move_us p50={:>6.1} \
             frame_us p50={:>6.1} p95={:>6.1} max={:>7.1} | allocs p50={:>4} max={:>4} | \
             kpx p50={:>7.1} p95={:>7.1}",
            self.frame_kcyc.len(),
            pct(&self.move_kcyc, 0.5),
            pct(&self.move_kcyc, 0.95),
            pct(&self.move_kcyc, 1.0),
            pct(&self.frame_kcyc, 0.5),
            pct(&self.frame_kcyc, 0.95),
            pct(&self.frame_kcyc, 1.0),
            pct(&self.move_us, 0.5),
            pct(&self.frame_us, 0.5),
            pct(&self.frame_us, 0.95),
            pct(&self.frame_us, 1.0),
            pct(&a, 0.5),
            pct(&a, 1.0),
            pct(&px, 0.5) / 1000.0,
            pct(&px, 0.95) / 1000.0,
        );
    }
}

/// One refresh: `moves` pointer moves (several for a 1000 Hz mouse at 240 Hz), then the
/// loop's turn that paints their frame.
fn refresh(overlay: &mut Overlay, moves: &[Point], down: bool, costs: &mut Costs) {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
    let a0 = allocations();
    let paints0 = overlay.state.borrow().paints;
    let c0 = cycles();
    let t0 = Instant::now();
    for &p in moves {
        overlay.state.borrow_mut().on_move(p, down);
    }
    let c1 = cycles();
    let t1 = Instant::now();
    // As [`turn`], with its parts timed.
    let mut msg = MSG::default();
    let mut messages = 0;
    // SAFETY: `msg` is a live local; messages of this thread only.
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        messages += 1;
        // SAFETY: `msg` came from PeekMessageW.
        unsafe {
            DispatchMessageW(&msg);
        }
    }
    let t_msgs = t1.elapsed();
    let mut each = Vec::new();
    if let Some(waits) = overlay.frame_waits() {
        for h in waits {
            let t = Instant::now();
            overlay.on_frame(Some(h));
            each.push(t.elapsed().as_secs_f64() * 1e3);
        }
    }
    let c2 = cycles();
    let t2 = Instant::now();
    let frame_ms = (t2 - t1).as_secs_f64() * 1e3;
    if frame_ms > 50.0 {
        eprintln!(
            "SLOW refresh {frame_ms:.1} ms: messages {messages} in {:.1} ms, frames {each:?}",
            t_msgs.as_secs_f64() * 1e3
        );
    }
    costs.move_kcyc.push((c1 - c0) as f64 / 1000.0);
    costs.frame_kcyc.push((c2 - c1) as f64 / 1000.0);
    costs.move_us.push((t1 - t0).as_secs_f64() * 1e6);
    costs.frame_us.push((t2 - t1).as_secs_f64() * 1e6);
    costs.allocs.push(allocations() - a0);
    let state = overlay.state.borrow();
    costs.px.push(if state.paints != paints0 {
        state.marks_px
    } else {
        0
    });
}

/// `n` refreshes from `from`, `step` pixels per pointer report, `per` reports a refresh.
fn path(from: Point, step: (i32, i32), per: usize, n: usize) -> Vec<Vec<Point>> {
    let mut p = from;
    (0..n)
        .map(|_| {
            (0..per)
                .map(|_| {
                    p = at(p.x + step.0, p.y + step.1);
                    p
                })
                .collect()
        })
        .collect()
}

fn patterned(overlay: &mut Overlay, layout: &Layout) -> Frozen {
    let device = overlay.device().unwrap();
    let pictures: Vec<snip_geometry::Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = snip_geometry::Bitmap::new(m.bounds.size());
            let w = b.size.w as usize;
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                px.copy_from_slice(&[(x * 3) as u8, (y * 5) as u8, ((x ^ y) >> 2) as u8, 255]);
            }
            b
        })
        .collect();
    Frozen::from_pictures(&device, layout, &pictures).unwrap()
}

fn four_k() -> Layout {
    Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 3840, 2160),
        scale_percent: 150,
        hdr: false,
    }])
    .unwrap()
}

fn two_monitors() -> Layout {
    Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(0, 0, 3840, 2160),
            scale_percent: 150,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(3840, 0, 5760, 1080),
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap()
}

fn opened(layout: Layout, magnifier: MagnifierMode) -> Overlay {
    CTRL_HELD.set(false);
    let (mut overlay, layout) = hidden_overlay_on(layout, true);
    overlay.set_selection_magnifier(magnifier);
    let frozen = patterned(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    end_fades(&mut overlay);
    settle_frames(&mut overlay);
    overlay
}

fn run(
    overlay: &mut Overlay,
    name: &str,
    down_at: Option<Point>,
    from: Point,
    step: (i32, i32),
    per: usize,
) {
    let n = 200;
    // Warm-up pass, then the measured one over the same path.
    for pass in 0..2 {
        if let Some(d) = down_at {
            overlay.state.borrow_mut().on_move(d, false);
            settle_frames(overlay);
            overlay.state.borrow_mut().on_down(d);
            turn(overlay);
        }
        let mut costs = Costs::default();
        for moves in path(from, step, per, n) {
            refresh(overlay, &moves, down_at.is_some(), &mut costs);
        }
        if pass == 1 {
            costs.print(name);
        }
        if let Some(down) = down_at {
            // Back to where the drag began, so the second pass repeats the first.
            overlay.state.borrow_mut().on_move(down, true);
            overlay.state.borrow_mut().on_up(down);
        }
        settle_frames(overlay);
    }
}

fn selection(overlay: &mut Overlay) {
    overlay.state.borrow_mut().on_move(at(800, 600), false);
    overlay.state.borrow_mut().on_down(at(800, 600));
    overlay.state.borrow_mut().on_move(at(2400, 1500), true);
    overlay.state.borrow_mut().on_up(at(2400, 1500));
    settle_frames(overlay);
}

/// The graphics memory in use on the card of `overlay`'s device, in MB.
fn graphics_mb(overlay: &mut Overlay) -> f64 {
    use windows::Win32::Graphics::Dxgi::{
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
    };
    use windows::core::Interface as _;
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    let adapter: IDXGIAdapter3 = overlay
        .device()
        .unwrap()
        .cast::<IDXGIDevice>()
        // SAFETY: plain calls on live objects; `info` is a live local.
        .and_then(|d| unsafe { d.GetAdapter() })
        .and_then(|a| a.cast())
        .unwrap();
    // SAFETY: as above.
    unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.unwrap();
    info.CurrentUsage as f64 / 1_048_576.0
}
