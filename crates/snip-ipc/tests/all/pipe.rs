//! The pipe between the programs. Each test listens on a pipe name of its own, never on
//! the name of the user's Core.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snip_ipc::{
    Always, CoreProtocol, IpcError, Reply, Request, Server, VideoProtocol, VideoReply,
    VideoRequest, encode_request, pipe_name, send, send_as, send_as_if,
};

/// A name nobody else uses: this process, the time and a counter.
fn random_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        r"\\.\pipe\snip-test-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn status() -> Reply {
    Reply::Status {
        audio: None,
        paused: false,
        recording: false,
        hook_alive: true,
        version: "test".into(),
        always: Always::Off,
        failed_shortcuts: vec![],
        first_run_done: true,
    }
}

/// A server that answers `Status` with [`status`] and everything else with `Ok`.
fn status_server(name: &str) -> Server {
    Server::listen(name, |r| match r {
        Request::Status => status(),
        _ => Reply::Ok,
    })
    .unwrap()
}

#[test]
fn update_probe_distinguishes_a_live_caller_from_a_disconnected_one() {
    let pipe = random_name();
    let (tx, rx) = mpsc::channel();
    let _server = Server::listen_with_client::<CoreProtocol>(&pipe, move |_, probe| {
        let client = probe().unwrap();
        assert!(client.connected());
        tx.send(client).unwrap();
        Reply::Ok
    })
    .unwrap();
    assert_eq!(send(&pipe, &Request::Status, 2000), Ok(Reply::Ok));
    assert!(!rx.recv().unwrap().connected());
}

/// A raw client end, as another program would open it (retrying briefly if the listener
/// is between `ConnectNamedPipe` and creating the next instance).
fn raw_client(name: &str) -> std::fs::File {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
        {
            Ok(f) => return f,
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::yield_now();
            }
            Err(e) => panic!("raw_client open failed: {e}"),
        }
    }
}

/// True when the server closes `client` within `limit`: a read ends without data.
fn closed_within(mut client: std::fs::File, limit: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let _ = tx.send(client.read(&mut buf).map_or(true, |n| n == 0));
    });
    rx.recv_timeout(limit).unwrap_or(false)
}

#[test]
fn request_reaches_the_handler_and_the_reply_comes_back() {
    let name = random_name();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let _server = Server::listen(&name, move |r| {
        log.lock().unwrap().push(r);
        status()
    })
    .unwrap();
    assert_eq!(send(&name, &Request::Status, 5000), Ok(status()));
    assert_eq!(*seen.lock().unwrap(), vec![Request::Status]);
}

#[test]
fn name_contains_session_and_user() {
    assert_eq!(pipe_name(3, "S-1-5-21-1"), r"\\.\pipe\snip-3-S-1-5-21-1");
}

#[test]
fn junk_closes_the_connection_and_the_server_survives() {
    let name = random_name();
    let _server = status_server(&name);
    // 200 pseudo-random bytes (xorshift), the same in every run.
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let junk: Vec<u8> = (0..200)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let mut client = raw_client(&name);
    client.write_all(&junk).unwrap();
    assert!(
        closed_within(client, Duration::from_secs(3)),
        "the connection was not closed"
    );
    // A length that fits, then a body that is not a message: dropped at once, no reply.
    let mut client = raw_client(&name);
    client.write_all(&5u32.to_le_bytes()).unwrap();
    client.write_all(b"hello").unwrap();
    assert!(closed_within(client, Duration::from_secs(3)));
    assert_eq!(send(&name, &Request::Status, 5000), Ok(status()));
}

/// A crash of the windows helper affects nothing else. `facet-ui.exe` reaches Core
/// only through this pipe; when it dies, Windows closes its end, here half-way through a
/// request and again while a reply waits to be read. Core's server goes on serving.
#[test]
fn a_client_that_dies_mid_request_leaves_the_server_serving() {
    let name = random_name();
    let served = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&served);
    let _server = Server::listen(&name, move |r| {
        count.fetch_add(1, Ordering::Relaxed);
        match r {
            Request::Status => status(),
            _ => Reply::Ok,
        }
    })
    .unwrap();
    // A length that promises 64 bytes, then 3 of them, then the client is gone.
    let mut client = raw_client(&name);
    client.write_all(&64u32.to_le_bytes()).unwrap();
    client.write_all(b"abc").unwrap();
    drop(client);
    assert_eq!(send(&name, &Request::Status, 5000), Ok(status()));
    assert_eq!(
        served.load(Ordering::Relaxed),
        1,
        "the cut request never ran"
    );
    // A whole request, then gone before its reply is read.
    let mut client = raw_client(&name);
    client.write_all(&encode_request(&Request::Pause)).unwrap();
    drop(client);
    assert_eq!(send(&name, &Request::Status, 5000), Ok(status()));
}

#[test]
fn silent_client_is_dropped_after_two_seconds() {
    assert_eq!(snip_ipc::REQUEST_TIME, Duration::from_secs(2));
    let name = random_name();
    let _server = status_server(&name);
    check_silent_client(&name, Duration::from_millis(1900));
}

#[test]
fn silent_client_is_dropped_after_a_custom_timeout() {
    let timeout = Duration::from_millis(120);
    let name = random_name();
    let _server = Server::listen_within(&name, timeout, |r| match r {
        Request::Status => status(),
        _ => Reply::Ok,
    })
    .unwrap();
    check_silent_client(&name, Duration::from_millis(100));
}

fn check_silent_client(name: &str, minimum: Duration) {
    let mut silent = raw_client(name);
    let connected = Instant::now();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let ended = silent.read(&mut buf).map_or(true, |n| n == 0);
        let _ = tx.send((ended, connected.elapsed()));
    });
    // Closed by the server, never before the request timeout; the upper limit only stops a hang.
    let (ended, after) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(ended, "the server sent data to a silent client");
    assert!(after >= minimum, "closed after {after:?}");
    assert_eq!(send(name, &Request::Status, 5000), Ok(status()));
}

#[test]
fn no_server_is_reported() {
    let t = Instant::now();
    assert_eq!(
        send(&random_name(), &Request::Status, 3000),
        Err(IpcError::NoServer)
    );
    assert!(t.elapsed() < Duration::from_millis(3000));
}

#[test]
fn ten_clients_at_once() {
    let name = random_name();
    let _server = status_server(&name);
    let clients: Vec<_> = (0..10)
        .map(|_| {
            let name = name.clone();
            std::thread::spawn(move || send(&name, &Request::Status, 5000))
        })
        .collect();
    for c in clients {
        assert_eq!(c.join().unwrap(), Ok(status()));
    }
}

#[test]
fn a_name_that_exists_cannot_be_listened_on_again() {
    // FILE_FLAG_FIRST_PIPE_INSTANCE: nobody can make Core's name first and pose as Core.
    let name = random_name();
    let _first = status_server(&name);
    assert!(Server::listen(&name, |_| Reply::Ok).is_err());
}

#[test]
fn a_caller_can_decline_the_connected_server_before_sending() {
    let name = random_name();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let _server = Server::listen_as::<VideoProtocol>(&name, move |r| {
        log.lock().unwrap().push(r);
        VideoReply::Ok
    })
    .unwrap();
    let mut checked = None;
    let aborted = send_as_if::<VideoProtocol>(&name, &VideoRequest::Discard, 2000, |pid| {
        checked = Some(pid);
        false
    });
    assert_eq!(checked, Some(std::process::id()));
    assert_eq!(aborted, Err(IpcError::NoServer));
    let reply = send_as_if::<VideoProtocol>(&name, &VideoRequest::Report, 2000, |pid| {
        Some(pid) == checked
    });
    assert_eq!(reply, Ok(VideoReply::Ok));
    assert_eq!(*seen.lock().unwrap(), [VideoRequest::Report]);
}

#[test]
fn a_video_server_answers_a_video_client_and_not_a_core_client() {
    let name = random_name();
    let _server = Server::listen_as::<VideoProtocol>(&name, |r| match r {
        VideoRequest::Stop => VideoReply::Ok,
        _ => VideoReply::Refused {
            reason: "no".into(),
        },
    })
    .unwrap();
    assert_eq!(
        send_as::<VideoProtocol>(&name, &VideoRequest::Stop, 2000),
        Ok(VideoReply::Ok)
    );
    assert_eq!(
        send_as::<VideoProtocol>(&name, &VideoRequest::Discard, 2000),
        Ok(VideoReply::Refused {
            reason: "no".into()
        })
    );
    // Core's request is not one the helper knows: dropped with no reply.
    assert!(send_as::<CoreProtocol>(&name, &Request::Status, 2000).is_err());
}

#[test]
fn oversized_request_returns_too_large_and_leaves_server_healthy() {
    let name = random_name();
    let hits = Arc::new(AtomicU32::new(0));
    let hits_in = Arc::clone(&hits);
    let _server = Server::listen(&name, move |_| {
        hits_in.fetch_add(1, Ordering::Relaxed);
        status()
    })
    .unwrap();

    let huge = Request::OpenPicture {
        path: "a".repeat(snip_ipc::MAX_FRAME + 64),
    };
    let mut before_called = false;
    let err = snip_ipc::send_with(&name, &huge, 2000, |_| before_called = true);
    assert_eq!(err, Err(IpcError::TooLarge));
    assert!(
        !before_called,
        "must not grant foreground for an unsent oversized frame"
    );
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
}

#[test]
fn oversized_server_reply_closes_cleanly_without_panicking_worker() {
    let name = random_name();
    let threads = Arc::new(Mutex::new(Vec::new()));
    let threads_in = Arc::clone(&threads);
    let _server = Server::listen(&name, move |r| {
        threads_in.lock().unwrap().push(std::thread::current().id());
        match r {
            Request::Quit => Reply::Refused {
                reason: "e".repeat(snip_ipc::MAX_FRAME + 64),
            },
            _ => status(),
        }
    })
    .unwrap();

    // Warm one pooled worker thread, then trigger an oversized reply, then reuse the server.
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
    let err = send(&name, &Request::Quit, 2000);
    assert!(
        matches!(err, Err(IpcError::Truncated | IpcError::TooLarge)),
        "expected clean failure for oversized reply, got {err:?}"
    );
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
    let seen = threads.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(
        seen[0], seen[2],
        "oversized reply must not panic or kill the pooled worker thread"
    );
}

#[test]
fn non_utf8_path_request_fails_before_sending_empty_frame() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    let name = random_name();
    let _server = Server::listen_as::<VideoProtocol>(&name, |_| VideoReply::Ok).unwrap();
    // Unpaired UTF-16 surrogate: legal in Windows PathBuf, not valid JSON UTF-8.
    let bad_path = PathBuf::from(OsString::from_wide(&[0x0043, 0x003A, 0x005C, 0xD800]));
    let req = VideoRequest::OpenClip { path: bad_path };
    assert_eq!(
        send_as::<VideoProtocol>(&name, &req, 2000),
        Err(IpcError::NotJson)
    );
    assert_eq!(
        send_as::<VideoProtocol>(&name, &VideoRequest::Stop, 2000),
        Ok(VideoReply::Ok)
    );
}

#[test]
fn two_servers_starting_at_once_yield_exactly_one_winner() {
    use std::sync::Barrier;

    let name = random_name();
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let name = name.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            Server::listen(&name, |_| status())
        }));
    }
    let mut winners = Vec::new();
    for h in handles {
        if let Ok(s) = h.join().unwrap() {
            winners.push(s);
        }
    }
    assert_eq!(winners.len(), 1, "exactly one concurrent listener must win");
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
}

#[test]
fn late_reply_times_out_caller_flips_probe_and_server_recovers() {
    let name = random_name();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let (probe_tx, probe_rx) = mpsc::channel::<bool>();
    let _server = Server::listen_with_client::<CoreProtocol>(&name, move |r, probe| match r {
        Request::Pause => {
            let client = probe().unwrap();
            assert!(client.connected());
            let _ = gate_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
            let _ = probe_tx.send(client.connected());
            Reply::Ok
        }
        _ => status(),
    })
    .unwrap();

    let started = Instant::now();
    assert_eq!(send(&name, &Request::Pause, 250), Err(IpcError::Timeout));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timed-out send took too long: {:?}",
        started.elapsed()
    );
    let _ = gate_tx.send(());
    assert_eq!(
        probe_rx.recv_timeout(Duration::from_secs(3)),
        Ok(false),
        "client must appear disconnected after timeout"
    );
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
}

#[test]
fn server_stop_returns_promptly_while_client_is_silent() {
    let name = random_name();
    let server = status_server(&name);
    let _silent = raw_client(&name);
    let t0 = Instant::now();
    server.stop();
    assert!(
        t0.elapsed() < Duration::from_millis(1500),
        "Server::stop waited too long on a silent client: {:?}",
        t0.elapsed()
    );
}

#[test]
fn handler_panic_and_seeded_malformed_wire_frames_leave_server_healthy() {
    let seed: u64 = 0x51A0_1BC0_2026_1229;
    let mut state = seed;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let name = random_name();
    let _server = Server::listen(&name, |r| match r {
        Request::Quit => panic!("deliberate handler panic"),
        Request::Status => status(),
        _ => Reply::Ok,
    })
    .unwrap();

    // Handler panic closes the connection without poisoning the server.
    assert_eq!(send(&name, &Request::Quit, 2000), Err(IpcError::Truncated));
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));

    // Pipelined repeated frames on one connection: only the first is answered.
    let mut pipe = raw_client(&name);
    let f1 = encode_request(&Request::FirstNotification);
    let f2 = encode_request(&Request::Status);
    let mut both = Vec::with_capacity(f1.len() + f2.len());
    both.extend_from_slice(&f1);
    both.extend_from_slice(&f2);
    pipe.write_all(&both).unwrap();
    let body = snip_ipc::read_frame(&mut pipe).unwrap();
    assert_eq!(snip_ipc::decode_reply(&body), Ok(Reply::Ok));
    drop(pipe);

    // Seeded malformed / cut-off / oversized / unknown / wrong-protocol wire messages.
    for case in 0..32 {
        let mut client = raw_client(&name);
        match case % 6 {
            0 => {
                // Cut-off 1..3 byte header.
                let n = (next_u64() as usize % 3) + 1;
                let _ = client.write_all(&[0x10u8; 3][..n]);
            }
            1 => {
                // Oversized declared length (> MAX_FRAME).
                let len = (snip_ipc::MAX_FRAME as u32)
                    .saturating_add(1)
                    .saturating_add((next_u64() as u32) % 100_000);
                let _ = client.write_all(&len.to_le_bytes());
            }
            2 => {
                // Cut-off body.
                let declared = 32u32 + (next_u64() as u32 % 128);
                let sent = (next_u64() as usize) % (declared as usize);
                let mut buf = declared.to_le_bytes().to_vec();
                buf.extend((0..sent).map(|_| b'x'));
                let _ = client.write_all(&buf);
            }
            3 => {
                // Valid length, random non-JSON bytes.
                let len = (next_u64() as usize % 48) + 1;
                let mut buf = (len as u32).to_le_bytes().to_vec();
                buf.extend((0..len).map(|_| (next_u64() as u8) | 0x80));
                let _ = client.write_all(&buf);
            }
            4 => {
                // Unknown message tag (newer peer or wrong protocol).
                let payload = format!(r#"{{"type":"FutureOp{case}","v":{}}}"#, next_u64());
                let mut buf = (payload.len() as u32).to_le_bytes().to_vec();
                buf.extend_from_slice(payload.as_bytes());
                let _ = client.write_all(&buf);
            }
            _ => {
                // Known message with invalid field value.
                let payload = format!(
                    r#"{{"type":"Capture","mode":null,"delay_seconds":{}}}"#,
                    11 + (next_u64() % 200)
                );
                let mut buf = (payload.len() as u32).to_le_bytes().to_vec();
                buf.extend_from_slice(payload.as_bytes());
                let _ = client.write_all(&buf);
            }
        }
        drop(client);
    }

    assert_eq!(
        send(&name, &Request::Status, 2000),
        Ok(status()),
        "server stopped serving after seeded malformed frames (seed={seed:#x})"
    );
}
