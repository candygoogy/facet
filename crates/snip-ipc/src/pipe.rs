//! The named pipe between the programs: Core's [`Server`] and the client's [`send`].
//!
//! Only the current user can open the pipe. Its security descriptor grants access to the
//! user's SID alone, and remote clients are rejected (`PIPE_REJECT_REMOTE_CLIENTS`). The
//! server checks every connection again: the client's session before a byte is read, and
//! the client's user, from the client's own token (impersonated at the identification level
//! the client connects with), once the request has arrived and before it is decoded. The
//! client checks the server's process: same user, same session, and an integrity level no
//! lower than its own. The first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`,
//! so a server never shares a name another program created first, and the listener always
//! keeps one instance open, so the name stays Core's while it listens.
//!
//! A connection carries one request and one reply, then closes. A client that has not sent
//! its whole request within [`REQUEST_TIME`] is dropped; a request that does not decode is
//! dropped with no reply. Dropped connections are logged: the first at once, then at most
//! one line a minute with a count. Each connection is served on a thread of its own, at
//! most [`MAX_CONNECTIONS`] at once, with overlapped I/O, so every wait has a deadline and
//! [`Server::stop`] ends it.

use std::collections::VecDeque;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{error, warn};
use windows::Win32::Foundation::{
    E_FAIL, ERROR_ACCESS_DENIED, ERROR_BAD_PATHNAME, ERROR_FILE_NOT_FOUND,
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_NAME, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PATH_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT, GENERIC_READ,
    GENERIC_WRITE, HANDLE, HLOCAL, LocalFree, WAIT_EVENT, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    EqualSid, GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    IsValidSid, PSECURITY_DESCRIPTOR, PSID, RevertToSelf, SECURITY_ATTRIBUTES,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientSessionId, GetNamedPipeServerProcessId,
    GetNamedPipeServerSessionId, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, INFINITE, OpenProcess,
    OpenProcessToken, OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, PWSTR};

use crate::frame::{EncodedFrame, encode_message_small, read_frame_small};
use crate::{CoreProtocol, IpcError, Protocol, Reply, Request};

/// How long a client has to send its whole request after connecting. The server also gives
/// its reply and the client's close this long each.
pub const REQUEST_TIME: Duration = Duration::from_secs(2);
/// Connections served at once; one more is closed as soon as it connects.
pub const MAX_CONNECTIONS: usize = 16;
/// Each instance's buffer, each way. Messages are a few hundred bytes.
const BUFFER: u32 = 4096;
/// The wait before an instance that could not be made is tried again.
const RETRY_GAP: Duration = Duration::from_millis(50);
/// How long [`Server::stop`] waits for the connections under way.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// At most one line about dropped connections this often.
const DROP_LOG_GAP: Duration = Duration::from_secs(60);
/// How long an idle connection worker waits for the next pipe before exiting.
const WORKER_IDLE: Duration = Duration::from_secs(30);
/// Maximum idle workers kept warm for back-to-back IPC requests.
const MAX_IDLE_WORKERS: usize = 2;

/// The pipe of `user_sid`'s Core in session `session_id`: `\\.\pipe\snip-<session>-<sid>`.
pub fn pipe_name(session_id: u32, user_sid: &str) -> String {
    format!(r"\\.\pipe\snip-{session_id}-{user_sid}")
}

/// This process's session, and its user's SID as text (`S-1-5-21-…`), for [`pipe_name`].
pub fn own_session_and_user() -> Result<(u32, String), IpcError> {
    let me = Identity::current()?;
    Ok((me.session, me.user.clone()))
}

/// The pipe of this session's Core: [`pipe_name`] of this session and user. For a Core whose
/// files live in `data_dir` (`SNIP_DATA_DIR`), the name of that copy's single instance
/// ([`data_dir_instance`]) follows, so a test copy has a pipe of its own and a test's
/// command never reaches the user's Core. Every program that talks to Core uses this.
pub fn session_pipe_name(data_dir: Option<&Path>) -> Result<String, IpcError> {
    let me = Identity::current()?;
    let base = pipe_name(me.session, &me.user);
    Ok(match data_dir {
        Some(dir) => format!("{base}-{}", data_dir_instance(dir)),
        None => base,
    })
}

/// The single-instance name of a Core whose files live in `dir`: `snip-` and the FNV-1a
/// 64-bit hash of the path's UTF-16 units (each as two little-endian bytes), in hex. Written
/// out here so that every program, built by any Rust version, gets the same name.
pub fn data_dir_instance(dir: &Path) -> String {
    let bytes = dir.as_os_str().encode_wide().flat_map(u16::to_le_bytes);
    format!("snip-{:016x}", fnv1a64(bytes))
}

/// The single-instance name of the windows helper (`facet-ui.exe`) whose data folder is
/// `dir` (`SNIP_DATA_DIR`), or the user's own when `None`: the helper claims it, and Core
/// finds the running helper by it.
pub fn ui_instance(dir: Option<&Path>) -> String {
    match dir {
        Some(dir) => format!("snip-ui-{}", data_dir_instance(dir)),
        None => "snip-ui".to_owned(),
    }
}

/// FNV-1a, 64 bits.
fn fnv1a64(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A user in a session, at an integrity level.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    session: u32,
    user: String,
    /// Binary SID bytes stored in 4-byte-aligned `u32` words for fast `EqualSid` checks.
    user_sid: Vec<u32>,
    /// The integrity level's RID (0x2000 medium, 0x3000 high...).
    integrity: u32,
}

/// Result of checking a connected pipe client's user identity via thread impersonation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientCheck {
    /// Same user as this process; thread impersonation was cleanly reverted.
    Allowed,
    /// Different user or check failed; thread impersonation was cleanly reverted (or never started).
    Denied,
    /// `RevertToSelf` failed: the caller must end this connection and discard this thread.
    ImpersonationStuck,
}

impl Identity {
    /// Cached identity for this process: session, user SID and integrity level do not change
    /// during the process's lifetime.
    fn current() -> Result<&'static Identity, IpcError> {
        static SELF_ID: OnceLock<Identity> = OnceLock::new();
        if let Some(id) = SELF_ID.get() {
            return Ok(id);
        }
        let id = Identity::query_current()?;
        Ok(SELF_ID.get_or_init(|| id))
    }

    fn query_current() -> Result<Identity, IpcError> {
        let mut session = 0u32;
        // SAFETY: plain calls; `session` is a live local.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }
            .map_err(|e| windows_error(&e))?;
        // SAFETY: the pseudo-handle of this process, which needs no closing.
        let token = process_token(unsafe { GetCurrentProcess() })?;
        let (user, user_sid) = token_user_and_sid(raw(&token))?;
        Ok(Identity {
            session,
            user,
            user_sid,
            integrity: token_integrity(raw(&token))?,
        })
    }

    /// The process id of the server at the other end of `pipe`, when it runs as this
    /// identity's user, in its session, at an integrity level no lower than its own (a lower
    /// one could be a sandboxed program that made the name first). Anything that cannot be
    /// checked counts as not.
    fn trusted_server(&self, pipe: HANDLE) -> Option<u32> {
        let (mut pid, mut session) = (0u32, 0u32);
        // SAFETY: `pipe` is a live client end; `pid` and `session` are live locals.
        unsafe {
            GetNamedPipeServerProcessId(pipe, &mut pid)
                .and_then(|()| GetNamedPipeServerSessionId(pipe, &mut session))
        }
        .ok()?;
        if session != self.session {
            return None;
        }
        // SAFETY: plain call; the handle is owned just below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        // SAFETY: OpenProcess succeeded; nothing else owns the handle.
        let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let token = process_token(raw(&process)).ok()?;
        if !token_user_matches(raw(&token), &self.user_sid) {
            return None;
        }
        let integrity = token_integrity(raw(&token)).ok()?;
        (integrity >= self.integrity).then_some(pid)
    }

    /// Whether the client at the other end of `pipe` is in this identity's session.
    fn client_in_session(&self, pipe: HANDLE) -> bool {
        let mut session = 0u32;
        // SAFETY: `pipe` is a live server end; `session` is a live local.
        let known = unsafe { GetNamedPipeClientSessionId(pipe, &mut session) };
        known.is_ok() && session == self.session
    }

    /// Whether the client that sent the last message read from `pipe` runs as this
    /// identity's user, read from the client's own token: this thread impersonates the
    /// client (at the identification level it connects with) just long enough to open the
    /// token. An elevated client of this user counts too. Returns [`ClientCheck::ImpersonationStuck`]
    /// when this thread could not stop impersonating: the caller then ends the connection,
    /// and with it the thread.
    fn client_is_user(&self, pipe: HANDLE) -> ClientCheck {
        // SAFETY: `pipe` is a live server end a message was just read from.
        if unsafe { ImpersonateNamedPipeClient(pipe) }.is_err() {
            return ClientCheck::Denied;
        }
        let mut token = HANDLE::default();
        // SAFETY: the pseudo-handle of this thread; `token` is a live local. OpenAsSelf: the
        // access check uses this process's identity, as an identification-level one opens
        // nothing.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) };
        // SAFETY: plain call; ends the impersonation started above.
        let reverted = unsafe { RevertToSelf() }.is_ok();
        // SAFETY: OpenThreadToken succeeded; nothing else owns the handle.
        let token = opened
            .ok()
            .map(|()| unsafe { OwnedHandle::from_raw_handle(token.0) });
        if !reverted {
            error!("pipe: cannot stop impersonating a client; its connection ends");
            return ClientCheck::ImpersonationStuck;
        }
        if token.is_some_and(|t| token_user_matches(raw(&t), &self.user_sid)) {
            ClientCheck::Allowed
        } else {
            ClientCheck::Denied
        }
    }
}

fn windows_error(e: &windows::core::Error) -> IpcError {
    IpcError::Windows(e.code().0)
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// The token of `process`, for queries.
fn process_token(process: HANDLE) -> Result<OwnedHandle, IpcError> {
    let mut token = HANDLE::default();
    // SAFETY: `process` is a live process handle with query access; `token` is a live local.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(|e| windows_error(&e))?;
    // SAFETY: OpenProcessToken succeeded; nothing else owns the handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(token.0) })
}

/// Calls `f` with a pointer-aligned buffer filled by `GetTokenInformation` for `class`.
/// Uses an in-place stack buffer for the typical <= 128-byte response (one syscall, no heap
/// allocation), falling back to a heap `Vec<u64>` when larger. Because `GetTokenInformation`
/// writes self-referential pointers (`Sid`) into the buffer, the buffer never moves before
/// `f` returns.
fn with_token_info<R>(
    token: HANDLE,
    class: TOKEN_INFORMATION_CLASS,
    f: impl FnOnce(*const u64) -> Result<R, IpcError>,
) -> Result<R, IpcError> {
    let mut stack = [0u64; 16];
    let mut len = 0u32;
    let cap = size_of_val(&stack) as u32;
    // SAFETY: `stack` is pointer-aligned, holds `cap` bytes, stays at the same address
    // through `f`, and outlives both calls.
    match unsafe {
        GetTokenInformation(token, class, Some(stack.as_mut_ptr().cast()), cap, &mut len)
    } {
        Ok(()) => return f(stack.as_ptr()),
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        Err(e) => return Err(windows_error(&e)),
    }
    if len == 0 || len > 1024 {
        return Err(IpcError::Windows(E_FAIL.0));
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` bytes and outlives both calls.
    unsafe { GetTokenInformation(token, class, Some(buf.as_mut_ptr().cast()), len, &mut len) }
        .map_err(|e| windows_error(&e))?;
    f(buf.as_ptr())
}

/// The user SID of `token`, both as text (for pipe naming and SDDL) and as aligned binary
/// SID bytes (for zero-allocation `EqualSid` checks on each connection).
fn token_user_and_sid(token: HANDLE) -> Result<(String, Vec<u32>), IpcError> {
    with_token_info(token, TokenUser, |ptr| {
        // SAFETY: GetTokenInformation filled the aligned buffer at `ptr` with a TOKEN_USER;
        // its SID points into that unmoved buffer, which lives until this closure returns.
        let sid = unsafe { (*ptr.cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` points to the SID returned by `GetTokenInformation`.
        if !unsafe { IsValidSid(sid) }.as_bool() {
            return Err(IpcError::Windows(E_FAIL.0));
        }
        // SAFETY: `sid` was just validated by `IsValidSid`.
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        if sid_len == 0 || sid_len > 1024 {
            return Err(IpcError::Windows(E_FAIL.0));
        }
        let mut sid_words = vec![0u32; sid_len.div_ceil(4)];
        // SAFETY: `sid.0` holds `sid_len` readable bytes inside the unmoved token buffer,
        // and `sid_words` holds at least `sid_len` writable bytes with no overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                sid.0.cast::<u8>(),
                sid_words.as_mut_ptr().cast::<u8>(),
                sid_len,
            );
        }
        let mut text = PWSTR::null();
        // SAFETY: `sid` is a valid SID; `text` receives a string allocated with LocalAlloc.
        unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(|e| windows_error(&e))?;
        // SAFETY: `text` is the NUL-terminated string Windows just made.
        let user = unsafe { text.to_string() };
        // SAFETY: `text` came from LocalAlloc and is not used again.
        let _ = unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
        let user = user.map_err(|_| IpcError::Windows(E_FAIL.0))?;
        Ok((user, sid_words))
    })
}

/// True when `token`'s user SID equals `expected_sid` using `EqualSid` directly on the
/// stack-buffered `GetTokenInformation` result (zero heap allocation, no string conversion).
fn token_user_matches(token: HANDLE, expected_sid: &[u32]) -> bool {
    if expected_sid.is_empty() {
        return false;
    }
    let expected = PSID(expected_sid.as_ptr().cast_mut().cast());
    with_token_info(token, TokenUser, |ptr| {
        // SAFETY: GetTokenInformation filled the aligned buffer at `ptr` with a TOKEN_USER;
        // its SID points into that unmoved buffer, which lives until this closure returns.
        let sid = unsafe { (*ptr.cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` came from `GetTokenInformation` and `expected` is a valid, 4-byte
        // aligned SID captured once from the current process token.
        Ok(unsafe { EqualSid(sid, expected) }.is_ok())
    })
    .unwrap_or(false)
}

/// The integrity level of `token`: the last sub-authority of its label's SID.
fn token_integrity(token: HANDLE) -> Result<u32, IpcError> {
    with_token_info(token, TokenIntegrityLevel, |ptr| {
        // SAFETY: GetTokenInformation filled the aligned buffer at `ptr` with a
        // TOKEN_MANDATORY_LABEL; its SID points into that unmoved buffer, which lives until
        // this closure returns. The sub-authority read is within the count the SID gives.
        unsafe {
            let sid = (*ptr.cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(IpcError::Windows(E_FAIL.0));
            }
            Ok(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    })
}

/// The pipe's security descriptor: full access for one user, nothing for anyone else, and
/// nothing inherited.
struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is a block of memory that Windows only reads (CreateNamedPipeW),
// freed once, by its one owner.
unsafe impl Send for Descriptor {}
// SAFETY: as above; shared use only reads it.
unsafe impl Sync for Descriptor {}

impl Descriptor {
    fn for_user(sid: &str) -> Result<Descriptor, IpcError> {
        // D:P: a protected DACL; one entry allowing GENERIC_ALL to the user's SID.
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
        let mut sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        // SAFETY: `sddl` is NUL-terminated and outlives the call; `sd` is a live local that
        // receives a LocalAlloc'd descriptor, freed on drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(|e| windows_error(&e))?;
        Ok(Descriptor(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW with
        // LocalAlloc, freed once here.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// A manual-reset event, not set.
fn new_event() -> Result<OwnedHandle, IpcError> {
    // SAFETY: plain call, no name and no security attributes.
    let h = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(|e| windows_error(&e))?;
    // SAFETY: CreateEventW succeeded; nothing else owns the handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Milliseconds left until `deadline`, or `INFINITE` for none.
fn wait_ms(deadline: Option<Instant>) -> u32 {
    match deadline {
        None => INFINITE,
        Some(d) => u32::try_from(d.saturating_duration_since(Instant::now()).as_millis())
            .unwrap_or(INFINITE - 1)
            .min(INFINITE - 1),
    }
}

/// How an overlapped operation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// Done; the bytes moved.
    Done(u32),
    /// Windows refused or failed it.
    Failed(HRESULT),
    /// The deadline passed; the operation was cancelled.
    TimedOut,
    /// The server is stopping; the operation was cancelled.
    Stopped,
}

/// Waits for the overlapped operation on `h` that `started` reports, until `deadline` or
/// until `stop` is set. A wait that ends early cancels the operation and waits for the
/// cancel, so on return Windows no longer uses `ov` or the operation's buffer.
fn finish(
    h: HANDLE,
    ov: &mut OVERLAPPED,
    started: windows::core::Result<()>,
    deadline: Option<Instant>,
    stop: Option<HANDLE>,
) -> Wait {
    match started {
        Ok(()) => {
            let mut moved = 0u32;
            // SAFETY: the overlapped call completed synchronously; `ov` holds its result,
            // so no `WaitForMultipleObjects` syscall is needed.
            return match unsafe { GetOverlappedResult(h, ov, &mut moved, false) } {
                Ok(()) => Wait::Done(moved),
                Err(e) => Wait::Failed(e.code()),
            };
        }
        Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Wait::Failed(e.code()),
        Err(_) => {}
    }
    let (handles, count) = match stop {
        Some(s) => ([ov.hEvent, s], 2),
        None => ([ov.hEvent, HANDLE::default()], 1),
    };
    // SAFETY: the handles are live events: the operation's and (when given) the server's stop event.
    let woke = unsafe { WaitForMultipleObjects(&handles[..count], false, wait_ms(deadline)) };
    let mut moved = 0u32;
    if woke == WAIT_OBJECT_0 {
        // SAFETY: `ov` is the operation's own, which has completed.
        return match unsafe { GetOverlappedResult(h, ov, &mut moved, false) } {
            Ok(()) => Wait::Done(moved),
            Err(e) => Wait::Failed(e.code()),
        };
    }
    // SAFETY: cancels this operation only, then waits until it has ended, so `ov` and its
    // buffer are no longer Windows'.
    unsafe {
        let _ = CancelIoEx(h, Some(ov));
        let _ = GetOverlappedResult(h, ov, &mut moved, true);
    }
    if woke == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
        Wait::Stopped
    } else {
        Wait::TimedOut
    }
}

/// One end of a connection, opened for overlapped I/O, with the event its operations use.
struct Conn {
    pipe: OwnedHandle,
    event: OwnedHandle,
}

impl Conn {
    fn new(pipe: OwnedHandle) -> Result<Conn, IpcError> {
        Ok(Conn {
            pipe,
            event: new_event()?,
        })
    }

    fn h(&self) -> HANDLE {
        raw(&self.pipe)
    }

    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED {
            hEvent: raw(&self.event),
            ..Default::default()
        }
    }

    fn read(&self, buf: &mut [u8], deadline: Option<Instant>, stop: Option<HANDLE>) -> Wait {
        let mut ov = self.overlapped();
        // SAFETY: `buf` and `ov` outlive the operation: `finish` returns only once it has
        // ended. With an OVERLAPPED the count comes from GetOverlappedResult.
        let started = unsafe { ReadFile(self.h(), Some(buf), None, Some(&mut ov)) };
        finish(self.h(), &mut ov, started, deadline, stop)
    }

    fn write_all(
        &self,
        mut data: &[u8],
        deadline: Instant,
        stop: Option<HANDLE>,
    ) -> Result<(), IpcError> {
        while !data.is_empty() {
            let mut ov = self.overlapped();
            // SAFETY: as in `read`: `data` and `ov` outlive the operation.
            let started = unsafe { WriteFile(self.h(), Some(data), None, Some(&mut ov)) };
            match finish(self.h(), &mut ov, started, Some(deadline), stop) {
                Wait::Done(n) if n > 0 => data = data.get(n as usize..).unwrap_or_default(),
                Wait::TimedOut => return Err(IpcError::Timeout),
                _ => return Err(IpcError::Truncated),
            }
        }
        Ok(())
    }
}

/// Reads a connection for [`read_frame`], each read bounded by one deadline.
struct Reader<'a> {
    conn: &'a Conn,
    deadline: Instant,
    stop: Option<HANDLE>,
    timed_out: bool,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.conn.read(buf, Some(self.deadline), self.stop) {
            // A zero-byte message reads as the end: nothing this side sends.
            Wait::Done(n) => Ok(n as usize),
            Wait::TimedOut => {
                self.timed_out = true;
                Err(std::io::ErrorKind::TimedOut.into())
            }
            Wait::Stopped => Err(std::io::Error::other("the server is stopping")),
            Wait::Failed(_) => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }
}

/// Stack-allocated 512-byte buffered reader so typical one-read IPC frames (4-byte header +
/// small JSON body) coalesce into a single `ReadFile` syscall without a heap `BufReader`.
struct StackReader<R> {
    inner: R,
    buf: [u8; 512],
    pos: usize,
    cap: usize,
}

impl<R: Read> StackReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: [0u8; 512],
            pos: 0,
            cap: 0,
        }
    }
}

impl<R: Read> Read for StackReader<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos == self.cap {
            if out.len() >= self.buf.len() {
                return self.inner.read(out);
            }
            self.cap = self.inner.read(&mut self.buf)?;
            self.pos = 0;
            if self.cap == 0 {
                return Ok(0);
            }
        }
        let amt = (self.cap - self.pos).min(out.len());
        out[..amt].copy_from_slice(&self.buf[self.pos..self.pos + amt]);
        self.pos += amt;
        Ok(amt)
    }
}

/// Sends `r` to the server on the pipe `name` and returns its reply; the whole exchange,
/// the wait for a free instance included, takes at most `timeout_ms`.
///
/// [`IpcError::NoServer`] when nobody listens on `name`, or when what listens is not a
/// process of this user in this session at this process's integrity level or above (then
/// nothing is sent). [`IpcError::Timeout`] when the server did not answer in time; it may
/// still act on the request.
pub fn send(name: &str, r: &Request, timeout_ms: u32) -> Result<Reply, IpcError> {
    send_with(name, r, timeout_ms, |_| {})
}

/// [`send`] for any message set: Core's ([`CoreProtocol`]) or the helper's
/// ([`VideoProtocol`](crate::VideoProtocol)).
pub fn send_as<P: Protocol>(
    name: &str,
    r: &P::Request,
    timeout_ms: u32,
) -> Result<P::Reply, IpcError> {
    send_with_as::<P>(name, r, timeout_ms, |_| {})
}

/// [`send_as`], calling `before` with the server's process id once the server has been
/// checked and before the request goes: Core learns which helper process it talks to.
pub fn send_as_with<P: Protocol>(
    name: &str,
    r: &P::Request,
    timeout_ms: u32,
    before: impl FnOnce(u32),
) -> Result<P::Reply, IpcError> {
    send_with_as::<P>(name, r, timeout_ms, before)
}

/// [`send`], calling `before` with the server's process id once the server has been checked
/// and before the request goes: `facet.exe` hands Core its right to bring a window to the
/// front there, for the overlay a capture opens.
pub fn send_with(
    name: &str,
    r: &Request,
    timeout_ms: u32,
    before: impl FnOnce(u32),
) -> Result<Reply, IpcError> {
    send_with_as::<CoreProtocol>(name, r, timeout_ms, before)
}

fn send_with_as<P: Protocol>(
    name: &str,
    r: &P::Request,
    timeout_ms: u32,
    before: impl FnOnce(u32),
) -> Result<P::Reply, IpcError> {
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let me = Identity::current()?;
    let conn = Conn::new(open(&HSTRING::from(name), deadline)?)?;
    let Some(server) = me.trusted_server(conn.h()) else {
        warn!("pipe: the server is not this user's, in this session, at this level; nothing sent");
        return Err(IpcError::NoServer);
    };
    before(server);
    let encoded = encode_message_small(r);
    conn.write_all(encoded.as_slice(), deadline, None)?;
    let mut reader = Reader {
        conn: &conn,
        deadline,
        stop: None,
        timed_out: false,
    };
    let body = {
        let mut buffered = StackReader::new(&mut reader);
        read_frame_small(&mut buffered)
    };
    let body = body.map_err(|e| {
        if reader.timed_out {
            IpcError::Timeout
        } else {
            e
        }
    })?;
    P::decode_reply(body.as_slice())
}

/// Opens the client end of `name`, waiting until `deadline` while every instance is busy.
fn open(name: &HSTRING, deadline: Instant) -> Result<OwnedHandle, IpcError> {
    let absent = |code: HRESULT| {
        [
            ERROR_FILE_NOT_FOUND,
            ERROR_PATH_NOT_FOUND,
            ERROR_BAD_PATHNAME,
            ERROR_INVALID_NAME,
            // A pipe of that name that this user may not open is not Core's.
            ERROR_ACCESS_DENIED,
        ]
        .iter()
        .any(|e| e.to_hresult() == code)
    };
    loop {
        // Identification only: the server may check who connects, never act as them.
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        // SAFETY: `name` is NUL-terminated and outlives the call; the handle is owned below.
        let opened = unsafe {
            CreateFileW(
                name,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        let e = match opened {
            // SAFETY: CreateFileW succeeded; nothing else owns the handle.
            Ok(h) => return Ok(unsafe { OwnedHandle::from_raw_handle(h.0) }),
            Err(e) => e.code(),
        };
        if absent(e) {
            return Err(IpcError::NoServer);
        }
        if e != ERROR_PIPE_BUSY.to_hresult() {
            return Err(IpcError::Windows(e.0));
        }
        let ms = wait_ms(Some(deadline));
        if ms == 0 {
            return Err(IpcError::Timeout);
        }
        // SAFETY: `name` is NUL-terminated and outlives the call.
        if !unsafe { WaitNamedPipeW(name, ms) }.as_bool() {
            let e = windows::core::Error::from_thread().code();
            if absent(e) {
                return Err(IpcError::NoServer);
            }
            if e == ERROR_SEM_TIMEOUT.to_hresult() {
                return Err(IpcError::Timeout);
            }
            return Err(IpcError::Windows(e.0));
        }
    }
}

/// Decodes one request frame, runs the server's handler, encodes its reply.
type Handler = Box<dyn Fn(&[u8]) -> Served + Send + Sync>;

/// What a server's handler made of one request frame.
#[allow(
    clippy::large_enum_variant,
    reason = "short-lived reply frame stays on the stack for <= 512-byte replies"
)]
enum Served {
    /// The reply, as a frame.
    Reply(EncodedFrame),
    /// The request did not decode.
    Refused(IpcError),
    /// The handler panicked.
    Panicked,
}

/// What every thread of one server shares.
struct Shared {
    name: HSTRING,
    descriptor: Descriptor,
    me: Identity,
    handle: Handler,
    stop: OwnedHandle,
    active: Active,
    pool: WorkerPool,
    drops: DropLog,
}

impl Shared {
    fn stop_event(&self) -> HANDLE {
        raw(&self.stop)
    }

    /// Waits up to `d`; true when the server is stopping.
    fn stopping_within(&self, d: Duration) -> bool {
        // SAFETY: a live event of this server.
        let woke = unsafe {
            WaitForMultipleObjects(
                &[self.stop_event()],
                false,
                wait_ms(Some(Instant::now() + d)),
            )
        };
        woke == WAIT_OBJECT_0
    }

    /// Makes one instance of the pipe; the `first` one fails if the name exists already.
    fn instance(&self, first: bool) -> Result<OwnedHandle, IpcError> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0.0,
            bInheritHandle: false.into(),
        };
        let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: `name` is NUL-terminated and `attributes` with its descriptor outlive the
        // call; the handle is owned below.
        let h = unsafe {
            CreateNamedPipeW(
                &self.name,
                open,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                Some(&attributes),
            )
        };
        if h.is_invalid() {
            return Err(windows_error(&windows::core::Error::from_thread()));
        }
        // SAFETY: CreateNamedPipeW succeeded; nothing else owns the handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
    }
}

/// The connections under way.
#[derive(Default)]
struct Active {
    count: Mutex<usize>,
    changed: Condvar,
}

impl Active {
    /// Takes a place if fewer than [`MAX_CONNECTIONS`] are taken.
    fn enter(&self) -> bool {
        let mut n = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        if *n >= MAX_CONNECTIONS {
            return false;
        }
        *n += 1;
        true
    }

    fn leave(&self) {
        let mut n = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *n = n.saturating_sub(1);
        self.changed.notify_all();
    }

    /// Waits up to `d` for every connection to end.
    fn wait_empty(&self, d: Duration) {
        let n = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.changed.wait_timeout_while(n, d, |n| *n > 0);
    }
}

/// The log of dropped connections: the first line at once, then at most one line every
/// [`DROP_LOG_GAP`], with how many were dropped without a line since the last one.
#[derive(Default)]
struct DropLog {
    /// When the last line was written, and the drops since then.
    state: Mutex<(Option<Instant>, u64)>,
}

impl DropLog {
    /// Notes one dropped connection; true when it was logged.
    fn note(&self, why: impl FnOnce() -> String) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if state
            .0
            .is_some_and(|last| now.saturating_duration_since(last) < DROP_LOG_GAP)
        {
            state.1 = state.1.saturating_add(1);
            return false;
        }
        let unlogged = std::mem::take(&mut state.1);
        state.0 = Some(now);
        drop(state);
        warn!(
            dropped_without_a_line = unlogged,
            "pipe: a connection was dropped: {}",
            why()
        );
        true
    }
}

/// A place in [`Active`], given back when the connection's turn ends, however it ends.
struct Place(Arc<Shared>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.active.leave();
    }
}

/// Reusable worker pool for pipe connections: keeps up to [`MAX_IDLE_WORKERS`] warm for
/// [`WORKER_IDLE`] so back-to-back IPC requests skip OS thread creation, spawns additional
/// workers on burst up to [`MAX_CONNECTIONS`], and wakes all idle workers on server stop.
#[derive(Default)]
struct WorkerPool {
    state: Mutex<PoolState>,
    wake: Condvar,
}

#[derive(Default)]
struct PoolState {
    pending: VecDeque<(OwnedHandle, Place)>,
    idle: usize,
    live: usize,
    closed: bool,
}

/// Decrements [`PoolState::live`] when a worker thread exits, even on an unexpected unwind.
struct WorkerGuard<'a>(&'a WorkerPool);

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.live = state.live.saturating_sub(1);
        self.0.wake.notify_all();
    }
}

impl WorkerPool {
    /// Hands `(pipe, place)` to an idle worker, or spawns a new worker when none are idle.
    fn dispatch(&self, shared: &Arc<Shared>, pipe: OwnedHandle, place: Place) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return;
        }
        state.pending.push_back((pipe, place));
        if state.pending.len() <= state.idle {
            self.wake.notify_one();
            return;
        }
        state.live += 1;
        drop(state);

        let worker_shared = Arc::clone(shared);
        let spawned = std::thread::Builder::new()
            .name("snip-pipe-connection".into())
            .spawn(move || worker_loop(worker_shared));
        if spawned.is_err() {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.live = state.live.saturating_sub(1);
            if state.live == 0 {
                // No worker exists to drain the item we just queued; drop it now so `place`
                // leaves `Active`.
                let _ = state.pending.pop_back();
            }
            self.wake.notify_all();
            warn!("pipe: cannot start a connection's thread; it was closed");
        }
    }

    /// Marks the pool closed, drops any unstarted connections, and wakes idle workers so
    /// they exit promptly.
    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        let dropped: Vec<_> = state.pending.drain(..).collect();
        self.wake.notify_all();
        drop(state);
        drop(dropped);
    }

    /// Waits up to `d` for all worker threads to exit.
    fn wait_empty(&self, d: Duration) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.wake.wait_timeout_while(state, d, |s| s.live > 0);
    }
}

/// Worker loop shared by pooled pipe connection threads.
fn worker_loop(shared: Arc<Shared>) {
    let _guard = WorkerGuard(&shared.pool);
    loop {
        let next = {
            let mut state = shared
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(work) = state.pending.pop_front() {
                    break Some(work);
                }
                if state.closed || state.idle >= MAX_IDLE_WORKERS {
                    break None;
                }
                state.idle += 1;
                let (guard, timeout) = shared
                    .pool
                    .wake
                    .wait_timeout(state, WORKER_IDLE)
                    .unwrap_or_else(PoisonError::into_inner);
                state = guard;
                state.idle = state.idle.saturating_sub(1);
                if let Some(work) = state.pending.pop_front() {
                    break Some(work);
                }
                if timeout.timed_out() || state.closed {
                    break None;
                }
            }
        };
        let Some((pipe, place)) = next else {
            break;
        };
        let reusable = serve(&shared, pipe);
        drop(place);
        if !reusable {
            // `RevertToSelf` failed on this thread; end it instead of reusing it.
            break;
        }
    }
}

/// A pipe server: listens on its name until stopped or dropped.
pub struct Server {
    shared: Arc<Shared>,
    listener: Option<JoinHandle<()>>,
}

impl Server {
    /// Starts listening on `name`; `handle` answers each request, on the connection's own
    /// thread. Fails when the name exists already, whoever made it.
    ///
    /// A `handle` that panics closes its connection without a reply. Under a process-wide
    /// panic hook that treats a panic as a crash, `handle` should catch its own.
    pub fn listen(
        name: &str,
        handle: impl Fn(Request) -> Reply + Send + Sync + 'static,
    ) -> Result<Server, IpcError> {
        Server::listen_as::<CoreProtocol>(name, handle)
    }

    /// [`Server::listen`] for any message set: Core's ([`CoreProtocol`]) or the helper's
    /// ([`VideoProtocol`](crate::VideoProtocol)).
    pub fn listen_as<P: Protocol>(
        name: &str,
        handle: impl Fn(P::Request) -> P::Reply + Send + Sync + 'static,
    ) -> Result<Server, IpcError> {
        let me = Identity::current()?.clone();
        let shared = Arc::new(Shared {
            name: HSTRING::from(name),
            descriptor: Descriptor::for_user(&me.user)?,
            me,
            handle: Box::new(move |body| match P::decode_request(body) {
                Err(e) => Served::Refused(e),
                Ok(request) => {
                    match std::panic::catch_unwind(AssertUnwindSafe(|| handle(request))) {
                        Ok(reply) => Served::Reply(encode_message_small(&reply)),
                        Err(_) => Served::Panicked,
                    }
                }
            }),
            stop: new_event()?,
            active: Active::default(),
            pool: WorkerPool::default(),
            drops: DropLog::default(),
        });
        let first = shared.instance(true)?;
        let thread_shared = Arc::clone(&shared);
        let listener = std::thread::Builder::new()
            .name("snip-pipe".into())
            .spawn(move || listen_loop(&thread_shared, first))
            .map_err(|_| IpcError::Windows(E_FAIL.0))?;
        Ok(Server {
            shared,
            listener: Some(listener),
        })
    }

    /// Stops listening: no new connection is taken, the ones under way end within their
    /// next wait, and this returns once they have, or after a second.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: a live event of this server.
        let _ = unsafe { SetEvent(self.shared.stop_event()) };
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        let deadline = Instant::now() + STOP_WAIT;
        self.shared.pool.close();
        self.shared
            .active
            .wait_empty(deadline.saturating_duration_since(Instant::now()));
        self.shared
            .pool
            .wait_empty(deadline.saturating_duration_since(Instant::now()));
    }
}

/// The listener's thread: waits for a client on one instance, makes the next instance,
/// then hands the connection to a thread of its own.
fn listen_loop(shared: &Arc<Shared>, first: OwnedHandle) {
    let event = match new_event() {
        Ok(e) => e,
        Err(e) => {
            error!(?e, "pipe: cannot make the listener's event; not listening");
            return;
        }
    };
    let mut waiting = Some(first);
    loop {
        let pipe = match waiting.take() {
            Some(p) => p,
            None => match shared.instance(false) {
                Ok(p) => p,
                Err(e) => {
                    warn!(?e, "pipe: cannot make an instance; trying again");
                    if shared.stopping_within(RETRY_GAP) {
                        return;
                    }
                    continue;
                }
            },
        };
        let mut ov = OVERLAPPED {
            hEvent: raw(&event),
            ..Default::default()
        };
        // SAFETY: `ov` outlives the operation: `finish` returns only once it has ended.
        let started = unsafe { ConnectNamedPipe(raw(&pipe), Some(&mut ov)) };
        let connected = match started {
            // Connected at once, or before the call (a good connection too).
            Ok(()) => Wait::Done(0),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Wait::Done(0),
            started => finish(
                raw(&pipe),
                &mut ov,
                started,
                None,
                Some(shared.stop_event()),
            ),
        };
        match connected {
            Wait::Done(_) => {}
            Wait::Stopped => return,
            // A client that left before it was seen. The next instance is made before this
            // one closes (at the end of the turn), so the name never goes: a client asking
            // in between would otherwise read "no server" (found by the dying-client test).
            Wait::Failed(e) if e == ERROR_NO_DATA.to_hresult() => {
                waiting = shared.instance(false).ok();
                continue;
            }
            Wait::Failed(_) | Wait::TimedOut => {
                waiting = shared.instance(false).ok();
                if shared.stopping_within(RETRY_GAP) {
                    return;
                }
                continue;
            }
        }
        // The next instance first: the name never goes while the server listens.
        waiting = shared.instance(false).ok();
        serve_apart(shared, pipe);
    }
}

/// Serves `pipe` on a pooled worker thread, or closes it when too many are under way.
fn serve_apart(shared: &Arc<Shared>, pipe: OwnedHandle) {
    if !shared.active.enter() {
        shared
            .drops
            .note(|| "too many connections at once".to_owned());
        return;
    }
    let place = Place(Arc::clone(shared));
    shared.pool.dispatch(shared, pipe, place);
}

/// One connection: check the client's session, read one request, check the client's user,
/// answer, wait for the client to close its end (or the deadline), close. Returns `false`
/// only when this thread failed to revert impersonation and must not be reused.
fn serve(shared: &Shared, pipe: OwnedHandle) -> bool {
    let conn = match Conn::new(pipe) {
        Ok(c) => c,
        Err(e) => {
            warn!(?e, "pipe: cannot serve a connection; it was closed");
            return true;
        }
    };
    if !shared.me.client_in_session(conn.h()) {
        shared.drops.note(|| "not from this session".to_owned());
        return true;
    }
    let stop = Some(shared.stop_event());
    let mut reader = Reader {
        conn: &conn,
        deadline: Instant::now() + REQUEST_TIME,
        stop,
        timed_out: false,
    };
    let frame = {
        let mut buffered = StackReader::new(&mut reader);
        read_frame_small(&mut buffered)
    };
    let body = match frame {
        Ok(body) => body,
        Err(e) if reader.timed_out => {
            shared
                .drops
                .note(|| format!("no whole request in time ({e:?})"));
            return true;
        }
        Err(e) => {
            shared.drops.note(|| format!("{e:?}"));
            return true;
        }
    };
    // Who sent it, before a byte of it is decoded.
    match shared.me.client_is_user(conn.h()) {
        ClientCheck::Allowed => {}
        ClientCheck::Denied => {
            shared.drops.note(|| "not from this user".to_owned());
            return true;
        }
        ClientCheck::ImpersonationStuck => {
            shared.drops.note(|| "not from this user".to_owned());
            return false;
        }
    }
    let reply = match (shared.handle)(body.as_slice()) {
        Served::Reply(reply) => reply,
        Served::Refused(e) => {
            shared.drops.note(|| format!("{e:?}"));
            return true;
        }
        Served::Panicked => {
            error!("pipe: the request's handler failed; no reply");
            return true;
        }
    };
    if let Err(e) = conn.write_all(reply.as_slice(), Instant::now() + REQUEST_TIME, stop) {
        warn!(error = ?e, "pipe: the reply could not be sent");
        return true;
    }
    // The client reads the reply and closes its end, which ends this read. Anything it
    // sends meanwhile is not read: one request per connection.
    let mut byte = [0u8; 1];
    let _ = conn.read(&mut byte, Some(Instant::now() + REQUEST_TIME), stop);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_fnv_1a_and_the_instance_name_never_changes() {
        assert_eq!(fnv1a64([]), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(*b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(*b"foobar"), 0x8594_4171_f739_67e8);
        // snip-ui and facet.exe must find the same pipe in every build.
        assert_eq!(
            data_dir_instance(Path::new(r"C:\snip-test")),
            "snip-20cd06c8eb2c137f"
        );
    }

    #[test]
    fn dropped_connections_log_one_line_then_wait() {
        let log = DropLog::default();
        assert!(log.note(|| "first".to_owned()));
        assert!(!log.note(|| "second".to_owned()));
        assert_eq!(
            log.state.lock().unwrap_or_else(PoisonError::into_inner).1,
            1
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn stack_reader_coalesces_small_frames_and_streams_large_frames() {
        let small = crate::frame::encode_message(&Request::FirstNotification);
        let mut r = StackReader::new(small.as_slice());
        assert_eq!(
            crate::decode_request(&crate::read_frame(&mut r).expect("small")),
            Ok(Request::FirstNotification)
        );

        let big_payload = "x".repeat(2048);
        let reply = Reply::Status {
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

    #[test]
    #[allow(clippy::expect_used)]
    fn binary_sid_matches_current_process_token() {
        let me = Identity::current().expect("current identity");
        assert!(!me.user_sid.is_empty());
        // SAFETY: pseudo-handle of the current process.
        let token = process_token(unsafe { GetCurrentProcess() }).expect("process token");
        assert!(token_user_matches(raw(&token), &me.user_sid));
        assert!(!token_user_matches(raw(&token), &[]));
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn worker_pool_reuses_threads_and_drains_on_stop() {
        use std::collections::HashSet;
        use std::thread::ThreadId;

        let name = format!(
            r"\\.\pipe\snip-test-pool-{}-{}",
            std::process::id(),
            fnv1a64(*b"worker_pool_reuses_threads_and_drains_on_stop")
        );
        let seen = Arc::new(Mutex::new(HashSet::<ThreadId>::new()));
        let seen_in = Arc::clone(&seen);
        let server = Server::listen(&name, move |_| {
            seen_in
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(std::thread::current().id());
            Reply::Ok
        })
        .expect("server listen");

        for _ in 0..6 {
            let reply = send(&name, &Request::FirstNotification, 2000).expect("send");
            assert_eq!(reply, Reply::Ok);
        }
        let shared = Arc::clone(&server.shared);
        server.stop();
        assert_eq!(
            shared
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .live,
            0
        );
        let threads = seen.lock().unwrap_or_else(PoisonError::into_inner).len();
        assert!(
            threads <= 2,
            "expected pooled worker reuse across 6 sequential requests, got {threads} threads"
        );
    }
}
