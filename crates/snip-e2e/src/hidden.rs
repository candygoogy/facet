//! A desktop nobody sees, for tests that show windows while the user works at the PC
//! (`hidden.exe`).
//!
//! Windows draws only the input desktop on the screen, so the windows of a process started
//! on a desktop made here ([`Place::new`]) never appear, never take the focus and never get
//! the user's keys or pointer. Seen on 2026-12-23 on the user's PC (Radeon RX 9070 XT): on
//! such a desktop Direct3D 11 gets the real graphics card, DirectComposition and GDI windows
//! are drawn by the compositor and `PrintWindow` with `PW_RENDERFULLCONTENT` reads them
//! back exactly, while Desktop Duplication is refused (`E_ACCESSDENIED`) and Graphics Capture
//! of a window there is refused (`E_INVALIDARG`).
//!
//! Never run tests here that capture a monitor (Graphics Capture of a monitor would show the
//! user's own desktop), send input (`SendInput` goes to the input desktop, the user's), move
//! or clip the real pointer, or use the clipboard: the desktop is in WinSta0, whose clipboard
//! is the user's. A window station of its own would have its own clipboard, but there
//! nothing is drawn and the clipboard was refused (same day), so it is not offered.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop,
    UOI_NAME,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, GetCurrentThreadId, GetExitCodeProcess,
    INFINITE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

/// Set for every process started by [`Place::run`]: the desktop's full name
/// (`station\desktop`).
pub const HIDDEN_DESKTOP_VAR: &str = "SNIP_HIDDEN_DESKTOP";

/// `GENERIC_ALL`: the desktop is this process's own.
const GENERIC_ALL: u32 = 0x1000_0000;
/// `DESKTOP_READOBJECTS`: enough to read a desktop's name.
const DESKTOP_READOBJECTS: u32 = 0x0001;

/// A desktop of this process's own, closed (and gone with its last window) on drop.
pub struct Place {
    desktop: HDESK,
    name: String,
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn object_name(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is writable for its whole length in bytes.
    unsafe {
        GetUserObjectInformationW(
            h,
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            None,
        )
    }
    .ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// The name of the desktop that gets the user's input and is drawn on the screen, if this
/// process may open it (a process in another window station may not).
pub fn input_desktop() -> Option<String> {
    // SAFETY: plain call; the handle is closed below.
    let d = unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        )
    }
    .ok()?;
    let name = object_name(HANDLE(d.0));
    // SAFETY: opened above.
    let _ = unsafe { CloseDesktop(d) };
    name
}

/// `station\desktop` of the calling thread.
pub fn own_desktop() -> Option<String> {
    // SAFETY: neither handle may be closed (Microsoft's notes on both calls).
    let station = unsafe { GetProcessWindowStation() }.ok()?;
    // SAFETY: as above.
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok()?;
    Some(format!(
        "{}\\{}",
        object_name(HANDLE(station.0))?,
        object_name(HANDLE(desktop.0))?
    ))
}

/// The clipboard's change count in the calling process's window station. Reading it
/// touches nothing on the clipboard.
pub fn clipboard_sequence() -> u32 {
    // SAFETY: plain call.
    unsafe { GetClipboardSequenceNumber() }
}

impl Place {
    /// A new desktop in WinSta0, named after `tag` and this process.
    pub fn new(tag: &str) -> Result<Place, String> {
        let name = format!("{tag}-{}", std::process::id());
        let desktop = make_desktop(&name)?;
        Ok(Place {
            desktop,
            name: format!("WinSta0\\{name}"),
        })
    }

    /// `station\desktop`, as `STARTUPINFO.lpDesktop` takes it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Runs `program` with `args` on this desktop, with this process's standard handles,
    /// and returns its exit code. The process and everything it starts are in a job that
    /// ends them all when `limit` passes (exit code 124) or this process ends.
    pub fn run(
        &self,
        program: &OsStr,
        args: &[&OsStr],
        limit: Option<Duration>,
    ) -> Result<u32, String> {
        let mut line = quote(program);
        for a in args {
            line.push(' ');
            line.push_str(&quote(a));
        }
        let mut line = wide(OsStr::new(&line));
        let mut desktop = wide(OsStr::new(&self.name));
        // SAFETY: a job with no name; closed below, which ends what is still in it.
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObjectW: {e}"))?;
        let job = Owned(job);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the structure this information class takes.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|e| format!("SetInformationJobObject: {e}"))?;
        // The child writes to this process's console or pipes.
        let std = |which| {
            // SAFETY: plain calls; a missing handle stays null.
            let h = unsafe { GetStdHandle(which) }.unwrap_or_default();
            if !h.is_invalid() {
                // SAFETY: `h` is one of this process's standard handles.
                let _ = unsafe { SetHandleInformation(h, 1, HANDLE_FLAG_INHERIT) };
            }
            h
        };
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: std(STD_INPUT_HANDLE),
            hStdOutput: std(STD_OUTPUT_HANDLE),
            hStdError: std(STD_ERROR_HANDLE),
            ..Default::default()
        };
        // SAFETY: the variable is read by the child only; this process sets it before the
        // child starts, on this one thread.
        unsafe { std::env::set_var(HIDDEN_DESKTOP_VAR, &self.name) };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: every pointer refers to a live, NUL-terminated buffer of this frame.
        let made = unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                true,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        };
        // SAFETY: as above.
        unsafe { std::env::remove_var(HIDDEN_DESKTOP_VAR) };
        made.map_err(|e| format!("CreateProcessW: {e}"))?;
        let process = Owned(pi.hProcess);
        let thread = Owned(pi.hThread);
        // In the job before it runs a single instruction, so nothing it starts escapes.
        // SAFETY: both handles are this call's own.
        let assigned = unsafe { AssignProcessToJobObject(job.0, process.0) };
        if let Err(e) = assigned {
            // SAFETY: the process is this call's own and still suspended: it never ran.
            let _ = unsafe { TerminateProcess(process.0, 1) };
            return Err(format!("AssignProcessToJobObject: {e}"));
        }
        // SAFETY: the thread was made suspended above.
        unsafe { ResumeThread(thread.0) };
        let wait = limit.map_or(INFINITE, |d| {
            d.as_millis().min(u128::from(INFINITE - 1)) as u32
        });
        // SAFETY: a live process handle.
        if unsafe { WaitForSingleObject(process.0, wait) } != WAIT_OBJECT_0 {
            // SAFETY: as above.
            let _ = unsafe { TerminateJobObject(job.0, 124) };
            // SAFETY: as above.
            let _ = unsafe { WaitForSingleObject(process.0, 5_000) };
            return Ok(124);
        }
        let mut code = 0u32;
        // SAFETY: as above.
        unsafe { GetExitCodeProcess(process.0, &mut code) }
            .map_err(|e| format!("GetExitCodeProcess: {e}"))?;
        // Whatever the program left running on the desktop ends with the job, here.
        // SAFETY: as above.
        let _ = unsafe { TerminateJobObject(job.0, 0) };
        Ok(code)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // SAFETY: made by `Place::new` and closed once, here.
        let _ = unsafe { CloseDesktop(self.desktop) };
    }
}

fn make_desktop(name: &str) -> Result<HDESK, String> {
    let name = wide(OsStr::new(name));
    // SAFETY: the name is NUL-terminated and outlives the call.
    unsafe {
        CreateDesktopW(
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            GENERIC_ALL,
            None,
        )
    }
    .map_err(|e| format!("CreateDesktopW: {e}"))
}

/// A handle closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: each `Owned` holds a handle of its own.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// `arg` quoted for a command line as the C runtime splits it.
pub fn quote(arg: &OsStr) -> String {
    let s = arg.to_string_lossy();
    if !s.is_empty() && !s.contains([' ', '\t', '"']) {
        return s.into_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in s.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_as_the_c_runtime_splits_them() {
        for (arg, quoted) in [
            ("plain", "plain"),
            ("", "\"\""),
            ("two words", "\"two words\""),
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"no\space", r"no\space"),
        ] {
            assert_eq!(quote(OsStr::new(arg)), quoted, "{arg}");
        }
    }
}
