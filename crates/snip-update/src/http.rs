//! Synchronous WinHTTP on a disposable worker. Only this worker owns native
//! handles. The job thread enforces a wall-clock deadline even for a proxy
//! discovery stall or one byte per receive timeout.

use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::mpsc,
    time::{Duration, Instant},
};

use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::{
    Failure::{self, *},
    Progress, Result,
};

const API: &str = "api.github.com";
const GITHUB: &str = "github.com";
/// GitHub's download servers, `release-assets` in 2026. The name and the path have changed
/// before, so any one of them is followed: the signature decides what may run.
const CDN: &str = ".githubusercontent.com";

#[derive(Clone, Copy, Default)]
pub struct Http {
    #[cfg(test)]
    pub port: u16,
    #[cfg(test)]
    pub deadline: Option<Duration>,
}

impl Http {
    pub fn latest(self, progress: &Progress) -> Result<Vec<u8>> {
        self.get(
            API,
            "/repos/candygoogy/facet/releases/latest".into(),
            512 * 1024,
            None,
            progress,
        )
    }

    pub fn asset(
        self,
        version: &str,
        name: &str,
        limit: u64,
        size: Option<u64>,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        self.get(
            GITHUB,
            format!("/candygoogy/facet/releases/download/v{version}/{name}"),
            limit,
            size,
            progress,
        )
    }

    fn get(
        self,
        host: &'static str,
        path: String,
        limit: u64,
        size: Option<u64>,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        progress.check()?;
        let timeout = Duration::from_secs(if size.is_some() { 300 } else { 30 });
        #[cfg(test)]
        let timeout = self.deadline.unwrap_or(timeout);
        let deadline = Instant::now() + timeout;
        let (tx, rx) = mpsc::sync_channel(1);
        let state = progress.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let result = self.fetch(host, &path, limit, size, &state);
                let _ = tx.send(result);
            })
            .map_err(|_| Network)?;
        // A synchronous receive may be stalled, even after the UI exits.
        let mut checked = Instant::now();
        loop {
            progress.check()?;
            if checked.elapsed() >= Duration::from_secs(1) {
                progress.consent()?;
                checked = Instant::now();
            }
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Timeout)?;
            match rx.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Network),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn fetch(
        self,
        host: &str,
        path: &str,
        limit: u64,
        size: Option<u64>,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        let (mut host, mut path) = (host.to_owned(), path.to_owned());
        loop {
            progress.check()?;
            let request = self.request(&host, &path, progress)?;
            match request.header(WINHTTP_QUERY_STATUS_CODE)?.as_deref() {
                Some("200") => return request.read(limit, size, progress),
                Some("301" | "302" | "303" | "307" | "308") if host == GITHUB => {
                    let location = request.header(WINHTTP_QUERY_LOCATION)?.ok_or(Redirect)?;
                    let (server, rest) = redirect(&location)?;
                    (host, path) = (server.to_owned(), rest.to_owned());
                }
                Some(code) if code.starts_with('3') => return Err(Redirect),
                _ => return Err(Network),
            }
        }
    }

    fn request(self, host: &str, path: &str, progress: &Progress) -> Result<Request> {
        #[cfg(not(test))]
        let (proxy, host, port, flags) = (
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            host,
            443,
            WINHTTP_FLAG_SECURE,
        );
        #[cfg(test)]
        let (proxy, host, port, flags) = {
            assert!(matches!(host, API | GITHUB) || host.ends_with(CDN));
            assert_ne!(self.port, 0);
            (
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                "127.0.0.1",
                self.port,
                WINHTTP_OPEN_REQUEST_FLAGS(0),
            )
        };
        // SAFETY: all strings live until these synchronous calls return. Handles
        // are checked on creation and retained until their children are closed.
        unsafe {
            let session = Handle::new(WinHttpOpen(w!("Facet"), proxy, None, None, 0))?;
            WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 10000).map_err(network)?;
            session.option(
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
            )?;
            let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &HSTRING::from(path),
                None,
                None,
                std::ptr::null(),
                flags,
            ))?;
            request.option(
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES
                    | WINHTTP_DISABLE_AUTHENTICATION
                    | WINHTTP_DISABLE_REDIRECTS,
            )?;
            request.option(
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
            )?;
            request.option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 64 * 1024)?;
            progress.consent()?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(network)?;
            WinHttpReceiveResponse(request.0, null_mut()).map_err(network)?;
            Ok(Request {
                request,
                _connection: connection,
                _session: session,
            })
        }
    }
}

/// The host and path of the single hop from github.com to one of its download servers: HTTPS
/// on the usual port, one plain name before [`CDN`], and no characters WinHTTP could read
/// differently.
fn redirect(location: &str) -> Result<(&str, &str)> {
    let rest = location.strip_prefix("https://").ok_or(Redirect)?;
    let (host, path) = rest.split_at(rest.find('/').ok_or(Redirect)?);
    let name = host.strip_suffix(CDN).ok_or(Redirect)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || !path
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'\\' && b != b'#')
    {
        return Err(Redirect);
    }
    Ok((host, path))
}

fn network(e: windows::core::Error) -> Failure {
    if e.code() == windows::core::HRESULT::from_win32(ERROR_WINHTTP_TIMEOUT) {
        Timeout
    } else {
        Network
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            Err(Network)
        } else {
            Ok(Self(raw))
        }
    }

    fn option(&self, option: u32, value: u32) -> Result<()> {
        // SAFETY: all options used here take a DWORD, copied on return.
        unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) }
            .map_err(network)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: single owner of a non-null synchronous WinHTTP handle.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

struct Request {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

impl Request {
    fn header(&self, query: u32) -> Result<Option<String>> {
        let mut buffer = [0u16; 8192];
        let mut bytes = size_of_val(&buffer) as u32;
        // SAFETY: writable UTF-16 buffer with size in bytes. No custom name
        // or index. On success WinHTTP excludes the terminating NUL.
        match unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                query,
                PCWSTR::null(),
                Some(buffer.as_mut_ptr().cast()),
                &mut bytes,
                null_mut(),
            )
        } {
            Ok(()) => String::from_utf16(&buffer[..bytes as usize / 2])
                .map(Some)
                .map_err(|_| Network),
            Err(e)
                if e.code()
                    == windows::core::HRESULT::from_win32(ERROR_WINHTTP_HEADER_NOT_FOUND) =>
            {
                Ok(None)
            }
            Err(e) => Err(network(e)),
        }
    }

    fn read(&self, limit: u64, size: Option<u64>, progress: &Progress) -> Result<Vec<u8>> {
        let declared = self
            .header(WINHTTP_QUERY_CONTENT_LENGTH)?
            .map(|s| s.parse::<u64>().map_err(|_| Network))
            .transpose()?;
        if declared.is_some_and(|n| n > limit) {
            return Err(TooLarge);
        }
        if size.is_some() && declared.is_some() && declared != size {
            return Err(Truncated);
        }
        let mut data = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            progress.check()?;
            let mut n = 0;
            // SAFETY: this is a synchronous request. The buffer and count
            // remain live for the read and only the initialised prefix is used.
            unsafe {
                WinHttpReadData(
                    self.request.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut n,
                )
            }
            .map_err(network)?;
            if n == 0 {
                break;
            }
            if data.len() as u64 + u64::from(n) > limit {
                return Err(TooLarge);
            }
            data.try_reserve(n as usize).map_err(|_| TooLarge)?;
            data.extend_from_slice(&buf[..n as usize]);
            if size.is_some() {
                progress.received(data.len() as u64);
            }
        }
        if size
            .or(declared)
            .is_some_and(|expected| expected != data.len() as u64)
        {
            return Err(Truncated);
        }
        Ok(data)
    }
}
