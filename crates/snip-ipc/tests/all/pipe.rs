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
    VideoRequest, encode_request, pipe_name, send, send_as,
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

/// A raw client end, as another program would open it.
fn raw_client(name: &str) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(name)
        .unwrap()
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
    let name = random_name();
    let _server = status_server(&name);
    let mut silent = raw_client(&name);
    let connected = Instant::now();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let ended = silent.read(&mut buf).map_or(true, |n| n == 0);
        let _ = tx.send((ended, connected.elapsed()));
    });
    // Closed by the server, never before the two seconds; the upper limit only stops a hang.
    let (ended, after) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(ended, "the server sent data to a silent client");
    assert!(
        after >= Duration::from_millis(1900),
        "closed after {after:?}"
    );
    assert_eq!(send(&name, &Request::Status, 5000), Ok(status()));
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
