//! Where a server that found its pipe's name taken by another program says which name it
//! listens on instead: a small named memory block in Facet's private namespace
//! (`snip_names::private`), which only this user's programs at Medium integrity or above can
//! make or read. It lasts while the server keeps it: no file, nothing left behind.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::HSTRING;

/// The block's size: a length in UTF-16 units, then the name.
const SIZE: usize = 1024;
/// The longest name kept, in UTF-16 units.
const MAX_UNITS: usize = SIZE / 2 - 2;

/// The block's name for the pipe `pipe`: a hash of it, in the private namespace.
fn block_name(pipe: &str) -> Option<String> {
    let hash = pipe
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    snip_names::private(&format!("snip-pipe-{hash:016x}"))
}

/// A published name, kept until dropped.
pub(crate) struct Published(#[allow(dead_code, reason = "held open")] OwnedHandle);

impl Published {
    /// Says that the server of `pipe` listens on `instead`. `None` when the private
    /// namespace cannot be made, or another server of this user published one already.
    pub(crate) fn new(pipe: &str, instead: &str) -> Option<Published> {
        let units: Vec<u16> = instead.encode_utf16().collect();
        if units.len() > MAX_UNITS {
            return None;
        }
        let name = HSTRING::from(block_name(pipe)?);
        // SAFETY: a mapping of the paging file, named by `name`, which outlives the call;
        // the handle is owned below.
        let h = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                SIZE as u32,
                &name,
            )
        }
        .ok()?;
        // SAFETY: no call between CreateFileMappingW and this read changes the last error.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: CreateFileMappingW succeeded; nothing else owns the handle.
        let h = unsafe { OwnedHandle::from_raw_handle(h.0) };
        if existed {
            return None;
        }
        let view = View::map(raw(&h), FILE_MAP_WRITE)?;
        let len = units.len() as u16;
        // SAFETY: the view is `SIZE` bytes, page aligned and writable; `len` and the units
        // fit in it (checked above).
        unsafe {
            let base = view.0.Value.cast::<u16>();
            std::ptr::copy_nonoverlapping(units.as_ptr(), base.add(1), units.len());
            base.write(len);
        }
        Some(Published(h))
    }
}

/// The name the server of `pipe` published, if one did and it is a pipe name.
pub(crate) fn lookup(pipe: &str) -> Option<String> {
    let name = HSTRING::from(block_name(pipe)?);
    // SAFETY: `name` is NUL-terminated and outlives the call; the handle is owned below.
    let h = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &name) }.ok()?;
    // SAFETY: OpenFileMappingW succeeded; nothing else owns the handle.
    let h = unsafe { OwnedHandle::from_raw_handle(h.0) };
    let view = View::map(raw(&h), FILE_MAP_READ)?;
    // SAFETY: the view is `SIZE` readable bytes, page aligned; the length is checked before
    // the units it names are read.
    let units = unsafe {
        let base = view.0.Value.cast::<u16>().cast_const();
        let len = usize::from(base.read());
        if len == 0 || len > MAX_UNITS {
            return None;
        }
        std::slice::from_raw_parts(base.add(1), len).to_vec()
    };
    let found = String::from_utf16(&units).ok()?;
    found.starts_with(&format!("{pipe}-")).then_some(found)
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// A mapped view of a block, unmapped on drop.
struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn map(h: HANDLE, access: windows::Win32::System::Memory::FILE_MAP) -> Option<View> {
        // SAFETY: `h` is a live mapping of at least `SIZE` bytes.
        let view = unsafe { MapViewOfFile(h, access, 0, 0, SIZE) };
        (!view.Value.is_null()).then_some(View(view))
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: mapped by MapViewOfFile, unmapped once here.
        let _ = unsafe { UnmapViewOfFile(self.0) };
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_published_name_is_found_while_kept_and_only_then() {
        let pipe = format!(r"\\.\pipe\published-test-{}", std::process::id());
        assert_eq!(lookup(&pipe), None);
        let instead = format!("{pipe}-0123456789abcdef");
        let kept = Published::new(&pipe, &instead).expect("published");
        assert_eq!(lookup(&pipe).as_deref(), Some(instead.as_str()));
        assert!(Published::new(&pipe, &instead).is_none(), "published once");
        drop(kept);
        assert_eq!(lookup(&pipe), None);
        // Only a name of that pipe's family counts.
        let other = Published::new(&pipe, r"\\.\pipe\elsewhere").expect("published");
        assert_eq!(lookup(&pipe), None);
        drop(other);
    }
}
