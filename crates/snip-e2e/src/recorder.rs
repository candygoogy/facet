//! Desktop Duplication of the primary monitor on its own thread, for `cargo xtask smooth`.
//!
//! While a [`Job`] runs, every frame Windows composes is taken: its present time, how many
//! presents it merged, a hash of each requested strip (to tell which frames changed) and,
//! for the one probe strip (and the rows read beside it), the runs of the selection found in
//! it ([`crate::smooth`]); for each line of the split check, where the outline and the dim's
//! edge lie on it ([`crate::split`]); for each strip asked, its mean.
//! No pixels are kept: the strips are read into memory, reduced to those numbers and
//! dropped. Between jobs no frame is taken at all.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::core::Interface;

use crate::smooth::{EdgeSpec, strip_runs};
use crate::split::{EdgeRead, read_line};
use crate::sys::Qpc;

/// A strip of the primary monitor, in its pixels (the primary's top-left is 0,0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strip {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

impl Strip {
    /// A row `w` pixels long from `x`, `y`.
    pub fn row(x: u32, y: u32, w: u32) -> Strip {
        Strip { x, y, w, h: 1 }
    }

    fn len(&self) -> usize {
        self.w as usize * self.h as usize
    }
}

/// The strip whose selection runs are found in every frame.
#[derive(Debug, Clone)]
pub struct Probe {
    /// Which of the job's strips.
    pub strip: usize,
    /// The pattern's pixels for that strip, BGRA, row by row.
    pub expected: Vec<[u8; 4]>,
    /// What the runs are.
    pub spec: EdgeSpec,
    /// Rows whose runs are found too, to confirm the probe's edge
    /// ([`crate::smooth::confirmed`]): which of the job's strips, and the pattern's pixels.
    pub beside: Vec<(usize, Vec<[u8; 4]>)>,
}

/// A strip whose edges of the hole are read in every frame ([`crate::split::read_line`]).
#[derive(Debug, Clone)]
pub struct Line {
    /// Which of the job's strips.
    pub strip: usize,
    /// The pattern's pixels for that strip, BGRA, in order.
    pub expected: Vec<[u8; 4]>,
    /// The BGRA channel the pattern is bright on along it.
    pub channel: usize,
    /// A pixel of it known to lie inside the hole, if any.
    pub inside: Option<usize>,
}

/// What to record.
#[derive(Debug, Clone, Default)]
pub struct Job {
    /// The strips to hash in every frame.
    pub strips: Vec<Strip>,
    /// The strip to find runs in.
    pub probe: Option<Probe>,
    /// The strips to read the hole's edges on.
    pub lines: Vec<Line>,
    /// The strips whose mean is taken (which of the job's strips).
    pub means: Vec<usize>,
}

/// One frame as recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// Its present time (QueryPerformanceCounter).
    pub qpc: i64,
    /// How many presents it merged (more than 1: frames went by unseen).
    pub accumulated: u32,
    /// A hash of each strip.
    pub hashes: Vec<u64>,
    /// The probe strip's runs (`[start, end)`, offsets into the strip).
    pub runs: Vec<(u32, u32)>,
    /// The runs of each of the probe's rows beside it, in its order.
    pub beside: Vec<Vec<(u32, u32)>>,
    /// Each line's edges ([`Job::lines`], in its order).
    pub edges: Vec<[EdgeRead; 2]>,
    /// Each mean strip's mean of its pixels' blue, green and red ([`Job::means`], in its
    /// order).
    pub means: Vec<f64>,
    /// How long the recorder took over this frame, in microseconds.
    pub busy_us: u32,
}

/// What a job recorded.
#[derive(Debug, Clone, Default)]
pub struct Recording {
    /// Every frame with a new picture, in order.
    pub frames: Vec<Frame>,
    /// Times Windows took the duplication away.
    pub lost: u32,
}

enum Cmd {
    Begin(Job, Sender<Result<(), String>>),
    End(Sender<Result<Recording, String>>),
    Quit,
}

/// The recorder thread.
pub struct Recorder {
    tx: Sender<Cmd>,
    join: Option<JoinHandle<()>>,
    /// The primary monitor's size in pixels.
    pub size: (u32, u32),
}

impl Recorder {
    /// Starts the thread and duplicates the primary monitor. No frame is taken until
    /// [`Recorder::begin`].
    pub fn start() -> Result<Recorder, String> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let join = std::thread::spawn(move || {
            // SAFETY: plain call on this thread's pseudo handle.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            match Dup::new() {
                Ok(d) => {
                    let _ = ready_tx.send(Ok(d.size));
                    d.run(&rx);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        });
        let size = ready_rx
            .recv()
            .map_err(|_| "the recorder thread ended".to_owned())??;
        Ok(Recorder {
            tx,
            join: Some(join),
            size,
        })
    }

    /// Starts recording `job`, once the frames waiting are dropped.
    pub fn begin(&self, job: Job) -> Result<(), String> {
        let (tx, rx) = channel();
        self.tx
            .send(Cmd::Begin(job, tx))
            .map_err(|_| "the recorder is gone")?;
        rx.recv().map_err(|_| "the recorder is gone".to_owned())?
    }

    /// Stops recording and returns what was recorded.
    pub fn end(&self) -> Result<Recording, String> {
        let (tx, rx) = channel();
        self.tx
            .send(Cmd::End(tx))
            .map_err(|_| "the recorder is gone")?;
        rx.recv().map_err(|_| "the recorder is gone".to_owned())?
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn err(what: &'static str) -> impl FnOnce(windows::core::Error) -> String {
    move |e| format!("{what}: {e}")
}

/// The FNV-1a hash of `bytes`.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

struct Dup {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dup: IDXGIOutputDuplication,
    size: (u32, u32),
    clock: Qpc,
}

/// A job being recorded.
struct Active {
    job: Job,
    staging: ID3D11Texture2D,
    rec: Recording,
    /// The first error; the job then records nothing more.
    failed: Option<String>,
    format_checked: bool,
}

impl Dup {
    fn new() -> Result<Dup, String> {
        // SAFETY: plain factory creation.
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1() }.map_err(err("CreateDXGIFactory1"))?;
        let (adapter, output) = crate::dda::find_primary(&factory)?;
        // SAFETY: plain getter.
        let desc = unsafe { output.GetDesc() }.map_err(err("output description"))?;
        let r = desc.DesktopCoordinates;
        let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        let (mut device, mut context) = (None, None);
        // SAFETY: the out pointers are live locals; the adapter is valid.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(err("D3D11CreateDevice"))?;
        let device = device.ok_or("D3D11CreateDevice gave no device")?;
        let context = context.ok_or("D3D11CreateDevice gave no context")?;
        // SAFETY: the device belongs to the output's adapter.
        let dup = unsafe { output.DuplicateOutput(&device) }.map_err(err("DuplicateOutput"))?;
        Ok(Dup {
            device,
            context,
            output,
            dup,
            size,
            clock: Qpc::new(),
        })
    }

    fn run(mut self, rx: &Receiver<Cmd>) {
        let mut active: Option<Active> = None;
        loop {
            let cmd = if active.is_some() {
                match rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            match cmd {
                Some(Cmd::Quit) => return,
                Some(Cmd::Begin(job, reply)) => {
                    let started = self.prepare(job);
                    let _ = reply.send(started.as_ref().map(|_| ()).map_err(Clone::clone));
                    active = started.ok();
                }
                Some(Cmd::End(reply)) => {
                    let r = match active.take() {
                        Some(a) => match a.failed {
                            Some(e) => Err(e),
                            None => Ok(a.rec),
                        },
                        None => Err("nothing is being recorded".to_owned()),
                    };
                    let _ = reply.send(r);
                }
                None => {}
            }
            if let Some(a) = active.as_mut()
                && a.failed.is_none()
                && let Err(e) = self.step(a)
            {
                a.failed = Some(e);
            }
        }
    }

    /// Checks the job, makes its staging texture and drops the frames waiting.
    fn prepare(&mut self, job: Job) -> Result<Active, String> {
        for s in &job.strips {
            if s.w == 0 || s.h == 0 || s.x + s.w > self.size.0 || s.y + s.h > self.size.1 {
                return Err(format!(
                    "strip {s:?} is outside the monitor {:?}",
                    self.size
                ));
            }
        }
        if let Some(p) = &job.probe {
            let s = job
                .strips
                .get(p.strip)
                .ok_or("the probe strip is missing")?;
            if p.expected.len() != s.len() {
                return Err("the probe's pattern does not match its strip".to_owned());
            }
            for (i, expected) in &p.beside {
                let b = job
                    .strips
                    .get(*i)
                    .ok_or("a strip beside the probe is missing")?;
                if expected.len() != b.len() {
                    return Err("a pattern beside the probe does not match its strip".to_owned());
                }
            }
        }
        for l in &job.lines {
            let s = job.strips.get(l.strip).ok_or("a line's strip is missing")?;
            if l.expected.len() != s.len() {
                return Err("a line's pattern does not match its strip".to_owned());
            }
        }
        if job.means.iter().any(|&i| i >= job.strips.len()) {
            return Err("a mean's strip is missing".to_owned());
        }
        let w = job.strips.iter().map(|s| s.w).max().unwrap_or(1).max(1);
        let h = job.strips.iter().map(|s| s.h).sum::<u32>().max(1);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        // SAFETY: `desc` is complete; the out pointer is a live local.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }
            .map_err(err("CreateTexture2D"))?;
        let staging = staging.ok_or("CreateTexture2D gave no texture")?;
        let mut lost = 0;
        for _ in 0..200 {
            match self.acquire(0, &mut lost)? {
                Some(_) => self.release(),
                None => break,
            }
        }
        Ok(Active {
            job,
            staging,
            rec: Recording {
                frames: Vec::new(),
                lost,
            },
            failed: None,
            format_checked: false,
        })
    }

    /// Waits up to `timeout` ms for a frame. `Some` holds the frame (release it), with its
    /// present time and merged count when it has a new picture.
    #[allow(
        clippy::type_complexity,
        reason = "one private helper; a named type would only hide the pair"
    )]
    fn acquire(
        &mut self,
        timeout: u32,
        lost: &mut u32,
    ) -> Result<Option<(Option<(i64, u32)>, Option<IDXGIResource>)>, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are live locals.
        match unsafe { self.dup.AcquireNextFrame(timeout, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                *lost += 1;
                std::thread::sleep(Duration::from_millis(20));
                // SAFETY: the device belongs to the output's adapter.
                self.dup = unsafe { self.output.DuplicateOutput(&self.device) }
                    .map_err(err("DuplicateOutput again"))?;
                return Ok(None);
            }
            Err(e) => return Err(format!("AcquireNextFrame: {e}")),
        }
        // A frame with only a pointer change has no present time: no new picture.
        let picture =
            (info.LastPresentTime != 0).then_some((info.LastPresentTime, info.AccumulatedFrames));
        Ok(Some((picture, resource)))
    }

    fn release(&mut self) {
        // SAFETY: called only while a frame is held.
        let _ = unsafe { self.dup.ReleaseFrame() };
    }

    /// Takes one frame, if one comes within 2 ms.
    fn step(&mut self, a: &mut Active) -> Result<(), String> {
        let Some((picture, resource)) = self.acquire(2, &mut a.rec.lost)? else {
            return Ok(());
        };
        let began = self.clock.now();
        let result = match (picture, resource) {
            (Some((qpc, accumulated)), Some(resource)) => self
                .read(a, &resource)
                .map(|read| Some((qpc, accumulated, read))),
            _ => Ok(None),
        };
        self.release();
        if let Some((qpc, accumulated, read)) = result? {
            let busy = self.clock.ms(began, self.clock.now());
            a.rec.frames.push(Frame {
                qpc,
                accumulated,
                hashes: read.hashes,
                runs: read.runs,
                beside: read.beside,
                edges: read.edges,
                means: read.means,
                busy_us: (busy * 1000.0) as u32,
            });
        }
        Ok(())
    }

    /// Hashes the job's strips of the frame and finds the probe's runs.
    fn read(&self, a: &mut Active, resource: &IDXGIResource) -> Result<Read, String> {
        let texture: ID3D11Texture2D = resource.cast().map_err(err("desktop picture"))?;
        if !a.format_checked {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: `d` is a live local.
            unsafe { texture.GetDesc(&mut d) };
            if d.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(format!(
                    "the desktop is {:?}, not 8-bit BGRA (is HDR on?)",
                    d.Format
                ));
            }
            a.format_checked = true;
        }
        let mut y = 0u32;
        for s in &a.job.strips {
            let area = D3D11_BOX {
                left: s.x,
                top: s.y,
                front: 0,
                right: s.x + s.w,
                bottom: s.y + s.h,
                back: 1,
            };
            // SAFETY: both textures are on this device; the box lies inside the monitor
            // (checked in `prepare`) and fits the staging texture, which stacks the strips.
            unsafe {
                self.context.CopySubresourceRegion(
                    &a.staging,
                    0,
                    0,
                    y,
                    0,
                    &texture,
                    0,
                    Some(&area),
                );
            }
            y += s.h;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut hashes = Vec::with_capacity(a.job.strips.len());
        let mut runs = Vec::new();
        let beside_n = a.job.probe.as_ref().map_or(0, |p| p.beside.len());
        let mut beside = vec![Vec::new(); beside_n];
        let mut edges = vec![[EdgeRead::default(); 2]; a.job.lines.len()];
        let mut means = vec![0.0; a.job.means.len()];
        // SAFETY: the staging texture has CPU read access and is read only while mapped;
        // each row read lies inside it (its width is the widest strip, its height their sum).
        unsafe {
            self.context
                .Map(&a.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("Map"))?;
            let mut row0 = 0usize;
            for (i, s) in a.job.strips.iter().enumerate() {
                let mut bytes = Vec::with_capacity(s.len() * 4);
                for r in 0..s.h as usize {
                    let p = mapped
                        .pData
                        .cast::<u8>()
                        .add((row0 + r) * mapped.RowPitch as usize);
                    bytes.extend_from_slice(std::slice::from_raw_parts(p, s.w as usize * 4));
                }
                row0 += s.h as usize;
                hashes.push(fnv1a(&bytes));
                let px = || bytes.as_chunks::<4>().0;
                for (k, l) in a.job.lines.iter().enumerate() {
                    if l.strip == i {
                        edges[k] = read_line(px(), &l.expected, l.channel, l.inside);
                    }
                }
                for (k, &m) in a.job.means.iter().enumerate() {
                    if m == i {
                        let sum: u64 = px()
                            .iter()
                            .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
                            .sum();
                        means[k] = sum as f64 / (3.0 * s.len().max(1) as f64);
                    }
                }
                if let Some(p) = &a.job.probe {
                    let px = || bytes.as_chunks::<4>().0;
                    if p.strip == i {
                        runs = strip_runs(px(), &p.expected, &p.spec);
                    }
                    for (k, (strip, expected)) in p.beside.iter().enumerate() {
                        if *strip == i {
                            beside[k] = strip_runs(px(), expected, &p.spec);
                        }
                    }
                }
            }
            self.context.Unmap(&a.staging, 0);
        }
        Ok(Read {
            hashes,
            runs,
            beside,
            edges,
            means,
        })
    }
}

/// What [`Dup::read`] found in one frame.
struct Read {
    hashes: Vec<u64>,
    runs: Vec<(u32, u32)>,
    beside: Vec<Vec<(u32, u32)>>,
    edges: Vec<[EdgeRead; 2]>,
    means: Vec<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_tell_strips_apart() {
        assert_ne!(fnv1a(&[1, 2, 3, 4]), fnv1a(&[1, 2, 3, 5]));
        assert_eq!(fnv1a(&[]), 0xcbf2_9ce4_8422_2325);
    }
}
