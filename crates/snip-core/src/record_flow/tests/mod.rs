use super::*;

mod clips;
mod helper;

// Recording jobs require a path without parent components.
fn record_path(tag: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("target")
        .join("tmp")
        .join(format!("record-{tag}"))
}

fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn zone(zone: Rect) -> RecordSelection {
    RecordSelection::Zone {
        zone,
        monitors: vec![r(0, 0, 1920, 1080)],
    }
}

fn quiet_recorder() -> Recorder {
    Recorder::new(
        Box::new(|_| Err(snip_win::WinError::new("none", 1))),
        "pipe".into(),
        Vec::new(),
        Arc::new(|_| {}),
    )
}

fn finished(stopped: StopReason, without_sound: bool, opened: bool) -> RecState {
    RecState::Finished {
        job_id: None,
        path: PathBuf::from("clip.mp4"),
        duration_ms: 4000,
        stopped,
        without_sound,
        thumbnail: None,
        opened,
    }
}

/// A recorder whose launcher counts its starts and hands out stand-in helpers, its events
/// on a channel, and a stand-in helper's pipe that passes on each request it gets.
struct Ahead {
    recorder: Recorder,
    starts: Arc<std::sync::Mutex<u32>>,
    events: mpsc::Receiver<VideoEvent>,
    requests: mpsc::Receiver<VideoRequest>,
    _exits: Arc<std::sync::Mutex<Vec<mpsc::Sender<u32>>>>,
    _server: snip_ipc::Server,
}

/// Only the simulated helper sees the job. No desktop or audio capture.
pub(crate) fn next_job_audio(settings: &Settings, data: &Path) -> (bool, bool) {
    let mut a = Ahead::new("settings-audio");
    let mut settings = settings.clone();
    settings.recording.auto_save = false;
    a.start_zone(&settings, data);
    let VideoRequest::Start { job } = a.next_request() else {
        panic!("no job sent");
    };
    let _ = a.recorder.on_state(RecState::Discarded);
    (job.microphone, job.system_sound)
}

impl Ahead {
    fn new(test: &str) -> Ahead {
        let core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-{test}", std::process::id());
        let (req_tx, requests) = mpsc::channel();
        let req_tx = std::sync::Mutex::new(req_tx);
        let server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&core_pipe),
            move |r| {
                let _ = req_tx.lock().unwrap().send(r);
                VideoReply::Ok
            },
        )
        .unwrap();
        let starts = Arc::new(std::sync::Mutex::new(0));
        let exits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (counted, kept) = (Arc::clone(&starts), Arc::clone(&exits));
        let (ev_tx, events) = mpsc::channel();
        let ev_tx = std::sync::Mutex::new(ev_tx);
        let recorder = Recorder::new(
            Box::new(move |_| {
                *counted.lock().unwrap() += 1;
                let (tx, rx) = mpsc::channel();
                kept.lock().unwrap().push(tx);
                Ok(VideoChild::simulated(rx))
            }),
            core_pipe,
            Vec::new(),
            Arc::new(move |e| {
                let _ = ev_tx.lock().unwrap().send(e);
            }),
        );
        Ahead {
            recorder,
            starts,
            events,
            requests,
            _exits: exits,
            _server: server,
        }
    }

    #[track_caller]
    fn start_zone(&mut self, settings: &Settings, data: &Path) {
        let selection = zone(r(0, 0, 400, 300));
        assert_eq!(
            self.recorder
                .start(settings, data, "s", selection, RecordOptions::default()),
            Ok(())
        );
    }

    fn starts(&self) -> u32 {
        *self.starts.lock().unwrap()
    }

    /// Hands the next launch's result to the recorder, as Core's UI thread does.
    fn take_launch(&mut self) {
        let wait = Duration::from_secs(5);
        loop {
            match self.events.recv_timeout(wait) {
                Ok(VideoEvent::Launched { child, result }) => {
                    assert!(self.recorder.on_launched(child, result).is_empty());
                    return;
                }
                Ok(_) => {}
                Err(e) => panic!("no launch: {e}"),
            }
        }
    }

    /// Both launch paths take a serial before starting any work.
    #[track_caller]
    fn no_launch_since(&self, serial: u64) {
        assert_eq!(self.recorder.serial, serial);
        assert!(self.recorder.launching.is_none());
        assert!(
            !self
                .events
                .try_iter()
                .any(|e| matches!(e, VideoEvent::Launched { .. }))
        );
    }

    /// The sender handles one request at a time. Once this Report has a
    /// reply, any earlier requests have reached the stand-in first.
    #[track_caller]
    fn no_request(&self) {
        let (sent, reply) = mpsc::channel();
        send_to_helper(
            &self.recorder.core_pipe,
            VideoRequest::Report,
            move |r, _| {
                let _ = sent.send(r);
            },
        );
        let answer = reply
            .recv_timeout(Duration::from_secs(5))
            .expect("no reply to Report");
        assert_eq!(answer.expect("sending Report"), VideoReply::Ok);
        assert_eq!(
            self.requests.try_iter().collect::<Vec<_>>(),
            [VideoRequest::Report]
        );
    }

    /// The next request the stand-in helper got.
    fn next_request(&self) -> VideoRequest {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("no request reached the helper")
    }

    /// Hold the one sender in an earlier reply until the test has delivered the exit.
    fn hold_sender(&self) -> mpsc::Sender<()> {
        let (release, wait) = mpsc::channel();
        let (sent, reply) = mpsc::channel();
        send_to_helper(
            &self.recorder.core_pipe,
            VideoRequest::Report,
            move |r, _| {
                sent.send(r).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
            },
        );
        assert_eq!(
            reply.recv_timeout(Duration::from_secs(5)).unwrap(),
            Ok(VideoReply::Ok)
        );
        assert_eq!(self.next_request(), VideoRequest::Report);
        release
    }
}
