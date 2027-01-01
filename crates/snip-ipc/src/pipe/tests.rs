use super::*;

#[test]
fn stack_reader_coalesces_small_frames_and_streams_large_frames() {
    let small = crate::frame::encode_message(&Request::FirstNotification);
    let mut r = StackReader::new(small.as_slice());
    assert_eq!(
        crate::decode_request(&crate::read_frame(&mut r).expect("small")),
        Ok(Request::FirstNotification)
    );

    let big_payload = "x".repeat(2048);
    let reply = Reply::Status {
        audio: None,
        paused: false,
        recording: false,
        hook_alive: true,
        version: big_payload,
        always: crate::Always::Off,
        failed_shortcuts: Vec::new(),
        first_run_done: true,
    };
    let encoded = crate::frame::encode_message(&reply);
    let mut r = StackReader::new(encoded.as_slice());
    assert_eq!(
        crate::decode_reply(&crate::read_frame(&mut r).expect("large")),
        Ok(reply)
    );
}

fn status() -> Reply {
    Reply::Status {
        audio: None,
        paused: false,
        recording: false,
        hook_alive: true,
        version: "test".into(),
        always: crate::Always::Off,
        failed_shortcuts: vec![],
        first_run_done: true,
    }
}

/// A sandboxed program of the same user (Low integrity) cannot open the pipe at all,
/// not even to read, so it cannot hold its places; this user's own programs still can.
#[test]
fn a_low_integrity_program_cannot_open_the_pipe() {
    let name = format!(r"\\.\pipe\snip-label-test-{}", std::process::id());
    let _server = Server::listen(&name, |_| status()).unwrap();
    let wide = HSTRING::from(name.as_str());
    let open_for = |access: u32| {
        // SAFETY: `wide` is NUL-terminated; a handle that opens is closed at once.
        unsafe {
            CreateFileW(
                &wide,
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        }
        .map(|h| drop(unsafe { OwnedHandle::from_raw_handle(h.0) }))
        .map_err(|e| e.code())
    };
    for access in [GENERIC_READ.0, GENERIC_WRITE.0] {
        let low = snip_names::with_low_integrity(|| open_for(access)).unwrap();
        assert_eq!(
            low,
            Err(ERROR_ACCESS_DENIED.to_hresult()),
            "access {access:#x}"
        );
    }
    assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
}

/// A launch above the server's level (an administrator terminal, and Core as it normally
/// runs) has its command taken, and learns only whether it was; anything else it sends
/// finds no server there.
#[test]
fn a_command_from_a_higher_level_is_taken_and_only_its_outcome_comes_back() {
    let name = format!(r"\\.\pipe\snip-command-test-{}", std::process::id());
    let _server = Server::listen(&name, |r| match r {
        Request::Quit => Reply::Refused {
            reason: "the server's words".into(),
        },
        _ => status(),
    })
    .unwrap();
    let mut higher = Identity::query_current().unwrap();
    higher.integrity += 0x1000;
    let command = |me: &Identity, r| send_command_from(me, &name, &r, 2000, |_| {});
    assert_eq!(command(&higher, Request::Status), Ok(Reply::Ok));
    assert_eq!(
        command(&higher, Request::Quit),
        Ok(Reply::Refused {
            reason: String::new()
        })
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    assert!(matches!(
        connect(&higher, &name, deadline, higher.integrity),
        Err(IpcError::NoServer)
    ));
    // At the server's own level the whole reply comes back.
    let same = Identity::current().unwrap();
    assert_eq!(command(same, Request::Status), Ok(status()));
}

/// What the Low integrity child of the test below is told to squat.
const CHILD_VAR: &str = "SNIP_TEST_LOW_SQUATTER";

/// Not a test of its own: run by the test below as its Low integrity child. It makes
/// the pipe name it is given first and keeps it for 20 s.
#[test]
#[ignore = "desktop: claims the pipe name at low integrity, started by the test `a_name_taken_first_by_a_low_integrity_program_does_not_stop_the_server`"]
fn low_integrity_squatter_child() {
    let Some(name) = std::env::var_os(CHILD_VAR) else {
        return;
    };
    let name = HSTRING::from(name.to_string_lossy().as_ref());
    // SAFETY: `name` is NUL-terminated and outlives the call; the handle is kept until
    // the process ends.
    let h = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            None,
        )
    };
    assert!(!h.is_invalid(), "the squatter could not make the name");
    std::thread::sleep(Duration::from_secs(20));
}

/// A program at Low integrity (or of another account) that made the pipe's name first
/// no longer keeps the server from listening: the server takes a name of its own and
/// clients find it.
#[test]
fn a_name_taken_first_by_a_low_integrity_program_does_not_stop_the_server() {
    let name = format!(r"\\.\pipe\snip-squat-test-{}", std::process::id());
    let exe = std::env::current_exe().unwrap();
    let _squatter = snip_names::LowChild::start(
        &exe,
        &[
            "--exact",
            "pipe::tests::low_integrity_squatter_child",
            "--ignored",
        ],
        CHILD_VAR,
        &name,
    )
    .unwrap();
    let wide = HSTRING::from(name.as_str());
    let end = Instant::now() + Duration::from_secs(20);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    while !unsafe { WaitNamedPipeW(&wide, 1) }.as_bool()
        && windows::core::Error::from_thread().code() != ERROR_SEM_TIMEOUT.to_hresult()
    {
        assert!(Instant::now() < end, "the squatter never made the name");
        std::thread::sleep(Duration::from_millis(20));
    }
    let server = Server::listen(&name, |_| status());
    assert!(server.is_ok(), "listen failed: {:?}", server.err());
    for _ in 0..3 {
        assert_eq!(send(&name, &Request::Status, 2000), Ok(status()));
    }
    drop(server);
    // Nothing trusted is left: what holds the name gets nothing.
    assert!(send(&name, &Request::Status, 500).is_err());
    assert!(send_command(&name, &Request::Status, 500, |_| {}).is_err());
}
