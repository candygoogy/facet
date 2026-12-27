//! Silent, per-user Setup handoff. No shell, elevation verb, user-supplied
//! switches or search for an executable on PATH.

use std::{
    fs::File,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::*,
    },
    core::{PCWSTR, PWSTR, w},
};

use crate::{
    Failure::*,
    Result,
    cache::{Cache, SETUP},
};

/// Publish activity only after the cancel pipe is ready. Setup and
/// Uninstall hold the other mutex before they ask the updater to exit.
pub fn active() -> Result<OwnedHandle> {
    // SAFETY: NUL-terminated constant names, no custom attributes. Transfer
    // the one new handle to its owner and close any successful probe.
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\Facet-Update")).map_err(|_| Busy)?;
        let active = OwnedHandle::from_raw_handle(handle.0);
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\Facet-Setup")) {
            Ok(running) => {
                let _ = CloseHandle(running);
                Err(Busy)
            }
            Err(e) if e.code() == windows::core::HRESULT::from_win32(2) => Ok(active),
            Err(_) => Err(Busy),
        }
    }
}

pub fn unelevated() -> Result<()> {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: the process pseudo-handle is valid, token and output are
    // correctly sized locals. Only a successfully opened token is closed.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|_| Privilege)?;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of_val(&elevation) as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        result.map_err(|_| Privilege)?;
    }
    if elevation.TokenIsElevated != 0 {
        Err(Privilege)
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Ready,
    Recording,
    Picture,
}

pub fn permission(quit: bool) -> Result<Permission> {
    use snip_ipc::{Reply, Request, update};
    let pipe = snip_ipc::session_pipe_name(None).map_err(|_| Core)?;
    let request = Request::PrepareUpdate {
        quit,
        sent: update::counter(),
    };
    match snip_ipc::send(&pipe, &request, 2000) {
        Ok(Reply::Ok) => Ok(Permission::Ready),
        Ok(Reply::Refused { reason }) if reason == update::RECORDING => Ok(Permission::Recording),
        Ok(Reply::Refused { reason }) if reason == update::UNSAVED => Ok(Permission::Picture),
        _ => Err(Core),
    }
}

/// Keep the verified file, its ancestors and the exclusive job lock pinned
/// in the Setup loader until it exits. This process must exit so Setup can
/// replace facet-update.exe. Inno may reopen its payload by name.
pub fn launch(cache: &Cache, setup: &File) -> Result<()> {
    let mut system = [0u16; 32768];
    // SAFETY: the buffer stays alive, including the terminating NUL.
    let n = unsafe {
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut system))
    };
    if n == 0 || n as usize >= system.len() {
        return Err(Install);
    }
    let path = cache.dir.join(SETUP);
    let application: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut cmd: Vec<_> = std::iter::once(b'"' as u16)
        .chain(path.as_os_str().encode_wide())
        .chain(
            "\" /FACETUPDATE /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /NOCLOSEAPPLICATIONS /SP-\0"
                .encode_utf16(),
        )
        .collect();
    let handles: Vec<_> = cache
        .locks
        .iter()
        .chain([setup])
        .map(|f| HANDLE(f.as_raw_handle()))
        .collect();
    let mut bytes = 0;
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: first call asks for the buffer size. The pointer-aligned backing
    // store and handle array stay live until the list is deleted. Only our
    // pinned File handles are inherited, never pipe or other process handles.
    unsafe {
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
        if bytes == 0 {
            return Err(Install);
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        for &handle in &handles {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
                .map_err(|_| Install)?;
        }
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut bytes).map_err(|_| Install)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = list;
        // Both command strings are NUL-terminated. lpApplicationName is the
        // full pinned path, separate from the mutable, fixed-argument line.
        let result = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()),
            size_of_val(handles.as_slice()),
            None,
            None,
        )
        .and_then(|_| {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                true,
                EXTENDED_STARTUPINFO_PRESENT,
                None,
                PCWSTR(system.as_ptr()),
                &startup.StartupInfo,
                &mut info,
            )
        });
        DeleteProcThreadAttributeList(list);
        result.map_err(|_| Install)?;
        let _ = CloseHandle(info.hThread);
        let _ = CloseHandle(info.hProcess);
    }
    Ok(())
}
