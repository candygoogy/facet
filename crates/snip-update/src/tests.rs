//! All HTTP in this target is hard-wired to loopback. Signed with a discarded
//! throwaway key (fixtures/generate.py). Never start Setup or contact Core.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use proptest::prelude::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const VERSION: &str = "1.2.3";
const KEY: &str = include_str!("../fixtures/test.pub");
const SIGNED: &str = include_str!("../fixtures/valid.minisig");
const PAYLOAD: &[u8] = b"test installer";

/// For a job or a server that never answers. A busy PC can hold up either for seconds, so
/// only the test of the deadline itself has a short one.
const STUCK: Duration = Duration::from_secs(30);

struct Site {
    port: u16,
    dir: PathBuf,
    done: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

enum Response {
    Ok(Vec<u8>),
    Raw(String),
    RedirectAfterOff,
    Stall,
    Pending(mpsc::Sender<()>),
}

fn ok(bytes: impl AsRef<[u8]>) -> Response {
    Response::Ok(bytes.as_ref().to_vec())
}

fn json() -> String {
    format!(
        r#"{{"tag_name":"v1.2.3","draft":false,"prerelease":false,"assets":[
        {{"name":"facet-setup-1.2.3.exe","size":{}}},
        {{"name":"SHA256SUMS.txt","size":88}},
        {{"name":"SHA256SUMS.txt.minisig","size":278}}]}}"#,
        PAYLOAD.len()
    )
}

fn sums(prefix: &str) -> String {
    let digest: String = release::hash(PAYLOAD)
        .unwrap()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{digest}  {prefix}facet-setup-1.2.3.exe\n")
}

fn responses() -> Vec<Response> {
    vec![ok(json()), ok(sums("")), ok(SIGNED)]
}

impl Site {
    fn new(replies: Vec<Response>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let dir = std::path::absolute(root).unwrap().join("tmp").join(format!(
            "facet-update-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.toml");
        fs::write(&settings, "[general]\nonline = \"on\"").unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // Wait for shutdown between accepts, even if the client never connects.
        // A wake-up connection can race a closed listener and wait for a TCP timeout.
        listener.set_nonblocking(true).unwrap();
        let (done, stop) = mpsc::channel();
        let worker = thread::spawn(move || {
            for reply in replies {
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            match stop.recv_timeout(Duration::from_millis(2)) {
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                _ => return,
                            }
                        }
                        Err(e) => panic!("test server accept failed: {e}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(STUCK)).unwrap();
                let mut lines = BufReader::new(&socket).lines();
                let Some(request) = lines.next() else {
                    return;
                };
                let request = request.unwrap();
                assert!(request.starts_with("GET /"));
                assert!(
                    request.contains("/candygoogy/facet/")
                        || request.contains("/github-production-release-asset/")
                        || request.contains("/another-layout/")
                );
                let mut agent = false;
                for line in lines {
                    let line = line.unwrap().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    assert!(!line.starts_with("cookie:") && !line.contains("authorization:"));
                    if line.starts_with("user-agent:") {
                        assert_eq!(line, "user-agent: facet");
                        agent = true;
                    }
                }
                assert!(agent);
                let reply = if matches!(reply, Response::RedirectAfterOff) {
                    fs::write(&settings, "[general]\nonline = \"off\"").unwrap();
                    redirect(CDN)
                } else {
                    reply
                };
                match reply {
                    Response::RedirectAfterOff => unreachable!(),
                    Response::Ok(bytes) => {
                        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nSet-Cookie: id=abc\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                        let _ = socket.write_all(&bytes);
                    }
                    Response::Raw(data) => {
                        let _ = socket.write_all(data.as_bytes());
                    }
                    Response::Stall => {
                        let _ =
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{");
                        if stop.recv_timeout(STUCK).is_ok() {
                            return;
                        }
                    }
                    Response::Pending(started) => {
                        started.send(()).unwrap();
                        if stop.recv_timeout(STUCK).is_ok() {
                            return;
                        }
                    }
                }
            }
        });
        Self {
            port,
            dir,
            done,
            worker: Some(worker),
        }
    }

    fn updater(&self) -> Updater<'static> {
        Updater {
            cache: Cache::open(self.dir.clone()).unwrap(),
            http: Http {
                port: self.port,
                deadline: Some(STUCK),
            },
            current: [1, 2, 2],
            keys: &[KEY],
            progress: Progress::new(self.dir.join("settings.toml")),
        }
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = self.done.send(());
        let result = self.worker.take().map(thread::JoinHandle::join);
        let _ = fs::remove_dir_all(&self.dir);
        if !thread::panicking()
            && let Some(result) = result
        {
            result.unwrap();
        }
    }
}

fn rejected(replies: Vec<Response>, expected: Failure) {
    let site = Site::new(replies);
    let updater = site.updater();
    assert_eq!(updater.run(Job::Check, 7), Err(expected));
    assert!(!site.dir.join(OFFER).exists() && !site.dir.join(SETUP).exists());
}

#[test]
fn published_binary_mode_checksum() {
    let site = Site::new(vec![
        ok(json()),
        ok(sums("").replace("  facet-", " *facet-")),
        ok(include_str!("../fixtures/binary.minisig")),
    ]);
    assert_eq!(
        site.updater().check(1),
        Ok(State::Available {
            version: VERSION.into(),
            size: 14
        })
    );
}

#[test]
fn wrong_signature_and_unknown_key() {
    rejected(
        vec![
            ok(json()),
            ok(sums("").replace("facet", "facEt")),
            ok(SIGNED),
        ],
        Failure::Signature,
    );
    let site = Site::new(responses());
    let mut updater = site.updater();
    updater.keys = &release::KEYS;
    assert_eq!(updater.check(0), Err(Failure::Signature));
}

#[test]
fn signed_older_and_equal_versions_never_download() {
    for current in [[1, 2, 3], [1, 3, 0]] {
        let site = Site::new(responses());
        let mut u = site.updater();
        u.current = current;
        let result = u.check(42);
        if current == [1, 2, 3] {
            assert_eq!(result, Ok(State::UpToDate { checked: 42 }));
        } else {
            assert_eq!(result, Err(Failure::NotNewer));
        }
        let offer = Offer {
            version: VERSION.into(),
            sums: sums(""),
            signature: SIGNED.into(),
            size: 14,
        };
        u.cache
            .store(OFFER, &serde_json::to_vec(&offer).unwrap())
            .unwrap();
        assert_eq!(u.download(VERSION.into(), || {}), Err(Failure::NotNewer));
        assert!(!site.dir.join(SETUP).exists());
    }
}

#[test]
fn prerelease_draft_and_garbage_json() {
    for bad in [
        json().replace("false", "true"),
        json().replace("v1.2.3", "v1.2.3-rc1"),
    ] {
        rejected(vec![ok(bad)], Failure::Prerelease);
    }
    rejected(vec![ok("[]junk")], Failure::InvalidRelease);
}

#[test]
fn path_in_api_or_signed_filename() {
    rejected(
        vec![ok(json().replace("facet-setup", "../facet-setup"))],
        Failure::InvalidRelease,
    );
    rejected(
        vec![
            ok(json()),
            ok(sums("../")),
            ok(include_str!("../fixtures/path.minisig")),
        ],
        Failure::InvalidRelease,
    );
}

fn download_error(response: Response, expected: &[Failure], full: bool) {
    let mut replies = responses();
    replies.push(response);
    let site = Site::new(replies);
    let mut u = site.updater();
    u.cache.full = full;
    u.run(Job::Check, 0).unwrap();
    let error = u.run(Job::Download(VERSION.into()), 1).unwrap_err();
    assert!(expected.contains(&error), "{error:?}");
    assert!(!site.dir.join(SETUP).exists() && !site.dir.join("pending").exists());
}

#[test]
fn wrong_hash_cut_off_and_disk_full() {
    download_error(ok(b"TEST installer"), &[Failure::Hash], false);
    download_error(ok(b"test"), &[Failure::Truncated], false);
    download_error(
        Response::Raw("HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\ntest".into()),
        &[Failure::Truncated, Failure::Network],
        false,
    );
    download_error(ok(PAYLOAD), &[Failure::Disk], true);
}

#[test]
fn too_large_advertised_and_streamed() {
    rejected(
        vec![
            ok(json().replace("\"size\":14", "\"size\":134217729")),
            ok(sums("")),
            ok(SIGNED),
        ],
        Failure::TooLarge,
    );
    download_error(
        Response::Raw("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ntest installer!".into()),
        &[Failure::TooLarge],
        false,
    );
}

#[test]
fn endless_response_has_a_whole_job_deadline() {
    let site = Site::new(vec![Response::Stall]);
    let mut u = site.updater();
    u.http.deadline = Some(Duration::from_millis(250));
    assert_eq!(u.check(0), Err(Failure::Timeout));
}

fn redirect(url: &str) -> Response {
    Response::Raw(format!(
        "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\n\r\n"
    ))
}

const CDN: &str = "https://release-assets.githubusercontent.com/github-production-release-asset/1484425222/67db7f3a-74c6-478e-853c-171e2cb50142?x=1";

#[test]
fn rejects_other_hosts_http_and_second_hops() {
    for bad in [
        CDN.replace("https:", "http:"),
        CDN.replace(".com/", ".com.example/"),
        CDN.replace(".com/", ".com@evil/"),
        CDN.replace(".com/", ".com:8443/"),
        CDN.replace("https://release-assets.", "https://"),
        CDN.replace("https://release-assets.", "https://evil.example/."),
        CDN.replace("https://release-assets.", "https://user@release-assets."),
        CDN.replace("https://release-assets.", "https://a.release-assets."),
        CDN.replace("?x=1", "?x=1\\y"),
    ] {
        rejected(vec![ok(json()), redirect(&bad)], Failure::Redirect);
    }
    rejected(
        vec![ok(json()), redirect(CDN), redirect(CDN)],
        Failure::Redirect,
    );
}

/// GitHub has renamed its download servers before. The signature makes a file safe, so a new
/// name or path there must not strand the updaters already installed.
#[test]
fn another_github_download_server_is_followed() {
    let moved = "https://objects-2.githubusercontent.com/another-layout/1?sig=a%2Bb";
    let site = Site::new(vec![
        ok(json()),
        redirect(moved),
        ok(sums("")),
        redirect(moved),
        ok(SIGNED),
    ]);
    assert!(site.updater().check(0).is_ok());
}

#[test]
fn two_updaters_and_daily_limit() {
    let site = Site::new(responses());
    let u = site.updater();
    assert!(matches!(Cache::open(site.dir.clone()), Err(Failure::Busy)));
    u.run(Job::Daily, 10).unwrap();
    assert!(u.due(9), "the clock moved back");
    assert!(!u.due(86409));
    assert!(u.due(86410));
    u.run(Job::Daily, 86409).unwrap(); // server is gone
    assert_eq!(u.run(Job::Check, 86409), Err(Failure::Network));
    assert!(!u.due(86410));
}

#[test]
fn failed_and_cancelled_jobs_keep_the_last_offer() {
    let mut replies = responses();
    replies.push(ok(b"TEST installer"));
    let site = Site::new(replies);
    site.updater().run(Job::Check, 7).unwrap();
    for reason in [Failure::Hash, Failure::Cancelled] {
        let u = site.updater();
        if reason == Failure::Cancelled {
            u.progress.answer(Request::Cancel);
            let before = u.cache.load(OFFER).unwrap();
            assert_eq!(
                u.finish_check(State::UpToDate { checked: 8 }, || u.cache.remove(OFFER)),
                Err(Failure::Cancelled)
            );
            assert_eq!(u.cache.load(OFFER).unwrap(), before);
        }
        assert_eq!(u.run(Job::Download(VERSION.into()), 8), Err(reason));
        drop(u);
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(site.dir.join(STATE)).unwrap()).unwrap();
        assert_eq!(saved["offer"]["version"], VERSION);
        assert_eq!(saved["offer"]["size"], 14);
        assert_eq!(saved["offer"]["ready"], false);
        if reason == Failure::Hash {
            assert_eq!(saved["state"]["reason"], "Hash");
        } else {
            assert_eq!(saved["state"]["type"], "Cancelled");
        }
    }
    // The failed job can name a different version from the offer we kept.
    for (job, kind, version) in [
        (Job::Download("1.2.4".into()), "Download", "1.2.4"),
        (Job::Install(VERSION.into()), "Install", VERSION),
        (Job::Check, "Check", env!("CARGO_PKG_VERSION")),
    ] {
        assert!(site.updater().run(job, 8).is_err());
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(site.dir.join(STATE)).unwrap()).unwrap();
        assert_eq!(saved["failed"]["job"], kind);
        assert_eq!(saved["failed"]["version"], version);
        assert_eq!(saved["offer"]["version"], VERSION);
    }
}

#[test]
fn queued_request_needs_current_consent() {
    for value in [
        None,
        Some(""),
        Some("online = \"on\""),
        Some("[general]\nonline = true"),
        Some("[general]\nonline = \"off\""),
        Some("[general]\nonline = \"On\""),
        Some("[general]\nonline = \"on\"\n["),
    ] {
        let site = Site::new(responses());
        let u = site.updater();
        let file = site.dir.join("settings.toml");
        match value {
            Some(text) => fs::write(file, text).unwrap(),
            None => fs::remove_file(file).unwrap(),
        }
        assert_eq!(u.run(Job::Check, 7), Err(Failure::Cancelled), "{value:?}");
        assert!(!site.dir.join(ATTEMPT).exists());
    }
}

#[test]
fn off_stops_a_redirect_and_a_stalled_receive_without_a_window() {
    rejected(
        vec![ok(json()), Response::RedirectAfterOff],
        Failure::Cancelled,
    );

    let (started, request) = mpsc::channel();
    let mut replies = responses();
    replies.push(Response::Pending(started));
    let site = Site::new(replies);
    let u = site.updater();
    u.run(Job::Check, 7).unwrap();
    let job = thread::spawn(move || u.run(Job::Download(VERSION.into()), 8));
    request.recv_timeout(STUCK).unwrap();
    fs::write(
        site.dir.join("settings.toml"),
        "[general]\nonline = \"off\"",
    )
    .unwrap();
    assert_eq!(job.join().unwrap(), Err(Failure::Cancelled));
    assert!(!site.dir.join(SETUP).exists() && !site.dir.join("pending").exists());
}

#[test]
fn detached_transfer_rechecks_after_the_pipe_closes() {
    let mut replies = responses();
    replies.push(ok(PAYLOAD));
    let site = Site::new(replies);
    let u = site.updater();
    u.run(Job::Check, 7).unwrap();
    u.cache.store(SETUP, b"prior package").unwrap();
    let result = u.run_until_close(Job::Download(VERSION.into()), 8, || {
        assert_eq!(fs::read(site.dir.join("pending")).unwrap(), PAYLOAD);
        fs::remove_file(site.dir.join("settings.toml")).unwrap();
    });
    assert_eq!(result, Err(Failure::Cancelled));
    assert!(!site.dir.join("pending").exists());
    assert_eq!(fs::read(site.dir.join(SETUP)).unwrap(), b"prior package");
    assert_eq!(*u.progress.state(), State::Cancelled);
}

#[test]
fn missing_offer_requires_a_new_check() {
    let site = Site::new(responses());
    let u = site.updater();
    u.run(Job::Check, 7).unwrap();
    u.cache.remove(OFFER).unwrap();
    assert_eq!(
        u.run(Job::Download(VERSION.into()), 8),
        Err(Failure::Changed)
    );
}

#[test]
fn no_network() {
    let mut site = Site::new(vec![]);
    site.worker.take().unwrap().join().unwrap();
    assert_eq!(site.updater().check(1), Err(Failure::Network));
}

#[test]
fn stale_download_keeps_the_verified_package() {
    let site = Site::new(responses());
    let u = site.updater();
    u.run(Job::Check, 7).unwrap();
    u.cache.store(SETUP, PAYLOAD).unwrap();
    assert_eq!(
        u.run(Job::Download("1.2.4".into()), 8),
        Err(Failure::Changed)
    );
    u.cache
        .verified(PAYLOAD.len() as u64, release::hash(PAYLOAD).unwrap())
        .unwrap();
}

#[test]
fn cancelling_over_the_pipe_stops_a_stalled_download_and_cleans_up() {
    let (started, request) = mpsc::channel();
    let mut replies = responses();
    replies.push(Response::Pending(started));
    let site = Site::new(replies);
    let u = site.updater();
    u.check(42).unwrap();
    let name = format!(
        "{}-update",
        snip_ipc::session_pipe_name(Some(&site.dir)).unwrap()
    );
    let progress = u.progress.clone();
    let _server =
        snip_ipc::Server::listen_as::<UpdateProtocol>(&name, move |r| progress.answer(r)).unwrap();
    let job = thread::spawn(move || u.run(Job::Download(VERSION.into()), 43));
    request.recv_timeout(STUCK).unwrap();
    let send = |r| snip_ipc::send_as::<UpdateProtocol>(&name, &r, 1000).unwrap();
    assert!(matches!(
        send(Request::Status),
        State::Downloading { size: 14, .. }
    ));
    assert_eq!(send(Request::Cancel), State::Cancelled);
    assert_eq!(job.join().unwrap(), Err(Failure::Cancelled));
    assert!(!site.dir.join(SETUP).exists() && !site.dir.join("pending").exists());

    // The same cancellation at the end of the last read, while the pipe drains.
    let mut replies = responses();
    replies.extend([ok(PAYLOAD), ok(PAYLOAD), ok(PAYLOAD)]);
    let site = Site::new(replies);
    let u = site.updater();
    u.run(Job::Check, 7).unwrap();
    u.cache.store(SETUP, PAYLOAD).unwrap();
    let result = u.run_until_close(Job::Download(VERSION.into()), 8, || {
        assert_eq!(fs::read(site.dir.join("pending")).unwrap(), PAYLOAD);
        assert_eq!(u.progress.answer(Request::Cancel), State::Cancelled);
    });
    assert_eq!(result, Err(Failure::Cancelled));
    assert!(!site.dir.join("pending").exists());
    u.cache
        .verified(PAYLOAD.len() as u64, release::hash(PAYLOAD).unwrap())
        .unwrap();
    drop(u);
    let u = site.updater();
    u.run(Job::Download(VERSION.into()), 9).unwrap();
    assert!(!site.dir.join("pending").exists());
    u.cache
        .verified(PAYLOAD.len() as u64, release::hash(PAYLOAD).unwrap())
        .unwrap();

    // A changed file must never replace a previously verified installer.
    let result = u.run_until_close(Job::Download(VERSION.into()), 10, || {
        fs::write(site.dir.join("pending"), b"fake installer").unwrap();
    });
    assert_eq!(result, Err(Failure::Hash));
    assert!(!site.dir.join("pending").exists());
    assert_eq!(fs::read(site.dir.join(SETUP)).unwrap(), PAYLOAD);
}

#[test]
fn signed_release_waits_and_hands_off_the_locked_file_only_on_install() {
    let site = Site::new(vec![
        ok(json()),
        redirect(CDN),
        ok(sums("")),
        ok(SIGNED),
        ok(PAYLOAD),
    ]);
    let mut u = site.updater();
    u.keys = &[release::KEYS[0], KEY];
    assert_eq!(
        u.check(1),
        Ok(State::Available {
            version: VERSION.into(),
            size: 14
        })
    );
    assert!(!site.dir.join(SETUP).exists());
    assert_eq!(u.download("1.2.4".into(), || {}), Err(Failure::Changed));
    u.run(Job::Download(VERSION.into()), 2).unwrap();
    assert_eq!(
        u.progress.answer(Request::Status),
        State::Ready {
            version: VERSION.into()
        }
    );
    let mut calls = 0;
    let state = u.install(
        VERSION.into(),
        || {
            calls += 1;
            Ok(match calls {
                1 => Permission::Recording,
                2 => {
                    assert!(matches!(
                        *u.progress.state(),
                        State::WaitingForRecording { .. }
                    ));
                    Permission::Picture
                }
                _ => {
                    assert!(matches!(
                        *u.progress.state(),
                        State::WaitingForPicture { .. }
                    ));
                    Permission::Ready
                }
            })
        },
        |cache, _| {
            let path = cache.dir.join(SETUP);
            assert!(fs::write(&path, "other").is_err());
            assert!(fs::rename(&path, cache.dir.join("other")).is_err());
            assert!(fs::rename(&cache.dir, cache.dir.with_extension("other")).is_err());
            assert_eq!(fs::read(path).unwrap(), PAYLOAD);
            Ok(())
        },
    );
    assert_eq!(
        state,
        Ok(State::Installing {
            version: VERSION.into()
        })
    );
    assert_eq!(calls, 3);
}

#[test]
fn cancellation_and_substitution_between_clicks() {
    let mut replies = responses();
    replies.push(ok(PAYLOAD));
    let site = Site::new(replies);
    let u = site.updater();
    u.check(1).unwrap();
    u.run(Job::Download(VERSION.into()), 2).unwrap();
    let mut waiting = false;
    assert_eq!(
        u.install(
            VERSION.into(),
            || {
                if waiting {
                    assert_eq!(u.progress.answer(Request::Cancel), State::Cancelled);
                }
                waiting = true;
                Ok(Permission::Recording)
            },
            |_, _| Err(Failure::Install)
        ),
        Err(Failure::Cancelled)
    );
    drop(u);
    fs::write(site.dir.join(SETUP), b"fake installer").unwrap();
    assert_eq!(
        site.updater().install(
            VERSION.into(),
            || Ok(Permission::Ready),
            |_, _| Err(Failure::Install)
        ),
        Err(Failure::Hash)
    );
    assert!(!site.dir.join(SETUP).exists());
}

proptest! {
    #[test]
    fn version_roundtrip_and_forbidden_suffixes(parts: [u32;3], suffix in "[^0-9]{1,6}") {
        let text = format!("{}.{}.{}", parts[0], parts[1], parts[2]);
        prop_assert_eq!(release::version(&text), Ok(parts));
        prop_assert!(release::version(&(text + &suffix)).is_err());
    }
}
