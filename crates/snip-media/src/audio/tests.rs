use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::AtomicI64;

/// A device with `left` silent packets ready. A `closing` one is closed while it hands
/// over the first, and a further read would find it gone.
#[implement(IAudioCaptureClient)]
struct SilentDevice {
    left: AtomicU32,
    closing: bool,
    stop: Arc<AtomicBool>,
}

impl windows::Win32::Media::Audio::IAudioCaptureClient_Impl for SilentDevice_Impl {
    fn GetNextPacketSize(&self) -> windows::core::Result<u32> {
        if self.stop.load(Ordering::Acquire) {
            return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
        }
        Ok(self.left.load(Ordering::Relaxed).min(1))
    }

    fn GetBuffer(
        &self,
        data: *mut *mut u8,
        frames: *mut u32,
        flags: *mut u32,
        _position: *mut u64,
        _time: *mut u64,
    ) -> windows::core::Result<()> {
        // SAFETY: drain supplies all three required out pointers.
        unsafe {
            *data = std::ptr::null_mut();
            *frames = 1;
            *flags = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;
        }
        Ok(())
    }

    fn ReleaseBuffer(&self, _frames: u32) -> windows::core::Result<()> {
        self.left.fetch_sub(1, Ordering::Relaxed);
        self.stop.store(self.closing, Ordering::Release);
        Ok(())
    }
}

#[test]
fn a_device_is_read_until_it_is_empty_or_closed() {
    for (closing, packets) in [(false, 3), (true, 1)] {
        let stop = Arc::new(AtomicBool::new(false));
        let capture: IAudioCaptureClient = SilentDevice {
            left: AtomicU32::new(3),
            closing,
            stop: Arc::clone(&stop),
        }
        .into();
        let (tx, rx) = mpsc::channel();
        let (_pool, recycle) = mpsc::channel();
        let goes_on = drain(&capture, &tx, &recycle, &stop).unwrap();
        assert_eq!(goes_on, !closing);
        drop(tx);
        let got: Vec<_> = rx.iter().collect();
        assert_eq!(got.len(), packets, "closing: {closing}");
        assert!(
            got.iter()
                .all(|m| matches!(m, Msg::Packet(p) if p.samples == [0.0, 0.0]))
        );
    }
}

/// What the stub's microphone does when opened.
#[derive(Clone, Copy)]
enum Mic {
    Works,
    Missing,
    Denied,
}

/// What the test controls: the clock, default-device changes, failing opens and the
/// packets system sound delivers.
#[derive(Default)]
struct Script {
    clock: AtomicI64,
    changed: AtomicBool,
    system_failures: Mutex<u32>,
    feed: Mutex<VecDeque<Packet>>,
    mic_feed: Mutex<VecDeque<Packet>>,
    recycled: AtomicU32,
    hurried: AtomicU32,
    unsettled: AtomicBool,
}

struct Stub {
    mic: Mic,
    script: Arc<Script>,
}

/// A stream that delivers what the script feeds its source.
struct Fed {
    script: Arc<Script>,
    source: Source,
}

impl AudioStream for Fed {
    fn take(&mut self, out: &mut Vec<Packet>) -> Result<(), Silent> {
        let feed = match self.source {
            Source::SystemSound => &self.script.feed,
            Source::Microphone => &self.script.mic_feed,
        };
        out.extend(feed.lock().unwrap().drain(..));
        Ok(())
    }

    fn recycle(&mut self, buf: Vec<f32>) {
        if buf.capacity() > 0 {
            self.script.recycled.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn hurry(&mut self) {
        self.script.hurried.fetch_add(1, Ordering::SeqCst);
    }

    fn settled(&self) -> bool {
        !self.script.unsettled.load(Ordering::SeqCst)
    }
}

impl Endpoints for Stub {
    fn now(&self) -> Ticks {
        self.script.clock.load(Ordering::SeqCst)
    }
    fn open(&mut self, source: Source) -> Result<Box<dyn AudioStream>, Silent> {
        match (source, self.mic) {
            (Source::Microphone, Mic::Missing) => Err(Silent::NoDevice),
            (Source::Microphone, Mic::Denied) => Err(Silent::Blocked),
            (Source::Microphone, Mic::Works) => Ok(Box::new(Fed {
                script: Arc::clone(&self.script),
                source,
            })),
            (Source::SystemSound, _) => {
                let mut fails = self.script.system_failures.lock().unwrap();
                if *fails > 0 {
                    *fails -= 1;
                    return Err(Silent::NoDevice);
                }
                Ok(Box::new(Fed {
                    script: Arc::clone(&self.script),
                    source,
                }))
            }
        }
    }
    fn default_changed(&mut self, source: Source) -> bool {
        source == Source::SystemSound && self.script.changed.swap(false, Ordering::SeqCst)
    }
}

fn stub(mic: Mic) -> (Box<dyn Endpoints>, Arc<Script>) {
    let script = Arc::new(Script::default());
    let s = Stub {
        mic,
        script: Arc::clone(&script),
    };
    (Box::new(s), script)
}

fn working_sources(system: bool, mic: bool) -> (AudioCapture, Arc<Script>) {
    let (e, script) = stub(Mic::Works);
    (AudioCapture::open_with(e, system, mic), script)
}

fn send_mic(script: &Script, packet: Packet) {
    script.mic_feed.lock().unwrap().push_back(packet);
}

/// Reads up to `t` with the clock at `t`.
fn read_at(a: &mut AudioCapture, script: &Script, t: Ticks) -> Vec<f32> {
    script.clock.store(t, Ordering::SeqCst);
    a.read(t)
}

/// Clock time of frame `f` (exact for multiples of 3).
fn at(f: i64) -> Ticks {
    f * TICKS_PER_SECOND / i64::from(RATE)
}

fn packet(frame: i64, frames: usize, v: f32) -> Packet {
    Packet {
        time: Some(at(frame)),
        samples: vec![v; frames * 2],
    }
}

#[test]
fn a_missing_or_blocked_microphone_is_silent_not_an_error() {
    for (mic, silent) in [
        (Mic::Missing, Silent::NoDevice),
        (Mic::Denied, Silent::Blocked),
    ] {
        let (e, script) = stub(mic);
        let mut a = AudioCapture::open_with(e, true, true);
        assert_eq!(a.microphone_state(), AudioSourceState::Silent(silent));
        assert_eq!(a.system_state(), AudioSourceState::Active);
        assert_eq!(read_at(&mut a, &script, TICKS_PER_SECOND).len(), 96_000);
        assert!(a.lost_sound());
    }
}

#[test]
fn only_a_loss_during_kept_audio_survives_recovery() {
    for paused in [true, false] {
        let (mut a, script) = working_sources(true, false);
        let _ = read_at(&mut a, &script, TICKS_PER_SECOND);
        *script.system_failures.lock().unwrap() = 2;
        script.changed.store(true, Ordering::SeqCst);
        for t in [2 * TICKS_PER_SECOND, 2 * TICKS_PER_SECOND + GRACE] {
            script.clock.store(t, Ordering::SeqCst);
            if paused {
                a.discard_until(t);
            } else {
                let _ = a.read(t);
            }
            assert_eq!(a.lost_sound(), !paused);
        }
        script.changed.store(true, Ordering::SeqCst);
        let _ = read_at(&mut a, &script, 3 * TICKS_PER_SECOND + GRACE);
        assert_eq!(a.system_state(), AudioSourceState::Active);
        assert_eq!(a.lost_sound(), !paused);
    }
}

#[test]
fn device_change_that_comes_back_is_not_lost_sound() {
    let (mut a, script) = working_sources(true, false);
    // Windows drops the device before naming the new default: the first re-open fails.
    *script.system_failures.lock().unwrap() = 1;
    script.changed.store(true, Ordering::SeqCst);
    read_at(&mut a, &script, TICKS_PER_SECOND);
    assert_eq!(
        a.system_state(),
        AudioSourceState::Silent(Silent::DeviceChanged)
    );
    read_at(&mut a, &script, TICKS_PER_SECOND + RETRY);
    assert_eq!(a.system_state(), AudioSourceState::Active);
    assert!(!a.lost_sound());
}

#[test]
fn packets_land_by_their_time() {
    let (mut a, script) = working_sources(true, false);
    {
        let mut feed = script.feed.lock().unwrap();
        feed.push_back(packet(0, 480, 0.1));
        // 5 ms of jitter (240 frames): joined on at 480.
        feed.push_back(packet(720, 480, 0.2));
        // 25 ms gap: placed by its time at 2160, silence before.
        feed.push_back(packet(2160, 480, 0.3));
        // Time unknown (a timestamp error): joined on at 2640.
        feed.push_back(Packet {
            time: None,
            samples: vec![0.4; 480 * 2],
        });
    }
    let s = read_at(&mut a, &script, at(3120));
    assert_eq!(s.len(), 3120 * 2);
    let frame = |s: &[f32], f: usize| s[f * 2];
    for (first, last, value) in [
        (0, 479, 0.1),
        (480, 959, 0.2),
        (960, 2159, 0.0),
        (2160, 2639, 0.3),
        (2640, 3119, 0.4),
    ] {
        assert_eq!(frame(&s, first), value, "frame {first}");
        assert_eq!(frame(&s, last), value, "frame {last}");
    }
    {
        let mut feed = script.feed.lock().unwrap();
        // Wholly late: skipped.
        feed.push_back(packet(99, 480, 0.5));
        // Partly late (starts 39 frames before the read position): the rest lands.
        feed.push_back(packet(3081, 480, 0.6));
        // Eleven seconds ahead: a bad time, dropped.
        feed.push_back(packet(3120 + 11 * i64::from(RATE), 480, 0.7));
    }
    let s = read_at(&mut a, &script, at(3600));
    assert_eq!(s.len(), 480 * 2);
    assert_eq!(frame(&s, 0), 0.6);
    assert_eq!(frame(&s, 440), 0.6);
    assert_eq!(frame(&s, 441), 0.0);
    assert!(s.iter().all(|&v| v != 0.5 && v != 0.7));
    let s = read_at(&mut a, &script, at(3120 + 12 * i64::from(RATE)));
    assert!(s.iter().all(|&v| v == 0.0));
    let mut lane = Lane::new(Source::SystemSound);
    lane.buf = vec![0.5; 8];
    lane.head = 4;
    let packet = Packet {
        time: None,
        samples: vec![0.1, 0.2, 0.3],
    };
    lane.place(&packet, Some(1), 0);
    assert_eq!(lane.buf, [0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.1, 0.2]);
    assert_eq!(lane.next, Some(2));
}

#[test]
fn two_sources_are_added_and_held_at_both_ends() {
    let (mut a, script) = working_sources(true, true);
    let samples = |samples: &[f32]| Packet {
        time: Some(0),
        samples: samples.to_vec(),
    };
    let system = samples(&[-0.5, 0.5, -0.75, 0.75, -0.25, 0.25]);
    script.feed.lock().unwrap().push_back(system);
    send_mic(&script, samples(&[0.25, -0.75, -0.5, 0.5]));
    let mixed = read_at(&mut a, &script, at(480));
    assert_eq!(mixed[..8], [-0.25, -0.25, -1.0, 1.0, -0.25, 0.25, 0.0, 0.0]);
}

/// The microphone's lane shares the peak of the packets it placed, and only the
/// microphone's: system sound never moves it; off, it is 0.
#[test]
fn the_microphone_lane_shares_its_peak() {
    let (a, script) = working_sources(true, true);
    let level = MicLevel::default();
    let mut a = a.with_mic_level(level.clone());
    script.feed.lock().unwrap().push_back(packet(0, 480, 0.9));
    {
        let mut mic = script.mic_feed.lock().unwrap();
        mic.push_back(packet(0, 480, 0.1));
        let mut loud = packet(480, 480, 0.2);
        loud.samples[7] = -0.5;
        mic.push_back(loud);
    }
    read_at(&mut a, &script, at(960));
    assert_eq!(level.peak(), 0.5);
    // A pass without packets keeps it; a silent packet brings it to 0.
    read_at(&mut a, &script, at(1440));
    assert_eq!(level.peak(), 0.5);
    send_mic(&script, packet(1440, 480, 0.0));
    read_at(&mut a, &script, at(1920));
    assert_eq!(level.peak(), 0.0);
    send_mic(&script, packet(1920, 480, 0.3));
    read_at(&mut a, &script, at(2400));
    assert_eq!(level.peak(), 0.3);
    a.set_enabled_at(true, false, a.endpoints.now());
    assert_eq!(level.peak(), 0.0);
}

#[test]
fn mute_keeps_unmixed_samples_only_up_to_the_click() {
    for mute_mic in [true, false] {
        let (mut a, script) = working_sources(true, true);
        // The mixer is 300 ms behind. Both sources have more waiting than we read.
        let delta = i64::from(RATE) * 3 / 10;
        let click = 480 + delta;
        for (feed, value) in [(&script.feed, 0.25), (&script.mic_feed, 0.5)] {
            feed.lock()
                .unwrap()
                .push_back(packet(0, click as usize + 480, value));
        }
        assert_eq!(read_at(&mut a, &script, at(480)), vec![0.75; 960]);
        script.clock.store(at(click), Ordering::SeqCst);
        a.set_enabled_at(mute_mic, !mute_mic, a.endpoints.now());
        let mixed = read_at(&mut a, &script, at(click + 480));
        let (before, after) = mixed.split_at(delta as usize * 2);
        assert!(
            before.iter().all(|&x| x == 0.75),
            "lost the end of the word"
        );
        let remaining = if mute_mic { 0.25 } else { 0.5 };
        assert_eq!(after, vec![remaining; 960]);
    }
}

#[test]
fn a_delayed_mute_cuts_queued_packets_and_leaves_a_gap_until_unmute() {
    let (mut a, script) = working_sources(false, true);
    send_mic(&script, packet(0, 480, 0.25));
    assert!(a.read(0).is_empty());
    send_mic(&script, packet(480, 480, 0.5));
    send_mic(&script, packet(960, 480, 1.0));
    script.clock.store(at(1440), Ordering::SeqCst);
    a.set_enabled_at(false, false, at(720));
    assert_eq!(a.microphone_state(), AudioSourceState::Silent(Silent::Off));
    a.set_enabled_at(false, true, a.endpoints.now());
    send_mic(&script, packet(1440, 480, 0.125));
    let samples = read_at(&mut a, &script, at(1920));
    assert_eq!(samples.len(), 3840);
    assert!(samples[..960].iter().all(|&x| x == 0.25));
    assert!(samples[960..1440].iter().all(|&x| x == 0.5));
    assert!(samples[1440..2880].iter().all(|&x| x == 0.0));
    assert!(samples[2880..].iter().all(|&x| x == 0.125));
}

#[test]
fn a_stale_packet_cannot_shift_the_next_one_across_unmute() {
    for timed in [true, false] {
        let (mut a, script) = working_sources(false, false);
        script.clock.store(at(1440), Ordering::SeqCst);
        a.set_enabled_at(false, true, a.endpoints.now());
        send_mic(&script, packet(960, 240, 1.0));
        let mut first = packet(1440, 480, 0.25);
        if !timed {
            first.time = None;
        }
        send_mic(&script, first);
        let samples = read_at(&mut a, &script, at(1920));
        assert!(samples[..2880].iter().all(|&x| x == 0.0));
        assert_eq!(samples[2880..], [0.25; 960]);
    }
}

#[test]
fn the_sound_is_in_once_it_reaches_the_stop_time_or_its_source_is_quiet() {
    let (mut a, script) = working_sources(false, true);
    let quiet = TICKS_PER_SECOND / 20;
    // The microphone's packets reach frame 4800 (100 ms); the stop is at 110 ms.
    send_mic(&script, packet(0, 4800, 0.1));
    script.clock.store(at(4800), Ordering::SeqCst);
    assert!(a.caught_up(at(4800), quiet), "reached exactly");
    assert!(!a.caught_up(at(5280), quiet), "10 ms still to come");
    send_mic(&script, packet(4800, 480, 0.1));
    script.clock.store(at(5280), Ordering::SeqCst);
    assert!(a.caught_up(at(5280), quiet), "the last packet came");
    // Nothing more comes: idle once `quiet` has passed since the last packet.
    assert!(!a.caught_up(at(6000), quiet));
    script.clock.store(at(5280) + quiet, Ordering::SeqCst);
    assert!(a.caught_up(at(6000), quiet));
    // The sound read up to the stop time is whole.
    let s = a.read(at(5280));
    assert_eq!(s.len(), 5280 * 2);
    assert!(s.iter().all(|&v| v == 0.1));
}

#[test]
fn a_hurried_source_is_quiet_only_once_it_handed_over_what_it_held() {
    let (mut a, script) = working_sources(true, false);
    let quiet = TICKS_PER_SECOND / 20;
    script.clock.store(at(48_000), Ordering::SeqCst);
    a.hurry();
    assert_eq!(script.hurried.load(Ordering::SeqCst), 1);
    // Nothing came for a second, but the hurried thread has not drained yet.
    script.unsettled.store(true, Ordering::SeqCst);
    assert!(!a.settled());
    assert!(!a.caught_up(at(48_000), quiet));
    script.unsettled.store(false, Ordering::SeqCst);
    assert!(a.settled());
    assert!(a.caught_up(at(48_000), quiet));
    // A source re-opened after the hurry is hurried too.
    script.changed.store(true, Ordering::SeqCst);
    a.caught_up(at(48_000), quiet);
    assert_eq!(script.hurried.load(Ordering::SeqCst), 2);
}

#[test]
fn discard_until_advances_timeline_and_updates_mic_level_without_mixing() {
    let (a, script) = working_sources(true, true);
    let level = MicLevel::default();
    let mut a = a.with_mic_level(level.clone());
    script.feed.lock().unwrap().push_back(packet(0, 480, 0.25));
    script.feed.lock().unwrap().push_back(packet(480, 480, 0.5));
    send_mic(&script, packet(0, 480, -0.75));
    script.clock.store(at(480), Ordering::SeqCst);
    a.discard_until(at(480));
    assert_eq!(level.peak(), 0.75);
    // The next read starts right at frame 480 and returns only the second packet.
    let s = read_at(&mut a, &script, at(960));
    assert_eq!(s.len(), 480 * 2);
    assert!(s.iter().all(|&v| v == 0.5));
}
