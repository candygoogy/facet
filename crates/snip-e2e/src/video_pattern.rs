//! `pattern.exe --video`: the animated window that video tests record.
//!
//! One flip-model window presents with sync interval 1 on every refresh and changes what it
//! draws, [`snip_media::marks`] (a frame counter, a stripe on the first frame(s) of each
//! second, a moving bar), every `--interval` refreshes (4 at 240 Hz for 60 frames a second;
//! the refresh rate is read, not assumed). It plays a short tone through WASAPI when a stripe
//! starts. It checks its own pacing ([`Pacing`]): one refresh per present, the content every
//! `--interval` presents, and refreshes of a steady length (the rate it measures, which a
//! variable-refresh display sets below the nominal one), judged only once the display has
//! settled (at least [`SETTLE_MIN`] in; printed, and logged as `settled <s>`); a slip is
//! printed at once (`UNEVEN PACING`) and makes it exit with code 3, as does a run that never
//! settles. A display whose statistics count presents but no refresh (a virtual one) gives no
//! clock to judge by: said once, logged as `no refresh clock`, and not a pass either.
//! `--log` writes the measured rate as
//! `refresh <Hz>` each time it is measured again and, per stripe, `stripe <frame>
//! <qpc>` (the time the stripe was on the screen, from the swap chain's statistics) and,
//! per tone, `tone <qpc>` (the time its first sample was played, from the audio clock), both
//! in QPC units of 100 ns, so a verifier can compare picture and sound with the recording.
//!
//! The first half of this file is pure (arguments, frame rules, tone samples, timing
//! sums) and is tested offscreen; the second half is the window, the swap chain and the audio
//! thread, which need the desktop and the sound device.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use snip_geometry::{Rect, Size};
use snip_media::marks::{self, MARKS_MIN, TONE_HZ, TONE_MS};
use snip_media::test_programs::NO_REFRESH_CLOCK;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_FRAME_STATISTICS, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_NONE,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISwapChain2,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClock, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW,
    SIZE_MINIMIZED, SW_SHOW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WINDOW_STYLE,
    WM_DESTROY, WM_KEYDOWN, WM_QUIT, WM_SIZE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOPMOST,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{Interface, w};

/// Sample rate of the tone.
pub const TONE_RATE: u32 = 48_000;
/// Volume of the tone (0..1).
pub const TONE_VOLUME: f32 = 0.25;
/// Unit of every logged time: 100 ns.
pub const UNITS_PER_SEC: i64 = 10_000_000;
/// Frames drawn without marks before frame 0, so the timing is known when frame 0 shows.
const WARM_UP_FRAMES: u32 = 12;
/// Largest sync interval DXGI accepts.
const MAX_INTERVAL: u32 = 4;
/// How far ahead of the speaker the audio thread fills the buffer, in frames (12 ms).
const AUDIO_FILL: u32 = 576;
/// Colour of the window outside the marks.
const BACKGROUND: [f32; 4] = [0.2, 0.2, 0.2, 1.0];

// ---------------------------------------------------------------- pure part

/// What the command line of `--video` asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoArgs {
    /// `--size WxH`: a normal window of this client size; none: covers the primary monitor.
    pub size: Option<(u32, u32)>,
    /// `--interval N`: refreshes per pattern frame (each present is one refresh); none: the
    /// refresh rate divided by 60.
    pub interval: Option<u32>,
    /// `--stripe-frames N`: how many frames the stripe stays (2 for 30 fps recordings).
    pub stripe_frames: u32,
    /// False with `--no-tone`.
    pub tone: bool,
    /// `--log <path>`.
    pub log: Option<PathBuf>,
    /// `--seconds N`: stop after N seconds of frames.
    pub seconds: Option<u32>,
    /// False with `--no-esc` (`crate::PATTERN_NO_ESC`), which the harness always passes: Esc
    /// must not close a pattern a recording may still be recording. True for a run by hand.
    pub esc_ends: bool,
}

/// Reads the flags of `--video` from `args` (the program's arguments after its name). Flags
/// of the static pattern (`--menu` and the like) are left alone.
pub fn parse_video_args(args: &[String]) -> Result<VideoArgs, String> {
    let mut out = VideoArgs {
        size: None,
        interval: None,
        stripe_frames: 1,
        tone: true,
        log: None,
        seconds: None,
        esc_ends: true,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--size" => {
                let v = value("--size")?;
                let (w, h) = v
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                    .filter(|&(w, h)| w >= MARKS_MIN.w && h >= MARKS_MIN.h)
                    .ok_or_else(|| {
                        format!(
                            "--size wants WxH, at least {}x{}, got {v}",
                            MARKS_MIN.w, MARKS_MIN.h
                        )
                    })?;
                out.size = Some((w, h));
            }
            "--interval" => {
                let v = value("--interval")?;
                let n = v
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_INTERVAL).contains(n))
                    .ok_or_else(|| format!("--interval wants 1 to {MAX_INTERVAL}, got {v}"))?;
                out.interval = Some(n);
            }
            "--stripe-frames" => {
                let v = value("--stripe-frames")?;
                out.stripe_frames = v
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("--stripe-frames wants a number from 1, got {v}"))?;
            }
            "--no-tone" => out.tone = false,
            crate::PATTERN_NO_ESC => out.esc_ends = false,
            "--log" => out.log = Some(PathBuf::from(value("--log")?)),
            "--seconds" => {
                let v = value("--seconds")?;
                out.seconds = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("--seconds wants a whole number, got {v}"))?,
                );
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The sync interval used without `--interval`: the refresh rate over 60, rounded, from 1 to
/// 4 (4 on a 240 Hz screen, so the counter advances once per frame of a 60 fps recording).
pub fn default_interval(refresh_hz: u32) -> u32 {
    ((refresh_hz + 30) / 60).clamp(1, MAX_INTERVAL)
}

/// Frames presented per second at `refresh_hz` with `interval`.
pub fn frames_per_second(refresh_hz: u32, interval: u32) -> u32 {
    let interval = interval.max(1);
    ((refresh_hz + interval / 2) / interval).max(1)
}

/// Whether frame `n` shows the stripe: the first `stripe_frames` frames of each second.
pub fn stripe_on(n: u64, fps: u32, stripe_frames: u32) -> bool {
    n % u64::from(fps) < u64::from(stripe_frames)
}

/// Whether frame `n` is the first of its second (where the tone plays).
pub fn stripe_starts(n: u64, fps: u32) -> bool {
    n.is_multiple_of(u64::from(fps))
}

/// How many frames `--seconds` lets the pattern draw.
pub fn frames_for_seconds(seconds: u32, fps: u32) -> u64 {
    u64::from(seconds) * u64::from(fps)
}

/// Paints frame `n` into the top rows of a BGRA bitmap `width` wide (`MARKS_MIN.h` rows or
/// more): the one function the window and the tests use. Does nothing when too small.
pub fn paint_frame(
    bgra: &mut [u8],
    stride: usize,
    width: u32,
    n: u64,
    fps: u32,
    stripe_frames: u32,
) {
    let size = Size {
        w: width,
        h: MARKS_MIN.h,
    };
    marks::draw_marks(bgra, stride, size, n, stripe_on(n, fps, stripe_frames));
}

/// The tone: `ms` of a sine at `hz`, mono, with 2 ms of fade at each end so it does not click.
pub fn tone_samples(rate: u32, hz: u32, ms: u32, volume: f32) -> Vec<f32> {
    let count = (u64::from(rate) * u64::from(ms) / 1000) as usize;
    let fade = (rate as usize * 2 / 1000).max(1);
    (0..count)
        .map(|i| {
            let phase = 2.0 * std::f64::consts::PI * f64::from(hz) * i as f64 / f64::from(rate);
            let edge = i.min(count - 1 - i);
            let gain = if edge < fade {
                edge as f32 / fade as f32
            } else {
                1.0
            };
            volume * gain * phase.sin() as f32
        })
        .collect()
}

/// The log line of a stripe.
pub fn stripe_line(frame: u64, qpc: i64) -> String {
    format!("stripe {frame} {qpc}")
}

/// The log's last line: `pacing <presents checked> <slips> <readings not judged>`.
pub fn pacing_line(p: &Pacing) -> String {
    format!("pacing {} {} {}", p.presents, p.slips, p.unjudged)
}

/// The log line written when the pacing settles ([`Pacing`]), `secs` after the loop began:
/// `settled <s>`.
pub fn settled_line(secs: f64) -> String {
    format!("settled {secs:.2}")
}

/// The log line of the display's measured refresh rate ([`Pacing::measured_hz`]), written
/// each time it is measured again: `refresh <Hz>`.
pub fn refresh_line(hz: f64) -> String {
    format!("refresh {hz:.1}")
}

/// The newest measured refresh rate in a pattern's log (see [`refresh_line`]).
pub fn measured_refresh(log: &str) -> Option<f64> {
    log.lines()
        .filter_map(|l| l.strip_prefix("refresh ")?.trim().parse().ok())
        .next_back()
}

/// The log line of a tone.
pub fn tone_line(qpc: i64) -> String {
    format!("tone {qpc}")
}

/// When a frame was (or will be) on the screen, from the newest frame statistics: `sync` is
/// the time of the vertical blank of the frame with present count `stats_present_count`, `id`
/// the present count of this frame, before or after it, `period` the refresh period (all in
/// 100 ns). Each present shows `interval` refreshes after the one before.
pub fn display_time(
    sync: i64,
    stats_present_count: u32,
    id: u32,
    interval: u32,
    period: f64,
) -> i64 {
    let ahead = f64::from(id.wrapping_sub(stats_present_count) as i32) * f64::from(interval);
    (sync as f64 + ahead * period) as i64
}

/// What present `k` (counted from the first, warm-up included) shows, when `warm_up`
/// presents without marks come first and each pattern frame stays `per_frame` presents (one
/// refresh each): `None` during the warm-up, else the pattern frame and whether this present
/// is its first (the content changes).
pub fn present_shows(k: u64, warm_up: u64, per_frame: u64) -> Option<(u64, bool)> {
    let shown = k.checked_sub(warm_up)?;
    let per_frame = per_frame.max(1);
    Some((shown / per_frame, shown % per_frame == 0))
}

/// When present `target` (`ahead` presents after the one just made at `t_present`) will be on
/// the screen, for a tone: on the vertical-blank grid of the newest statistics (`anchor`: a
/// blank's time and the present count shown at it), one refresh per present. Without
/// statistics, or when the grid says a time already past, `t_present + latency` plus `ahead`
/// refreshes.
pub fn tone_time(
    anchor: Option<(i64, u32)>,
    target: u32,
    ahead: u32,
    t_present: i64,
    period: f64,
    latency: f64,
) -> i64 {
    let guess = t_present + (latency + f64::from(ahead) * period) as i64;
    match anchor {
        Some((sync, count)) => {
            let on_grid = display_time(sync, count, target, 1, period);
            if on_grid > t_present { on_grid } else { guess }
        }
        None => guess,
    }
}

/// The refresh-rate check's stretch, in refreshes.
pub const RATE_STRETCH: u32 = 240;
/// How far a stretch's refresh may last from the one measured before it. Runs
/// in release with variable refresh measured 1108 to 1140 ms per 240 refreshes, within 2 %; the
/// debug run's 1188, with a stripe 100 ms late, is past 3 %.
pub const RATE_TOLERANCE: f64 = 0.03;
/// The earliest the pacing is judged, from the first statistics (100 ns): the display's
/// start-up is over by then. In a run (debug and release, full screen at 240 Hz
/// nominal) presents of 2 to 5 refreshes came up to about 2 s in, where the variable-refresh
/// display switched from about 218 Hz to 208.
pub const SETTLE_MIN: i64 = 25 * UNITS_PER_SEC / 10;

/// One reading of the swap chain's statistics (`DXGI_FRAME_STATISTICS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    /// The newest present shown (`PresentCount`).
    pub present_count: u32,
    /// The vertical blank it was shown at (`PresentRefreshCount`): tied to that present.
    pub present_refresh_count: u32,
    /// The vertical blank at which the statistics were last sampled (`SyncRefreshCount`).
    /// For a windowed, composed swap chain it advances in batches, not with each present, so
    /// it says nothing about one present's time on the screen (measured 2026-12-03).
    pub sync_refresh_count: u32,
}

/// The pattern's own pacing, from the swap chain's statistics: every present must stay on
/// the screen exactly `interval` refreshes. A present held longer (the pattern was late) is a
/// slip; a pattern that slips is not fit to measure a recorder with.
///
/// Judged by each present's own refresh (`PresentRefreshCount`, matched to it by
/// `PresentCount`): with statistics read *n* presents apart, those presents must have taken
/// *n* times `interval` refreshes. Statistics read without a new present say nothing.
///
/// Only the steady state is judged. The pacing settles at the end of the first stretch of
/// the refresh-rate check ([`Pacing::rate`]) that ends at least [`SETTLE_MIN`] after the
/// first statistics and lasts what the stretch before it did, within `RATE_TOLERANCE`; that
/// stretch alone is the first measured rate. Before it, misses are counted apart
/// (`startup_misses`), never as slips; a run that never settles is not a pass
/// ([`Pacing::not_settled`]).
#[derive(Debug, Default)]
pub struct Pacing {
    last: Option<FrameStats>,
    /// Presents checked.
    pub presents: u64,
    /// Stretches where the presents took more or fewer refreshes than they should.
    pub slips: u64,
    /// Readings whose present refresh count did not move with new presents: the statistics
    /// give no per-present refresh here, and those presents are not judged.
    pub unjudged: u64,
    /// The present that last changed the content.
    last_content: Option<u32>,
    /// Where the current stretch of the refresh-rate check began: the sampled refresh and
    /// its time (100 ns).
    rate_from: Option<(u32, i64)>,
    /// The refreshes and their time (100 ns) of the stretches that passed: the measured rate.
    measured: Option<(u64, i64)>,
    /// The time (100 ns) of the first sampled refresh: the settle period runs from here.
    first_sync: Option<i64>,
    /// Stretches measured before the pacing settled, and the newest one's refresh length
    /// (100 ns).
    stretches: u32,
    last_stretch: Option<f64>,
    /// The time (100 ns) of the sampled refresh the pacing settled at; nothing is judged
    /// before it.
    settled: Option<i64>,
    /// Presents' stretches that took the wrong number of refreshes before the pacing
    /// settled: start-up, not counted as slips.
    pub startup_misses: u64,
    /// The first present counted without a refresh time, and whether [`RATE_STRETCH`] of them
    /// came with no refresh sampled at all: the display gives no clock.
    clockless_from: Option<u32>,
    no_clock: bool,
}

impl Pacing {
    /// A reading that counts present `present_count` but holds no refresh time. True once, when
    /// [`RATE_STRETCH`] presents were shown and no refresh was ever sampled: this display gives
    /// no refresh clock (measured 2026-12-24 on a virtual display: every reading of a run had
    /// the refresh counts and the refresh time at 0).
    pub fn without_refresh(&mut self, present_count: u32) -> bool {
        let from = *self.clockless_from.get_or_insert(present_count);
        let found = !self.no_clock
            && self.first_sync.is_none()
            && present_count.wrapping_sub(from) >= RATE_STRETCH;
        self.no_clock |= found;
        found
    }

    /// Present `id` changed the content: it must come `per_frame` presents after the last
    /// one that did. Returns what was wrong otherwise (counted as a slip).
    pub fn content(&mut self, id: u32, per_frame: u32) -> Option<String> {
        let last = self.last_content.replace(id)?;
        let apart = id.wrapping_sub(last);
        if apart == per_frame {
            return None;
        }
        self.slips += 1;
        Some(format!(
            "the content changed {apart} presents after the last change (present {id}), want {per_frame}"
        ))
    }

    /// The display's refresh rate as measured over the stretches judged so far (Hz), `None`
    /// before the first: what the pattern really runs at, which a variable-refresh display
    /// sets below the nominal rate (about 211 Hz on this PC's 240 Hz screen).
    pub fn measured_hz(&self) -> Option<f64> {
        let (refreshes, time) = self.measured?;
        (time > 0).then(|| UNITS_PER_SEC as f64 * refreshes as f64 / time as f64)
    }

    /// How long after the first statistics the pacing settled (100 ns), `None` before.
    pub fn settled_at(&self) -> Option<i64> {
        Some(self.settled? - self.first_sync.unwrap_or(0))
    }

    /// Why the pacing was never judged, `None` once it settled: a run that ends here is
    /// not a pass.
    pub fn not_settled(&self) -> Option<String> {
        if self.settled.is_some() {
            return None;
        }
        let min = SETTLE_MIN as f64 / UNITS_PER_SEC as f64;
        let tol = RATE_TOLERANCE * 100.0;
        Some(match self.last_stretch {
            None if self.no_clock && self.first_sync.is_none() => format!(
                "{NO_REFRESH_CLOCK}: this display's frame statistics count presents but no refresh, so the pacing can't be judged here"
            ),
            None => format!(
                "no stretch of {RATE_STRETCH} refreshes was measured (a run too short, or no frame statistics), so the pacing was never judged"
            ),
            Some(each) => format!(
                "the display's refresh never settled: {} stretches of {RATE_STRETCH} refreshes, none ending {min:.1} s or more in within {tol:.0} % of the one before (the last {:.1} ms, {:.1} Hz), so the pacing was never judged",
                self.stretches,
                each * f64::from(RATE_STRETCH) / 10_000.0,
                UNITS_PER_SEC as f64 / each
            ),
        })
    }

    /// The display's real refresh, from the sampled refresh and its time (`SyncRefreshCount`,
    /// `SyncQPCTime`), judged over stretches of at least `RATE_STRETCH` refreshes (sampled
    /// refreshes come in batches, so a single reading says nothing). The rate is the one
    /// measured, not the nominal one: a variable-refresh display stretches
    /// its refreshes to the pattern's presents and runs at about 211 Hz instead of 240
    /// (measured 2026-12-03), evenly. Each stretch must last what the stretches
    /// before it measured, within `RATE_TOLERANCE`: a pace that changes (presents held back,
    /// then hurried) is not an even clock. Returns what was wrong (counted as a slip).
    pub fn rate(&mut self, sync_refresh: u32, sync_qpc: i64) -> Option<String> {
        let first = *self.first_sync.get_or_insert(sync_qpc);
        let Some((r0, t0)) = self.rate_from else {
            self.rate_from = Some((sync_refresh, sync_qpc));
            return None;
        };
        let refreshes = sync_refresh.wrapping_sub(r0);
        if refreshes > 100 * RATE_STRETCH {
            // A gap in the readings: start a new stretch.
            self.rate_from = Some((sync_refresh, sync_qpc));
            return None;
        }
        if refreshes < RATE_STRETCH {
            return None;
        }
        self.rate_from = Some((sync_refresh, sync_qpc));
        let time = sync_qpc - t0;
        let each = time as f64 / f64::from(refreshes);
        if self.settled.is_none() {
            // Start-up: settled once a stretch ending late enough lasts what the one before
            // it did. That stretch alone seeds the measured rate, so a faster start (218 Hz
            // before the display's switch to 208) never becomes the reference.
            self.stretches += 1;
            let before = self.last_stretch.replace(each);
            if sync_qpc - first >= SETTLE_MIN
                && before.is_some_and(|b| (each - b).abs() <= b * RATE_TOLERANCE)
            {
                self.settled = Some(sync_qpc);
                self.measured = Some((u64::from(refreshes), time));
            }
            return None;
        }
        let Some((total_r, total_t)) = self.measured else {
            self.measured = Some((u64::from(refreshes), time));
            return None;
        };
        let measured = total_t as f64 / total_r as f64;
        if (each - measured).abs() <= measured * RATE_TOLERANCE {
            self.measured = Some((total_r + u64::from(refreshes), total_t + time));
            return None;
        }
        self.slips += 1;
        let per = |p: f64| p * f64::from(RATE_STRETCH) / 10_000.0;
        let hz = |p: f64| UNITS_PER_SEC as f64 / p;
        Some(format!(
            "the display ran {:.1} ms per {RATE_STRETCH} refreshes ({:.1} Hz), against {:.1} ({:.1} Hz) measured before: the pattern's pace changed, so its counter is not an even clock",
            per(each),
            hz(each),
            per(measured),
            hz(measured)
        ))
    }

    /// A new reading. Returns what was wrong when the presents since the last reading took
    /// the wrong number of refreshes. Before the pacing settled, a reading is only
    /// remembered (a miss counts in `startup_misses`); the reading the pacing settles at is
    /// one of those when the loop reads `stats` before `rate`, so the first presents judged
    /// all came after it.
    pub fn stats(&mut self, now: FrameStats, interval: u32) -> Option<String> {
        let last = self.last.replace(now)?;
        let presents = now.present_count.wrapping_sub(last.present_count);
        if presents == 0 || presents > 1000 {
            return None;
        }
        let took = now
            .present_refresh_count
            .wrapping_sub(last.present_refresh_count);
        let want = presents.saturating_mul(interval);
        if self.settled.is_none() {
            if took != 0 && took != want {
                self.startup_misses += 1;
            }
            return None;
        }
        if took == 0 {
            self.unjudged += 1;
            return None;
        }
        self.presents += u64::from(presents);
        if took == want {
            return None;
        }
        self.slips += 1;
        Some(format!(
            "presents {}..{} took {took} refreshes, want {want}; the pattern's frames are not evenly paced, so its counter, stripes and tones can't measure a recorder",
            last.present_count.wrapping_add(1),
            now.present_count
        ))
    }
}

/// The audio frame at the speaker when `written` frames have been handed to the device and
/// `padding` of them are still queued (the device position would be wrong after a gap).
pub fn speaker_frame(written: u64, padding: u32) -> f64 {
    written as f64 - f64::from(padding)
}

/// The audio frame that plays at `target` (100 ns), given the frame at the speaker
/// (`speaker_frames`, see [`speaker_frame`]) at `pos_qpc`.
pub fn frame_at(pos_frames: f64, pos_qpc: i64, target: i64, rate: u32) -> f64 {
    pos_frames + (target - pos_qpc) as f64 * f64::from(rate) / UNITS_PER_SEC as f64
}

/// When audio frame `frame` plays (100 ns): the inverse of [`frame_at`].
pub fn play_time(pos_frames: f64, pos_qpc: i64, frame: u64, rate: u32) -> i64 {
    (pos_qpc as f64 + (frame as f64 - pos_frames) * UNITS_PER_SEC as f64 / f64::from(rate)) as i64
}

// ---------------------------------------------------------------- the window

fn qpc_frequency() -> i64 {
    let mut f = 0i64;
    // SAFETY: the out pointer is valid for the call.
    let _ = unsafe { QueryPerformanceFrequency(&mut f) };
    f.max(1)
}

fn to_units(ticks: i64) -> i64 {
    (i128::from(ticks) * i128::from(UNITS_PER_SEC) / i128::from(qpc_frequency())) as i64
}

fn qpc_now() -> i64 {
    let mut t = 0i64;
    // SAFETY: the out pointer is valid for the call.
    let _ = unsafe { QueryPerformanceCounter(&mut t) };
    to_units(t)
}

#[derive(Clone)]
struct Log(Option<Arc<Mutex<File>>>);

impl Log {
    fn line(&self, s: &str) {
        if let Some(f) = &self.0
            && let Ok(mut f) = f.lock()
        {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

/// The newest client size the window procedure saw, `width << 32 | height`.
static NEW_SIZE: AtomicU64 = AtomicU64::new(0);
/// Whether Esc ends the pattern ([`VideoArgs::esc_ends`]), for the window procedure.
static ESC_ENDS: AtomicBool = AtomicBool::new(true);

/// The style of the full-screen video window (without `--size`): the overlay's
/// [`snip_win::COVER_STYLE`], a hidden caption, so the window is not taken for a full-screen
/// game and a variable-refresh display keeps its rate (measured 2026-12-03: the pattern
/// ran the display at about 209 Hz instead of 240). Its procedure is [`cover_proc`].
pub fn full_screen_style() -> WINDOW_STYLE {
    snip_win::COVER_STYLE | WS_VISIBLE
}

/// The full-screen window's procedure: the hidden caption's answer first
/// ([`snip_win::hidden_caption`]), then the video window's.
unsafe extern "system" fn cover_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = snip_win::hidden_caption(msg) {
        return r;
    }
    // SAFETY: the same arguments Windows passed in.
    unsafe { video_proc(h, msg, wp, lp) }
}

unsafe extern "system" fn video_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE if wp.0 != SIZE_MINIMIZED as usize => {
            let (w, hgt) = ((lp.0 & 0xffff) as u64, ((lp.0 >> 16) & 0xffff) as u64);
            if w > 0 && hgt > 0 {
                NEW_SIZE.store(w << 32 | hgt, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == usize::from(VK_ESCAPE.0) && ESC_ENDS.load(Ordering::Relaxed) => {
            // SAFETY: our own window.
            let _ = unsafe { DestroyWindow(h) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain call.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn create_window(
    args: &VideoArgs,
    monitor: Rect,
    cover_owner: Option<HWND>,
) -> windows::core::Result<(HWND, u32, u32)> {
    // SAFETY: the class name is static; the procedure is above; the window is ours.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(video_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("snip-e2e-pattern-video"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let cover = WNDCLASSW {
            lpfnWndProc: Some(cover_proc),
            lpszClassName: w!("snip-e2e-pattern-video-cover"),
            ..class
        };
        RegisterClassW(&cover);
        if let Some((cw, ch)) = args.size {
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            let mut r = RECT {
                left: 0,
                top: 0,
                right: cw as i32,
                bottom: ch as i32,
            };
            AdjustWindowRectEx(&mut r, style, false, WS_EX_TOPMOST)?;
            // Topmost, like the static pattern it must show above. Its title is the one
            // snip-media's tests look for (`test_programs::VIDEO_PATTERN_TITLE`).
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("snip-e2e-pattern-video"),
                w!("Facet video pattern"),
                style,
                100,
                100,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                Some(module.into()),
                None,
            )?;
            // Square corners: Windows 11 rounds a captioned window's, and the still pattern
            // behind would show through the client area's bottom corners in a recording.
            let square = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const square).cast(),
                size_of_val(&square) as u32,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            Ok((hwnd, cw, ch))
        } else {
            let (cw, ch) = (monitor.width(), monitor.height());
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("snip-e2e-pattern-video-cover"),
                w!("Facet video pattern"),
                full_screen_style(),
                monitor.left,
                monitor.top,
                cw as i32,
                ch as i32,
                cover_owner,
                None,
                Some(module.into()),
                None,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok((hwnd, cw, ch))
        }
    }
}

struct Gfx {
    ctx: ID3D11DeviceContext,
    device: snip_media::GraphicsDevice,
    swap: IDXGISwapChain2,
    waitable: HANDLE,
}

const SWAP_FLAGS: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

fn create_gfx(hwnd: HWND, w: u32, h: u32) -> Result<Gfx, String> {
    let e = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
    let device = snip_media::GraphicsDevice::new().map_err(|e| format!("graphics device: {e}"))?;
    // SAFETY: plain COM calls on live interfaces; the description outlives the call.
    unsafe {
        let ctx = device
            .device()
            .GetImmediateContext()
            .map_err(e("GetImmediateContext"))?;
        let factory: IDXGIFactory2 = device
            .device()
            .cast::<IDXGIDevice>()
            .map_err(e("IDXGIDevice"))?
            .GetAdapter()
            .map_err(e("GetAdapter"))?
            .GetParent()
            .map_err(e("GetParent"))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: SWAP_FLAGS.0 as u32,
            ..Default::default()
        };
        let swap: IDXGISwapChain2 = factory
            .CreateSwapChainForHwnd(device.device(), hwnd, &desc, None, None)
            .map_err(e("CreateSwapChainForHwnd"))?
            .cast()
            .map_err(e("IDXGISwapChain2"))?;
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        // One frame queued at most: the pattern's frames stay evenly paced (with three
        // buffers and two queued, presents with interval 4 stopped landing every 4 refreshes,
        // measured 2026-12-03).
        swap.SetMaximumFrameLatency(1)
            .map_err(e("SetMaximumFrameLatency"))?;
        let waitable = swap.GetFrameLatencyWaitableObject();
        Ok(Gfx {
            ctx,
            device,
            swap,
            waitable,
        })
    }
}

/// Clears the back buffer and, when `marks_bitmap` is given, uploads it (`rows` rows of
/// `width` pixels) to the top.
fn draw(g: &Gfx, marks_bitmap: Option<&[u8]>, width: u32, rows: u32) -> windows::core::Result<()> {
    // SAFETY: plain calls on live interfaces; the bitmap holds `rows` rows of `width * 4`
    // bytes, which is what the box and the pitch describe.
    unsafe {
        let back: ID3D11Texture2D = g.swap.GetBuffer(0)?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        g.device
            .device()
            .CreateRenderTargetView(&back, None, Some(&mut rtv))?;
        if let Some(rtv) = rtv {
            g.ctx.ClearRenderTargetView(&rtv, &BACKGROUND);
        }
        if let Some(bitmap) = marks_bitmap {
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: rows,
                back: 1,
            };
            g.ctx.UpdateSubresource(
                &back,
                0,
                Some(&region),
                bitmap.as_ptr().cast(),
                width * 4,
                0,
            );
        }
    }
    Ok(())
}

/// Plays the tone when told to. `rx` carries the time (100 ns QPC) a stripe will be on the
/// screen; the tone starts at the audio frame that plays then.
fn audio_thread(
    rx: Receiver<i64>,
    ready: Sender<Result<(), String>>,
    log: Log,
    stop: Arc<AtomicBool>,
) {
    let init = || -> windows::core::Result<_> {
        // SAFETY: plain COM calls; the format outlives Initialize.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                // WAVE_FORMAT_IEEE_FLOAT
                wFormatTag: 3,
                nChannels: 2,
                nSamplesPerSec: TONE_RATE,
                nAvgBytesPerSec: TONE_RATE * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000,
                0,
                &fmt,
                None,
            )?;
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            client.Start()?;
            Ok((client, size, render, clock))
        }
    };
    let (client, size, render, clock) = match init() {
        Ok(v) => {
            let _ = ready.send(Ok(()));
            v
        }
        Err(e) => {
            let _ = ready.send(Err(format!("audio: {e}")));
            return;
        }
    };
    let tone = tone_samples(TONE_RATE, TONE_HZ, TONE_MS, TONE_VOLUME);
    let mut written = 0u64;
    let mut pending: Option<i64> = None;
    let mut playing: Option<u64> = None;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(2));
        while let Ok(t) = rx.try_recv() {
            pending = Some(t);
        }
        let mut step = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live interfaces; the buffer is `avail` frames of two
            // f32 until ReleaseBuffer.
            unsafe {
                let (mut pos, mut pos_qpc) = (0u64, 0u64);
                clock.GetPosition(&mut pos, Some(&mut pos_qpc))?;
                let padding = client.GetCurrentPadding()?;
                let avail = AUDIO_FILL.min(size).saturating_sub(padding);
                if avail == 0 {
                    return Ok(());
                }
                // The clock's QPC is the time of this moment; the frame at the speaker then is
                // what was written minus what is still queued.
                let pos_frames = speaker_frame(written, padding);
                let pos_qpc = pos_qpc as i64;
                let buf = render.GetBuffer(avail)?.cast::<f32>();
                let out = std::slice::from_raw_parts_mut(buf, avail as usize * 2);
                for (i, frame) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let f = written + i as u64;
                    if playing.is_none()
                        && let Some(target) = pending
                        && f as f64 >= frame_at(pos_frames, pos_qpc, target, TONE_RATE)
                    {
                        pending = None;
                        playing = Some(f);
                        log.line(&tone_line(play_time(pos_frames, pos_qpc, f, TONE_RATE)));
                    }
                    let mut s = 0.0;
                    if let Some(start) = playing {
                        match tone.get((f - start) as usize) {
                            Some(v) => s = *v,
                            None => playing = None,
                        }
                    }
                    frame[0] = s;
                    frame[1] = s;
                }
                render.ReleaseBuffer(avail, 0)?;
                written += u64::from(avail);
            }
            Ok(())
        };
        if let Err(e) = step() {
            eprintln!("video pattern: audio stopped: {e}");
            break;
        }
    }
    // SAFETY: plain call.
    let _ = unsafe { client.Stop() };
}

/// A stripe waiting for the swap chain's statistics.
struct PendingStripe {
    frame: u64,
    id: u32,
    present: i64,
}

/// The primary monitor's refresh rate in Hz (60 when Windows does not say): what the
/// pattern paces its frames by, and what the harness reads to know the pattern's rate.
pub fn primary_refresh_hz() -> u32 {
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `mode` is a live local with its size set; no device name is the primary one.
    let ok = unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    if ok && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        60
    }
}

/// Runs the video pattern on the calling thread, which has already made the static
/// pattern's windows: their messages are handled here too. Returns when the window closes,
/// Esc is pressed or `--seconds` is over. `on_ready` runs once the first frames are shown.
pub fn run(
    args: &VideoArgs,
    monitor: Rect,
    cover_owner: Option<HWND>,
    mut on_ready: impl FnMut(),
) -> Result<(), String> {
    // Present(1) every refresh, the content changing every `per_frame` refreshes: a window
    // over a whole monitor presented with a sync interval above 1 is shown unevenly on this
    // PC's full-screen path (4,4,4,4,1,1,1,1,16 refreshes, measured 2026-12-03), while
    // every present of interval 1 keeps its one refresh.
    let refresh = primary_refresh_hz();
    let per_frame = args
        .interval
        .unwrap_or_else(|| default_interval(refresh))
        .max(1);
    let fps = frames_per_second(refresh, per_frame);
    let (hwnd, mut w, mut h) =
        create_window(args, monitor, cover_owner).map_err(|e| format!("window: {e}"))?;
    NEW_SIZE.store(u64::from(w) << 32 | u64::from(h), Ordering::Relaxed);
    ESC_ENDS.store(args.esc_ends, Ordering::Relaxed);
    let g = create_gfx(hwnd, w, h)?;
    let log = Log(match &args.log {
        Some(p) => {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            Some(Arc::new(Mutex::new(
                File::create(p).map_err(|e| format!("{}: {e}", p.display()))?,
            )))
        }
        None => None,
    });
    let stop = Arc::new(AtomicBool::new(false));
    let (tone_tx, tone_rx) = channel::<i64>();
    let audio = if args.tone {
        let (ready_tx, ready_rx) = channel();
        let (log, stop) = (log.clone(), stop.clone());
        let handle = std::thread::spawn(move || audio_thread(tone_rx, ready_tx, log, stop));
        match ready_rx.recv() {
            Ok(Ok(())) => Some(handle),
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("audio thread ended before it was ready".to_owned()),
        }
    } else {
        None
    };

    // A present every refresh (4.2 ms at 240 Hz) is a short deadline for a test program
    // started at Below Normal next to builds: the loop thread gets the boost the overlay's
    // frames get (Above Normal, Highest, the MMCSS "Games" task), held until the loop ends.
    let boost = snip_win::raise_priority();
    if let Err(e) = boost.mmcss() {
        eprintln!("video pattern: no MMCSS boost ({e}); a late refresh will show as uneven pacing");
    }
    let end_frame = args.seconds.map(|s| frames_for_seconds(s, fps));
    let mut bitmap: Vec<u8> = Vec::new();
    // The refresh period: the nominal one until the statistics measure it.
    let mut period = UNITS_PER_SEC as f64 / f64::from(refresh);
    let mut latency = 2.0 * period;
    let mut prev_sync: Option<(i64, u32)> = None;
    // The newest statistics: a vertical blank's time and the present count shown at it.
    let mut anchor: Option<(i64, u32)> = None;
    let mut pacing = Pacing::default();
    // The measured refresh rate last written to the log.
    let mut logged_hz: Option<f64> = None;
    let mut presents: VecDeque<(u32, i64)> = VecDeque::new();
    let mut pending: Vec<PendingStripe> = Vec::new();
    let warm_up = u64::from(WARM_UP_FRAMES) * u64::from(per_frame);
    // Presents made so far, and the pattern frame now shown.
    let mut k = 0u64;
    let mut n = 0u64;
    let started = qpc_now();
    let mut announced = false;
    let mut presented = 0u32;
    let mut stats_ok = false;

    'outer: loop {
        // SAFETY: plain call; the handle belongs to the swap chain.
        unsafe { WaitForSingleObjectEx(g.waitable, 200, true) };
        let mut msg = MSG::default();
        // SAFETY: a plain message pump for this thread's windows.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // SAFETY: plain call. Esc ends the pattern wherever the focus is, unless `--no-esc`.
        if args.esc_ends && unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) } as u16 & 0x8000 != 0
        {
            break;
        }
        let now = qpc_now();
        let too_long = args
            .seconds
            .is_some_and(|s| now - started > (i64::from(s) + 3) * UNITS_PER_SEC);
        if end_frame.is_some_and(|e| n >= e) || too_long {
            break;
        }
        let want = NEW_SIZE.load(Ordering::Relaxed);
        let (nw, nh) = ((want >> 32) as u32, want as u32);
        if (nw, nh) != (w, h) && nw > 0 && nh > 0 {
            // SAFETY: no reference to a back buffer is held between frames.
            let r = unsafe {
                g.swap
                    .ResizeBuffers(0, nw, nh, DXGI_FORMAT_UNKNOWN, SWAP_FLAGS)
            };
            if r.is_ok() {
                (w, h) = (nw, nh);
            }
        }

        let shows = present_shows(k, warm_up, u64::from(per_frame));
        if let Some((f, _)) = shows {
            n = f;
            if end_frame.is_some_and(|e| n >= e) {
                break;
            }
        }
        let rows = MARKS_MIN.h.min(h);
        let marks_now = shows.is_some() && w >= MARKS_MIN.w && h >= MARKS_MIN.h;
        let stride = w as usize * 4;
        // The marks are painted when the content changes (or the window's size did), and
        // drawn again on every present, as a flip-discard back buffer starts empty.
        if marks_now && (matches!(shows, Some((_, true))) || bitmap.len() != stride * rows as usize)
        {
            bitmap.resize(stride * rows as usize, 0);
            paint_frame(&mut bitmap, stride, w, n, fps, args.stripe_frames);
        }
        if let Err(e) = draw(&g, marks_now.then_some(bitmap.as_slice()), w, rows) {
            eprintln!("video pattern: drawing failed: {e}");
        }
        let t_present = qpc_now();
        // SAFETY: plain call on the swap chain.
        let hr = unsafe { g.swap.Present(1, DXGI_PRESENT(0)) };
        if hr.is_err() {
            eprintln!("video pattern: Present failed: {hr:?}");
        }
        // SAFETY: plain call on the swap chain.
        let id = unsafe { g.swap.GetLastPresentCount() }.unwrap_or(0);
        // When the present a pattern frame from now starts a stripe, tell the audio thread when
        // that present will be on the screen, so the tone is not yet written by then. The
        // real time of the stripe is logged from the statistics once it has shown.
        let pf = u64::from(per_frame);
        if args.tone
            && let Some((f, true)) = present_shows(k + pf, warm_up, pf)
            && end_frame.is_none_or(|e| f < e)
            && stripe_starts(f, fps)
        {
            let target = id.wrapping_add(per_frame);
            let at = tone_time(anchor, target, per_frame, t_present, period, latency);
            let _ = tone_tx.send(at);
        }
        presents.push_back((id, t_present));
        if presents.len() > 64 {
            presents.pop_front();
        }
        presented += 1;
        if let Some((f, true)) = shows {
            if let Some(why) = pacing.content(id, per_frame) {
                eprintln!("video pattern: UNEVEN PACING: {why}");
            }
            if stripe_starts(f, fps) {
                pending.push(PendingStripe {
                    frame: f,
                    id,
                    present: t_present,
                });
            }
        }
        k += 1;
        if !announced && presented >= 3 {
            announced = true;
            on_ready();
        }

        let mut st = DXGI_FRAME_STATISTICS::default();
        // SAFETY: the out pointer is valid for the call.
        let read = unsafe { g.swap.GetFrameStatistics(&mut st) }.is_ok() && st.PresentCount != 0;
        if read && st.SyncQPCTime == 0 {
            // Presents without a refresh time: no time to place stripes and tones by either.
            if pacing.without_refresh(st.PresentCount) {
                eprintln!("video pattern: {NO_REFRESH_CLOCK} on this display");
                log.line(NO_REFRESH_CLOCK);
            }
        } else if read {
            stats_ok = true;
            let sync = to_units(st.SyncQPCTime);
            if let Some((psync, prefresh)) = prev_sync {
                let dr = st.SyncRefreshCount.wrapping_sub(prefresh);
                if dr > 0 && dr < 1000 {
                    period = 0.9 * period + 0.1 * ((sync - psync) as f64 / f64::from(dr));
                }
            }
            prev_sync = Some((sync, st.SyncRefreshCount));
            anchor = Some((sync, st.PresentCount));
            // Every present one refresh, judged once the pacing settled (`Pacing`): the
            // display's start-up does not count. `stats` before `rate`, so the reading the
            // pacing settles at is not judged.
            if let Some(why) = pacing.stats(
                FrameStats {
                    present_count: st.PresentCount,
                    present_refresh_count: st.PresentRefreshCount,
                    sync_refresh_count: st.SyncRefreshCount,
                },
                1,
            ) {
                eprintln!("video pattern: UNEVEN PACING: {why}");
            }
            let settled_before = pacing.settled_at().is_some();
            if let Some(why) = pacing.rate(st.SyncRefreshCount, sync) {
                eprintln!("video pattern: UNEVEN PACING: {why}");
            }
            if !settled_before && pacing.settled_at().is_some() {
                let secs = (qpc_now() - started) as f64 / UNITS_PER_SEC as f64;
                eprintln!(
                    "video pattern: settled {secs:.2} s in (present {k}) at {:.1} Hz; judged from here, {} start-up misses not counted",
                    pacing.measured_hz().unwrap_or(0.0),
                    pacing.startup_misses
                );
                log.line(&settled_line(secs));
            }
            if let Some(hz) = pacing.measured_hz()
                && logged_hz != Some(hz)
            {
                logged_hz = Some(hz);
                log.line(&refresh_line(hz));
            }
            if let Some(&(_, tp)) = presents.iter().find(|(pid, _)| *pid == st.PresentCount) {
                latency = 0.8 * latency + 0.2 * (sync - tp) as f64;
            }
            pending.retain(|p| {
                if st.PresentCount < p.id {
                    return true;
                }
                let at = display_time(sync, st.PresentCount, p.id, 1, period);
                log.line(&stripe_line(p.frame, at));
                false
            });
        }
        // Without statistics for 2 s, log the estimate rather than nothing.
        pending.retain(|p| {
            if now - p.present < 2 * UNITS_PER_SEC {
                return true;
            }
            if !stats_ok {
                eprintln!("video pattern: no frame statistics; stripe times are estimates");
            }
            log.line(&stripe_line(p.frame, p.present + latency as i64));
            false
        });
    }
    // The last stripe's statistics may still be on their way: log it as an estimate.
    for p in pending {
        log.line(&stripe_line(p.frame, p.present + latency as i64));
    }
    if let Some(hz) = pacing.measured_hz() {
        eprintln!(
            "video pattern: the display ran at {hz:.1} Hz ({refresh} Hz nominal): {:.1} pattern frames a second",
            hz / f64::from(per_frame)
        );
    }
    log.line(&pacing_line(&pacing));
    stop.store(true, Ordering::Relaxed);
    if let Some(a) = audio {
        let _ = a.join();
    }
    // SAFETY: our own window; it may already be gone.
    let _ = unsafe { DestroyWindow(hwnd) };
    if let Some(why) = pacing.not_settled() {
        // Not a pass: nothing was judged.
        return Err(format!("NOT SETTLED: {why}"));
    }
    if pacing.slips > 0 {
        // Loudly, and with a failing exit code: a pattern that slipped must not be read as
        // a recorder's dropped frames or A/V offset.
        return Err(format!(
            "UNEVEN PACING: {} of {} presents' stretches took the wrong number of refreshes",
            pacing.slips, pacing.presents
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| (*s).to_owned()).collect()
    }

    /// The slow pattern (about 209 Hz): a borderless window over the whole monitor
    /// is taken for a full-screen game, and a variable-refresh display then follows its
    /// presents. The overlay's cure: a hidden caption style.
    #[test]
    fn the_full_screen_window_has_the_overlay_s_hidden_caption_style() {
        use windows::Win32::UI::WindowsAndMessaging::WM_NCCALCSIZE;
        let style = full_screen_style();
        assert_eq!(
            style.0 & snip_win::COVER_STYLE.0,
            snip_win::COVER_STYLE.0,
            "the full-screen pattern window lacks the hidden caption style: {:#x}",
            style.0
        );
        // Its procedure takes the caption away: WM_NCCALCSIZE answered with 0 (before it
        // looks at the window, so a null one does here).
        // SAFETY: the message is answered before the window handle is used.
        let r = unsafe { cover_proc(HWND::default(), WM_NCCALCSIZE, WPARAM(0), LPARAM(0)) };
        assert_eq!(r, LRESULT(0));
    }

    #[test]
    fn arguments_and_defaults() {
        let a = parse_video_args(&args(&[
            "--video",
            "--size",
            "800x360",
            "--interval",
            "2",
            "--stripe-frames",
            "2",
            "--no-tone",
            "--log",
            "x.txt",
            "--seconds",
            "3",
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.size, Some((800, 360)));
        assert_eq!(a.interval, Some(2));
        assert_eq!(a.stripe_frames, 2);
        assert!(!a.tone);
        assert_eq!(a.seconds, Some(3));
        assert!(a.esc_ends);
        let a = parse_video_args(&args(&["--video", "--no-esc"])).unwrap_or_else(|e| panic!("{e}"));
        assert!(!a.esc_ends);
        assert!(parse_video_args(&args(&["--interval", "5"])).is_err());
        assert!(parse_video_args(&args(&["--size", "0x9"])).is_err());
        assert!(parse_video_args(&args(&["--size", "640x360"])).is_err());
        assert_eq!(default_interval(240), 4);
        assert_eq!(default_interval(60), 1);
        assert_eq!(default_interval(144), 2);
        assert_eq!(frames_per_second(240, 4), 60);
    }

    #[test]
    fn stripe_rule() {
        assert!(stripe_on(0, 60, 2) && stripe_on(1, 60, 2) && !stripe_on(2, 60, 2));
        assert!(stripe_on(60, 60, 1) && !stripe_on(61, 60, 1));
        assert!(stripe_starts(120, 60) && !stripe_starts(121, 60));
    }

    #[test]
    fn tone_has_the_right_pitch_and_length() {
        let t = tone_samples(TONE_RATE, TONE_HZ, TONE_MS, 0.25);
        assert_eq!(t.len(), 2400);
        assert!(t.iter().all(|s| s.abs() <= 0.25));
        // 50 ms of 1 kHz: 50 periods, so about 100 zero crossings.
        let crossings = t
            .windows(2)
            .filter(|p| (p[0] < 0.0) != (p[1] < 0.0))
            .count();
        assert!((98..=101).contains(&crossings), "{crossings}");
    }

    /// Present(1) every refresh; the content changes every `per_frame` presents.
    #[test]
    fn each_pattern_frame_stays_per_frame_presents() {
        // 240 Hz for 60 fps: 4 presents a frame, after 48 warm-up presents.
        assert_eq!(present_shows(0, 48, 4), None);
        assert_eq!(present_shows(47, 48, 4), None);
        assert_eq!(present_shows(48, 48, 4), Some((0, true)));
        assert_eq!(present_shows(49, 48, 4), Some((0, false)));
        assert_eq!(present_shows(51, 48, 4), Some((0, false)));
        assert_eq!(present_shows(52, 48, 4), Some((1, true)));
        assert_eq!(present_shows(48 + 4 * 60, 48, 4), Some((60, true)));
        // 60 Hz: every present a new frame.
        assert_eq!(present_shows(12, 12, 1), Some((0, true)));
        assert_eq!(present_shows(13, 12, 1), Some((1, true)));
    }

    #[test]
    fn a_tone_is_timed_for_its_present_on_the_refresh_grid() {
        let period = 41_666.0;
        let anchor = Some((1_000_000, 12));
        // Present 14 just made; the stripe's present is 18, 6 presents after the statistics.
        let on_grid = (1_000_000.0 + 6.0 * period) as i64;
        assert_eq!(tone_time(anchor, 18, 4, 1_000_000, period, 0.0), on_grid);
        // The grid says a time already past (stale statistics): the present-based guess.
        let late = on_grid + 10_000;
        assert_eq!(
            tone_time(anchor, 18, 4, late, period, 1000.0),
            late + 1000 + (4.0 * period) as i64
        );
        assert_eq!(
            tone_time(None, 7, 4, 500, period, 1000.0),
            500 + 1000 + (4.0 * period) as i64
        );
    }

    /// The content must change every `per_frame` presents: a present lost or doubled between
    /// two changes is caught.
    #[test]
    fn content_changes_land_every_per_frame_presents() {
        let mut p = Pacing::default();
        assert_eq!(p.content(100, 4), None);
        assert_eq!(p.content(104, 4), None);
        assert_eq!(p.content(108, 4), None);
        let why = p.content(113, 4);
        assert!(
            why.as_deref()
                .is_some_and(|w| w.contains("5 presents") && w.contains("want 4")),
            "{why:?}"
        );
        assert_eq!(p.slips, 1);
    }

    /// With variable refresh on, the 240 Hz display runs
    /// at about 211 Hz under the full-screen pattern, one refresh per present. Judged against
    /// the rate it measures, an even run at 211 Hz passes and says its rate; presents bunched
    /// into one refresh, or a stretch whose pace breaks from the measured one, fail.
    #[test]
    fn an_even_run_at_its_measured_rate_passes_and_bunched_presents_fail() {
        // 240 refreshes in 1137 ms, as measured on a variable-refresh display.
        let period = 1137.0 * 10_000.0 / 240.0;
        let mut p = Pacing::default();
        let mut said = Vec::new();
        // Each present one refresh; the sampled refresh comes in batches (4 x 1, then 16).
        let (mut pc, mut prc, mut src, mut t) = (100u32, 5000u32, 5000u32, 0f64);
        let read = |p: &mut Pacing, pc: u32, prc: u32, src: u32, t: f64| {
            let now = FrameStats {
                present_count: pc,
                present_refresh_count: prc,
                sync_refresh_count: src,
            };
            p.stats(now, 1)
                .into_iter()
                .chain(p.rate(src, t as i64))
                .collect::<Vec<_>>()
        };
        for _ in 0..60 {
            for step in [1u32, 1, 1, 1, 16] {
                pc += step;
                prc += step;
                src += step;
                t += f64::from(step) * period;
                said.extend(read(&mut p, pc, prc, src, t));
            }
        }
        assert!(said.is_empty(), "an even run at 211 Hz failed: {said:?}");
        assert_eq!(p.slips, 0);
        let hz = p.measured_hz().unwrap_or(0.0);
        assert!(
            (hz - 211.1).abs() < 0.2,
            "measured {hz} Hz, want about 211.1"
        );
        // Bunched: two presents shown at one refresh (one of them never on the screen).
        pc += 2;
        prc += 1;
        src += 1;
        t += period;
        let bunched = read(&mut p, pc, prc, src, t);
        assert!(
            bunched
                .iter()
                .any(|w| w.contains("took 1 refreshes, want 2")),
            "{bunched:?}"
        );
        // A stretch whose pace breaks from the measured one: 240 refreshes in 1250 ms.
        let slips = p.slips;
        let slow = 1250.0 * 10_000.0 / 240.0;
        let mut stretched = Vec::new();
        for _ in 0..300 {
            pc += 1;
            prc += 1;
            src += 1;
            t += slow;
            stretched.extend(read(&mut p, pc, prc, src, t));
        }
        assert!(
            stretched
                .first()
                .is_some_and(|w| w.contains("ms per 240 refreshes") && w.contains("Hz")),
            "{stretched:?}"
        );
        assert!(p.slips > slips);
    }

    /// A pacing past its settle period, for the tests of the per-present check alone.
    fn judging() -> Pacing {
        Pacing {
            settled: Some(0),
            ..Pacing::default()
        }
    }

    /// A full-screen run as the loop reads it: a reading after each present (stats, then
    /// rate), the sampled refresh at the present's own refresh, `t` in 100 ns.
    #[derive(Default)]
    struct Sim {
        pc: u32,
        prc: u32,
        t: f64,
        said: Vec<String>,
    }

    impl Sim {
        /// One present that stays `refreshes` refreshes of `hz` each.
        fn present(&mut self, p: &mut Pacing, refreshes: u32, hz: f64) {
            self.pc += 1;
            self.prc += refreshes;
            self.t += f64::from(refreshes) * UNITS_PER_SEC as f64 / hz;
            let now = FrameStats {
                present_count: self.pc,
                present_refresh_count: self.prc,
                sync_refresh_count: self.prc,
            };
            self.said.extend(p.stats(now, 1));
            self.said.extend(p.rate(self.prc, self.t as i64));
        }

        fn secs(&self) -> f64 {
            self.t / UNITS_PER_SEC as f64
        }
    }

    /// A debug run of 2026-12-04: presents of 2 refreshes in the first half second, the
    /// display at 218 Hz until its switch at about 2 s (a present of 5 refreshes there), then
    /// 208 Hz. Start-up is not judged: no slip, and the rate is the settled one.
    #[test]
    fn start_up_misses_are_ignored() {
        let mut p = Pacing::default();
        let mut run = Sim::default();
        let mut k = 0u32;
        while run.secs() < 10.0 {
            let hz = if run.secs() < 2.0 { 218.0 } else { 208.0 };
            let refreshes = match k {
                45..=51 | 109 | 116 => 2,
                427 => 5,
                _ => 1,
            };
            run.present(&mut p, refreshes, hz);
            k += 1;
        }
        assert!(run.said.is_empty(), "{:?}", run.said);
        assert_eq!(p.slips, 0);
        assert_eq!(p.not_settled(), None);
        let at = p.settled_at().unwrap_or(0) as f64 / UNITS_PER_SEC as f64;
        assert!((2.5..6.0).contains(&at), "settled {at} s in");
        assert_eq!(p.startup_misses, 10);
        let hz = p.measured_hz().unwrap_or(0.0);
        assert!((hz - 208.0).abs() < 0.2, "measured {hz} Hz, want 208");
        assert!(p.presents > 800, "{}", p.presents);
    }

    /// Once settled, the check is as strict as before: one present held a refresh longer
    /// fails it.
    #[test]
    fn a_miss_after_settling_fails_the_check() {
        let mut p = Pacing::default();
        let mut run = Sim::default();
        while p.settled_at().is_none() && run.secs() < 10.0 {
            run.present(&mut p, 1, 208.0);
        }
        assert!(run.said.is_empty(), "{:?}", run.said);
        assert_eq!(p.not_settled(), None);
        for _ in 0..10 {
            run.present(&mut p, 1, 208.0);
        }
        run.present(&mut p, 2, 208.0);
        assert!(
            run.said
                .iter()
                .any(|w| w.contains("took 2 refreshes, want 1")),
            "{:?}",
            run.said
        );
        assert_eq!(p.slips, 1);
    }

    /// A display whose rate keeps changing (218 and 200 Hz by turns, each for a stretch)
    /// never settles: nothing is judged, and the run is reported as not settled, never as a
    /// pass. A run with no stretch at all says so too.
    #[test]
    fn an_unstable_refresh_never_settles() {
        let mut p = Pacing::default();
        let mut run = Sim::default();
        let mut k = 0u32;
        while run.secs() < 10.0 {
            let hz = if (k / RATE_STRETCH).is_multiple_of(2) {
                218.0
            } else {
                200.0
            };
            run.present(&mut p, 1, hz);
            k += 1;
        }
        assert_eq!(p.settled_at(), None);
        assert_eq!(p.measured_hz(), None);
        assert_eq!(p.presents, 0);
        let why = p.not_settled();
        assert!(
            why.as_deref().is_some_and(|w| w.contains("never settled")),
            "{why:?}"
        );
        let why = Pacing::default().not_settled();
        assert!(
            why.as_deref().is_some_and(|w| w.contains("no stretch")),
            "{why:?}"
        );
    }

    /// A virtual display's run (2026-12-24): the presents count up and nothing else does. Said
    /// once, after a stretch of presents, and never a pass. A display that ever sampled a
    /// refresh is not excused.
    #[test]
    fn a_display_without_a_refresh_clock_is_named() {
        let mut p = Pacing::default();
        let said: Vec<u32> = (3..1485).filter(|&pc| p.without_refresh(pc)).collect();
        assert_eq!(said, [3 + RATE_STRETCH]);
        let why = p.not_settled();
        assert!(
            why.as_deref().is_some_and(|w| w.contains(NO_REFRESH_CLOCK)),
            "{why:?}"
        );

        let mut p = Pacing::default();
        assert_eq!(p.rate(100, 1_000_000), None);
        assert!(!(3..1485).any(|pc| p.without_refresh(pc)));
        let why = p.not_settled();
        assert!(
            why.as_deref().is_some_and(|w| w.contains("no stretch")),
            "{why:?}"
        );
    }

    /// Readings of the statistics as a run gives them: `(present_count,
    /// present_refresh_count, sync_refresh_count)`.
    fn feed(p: &mut Pacing, readings: &[(u32, u32, u32)]) -> Vec<String> {
        readings
            .iter()
            .filter_map(|&(pc, prc, src)| {
                p.stats(
                    FrameStats {
                        present_count: pc,
                        present_refresh_count: prc,
                        sync_refresh_count: src,
                    },
                    4,
                )
            })
            .collect()
    }

    /// Batched statistics: the sampled refresh came four presents of 1 refresh
    /// then one of 16 (and of 11 or 10), while each present's own refresh moved by 4 (a
    /// windowed pattern, as confirmed): no slip.
    #[test]
    fn batched_statistics_of_a_steady_pattern_are_not_slips() {
        let mut p = judging();
        let mut readings = Vec::new();
        let (mut sync, mut shown, mut pc) = (1000u32, 1000u32, 10u32);
        for (k, batch) in [16u32, 11, 10, 16, 11, 16].iter().enumerate() {
            for step in [1, 1, 1, 1, *batch] {
                pc += 1;
                sync += step;
                shown += 4;
                readings.push((pc, shown, sync));
            }
            // Read twice without a new present now and then.
            if k % 2 == 0 {
                readings.push(*readings.last().unwrap_or(&(0, 0, 0)));
            }
        }
        let said = feed(&mut p, &readings);
        assert!(said.is_empty(), "{said:?}");
        assert_eq!((p.slips, p.unjudged), (0, 0));
        assert!(p.presents >= 29, "{}", p.presents);
    }

    /// Readings several presents apart: their refreshes add up.
    #[test]
    fn statistics_read_presents_apart_add_up() {
        let mut p = judging();
        let said = feed(
            &mut p,
            &[(10, 100, 7), (13, 112, 9), (14, 116, 30), (20, 140, 31)],
        );
        assert!(said.is_empty(), "{said:?}");
        assert_eq!((p.presents, p.slips), (10, 0));
    }

    /// A present held a frame longer (the pattern was late), or a refresh longer: caught,
    /// whatever the sampled refresh says.
    #[test]
    fn a_present_held_too_long_is_a_slip() {
        let mut p = judging();
        let said = feed(
            &mut p,
            &[
                (10, 100, 100),
                (11, 104, 101),
                (12, 112, 102),
                (13, 117, 120),
                (14, 121, 121),
            ],
        );
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(
            said[0].contains("presents 12..12 took 8 refreshes, want 4"),
            "{said:?}"
        );
        assert!(said[1].contains("took 5 refreshes"), "{said:?}");
        assert_eq!((p.presents, p.slips), (4, 2));
        assert_eq!(pacing_line(&p), "pacing 4 2 0");
    }

    /// Statistics without a per-present refresh (it stays put): not judged, and said so in
    /// the log line, never counted as slips.
    #[test]
    fn statistics_without_a_present_refresh_are_not_judged() {
        let mut p = judging();
        let said = feed(&mut p, &[(10, 0, 100), (11, 0, 101), (12, 0, 117)]);
        assert!(said.is_empty(), "{said:?}");
        assert_eq!((p.presents, p.slips, p.unjudged), (0, 0, 2));
        assert_eq!(pacing_line(&p), "pacing 0 0 2");
    }

    #[test]
    fn timing_sums() {
        let period = 41_666.0;
        let at = display_time(1_000_000, 12, 10, 4, period);
        assert_eq!(at, (1_000_000.0 - 8.0 * period) as i64);
        let target = 5_000_000;
        let f = frame_at(1000.0, 4_000_000, target, TONE_RATE);
        assert_eq!(f, 1000.0 + 4800.0);
        assert_eq!(play_time(1000.0, 4_000_000, f as u64, TONE_RATE), target);
        // A gap before the first write (nothing queued) does not shift the mapping.
        assert_eq!(speaker_frame(480, 480), 0.0);
        assert_eq!(speaker_frame(1000, 576), 424.0);
        assert_eq!(frames_for_seconds(3, 60), 180);
        assert_eq!(stripe_line(7, 99), "stripe 7 99");
        assert_eq!(tone_line(99), "tone 99");
    }
}
