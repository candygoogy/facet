//! Other processes of snip's own programs: found by their program file, waited for and ended.
//! For `facet.exe uninstall-cleanup`, which must end every copy before the files go.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::core::HRESULT;
use windows::core::PWSTR;

/// Opens process `pid` to read its program file, wait for it and end it; `None` for this
/// process itself, or one this user may not open.
pub(crate) fn open(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: plain call.
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
    // SAFETY: plain call; the handle is owned below.
    let h = unsafe { OpenProcess(access, false, pid) }.ok()?;
    // SAFETY: a handle just returned, owned by nothing else.
    Some(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Opens process `pid` only to wait for its end and read its exit code: Core watches a
/// recording helper it did not start (one that outlived an earlier Core). `None` when it
/// has ended already or cannot be opened.
pub fn open_to_wait(pid: u32) -> Option<OwnedHandle> {
    if pid == 0 {
        return None;
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: plain call; the handle is owned below.
    let h = unsafe { OpenProcess(access, false, pid) }.ok()?;
    // SAFETY: a handle just returned, owned by nothing else.
    Some(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// What can be told about whether a process still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// It runs.
    Running,
    /// It has ended, or no process has that id.
    Ended,
    /// It cannot be opened (another user's, or one on its way out): not known. As in the
    /// single instance's rule, an unreadable process is taken as ending, not as gone, so
    /// nothing of its is removed now.
    Unknown,
}

/// Whether process `pid` still runs.
pub fn liveness(pid: u32) -> Liveness {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: plain call; the handle is owned below.
    let opened = unsafe { OpenProcess(access, false, pid) }.map_err(|e| e.code());
    liveness_of(opened.map(|h| {
        // SAFETY: a handle just returned, owned by nothing else.
        let h = unsafe { OwnedHandle::from_raw_handle(h.0) };
        // SAFETY: an open handle with SYNCHRONIZE access; a zero wait only looks.
        unsafe { WaitForSingleObject(HANDLE(h.as_raw_handle()), 0) == WAIT_OBJECT_0 }
    }))
}

/// [`liveness`] from what opening the process gave: whether its handle was already
/// signalled, or the error. Only "no such process" (`ERROR_INVALID_PARAMETER`) means ended.
fn liveness_of(opened: Result<bool, HRESULT>) -> Liveness {
    match opened {
        Ok(false) => Liveness::Running,
        Ok(true) => Liveness::Ended,
        Err(e) if e == ERROR_INVALID_PARAMETER.to_hresult() => Liveness::Ended,
        Err(_) => Liveness::Unknown,
    }
}

/// Waits for the process of a handle from [`open_to_wait`] to end, on the caller's thread,
/// and returns its exit code (`u32::MAX` when it cannot be read).
pub fn wait_for_exit(process: &OwnedHandle) -> u32 {
    let h = HANDLE(process.as_raw_handle());
    // SAFETY: `h` is an open handle with SYNCHRONIZE access, kept open by `process`.
    if unsafe { WaitForSingleObject(h, INFINITE) } != WAIT_OBJECT_0 {
        return u32::MAX;
    }
    let mut code = 0u32;
    // SAFETY: as above, with query access; `code` is a live local.
    match unsafe { GetExitCodeProcess(h, &mut code) } {
        Ok(()) => code,
        Err(_) => u32::MAX,
    }
}

/// The full path of the process's program file.
pub(crate) fn image_path(process: &OwnedHandle) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32_768];
    let mut len = u32::try_from(buf.len()).ok()?;
    // SAFETY: `process` has query access; the buffer holds `len` units, which the call is
    // told, and it writes the length back.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    buf.truncate(len as usize);
    Some(PathBuf::from(String::from_utf16_lossy(&buf)))
}

/// Whether the process's program file has one of `names` (without regard to case); `None`
/// when it cannot be read, which for a process of this user means it is ending: Windows no
/// longer tells the program file of a process on its way out (error 31), even a moment
/// before its handle reports the end.
pub(crate) fn image_is_one_of(process: &OwnedHandle, names: &[&str]) -> Option<bool> {
    let path = image_path(process)?;
    let file = path.file_name()?.to_string_lossy();
    Some(names.iter().any(|n| file.eq_ignore_ascii_case(n)))
}

/// Waits up to `wait` for the process to end by itself, then ends it and waits up to
/// `after` for it to be gone. True once it has ended.
pub(crate) fn end(process: &OwnedHandle, wait: Duration, after: Duration) -> bool {
    let h = HANDLE(process.as_raw_handle());
    let ms = |d: Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: `h` is an open handle with SYNCHRONIZE access.
    if unsafe { WaitForSingleObject(h, ms(wait)) } == WAIT_OBJECT_0 {
        return true;
    }
    // SAFETY: as above, with PROCESS_TERMINATE access; the process has not ended, so its id
    // has not been reused.
    let _ = unsafe { TerminateProcess(h, 1) };
    // SAFETY: as above.
    unsafe { WaitForSingleObject(h, ms(after)) == WAIT_OBJECT_0 }
}

/// The session of process `pid`.
fn session_of(pid: u32) -> Option<u32> {
    let mut session = 0u32;
    // SAFETY: `session` is a live local.
    unsafe { ProcessIdToSessionId(pid, &mut session) }.ok()?;
    Some(session)
}

/// Ends every process in this session whose program file is `program` (the same path,
/// without regard to case), other than this one, and waits up to `wait` for each to be gone.
/// Returns how many were found and how many of them are still running.
///
/// For a program that keeps nothing unsaved (snip-ui writes each setting as it changes), so
/// it is ended at once rather than asked to close.
pub fn end_programs_at(program: &Path, wait: Duration) -> (usize, usize) {
    let Some(name) = program
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
    else {
        return (0, 0);
    };
    let wanted = program.to_string_lossy().to_lowercase();
    // SAFETY: plain call.
    let Some(me) = session_of(unsafe { GetCurrentProcessId() }) else {
        return (0, 0);
    };
    let (mut found, mut left) = (0, 0);
    for pid in pids_named(&name) {
        if session_of(pid) != Some(me) {
            continue;
        }
        let Some(process) = open(pid) else {
            continue;
        };
        let same =
            image_path(&process).is_some_and(|p| p.to_string_lossy().to_lowercase() == wanted);
        if !same {
            continue;
        }
        found += 1;
        if !end(&process, Duration::ZERO, wait) {
            left += 1;
        }
    }
    (found, left)
}

/// The ids of the processes whose program file is named `name`.
fn pids_named(name: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    // SAFETY: plain call; the handle is owned below.
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return pids;
    };
    // SAFETY: a handle just returned, owned by nothing else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
    let snap = HANDLE(snapshot.as_raw_handle());
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `entry` is valid with its size set, for each call.
    let mut more = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(name) {
            pids.push(entry.th32ProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    pids
}

#[cfg(test)]
mod liveness_tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

    /// Re-review N3: a process that cannot be opened is not taken as ended.
    #[test]
    fn a_process_that_cannot_be_opened_is_not_taken_as_ended() {
        assert_eq!(liveness_of(Ok(false)), Liveness::Running);
        assert_eq!(liveness_of(Ok(true)), Liveness::Ended);
        assert_eq!(
            liveness_of(Err(ERROR_INVALID_PARAMETER.to_hresult())),
            Liveness::Ended
        );
        assert_eq!(
            liveness_of(Err(ERROR_ACCESS_DENIED.to_hresult())),
            Liveness::Unknown
        );
        // SAFETY: plain call.
        assert_eq!(
            liveness(unsafe { GetCurrentProcessId() }),
            Liveness::Running
        );
    }
}
