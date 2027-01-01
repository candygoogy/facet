//! A byte stream whose file comes later: it keeps what is written in memory until a file is
//! attached ([`Deferred::attach`]), then writes those bytes into it and goes on in the file.
//! A sink writer made over it ahead of a recording (the encoder warm-up, `encoder::Warm`)
//! becomes the recording's own once the recording's file is known, and no file exists
//! before then: a warm-up that is never used leaves nothing on disk.

#![expect(unsafe_code, reason = "IStream receives raw buffers from COM")]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, S_OK, STG_E_INVALIDFUNCTION};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC,
    STGM_READWRITE, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, implement};

/// Where the bytes are.
enum Store {
    /// Before the file: the bytes so far and the position.
    Memory {
        bytes: Vec<u8>,
        pos: u64,
    },
    File(File),
}

impl Store {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self {
            Store::Memory { bytes, pos } => {
                let start = usize::try_from(*pos).map_err(std::io::Error::other)?;
                let end = start + data.len();
                if bytes.len() < end {
                    bytes.resize(end, 0);
                }
                bytes[start..end].copy_from_slice(data);
                *pos = end as u64;
                Ok(())
            }
            Store::File(f) => f.write_all(data),
        }
    }

    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Store::Memory { bytes, pos } => {
                let start = usize::try_from(*pos).unwrap_or(usize::MAX).min(bytes.len());
                let n = out.len().min(bytes.len() - start);
                out[..n].copy_from_slice(&bytes[start..start + n]);
                *pos = (start + n) as u64;
                Ok(n)
            }
            Store::File(f) => {
                let mut done = 0;
                while done < out.len() {
                    match f.read(&mut out[done..])? {
                        0 => break,
                        n => done += n,
                    }
                }
                Ok(done)
            }
        }
    }

    fn len(&self) -> std::io::Result<u64> {
        match self {
            Store::Memory { bytes, .. } => Ok(bytes.len() as u64),
            Store::File(f) => Ok(f.metadata()?.len()),
        }
    }

    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        match self {
            Store::Memory { bytes, pos } => {
                let base = match to {
                    SeekFrom::Start(n) => Some(n),
                    SeekFrom::Current(d) => pos.checked_add_signed(d),
                    SeekFrom::End(d) => (bytes.len() as u64).checked_add_signed(d),
                };
                *pos = base.ok_or_else(|| std::io::Error::other("seek before the start"))?;
                Ok(*pos)
            }
            Store::File(f) => f.seek(to),
        }
    }

    fn set_len(&mut self, len: u64) -> std::io::Result<()> {
        match self {
            Store::Memory { bytes, .. } => {
                bytes.resize(usize::try_from(len).map_err(std::io::Error::other)?, 0);
                Ok(())
            }
            Store::File(f) => f.set_len(len),
        }
    }
}

/// The handle kept beside the stream: it attaches the file.
#[derive(Clone)]
pub(crate) struct Deferred(Arc<Mutex<Store>>);

impl Deferred {
    /// A new stream in memory, and its handle.
    pub(crate) fn new() -> (IStream, Deferred) {
        let store = Arc::new(Mutex::new(Store::Memory {
            bytes: Vec::new(),
            pos: 0,
        }));
        let stream: IStream = Stream(Arc::clone(&store)).into();
        (stream, Deferred(store))
    }

    /// Creates the file at `path` (replacing any file there, as a sink writer made on the
    /// path does), writes the bytes so far into it at the same position, and sends every
    /// later read and write there. Fails if a file is attached already.
    pub(crate) fn attach(&self, path: &Path) -> std::io::Result<()> {
        let mut store = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Store::Memory { bytes, pos } = &*store else {
            return Err(std::io::Error::other("a file is attached already"));
        };
        let mut f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        f.write_all(bytes)?;
        f.seek(SeekFrom::Start(*pos))?;
        *store = Store::File(f);
        Ok(())
    }

    /// Bytes held in memory before a file is attached.
    pub(crate) fn held(&self) -> usize {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Store::Memory { bytes, .. } => bytes.capacity(),
            Store::File(_) => 0,
        }
    }
}

#[implement(IStream)]
struct Stream(Arc<Mutex<Store>>);

impl Stream {
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn io_error(e: &std::io::Error) -> windows::core::Error {
    e.raw_os_error()
        .map_or(E_FAIL, |c| HRESULT::from_win32(c as u32))
        .into()
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, pv: *mut core::ffi::c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: the caller gives a buffer of `cb` bytes at `pv`.
        let out = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        let r = self.store().read(out);
        match r {
            Ok(n) => {
                if !pcbread.is_null() {
                    // SAFETY: a caller's out pointer, checked above.
                    unsafe { *pcbread = n as u32 };
                }
                S_OK
            }
            Err(e) => io_error(&e).code(),
        }
    }

    fn Write(&self, pv: *const core::ffi::c_void, cb: u32, pcbwritten: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: the caller gives `cb` bytes at `pv`.
        let data = unsafe { std::slice::from_raw_parts(pv.cast::<u8>(), cb as usize) };
        match self.store().write(data) {
            Ok(()) => {
                if !pcbwritten.is_null() {
                    // SAFETY: a caller's out pointer, checked above.
                    unsafe { *pcbwritten = cb };
                }
                S_OK
            }
            Err(e) => io_error(&e).code(),
        }
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(
        &self,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> windows::core::Result<()> {
        let to = match dworigin {
            STREAM_SEEK_SET => SeekFrom::Start(
                u64::try_from(dlibmove).map_err(|_| windows::core::Error::from(E_INVALIDARG))?,
            ),
            STREAM_SEEK_CUR => SeekFrom::Current(dlibmove),
            STREAM_SEEK_END => SeekFrom::End(dlibmove),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let at = self.store().seek(to).map_err(|e| io_error(&e))?;
        if !plibnewposition.is_null() {
            // SAFETY: a caller's out pointer, checked above.
            unsafe { *plibnewposition = at };
        }
        Ok(())
    }

    fn SetSize(&self, libnewsize: u64) -> windows::core::Result<()> {
        self.store().set_len(libnewsize).map_err(|e| io_error(&e))
    }

    fn CopyTo(
        &self,
        _pstm: windows::core::Ref<IStream>,
        _cb: u64,
        _pcbread: *mut u64,
        _pcbwritten: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(
        &self,
        _liboffset: u64,
        _cb: u64,
        _dwlocktype: &LOCKTYPE,
    ) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(
        &self,
        _liboffset: u64,
        _cb: u64,
        _dwlocktype: u32,
    ) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> windows::core::Result<()> {
        if pstatstg.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let len = self.store().len().map_err(|e| io_error(&e))?;
        // SAFETY: a caller's out pointer, checked above. No name is given (as if
        // STATFLAG_NONAME), so nothing is left for the caller to free.
        unsafe {
            *pstatstg = STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: len,
                grfMode: STGM_READWRITE,
                ..Default::default()
            };
        }
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(s: &IStream, data: &[u8]) {
        let mut n = 0;
        // SAFETY: `data` outlives the call; `n` is a live local.
        unsafe { s.Write(data.as_ptr().cast(), data.len() as u32, Some(&mut n)) }
            .ok()
            .unwrap();
        assert_eq!(n as usize, data.len());
    }

    fn seek(s: &IStream, to: i64, from: STREAM_SEEK) -> u64 {
        let mut at = 0;
        // SAFETY: `at` is a live local.
        unsafe { s.Seek(to, from, Some(&mut at)) }.unwrap();
        at
    }

    /// What was written before the file, a seek back over it included, is in the file once
    /// attached, and writing goes on there at the same position.
    #[test]
    fn bytes_before_the_file_land_in_it_at_their_place() {
        let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/tmp"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("deferred-{}.bin", std::process::id()));
        let (s, handle) = Deferred::new();
        write(&s, b"head");
        write(&s, b"....");
        assert_eq!(seek(&s, 4, STREAM_SEEK_SET), 4);
        write(&s, b"ABCD");
        assert_eq!(seek(&s, 0, STREAM_SEEK_CUR), 8);
        assert_eq!(seek(&s, 0, STREAM_SEEK_END), 8);
        assert!(!path.exists(), "no file before it is attached");
        handle.attach(&path).unwrap();
        assert!(handle.attach(&path).is_err());
        write(&s, b"-tail");
        assert_eq!(seek(&s, -5, STREAM_SEEK_CUR), 8);
        let mut stat = STATSTG::default();
        // SAFETY: `stat` is a live local.
        unsafe { s.Stat(&mut stat, windows::Win32::System::Com::STATFLAG_NONAME) }.unwrap();
        assert_eq!(stat.cbSize, 13);
        drop(s);
        assert_eq!(std::fs::read(&path).unwrap(), b"headABCD-tail");
        std::fs::remove_file(&path).unwrap();
    }
}
