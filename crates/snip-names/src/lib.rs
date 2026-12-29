//! Names of Facet's kernel objects that no other program can take first, and the check of
//! whether another process is one of this user's own.
//!
//! A named object in the session's namespace (`Local\...`) can be made first by any program
//! in the session, also a sandboxed one at Low integrity, which then decides what the name
//! means. [`private`] gives names inside a private namespace whose boundary holds this
//! user's SID and the Medium integrity label: only a process of this user at Medium
//! integrity or above can make or open that namespace, so a lower program or another
//! account can neither take a name in it nor see it. Each process keeps its handle to the
//! namespace open until it ends, so the namespace lasts while any of Facet's programs runs.
//! When the namespace cannot be made, [`private`] says `None` (logged once) and callers use
//! the session name they always used.
//!
//! [`process_takes_commands`] is the check a launch makes of the copy it hands its command
//! line to, found by its window: same user, same session, at [`command_level`] or above. It
//! is no ground for taking orders or data from that process.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    E_FAIL, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER,
    ERROR_PATH_NOT_FOUND, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{
    EqualSid, GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    IsValidSid, PSID, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
    TokenIntegrityLevel, TokenUser,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    AddIntegrityLabelToBoundaryDescriptor, AddSIDToBoundaryDescriptor, CreateBoundaryDescriptorW,
    CreatePrivateNamespaceW, DeleteBoundaryDescriptor, GetCurrentProcess, GetCurrentProcessId,
    OpenPrivateNamespaceW, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{HSTRING, PCWSTR};

/// The namespace's alias, the first part of every name [`private`] gives.
const ALIAS: &str = "Facet";
/// The boundary's own name.
const BOUNDARY: &str = "Facet";
/// The Medium integrity label's SID: a process below it is outside the boundary.
const MEDIUM_LABEL: &str = "S-1-16-8192";
/// The Medium integrity level's RID.
const MEDIUM: u32 = 0x2000;

/// This process: its session, its user's SID and its integrity level.
struct Me {
    session: u32,
    /// The user's SID, in 4-byte words so it is aligned for `EqualSid`.
    user_sid: Vec<u32>,
    /// The integrity level's RID (0x2000 Medium, 0x3000 High).
    integrity: u32,
}

fn me() -> Option<&'static Me> {
    static ME: OnceLock<Option<Me>> = OnceLock::new();
    ME.get_or_init(|| {
        let me = query_me();
        if let Err(e) = &me {
            tracing::warn!("names: cannot read this process's identity ({e})");
        }
        me.ok()
    })
    .as_ref()
}

fn query_me() -> windows::core::Result<Me> {
    let mut session = 0u32;
    // SAFETY: plain calls; `session` is a live local.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }?;
    // SAFETY: the pseudo-handle of this process, which needs no closing.
    let token = process_token(unsafe { GetCurrentProcess() })?;
    Ok(Me {
        session,
        user_sid: token_user(raw(&token))?,
        integrity: token_integrity(raw(&token))?,
    })
}

/// This process's session.
pub fn session_id() -> Option<u32> {
    me().map(|m| m.session)
}

/// The name of the kernel object `name` (a mutex, a file mapping) in Facet's private
/// namespace, for this session: `Facet\<name>-<session>`. `None` when the namespace cannot
/// be made or opened (logged once): the caller then uses its session name (`Local\...`).
///
/// The first call makes or opens the namespace (a few system calls); later calls only
/// format the name.
pub fn private(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['\\', '\0']) {
        return None;
    }
    namespace()?;
    let session = session_id()?;
    Some(format!("{ALIAS}\\{name}-{session}"))
}

/// This process's handle to the namespace, kept until the process ends.
struct Namespace(#[allow(dead_code, reason = "held open, never read")] HANDLE);

// SAFETY: a kernel handle that is only held, never used through this value.
unsafe impl Send for Namespace {}
// SAFETY: as above.
unsafe impl Sync for Namespace {}

fn namespace() -> Option<&'static Namespace> {
    static NAMESPACE: OnceLock<Option<Namespace>> = OnceLock::new();
    NAMESPACE
        .get_or_init(|| match make_or_open(MEDIUM_LABEL) {
            Ok(h) => Some(Namespace(h)),
            Err(e) => {
                tracing::warn!("names: no private namespace ({e}); using session names");
                None
            }
        })
        .as_ref()
}

/// Makes the namespace of this user's boundary at integrity `label` (a SID string), or
/// opens it when another of Facet's processes made it first.
fn make_or_open(label: &str) -> windows::core::Result<HANDLE> {
    let me = me().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let boundary = Boundary::new(&me.user_sid, label)?;
    let alias = HSTRING::from(ALIAS);
    // Made by another process, which ended between the two calls: made again here.
    for _ in 0..8 {
        // SAFETY: `boundary` is a live boundary descriptor and `alias` NUL-terminated; both
        // outlive the call. The handle is kept for the process's life.
        let h = unsafe { CreatePrivateNamespaceW(None, boundary.ptr(), &alias) };
        if !h.is_invalid() {
            return Ok(h);
        }
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_ALREADY_EXISTS.to_hresult() {
            return Err(e);
        }
        // SAFETY: as above.
        let h = unsafe { OpenPrivateNamespaceW(boundary.ptr(), &alias) };
        if !h.is_invalid() {
            return Ok(h);
        }
        let e = windows::core::Error::from_thread();
        let gone = [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
            .iter()
            .any(|g| g.to_hresult() == e.code());
        if !gone {
            return Err(e);
        }
    }
    Err(windows::core::Error::from(E_FAIL))
}

/// A boundary descriptor: this user's SID and an integrity label. Deleted on drop.
struct Boundary(HANDLE);

impl Boundary {
    fn new(user_sid: &[u32], label: &str) -> windows::core::Result<Boundary> {
        let name = HSTRING::from(BOUNDARY);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let h = unsafe { CreateBoundaryDescriptorW(&name, 0) };
        if h.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let mut boundary = Boundary(h);
        let label = LocalSid::parse(label)?;
        // SAFETY: `boundary.0` is a live descriptor these calls may move (they take its
        // address); `user_sid` is a valid, aligned SID and `label` one Windows made; both
        // are copied into the descriptor.
        unsafe {
            AddSIDToBoundaryDescriptor(&mut boundary.0, PSID(user_sid.as_ptr().cast_mut().cast()))?;
            AddIntegrityLabelToBoundaryDescriptor(&mut boundary.0, label.0)?;
        }
        Ok(boundary)
    }

    fn ptr(&self) -> *const core::ffi::c_void {
        self.0.0
    }
}

impl Drop for Boundary {
    fn drop(&mut self) {
        // SAFETY: made by CreateBoundaryDescriptorW, deleted once, here.
        unsafe { DeleteBoundaryDescriptor(self.0) };
    }
}

/// A SID made from its text by Windows, freed on drop.
struct LocalSid(PSID);

impl LocalSid {
    fn parse(text: &str) -> windows::core::Result<LocalSid> {
        let mut sid = PSID::default();
        // SAFETY: `text` is NUL-terminated and outlives the call; `sid` receives a SID
        // allocated with LocalAlloc, freed on drop.
        unsafe { ConvertStringSidToSidW(&HSTRING::from(text), &mut sid) }?;
        Ok(LocalSid(sid))
    }
}

impl Drop for LocalSid {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSidToSidW with LocalAlloc, freed once here.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// The lowest integrity level (a RID) of a copy of Facet that a process at `own` hands a
/// command to: its own, but no more than Medium, where Facet normally runs, so a launch
/// from an administrator terminal still reaches it. Below Medium only a process that is
/// there itself goes.
///
/// For commands that go out only. What a process takes in (orders, settings, a reply's
/// words) must come from its own level or above.
pub fn command_level(own: u32) -> u32 {
    own.min(MEDIUM)
}

/// Whether process `pid` may be handed a command: it runs as this process's user, in its
/// session, at [`command_level`] or above. Anything that cannot be checked counts as not;
/// this process itself counts.
pub fn process_takes_commands(pid: u32) -> bool {
    me().is_some_and(|me| takes_commands_from(me, pid))
}

/// [`process_takes_commands`] for a launch that is `me`.
fn takes_commands_from(me: &Me, pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: plain call.
    if pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    let mut session = 0u32;
    // SAFETY: plain call; `session` is a live local.
    if unsafe { ProcessIdToSessionId(pid, &mut session) }.is_err() || session != me.session {
        return false;
    }
    // SAFETY: plain call; the handle is owned just below.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    // SAFETY: OpenProcess succeeded; nothing else owns the handle.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let Ok(token) = process_token(raw(&process)) else {
        return false;
    };
    let same_user = token_user(raw(&token)).is_ok_and(|sid| {
        // SAFETY: both are valid SIDs in aligned buffers that outlive the call.
        unsafe {
            EqualSid(
                PSID(sid.as_ptr().cast_mut().cast()),
                PSID(me.user_sid.as_ptr().cast_mut().cast()),
            )
        }
        .is_ok()
    });
    same_user
        && token_integrity(raw(&token)).is_ok_and(|level| level >= command_level(me.integrity))
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// The token of `process`, for queries.
fn process_token(process: HANDLE) -> windows::core::Result<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: `process` is a live process handle with query access; `token` a live local.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }?;
    // SAFETY: OpenProcessToken succeeded; nothing else owns the handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(token.0) })
}

/// Calls `f` with an aligned buffer `GetTokenInformation` filled for `class`.
fn with_token_info<R>(
    token: HANDLE,
    class: TOKEN_INFORMATION_CLASS,
    f: impl FnOnce(*const u64) -> windows::core::Result<R>,
) -> windows::core::Result<R> {
    let mut stack = [0u64; 16];
    let mut len = 0u32;
    let cap = size_of_val(&stack) as u32;
    // SAFETY: `stack` is aligned, holds `cap` bytes and does not move before `f` returns.
    match unsafe {
        GetTokenInformation(token, class, Some(stack.as_mut_ptr().cast()), cap, &mut len)
    } {
        Ok(()) => return f(stack.as_ptr()),
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        Err(e) => return Err(e),
    }
    if len == 0 || len > 1024 {
        return Err(E_FAIL.into());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` bytes and outlives both calls.
    unsafe { GetTokenInformation(token, class, Some(buf.as_mut_ptr().cast()), len, &mut len) }?;
    f(buf.as_ptr())
}

/// The user SID of `token`, copied into aligned words.
fn token_user(token: HANDLE) -> windows::core::Result<Vec<u32>> {
    with_token_info(token, TokenUser, |ptr| {
        // SAFETY: the buffer at `ptr` holds a TOKEN_USER whose SID points into it.
        let sid = unsafe { (*ptr.cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` points into the filled buffer.
        if !unsafe { IsValidSid(sid) }.as_bool() {
            return Err(E_FAIL.into());
        }
        // SAFETY: `sid` was just validated.
        let len = unsafe { GetLengthSid(sid) } as usize;
        if len == 0 || len > 1024 {
            return Err(E_FAIL.into());
        }
        let mut words = vec![0u32; len.div_ceil(4)];
        // SAFETY: `sid` holds `len` readable bytes and `words` at least `len` writable
        // bytes; they do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(sid.0.cast::<u8>(), words.as_mut_ptr().cast::<u8>(), len);
        }
        Ok(words)
    })
}

/// The integrity level of `token`: the last sub-authority of its label's SID.
fn token_integrity(token: HANDLE) -> windows::core::Result<u32> {
    with_token_info(token, TokenIntegrityLevel, |ptr| {
        // SAFETY: the buffer at `ptr` holds a TOKEN_MANDATORY_LABEL whose SID points into
        // it; the sub-authority read is within the count the SID gives.
        unsafe {
            let sid = (*ptr.cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(E_FAIL.into());
            }
            Ok(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    })
}

/// `SE_GROUP_INTEGRITY`.
const GROUP_INTEGRITY: u32 = 0x20;

/// A copy of this process's token at Low integrity, of `kind` (impersonation or primary).
fn low_token(primary: bool) -> windows::core::Result<OwnedHandle> {
    use windows::Win32::Security::{
        DuplicateTokenEx, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
        TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
        TokenImpersonation, TokenPrimary,
    };
    let mut token = HANDLE::default();
    // SAFETY: the pseudo-handle of this process; `token` is a live local, owned below.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut token,
        )
    }?;
    // SAFETY: OpenProcessToken succeeded; nothing else owns the handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    let mut low = HANDLE::default();
    let access = TOKEN_QUERY
        | TOKEN_IMPERSONATE
        | TOKEN_ADJUST_DEFAULT
        | TOKEN_DUPLICATE
        | TOKEN_ASSIGN_PRIMARY;
    let kind = if primary {
        TokenPrimary
    } else {
        TokenImpersonation
    };
    // SAFETY: `token` is live with duplicate access; `low` is a live local, owned below.
    unsafe {
        DuplicateTokenEx(
            raw(&token),
            access,
            None,
            SecurityImpersonation,
            kind,
            &mut low,
        )
    }?;
    // SAFETY: DuplicateTokenEx succeeded; nothing else owns the handle.
    let low = unsafe { OwnedHandle::from_raw_handle(low.0) };
    let label = LocalSid::parse("S-1-16-4096")?;
    let info = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: label.0,
            Attributes: GROUP_INTEGRITY,
        },
    };
    // SAFETY: `label.0` is a valid SID made by Windows.
    let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + unsafe { GetLengthSid(label.0) };
    // SAFETY: `info` and the SID it points to outlive the call; lowering a token's level
    // needs no privilege.
    unsafe {
        SetTokenInformation(
            raw(&low),
            TokenIntegrityLevel,
            (&raw const info).cast(),
            size,
        )
    }?;
    Ok(low)
}

/// For tests: runs `f` on this thread while it acts with this process's token lowered to
/// Low integrity, as a sandboxed program of the same user runs. `Err` when the lowered
/// token cannot be made or put on the thread (then `f` does not run).
#[doc(hidden)]
pub fn with_low_integrity<R>(f: impl FnOnce() -> R) -> windows::core::Result<R> {
    use windows::Win32::Security::RevertToSelf;
    use windows::Win32::System::Threading::SetThreadToken;
    struct RevertGuard(bool);
    impl Drop for RevertGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: ends the thread impersonation started before this guard was armed.
                let _ = unsafe { RevertToSelf() };
            }
        }
    }
    let low = low_token(false)?;
    // SAFETY: `low` is an impersonation token of this process's user; it goes on this
    // thread only, and comes off below (or on drop if `f` unwinds).
    unsafe { SetThreadToken(None, Some(raw(&low))) }?;
    let mut guard = RevertGuard(true);
    let r = f();
    guard.0 = false;
    // SAFETY: plain call; ends the impersonation started above.
    unsafe { RevertToSelf() }?;
    Ok(r)
}

/// For tests: a process started at Low integrity, as a sandboxed program of this user
/// runs. Ended when dropped.
#[doc(hidden)]
pub struct LowChild {
    process: OwnedHandle,
    /// Its process id.
    pub pid: u32,
}

impl LowChild {
    /// Starts `exe` with `args` (each quoted) at Low integrity, with no window, with this
    /// process's environment and `var` set to `value` in it.
    pub fn start(
        exe: &std::path::Path,
        args: &[&str],
        var: &str,
        value: &str,
    ) -> windows::core::Result<LowChild> {
        use windows::Win32::System::Threading::{
            CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
            PROCESS_INFORMATION, STARTUPINFOW,
        };
        use windows::core::PWSTR;
        let token = low_token(true)?;
        let mut line = format!("\"{}\"", exe.display());
        for a in args {
            line.push_str(&format!(" \"{a}\""));
        }
        let mut line = wide(&line);
        let mut env: Vec<u16> = Vec::new();
        for (k, v) in std::env::vars_os() {
            if k.to_string_lossy().eq_ignore_ascii_case(var) {
                continue;
            }
            env.extend(k.to_string_lossy().encode_utf16());
            env.push(u16::from(b'='));
            env.extend(v.to_string_lossy().encode_utf16());
            env.push(0);
        }
        env.extend(format!("{var}={value}").encode_utf16());
        env.extend([0, 0]);
        let app = wide(&exe.to_string_lossy());
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: every buffer is NUL-terminated (the environment block twice) and outlives
        // the call; `line` is writable; `startup` and `info` are valid. No handle is
        // inherited.
        unsafe {
            CreateProcessAsUserW(
                Some(raw(&token)),
                pcwstr(&app),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                Some(env.as_ptr().cast()),
                PCWSTR::null(),
                &startup,
                &mut info,
            )
        }?;
        // SAFETY: CreateProcessAsUserW succeeded; both handles are this process's own.
        let process = unsafe {
            drop(OwnedHandle::from_raw_handle(info.hThread.0));
            OwnedHandle::from_raw_handle(info.hProcess.0)
        };
        Ok(LowChild {
            process,
            pid: info.dwProcessId,
        })
    }
}

impl LowChild {
    /// Waits up to `timeout` for the child to end; its exit code.
    pub fn wait(&self, timeout: std::time::Duration) -> Option<u32> {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: a live process handle of this process's own child.
        if unsafe { WaitForSingleObject(raw(&self.process), ms) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: as above; `code` is a live local.
        unsafe { GetExitCodeProcess(raw(&self.process), &mut code) }.ok()?;
        Some(code)
    }
}

impl Drop for LowChild {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
        // SAFETY: a live process handle of this process's own child.
        unsafe {
            let _ = TerminateProcess(raw(&self.process), 1);
            let _ = WaitForSingleObject(raw(&self.process), 2000);
        }
    }
}

/// For tests: whether a process at Low integrity could make or open the namespace that
/// [`private`] names objects in. Run inside [`with_low_integrity`].
#[doc(hidden)]
pub fn namespace_reachable() -> bool {
    make_or_open(MEDIUM_LABEL).is_ok()
}

/// The raw form of a name for Windows calls: NUL-terminated UTF-16.
#[doc(hidden)]
pub fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

/// `PCWSTR` for a buffer from [`wide`].
#[doc(hidden)]
pub fn pcwstr(wide: &[u16]) -> PCWSTR {
    PCWSTR(wide.as_ptr())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use windows::Win32::Foundation::{CloseHandle, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;

    #[test]
    fn this_users_names_are_in_the_private_namespace_of_this_session() {
        let name = private("test-name").expect("the namespace is made");
        assert_eq!(name, format!("Facet\\test-name-{}", session_id().unwrap()));
        let wide = wide(&name);
        // SAFETY: `wide` is NUL-terminated; the handles are closed below.
        unsafe {
            let a = CreateMutexW(None, false, pcwstr(&wide)).unwrap();
            let b = CreateMutexW(None, false, pcwstr(&wide)).unwrap();
            assert_eq!(GetLastError(), ERROR_ALREADY_EXISTS, "the same object");
            let _ = CloseHandle(a);
            let _ = CloseHandle(b);
        }
    }

    /// What tells the probe child below to probe.
    const PROBE_VAR: &str = "SNIP_TEST_NAMESPACE_PROBE";

    /// Not a test of its own: run by the test below as its child. Ends with 0 when it
    /// could make or open the namespace, 3 when not.
    #[test]
    #[ignore = "the child of the namespace test"]
    fn namespace_probe_child() {
        if std::env::var_os(PROBE_VAR).is_none() {
            return;
        }
        std::process::exit(if namespace_reachable() { 0 } else { 3 });
    }

    /// A program at Low integrity (a sandboxed one of the same user) can neither make nor
    /// open the namespace, so it cannot take a name in it first; another program of this
    /// user at Medium integrity opens the same one.
    #[test]
    fn a_low_integrity_program_cannot_reach_the_namespace() {
        use std::os::windows::process::CommandExt;
        assert!(private("test-reach").is_some(), "made here, and held");
        let exe = std::env::current_exe().unwrap();
        let args = ["--exact", "tests::namespace_probe_child", "--ignored"];
        let medium = std::process::Command::new(&exe)
            .args(args)
            .env(PROBE_VAR, "1")
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(medium.code(), Some(0), "this user's own program reaches it");
        let low = LowChild::start(&exe, &args, PROBE_VAR, "1").expect("a Low child starts");
        assert_eq!(
            low.wait(std::time::Duration::from_secs(30)),
            Some(3),
            "a Low integrity program reached the namespace"
        );
    }

    #[test]
    fn this_process_and_only_live_processes_take_commands() {
        // SAFETY: plain call.
        assert!(process_takes_commands(unsafe { GetCurrentProcessId() }));
        assert!(!process_takes_commands(0));
        // The System process: another user, session 0.
        assert!(!process_takes_commands(4));
    }

    /// `cmd /c pause`, which waits on its input until it is ended.
    fn pausing_cmd() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe")
    }

    /// A process of this user at Low integrity gets no command, not even from a launch that
    /// runs as administrator.
    #[test]
    fn a_low_integrity_process_takes_no_commands() {
        let child = LowChild::start(&pausing_cmd(), &["/c", "pause"], "SNIP_LOW", "1")
            .expect("a Low integrity child starts");
        assert!(
            !process_takes_commands(child.pid),
            "a Low integrity child counted"
        );
        let mut elevated = query_me().unwrap();
        elevated.integrity = 0x3000;
        assert!(!takes_commands_from(&elevated, child.pid));
    }

    /// A launch above this program's level (from an administrator terminal, say) reaches a
    /// copy that runs normally.
    #[test]
    fn a_launch_at_a_higher_level_reaches_a_normal_process() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new(pausing_cmd())
            .args(["/c", "pause"])
            .creation_flags(0x0800_0000)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut higher = query_me().unwrap();
        higher.integrity += 0x1000;
        let reached = takes_commands_from(&higher, child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reached);
    }

    #[test]
    fn a_command_goes_to_the_launch_s_own_level_or_medium_whichever_is_lower() {
        assert_eq!(command_level(0x3000), MEDIUM);
        assert_eq!(command_level(MEDIUM), MEDIUM);
        assert_eq!(command_level(0x1000), 0x1000);
    }

    #[test]
    fn private_rejects_empty_backslash_and_embedded_nul_names() {
        for bad in ["", "a\\b", "\\lead", "trail\\", "foo\0bar", "\0"] {
            assert_eq!(
                private(bad),
                None,
                "invalid kernel object name {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn with_low_integrity_reverts_thread_token_even_on_panic() {
        use windows::Win32::Foundation::ERROR_NO_TOKEN;
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

        // Run on a dedicated thread so a failure cannot taint the test runner thread.
        let after_err = std::thread::spawn(|| {
            let panicked = std::panic::catch_unwind(|| {
                let _ = with_low_integrity(|| -> () {
                    let mut tok = HANDLE::default();
                    // SAFETY: pseudo-handle of this thread; `tok` is a live local owned below.
                    unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok) }
                        .expect("thread must be impersonating inside with_low_integrity");
                    // SAFETY: OpenThreadToken succeeded; nothing else owns the handle.
                    let tok = unsafe { OwnedHandle::from_raw_handle(tok.0) };
                    assert_eq!(token_integrity(raw(&tok)).unwrap(), 0x1000);
                    panic!("deliberate panic under low integrity");
                });
            });
            assert!(panicked.is_err());
            let mut tok = HANDLE::default();
            // SAFETY: pseudo-handle of this thread; `tok` is a live local.
            let res = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok) };
            if res.is_ok() {
                // SAFETY: OpenThreadToken succeeded; close before reporting failure.
                let _ = unsafe { OwnedHandle::from_raw_handle(tok.0) };
            }
            res.err().map(|e| e.code())
        })
        .join()
        .unwrap();
        assert_eq!(
            after_err,
            Some(ERROR_NO_TOKEN.to_hresult()),
            "thread stayed impersonating Low integrity after closure panicked"
        );
    }

    #[test]
    fn seeded_names_command_level_and_wide_invariants() {
        let seed: u64 = 0x4A3E_5090_2026_1229;
        let mut state = seed;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let session = session_id().expect("current session id");
        // Valid names including ASCII, Unicode, emoji, joined sequences, and RTL text.
        let valid_samples = [
            "snip-core",
            "snip-ui",
            "café-🚀",
            "family-👨‍👩‍👧‍👦",
            "مرحبا-1",
            "שלום",
            "dots...and spaces ",
        ];
        for sample in valid_samples {
            let full = private(sample)
                .unwrap_or_else(|| panic!("seed={seed:#x}: valid name {sample:?} should succeed"));
            assert_eq!(full, format!("Facet\\{sample}-{session}"));
            let w = wide(&full);
            assert_eq!(w.last(), Some(&0));
            assert_eq!(String::from_utf16(&w[..w.len() - 1]).unwrap(), full);
        }

        // Seeded valid and invalid names + command_level algebraic properties.
        let alphabet: &[char] = &[
            'a', 'Z', '0', '-', '_', '.', ' ', 'é', '中', '🔥', '\u{200D}', 'א',
        ];
        for case in 0..256 {
            let own = match case {
                0 => 0,
                1 => 0x1000,
                2 => MEDIUM - 1,
                3 => MEDIUM,
                4 => MEDIUM + 1,
                5 => 0x3000,
                6 => u32::MAX,
                _ => next_u64() as u32,
            };
            let lvl = command_level(own);
            assert!(
                lvl <= own,
                "seed={seed:#x} case={case}: lvl {lvl} > own {own}"
            );
            assert!(
                lvl <= MEDIUM,
                "seed={seed:#x} case={case}: lvl {lvl} > MEDIUM"
            );
            assert_eq!(
                command_level(lvl),
                lvl,
                "seed={seed:#x} case={case}: command_level not idempotent"
            );
            let other = next_u64() as u32;
            if own <= other {
                assert!(
                    command_level(own) <= command_level(other),
                    "seed={seed:#x} case={case}: command_level not monotonic"
                );
            }

            let len = (next_u64() as usize % 24) + 1;
            let mut s = String::new();
            for _ in 0..len {
                s.push(alphabet[next_u64() as usize % alphabet.len()]);
            }
            let got = private(&s).unwrap_or_else(|| {
                panic!("seed={seed:#x} case={case}: valid generated name {s:?} failed")
            });
            assert_eq!(got, format!("Facet\\{s}-{session}"));
            let w = wide(&s);
            assert_eq!(w.last(), Some(&0));
            assert_eq!(String::from_utf16(&w[..w.len() - 1]).unwrap(), s);

            // Injecting '\\' or '\0' anywhere must reject the name.
            let bad = if case % 2 == 0 {
                format!("{s}\\tail")
            } else {
                format!("{s}\0tail")
            };
            assert_eq!(
                private(&bad),
                None,
                "seed={seed:#x} case={case}: bad name {bad:?} must be None"
            );
        }

        // High unused PIDs never pass process_takes_commands.
        for case in 0..32 {
            let pid = 0x7FFF_0000u32.wrapping_add((next_u64() as u32) & 0xFFFC);
            assert!(
                !process_takes_commands(pid),
                "seed={seed:#x} case={case}: bogus pid {pid} accepted"
            );
        }
    }
}
