//! Filming the demo: Desktop Duplication of the primary monitor on a thread of its own, at
//! the display's rate. Between takes it keeps only the latest frame, on the graphics card;
//! during a take ([`Filmer::begin`]) every new frame's crop goes to an H.264 MP4 through
//! Facet's own encoder (`snip_media::VideoWriter`, 60 frames a second at most), and
//! [`Filmer::still`] writes a crop of the latest frame as a PNG.
//!
//! Desktop Duplication hands over the pointer apart from the picture: a take draws it in
//! ([`draw_pointer`]), in the shape Windows shows, so the clicks are seen; stills are left
//! without it.
//!
//! The caller films only while the demo backdrop covers every monitor, and throws a take
//! away ([`Filmer::discard`]) when it stops covering them.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use snip_geometry::{Rect, Size};
use snip_media::{GraphicsDevice, SourceFrame, VideoWriter};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAP_READ_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::core::Interface;

use crate::sys::Qpc;

/// The takes' frame rate.
pub const TAKE_FPS: u8 = 60;

enum Cmd {
    Begin(Rect, PathBuf, Sender<Result<(), String>>),
    End(Sender<Result<TakeReport, String>>),
    Still(Rect, PathBuf, Sender<Result<(), String>>),
    Quit,
}

/// What a finished take recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TakeReport {
    /// New pictures written.
    pub frames: u64,
    /// Seconds from begin to end.
    pub seconds: f64,
}

/// The filming thread.
pub struct Filmer {
    tx: Sender<Cmd>,
    join: Option<JoinHandle<()>>,
    /// The primary monitor's size in pixels.
    pub size: (u32, u32),
}

impl Filmer {
    /// Starts duplicating the primary monitor; nothing is written until asked.
    pub fn start() -> Result<Filmer, String> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let join = std::thread::spawn(move || match Dup::new() {
            Ok(d) => {
                let _ = ready_tx.send(Ok(d.size));
                d.run(&rx);
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        });
        let size = ready_rx
            .recv()
            .map_err(|_| "the filming thread ended".to_owned())??;
        Ok(Filmer {
            tx,
            join: Some(join),
            size,
        })
    }

    fn ask<T>(&self, cmd: impl FnOnce(Sender<Result<T, String>>) -> Cmd) -> Result<T, String> {
        let (tx, rx) = channel();
        self.tx
            .send(cmd(tx))
            .map_err(|_| "the filming thread is gone")?;
        rx.recv()
            .map_err(|_| "the filming thread is gone".to_owned())?
    }

    /// Starts a take of `crop` (primary-monitor pixels, its top-left 0,0; even sides) into
    /// the MP4 `mp4`.
    pub fn begin(&self, crop: Rect, mp4: &Path) -> Result<(), String> {
        self.ask(|tx| Cmd::Begin(crop, mp4.to_path_buf(), tx))
    }

    /// Ends the take: its MP4 is finished and made plain (seekable everywhere).
    pub fn end(&self) -> Result<TakeReport, String> {
        self.ask(Cmd::End)
    }

    /// Ends the take and deletes its MP4.
    pub fn discard(&self, mp4: &Path) {
        let _ = self.end();
        let _ = std::fs::remove_file(mp4);
    }

    /// Writes the part `crop` (primary-monitor pixels) of the latest frame to the PNG `png`.
    pub fn still(&self, crop: Rect, png: &Path) -> Result<(), String> {
        self.ask(|tx| Cmd::Still(crop, png.to_path_buf(), tx))
    }
}

impl Drop for Filmer {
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

/// A take being written.
struct Take {
    writer: VideoWriter,
    crop: Rect,
    texture: ID3D11Texture2D,
    path: PathBuf,
    start: i64,
    frames: u64,
    /// The latest frame's time went in: the end repeats the picture up to the end's time.
    last_time: i64,
    /// How far the take's silent sound track has been written. The MP4 writer interleaves
    /// its two tracks: with no sound at all it holds every video frame waiting for some,
    /// the encoder's pool of frames runs dry after a couple of seconds, and the rest of the
    /// take is dropped.
    audio_time: i64,
}

struct Dup {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    graphics: GraphicsDevice,
    output: IDXGIOutput1,
    dup: IDXGIOutputDuplication,
    size: (u32, u32),
    /// A copy of the latest frame, whole.
    latest: Option<ID3D11Texture2D>,
    /// The pointer as Windows last reported it.
    pointer: Pointer,
    /// Where the pointer's part of a take is drawn on (CPU read and write).
    pointer_staging: Option<ID3D11Texture2D>,
    clock: Qpc,
}

/// The pointer's shape, as Desktop Duplication gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PointerShape {
    /// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE`: 1 monochrome, 2 colour, 4 masked colour.
    pub kind: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels (a monochrome shape's AND and XOR masks: twice its height).
    pub height: u32,
    /// Bytes per row.
    pub pitch: u32,
    /// The shape's bytes.
    pub data: Vec<u8>,
}

impl PointerShape {
    /// The size it covers on the screen.
    pub fn size(&self) -> (u32, u32) {
        if self.kind == MONOCHROME {
            (self.width, self.height / 2)
        } else {
            (self.width, self.height)
        }
    }
}

const MONOCHROME: u32 = 1;
const COLOR: u32 = 2;
const MASKED_COLOR: u32 = 4;

/// The pointer: where its shape's top-left is (monitor pixels), whether it shows, its
/// shape.
#[derive(Debug, Clone, Default)]
struct Pointer {
    x: i32,
    y: i32,
    visible: bool,
    shape: Option<PointerShape>,
}

/// Draws `shape` with its top-left at `x`, `y` onto `dst`: BGRA rows `pitch` bytes apart,
/// `w` by `h` pixels. Colour shapes blend by their alpha; masked colour ones replace
/// (alpha 0) or invert with their colour (alpha 255); monochrome ones apply the AND mask,
/// then the XOR mask, as Windows draws pointers.
pub fn draw_pointer(
    dst: &mut [u8],
    pitch: usize,
    w: i32,
    h: i32,
    shape: &PointerShape,
    x: i32,
    y: i32,
) {
    let (sw, sh) = shape.size();
    let sp = shape.pitch as usize;
    for row in 0..sh as i32 {
        let dy = y + row;
        if dy < 0 || dy >= h {
            continue;
        }
        for col in 0..sw as i32 {
            let dx = x + col;
            if dx < 0 || dx >= w {
                continue;
            }
            let d = dy as usize * pitch + dx as usize * 4;
            let Some(px) = dst.get_mut(d..d + 4) else {
                continue;
            };
            match shape.kind {
                MONOCHROME => {
                    let bit = |r: usize| {
                        let byte = shape
                            .data
                            .get(r * sp + col as usize / 8)
                            .copied()
                            .unwrap_or(0);
                        byte & (0x80 >> (col % 8)) != 0
                    };
                    let and = bit(row as usize);
                    let xor = bit(row as usize + sh as usize);
                    for c in &mut px[..3] {
                        let v = if and { *c } else { 0 };
                        *c = if xor { v ^ 0xff } else { v };
                    }
                }
                COLOR | MASKED_COLOR => {
                    let s = row as usize * sp + col as usize * 4;
                    let Some(&[b, g, r, a]) =
                        shape.data.get(s..s + 4).and_then(|v| v.first_chunk::<4>())
                    else {
                        continue;
                    };
                    if shape.kind == MASKED_COLOR {
                        if a == 0 {
                            px[..3].copy_from_slice(&[b, g, r]);
                        } else {
                            px[0] ^= b;
                            px[1] ^= g;
                            px[2] ^= r;
                        }
                    } else {
                        let k = u32::from(a);
                        for (c, v) in px[..3].iter_mut().zip([b, g, r]) {
                            *c = ((u32::from(v) * k + u32::from(*c) * (255 - k) + 127) / 255) as u8;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn texture(
    device: &ID3D11Device,
    size: Size,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: `desc` is complete; the out pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.map_err(err("CreateTexture2D"))?;
    t.ok_or_else(|| "CreateTexture2D gave no texture".to_owned())
}

/// Whether `crop` lies inside a monitor of `size`, with even, non-zero sides.
pub fn crop_fits(crop: Rect, size: (u32, u32)) -> bool {
    crop.left >= 0
        && crop.top >= 0
        && crop.right > crop.left
        && crop.bottom > crop.top
        && crop.right as u32 <= size.0
        && crop.bottom as u32 <= size.1
        && (crop.right - crop.left) % 2 == 0
        && (crop.bottom - crop.top) % 2 == 0
}

/// How many 48 kHz sound frames cover `from` to `to` (100-nanosecond times), whole ones.
fn silence_frames(from: i64, to: i64) -> i64 {
    (to - from).max(0) * i64::from(snip_media::AUDIO_RATE) / 10_000_000
}

/// A 100-nanosecond media time from a QueryPerformanceCounter difference.
fn ticks(clock: &Qpc, from: i64, to: i64) -> i64 {
    (clock.ms(from, to) * 10_000.0).round() as i64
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
        // SAFETY: the out pointers are live locals; the adapter is valid. Video support,
        // so Facet's encoder can convert the frames on this device.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(err("D3D11CreateDevice"))?;
        let device: ID3D11Device = device.ok_or("D3D11CreateDevice gave no device")?;
        let context = context.ok_or("D3D11CreateDevice gave no context")?;
        let graphics = GraphicsDevice::on(&device).map_err(|e| format!("graphics device: {e}"))?;
        // SAFETY: the device belongs to the output's adapter.
        let dup = unsafe { output.DuplicateOutput(&device) }.map_err(err("DuplicateOutput"))?;
        Ok(Dup {
            device,
            context,
            graphics,
            output,
            dup,
            size,
            latest: None,
            pointer: Pointer::default(),
            pointer_staging: None,
            clock: Qpc::new(),
        })
    }

    fn run(mut self, rx: &Receiver<Cmd>) {
        let mut take: Option<Take> = None;
        loop {
            loop {
                let cmd = match rx.try_recv() {
                    Ok(c) => c,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                };
                match cmd {
                    Cmd::Quit => return,
                    Cmd::Begin(crop, path, reply) => {
                        let r = self.begin(crop, path);
                        let _ = reply.send(r.as_ref().map(|_| ()).map_err(Clone::clone));
                        take = r.ok();
                    }
                    Cmd::End(reply) => {
                        let r = match take.take() {
                            Some(t) => self.end(t),
                            None => Err("no take is being filmed".to_owned()),
                        };
                        let _ = reply.send(r);
                    }
                    Cmd::Still(crop, path, reply) => {
                        let _ = reply.send(self.still(crop, &path));
                    }
                }
            }
            match self.next_frame() {
                Ok(Some(qpc)) => {
                    if let Some(t) = take.as_mut()
                        && let Err(e) = self.write(t, qpc)
                    {
                        eprintln!("demo: a frame was not written: {e}");
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("demo: Desktop Duplication: {e}");
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    /// Waits up to 8 ms for a new picture; keeps a copy of it, returns its present time.
    fn next_frame(&mut self) -> Result<Option<i64>, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are live locals.
        match unsafe { self.dup.AcquireNextFrame(8, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                // SAFETY: the device belongs to the output's adapter.
                self.dup = unsafe { self.output.DuplicateOutput(&self.device) }
                    .map_err(err("DuplicateOutput again"))?;
                return Ok(None);
            }
            Err(e) => return Err(format!("AcquireNextFrame: {e}")),
        }
        if info.LastMouseUpdateTime != 0 {
            self.pointer.x = info.PointerPosition.Position.x;
            self.pointer.y = info.PointerPosition.Position.y;
            self.pointer.visible = info.PointerPosition.Visible.as_bool();
        }
        if info.PointerShapeBufferSize > 0 {
            let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
            let (mut needed, mut shape) = (0u32, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            // SAFETY: `data` holds the size passed; the other out pointers are live locals.
            let got = unsafe {
                self.dup.GetFramePointerShape(
                    data.len() as u32,
                    data.as_mut_ptr().cast(),
                    &mut needed,
                    &mut shape,
                )
            };
            if got.is_ok() {
                self.pointer.shape = Some(PointerShape {
                    kind: shape.Type,
                    width: shape.Width,
                    height: shape.Height,
                    pitch: shape.Pitch,
                    data,
                });
            }
        }
        let moved = (info.LastMouseUpdateTime != 0).then_some(info.LastMouseUpdateTime);
        let copied = (|| {
            if info.LastPresentTime == 0 {
                // Only the pointer moved: a take shows that too.
                return Ok(moved.filter(|_| self.latest.is_some()));
            }
            let frame: ID3D11Texture2D = resource
                .ok_or("no desktop picture")?
                .cast()
                .map_err(err("desktop picture"))?;
            if self.latest.is_none() {
                let size = Size {
                    w: self.size.0,
                    h: self.size.1,
                };
                self.latest = Some(texture(&self.device, size, D3D11_USAGE_DEFAULT, 0, 0)?);
            }
            if let Some(latest) = &self.latest {
                // SAFETY: both textures are on this device, the same size and format.
                unsafe { self.context.CopyResource(latest, &frame) };
            }
            Ok::<_, String>(Some(info.LastPresentTime))
        })();
        // SAFETY: a frame was acquired above.
        let _ = unsafe { self.dup.ReleaseFrame() };
        copied
    }

    fn begin(&mut self, crop: Rect, path: PathBuf) -> Result<Take, String> {
        if !crop_fits(crop, self.size) {
            return Err(format!("the crop {crop:?} does not fit {:?}", self.size));
        }
        let size = Size {
            w: (crop.right - crop.left) as u32,
            h: (crop.bottom - crop.top) as u32,
        };
        let writer = VideoWriter::create(&path, size, TAKE_FPS, &self.graphics)
            .map_err(|e| format!("the take's encoder: {e}"))?;
        let texture = texture(
            &self.device,
            size,
            D3D11_USAGE_DEFAULT,
            (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            0,
        )?;
        let start = self.clock.now();
        let mut t = Take {
            writer,
            crop,
            texture,
            path,
            start,
            frames: 0,
            last_time: -1,
            audio_time: 0,
        };
        // The picture as it is now opens the take, still or not.
        if self.latest.is_some() {
            self.write(&mut t, start)?;
        }
        Ok(t)
    }

    fn copy_crop(&self, t: &Take) {
        let Some(latest) = &self.latest else { return };
        let area = D3D11_BOX {
            left: t.crop.left as u32,
            top: t.crop.top as u32,
            front: 0,
            right: t.crop.right as u32,
            bottom: t.crop.bottom as u32,
            back: 1,
        };
        // SAFETY: both textures are on this device; the box lies inside the frame
        // (`crop_fits`) and is the take texture's size.
        unsafe {
            self.context
                .CopySubresourceRegion(&t.texture, 0, 0, 0, 0, latest, 0, Some(&area));
        }
    }

    /// Draws the pointer into the take's texture: the part it covers is read back, drawn on
    /// and written again.
    fn pointer_into(&mut self, t: &Take) -> Result<(), String> {
        let Some(shape) = self.pointer.shape.as_ref().filter(|_| self.pointer.visible) else {
            return Ok(());
        };
        let (sw, sh) = shape.size();
        let (cw, ch) = (t.crop.right - t.crop.left, t.crop.bottom - t.crop.top);
        let (x, y) = (self.pointer.x - t.crop.left, self.pointer.y - t.crop.top);
        let (left, top) = (x.max(0), y.max(0));
        let (right, bottom) = ((x + sw as i32).min(cw), (y + sh as i32).min(ch));
        if left >= right || top >= bottom {
            return Ok(());
        }
        const SIDE: u32 = 256;
        if self.pointer_staging.is_none() {
            self.pointer_staging = Some(texture(
                &self.device,
                Size { w: SIDE, h: SIDE },
                D3D11_USAGE_STAGING,
                0,
                (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32,
            )?);
        }
        let Some(staging) = &self.pointer_staging else {
            return Ok(());
        };
        let (w, h) = (
            (right - left).min(SIDE as i32),
            (bottom - top).min(SIDE as i32),
        );
        let area = D3D11_BOX {
            left: left as u32,
            top: top as u32,
            front: 0,
            right: (left + w) as u32,
            bottom: (top + h) as u32,
            back: 1,
        };
        let back = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w as u32,
            bottom: h as u32,
            back: 1,
        };
        // SAFETY: both textures are on this device; the boxes lie inside both; the mapping
        // is written within its pitch and the rows copied, then unmapped.
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &t.texture, 0, Some(&area));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut m))
                .map_err(err("Map"))?;
            let pitch = m.RowPitch as usize;
            let bytes = std::slice::from_raw_parts_mut(m.pData.cast::<u8>(), pitch * h as usize);
            draw_pointer(bytes, pitch, w, h, shape, x - left, y - top);
            self.context.Unmap(staging, 0);
            self.context.CopySubresourceRegion(
                &t.texture,
                0,
                left as u32,
                top as u32,
                0,
                staging,
                0,
                Some(&back),
            );
        }
        Ok(())
    }

    fn write(&mut self, t: &mut Take, qpc: i64) -> Result<(), String> {
        let time = ticks(&self.clock, t.start, qpc.max(t.start));
        if time <= t.last_time {
            return Ok(());
        }
        self.copy_crop(t);
        if let Err(e) = self.pointer_into(t) {
            eprintln!("demo: the pointer was not drawn: {e}");
        }
        let frame = SourceFrame {
            texture: t.texture.clone(),
            capture_time: time,
            content_size: Size {
                w: (t.crop.right - t.crop.left) as u32,
                h: (t.crop.bottom - t.crop.top) as u32,
            },
        };
        t.writer
            .write_frame(&frame, time)
            .map_err(|e| format!("write_frame: {e}"))?;
        t.frames += 1;
        t.last_time = time;
        // Silence up to this frame's time, so the writer can hand the frame on.
        let samples = silence_frames(t.audio_time, time);
        if samples > 0 {
            let silence = vec![0.0f32; samples as usize * snip_media::AUDIO_CHANNELS as usize];
            t.writer
                .write_audio(&silence, t.audio_time)
                .map_err(|e| format!("write_audio: {e}"))?;
            t.audio_time += samples * 10_000_000 / i64::from(snip_media::AUDIO_RATE);
        }
        Ok(())
    }

    fn end(&mut self, mut t: Take) -> Result<TakeReport, String> {
        let now = self.clock.now();
        // The last picture lasts to the end, though nothing changed since.
        self.write(&mut t, now)?;
        let seconds = self.clock.ms(t.start, now) / 1000.0;
        let frames = t.frames;
        let path = t.path.clone();
        t.writer
            .finish()
            .map_err(|e| format!("finishing the take: {e}"))?;
        snip_media::remux_to_plain(&path, std::time::Duration::from_secs(60))
            .map_err(|e| format!("making the take plain: {e}"))?;
        Ok(TakeReport { frames, seconds })
    }

    fn still(&self, crop: Rect, png: &Path) -> Result<(), String> {
        let latest = self.latest.as_ref().ok_or("no frame yet")?;
        let even = Rect {
            right: crop.left + ((crop.right - crop.left) & !1),
            bottom: crop.top + ((crop.bottom - crop.top) & !1),
            ..crop
        };
        if !crop_fits(even, self.size) {
            return Err(format!("the still {crop:?} does not fit {:?}", self.size));
        }
        // An odd side keeps its last pixel too.
        let crop = Rect {
            right: crop.right.min(self.size.0 as i32),
            bottom: crop.bottom.min(self.size.1 as i32),
            ..crop
        };
        let size = Size {
            w: (crop.right - crop.left) as u32,
            h: (crop.bottom - crop.top) as u32,
        };
        let staging = texture(
            &self.device,
            size,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        let area = D3D11_BOX {
            left: crop.left as u32,
            top: crop.top as u32,
            front: 0,
            right: crop.right as u32,
            bottom: crop.bottom as u32,
            back: 1,
        };
        let mut rgba = Vec::with_capacity(size.w as usize * size.h as usize * 4);
        // SAFETY: both textures are on this device; the box lies inside the frame; the
        // mapping is read row by row within its pitch, then unmapped.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, latest, 0, Some(&area));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(err("Map"))?;
            for y in 0..size.h as usize {
                let row = std::slice::from_raw_parts(
                    m.pData.cast::<u8>().add(y * m.RowPitch as usize),
                    size.w as usize * 4,
                );
                for p in row.as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[p[2], p[1], p[0], 255]);
                }
            }
            self.context.Unmap(&staging, 0);
        }
        write_png(png, size, &rgba)
    }
}

/// Writes `rgba` (`size`, row by row) as a PNG.
pub fn write_png(path: &Path, size: Size, rgba: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(file), size.w, size.h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_drawn_as_windows_draws_it() {
        let grey = |w: usize, h: usize| vec![100u8; w * h * 4];
        // Colour: blended by its alpha, clipped at the edges.
        let colour = PointerShape {
            kind: COLOR,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![0, 0, 255, 255, 200, 200, 200, 0],
        };
        let mut dst = grey(3, 2);
        draw_pointer(&mut dst, 12, 3, 2, &colour, 2, 1);
        assert_eq!(&dst[20..24], &[0, 0, 255, 100]);
        assert_eq!(&dst[16..20], &[100, 100, 100, 100]);
        // Masked colour: alpha 0 replaces, 255 inverts with the colour.
        let masked = PointerShape {
            kind: MASKED_COLOR,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![1, 2, 3, 0, 0xff, 0xff, 0xff, 0xff],
        };
        let mut dst = grey(2, 1);
        draw_pointer(&mut dst, 8, 2, 1, &masked, 0, 0);
        assert_eq!(&dst[..3], &[1, 2, 3]);
        assert_eq!(&dst[4..7], &[155, 155, 155]);
        // Monochrome, 8 wide and 1 high: AND then XOR. Pixel 0: AND 0, XOR 0 (black);
        // pixel 1: AND 1, XOR 0 (kept); pixel 2: AND 0, XOR 1 (white); pixel 3: AND 1,
        // XOR 1 (inverted).
        let mono = PointerShape {
            kind: MONOCHROME,
            width: 8,
            height: 2,
            pitch: 1,
            data: vec![0b0101_1111, 0b0011_0000],
        };
        let mut dst = grey(4, 1);
        draw_pointer(&mut dst, 16, 4, 1, &mono, 0, 0);
        assert_eq!(&dst[..3], &[0, 0, 0]);
        assert_eq!(&dst[4..7], &[100, 100, 100]);
        assert_eq!(&dst[8..11], &[255, 255, 255]);
        assert_eq!(&dst[12..15], &[155, 155, 155]);
        assert_eq!(mono.size(), (8, 1));
    }

    #[test]
    fn silence_covers_the_take_without_running_ahead() {
        // One second is 48 000 sound frames; less than one frame's worth is none.
        assert_eq!(silence_frames(0, 10_000_000), 48_000);
        assert_eq!(silence_frames(0, 100), 0);
        assert_eq!(silence_frames(5, 0), 0);
    }

    #[test]
    fn a_crop_must_lie_on_the_monitor_with_even_sides() {
        let r = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        assert!(crop_fits(r(0, 0, 3840, 2160), (3840, 2160)));
        assert!(crop_fits(r(10, 20, 810, 620), (3840, 2160)));
        assert!(!crop_fits(r(10, 20, 811, 620), (3840, 2160)));
        assert!(!crop_fits(r(-2, 0, 100, 100), (3840, 2160)));
        assert!(!crop_fits(r(3800, 0, 3842, 100), (3840, 2160)));
        assert!(!crop_fits(r(10, 10, 10, 20), (3840, 2160)));
    }
}
