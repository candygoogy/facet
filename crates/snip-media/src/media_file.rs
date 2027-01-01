//! Opening local media files. The URL resolver can reject a deep path
//! even when the file is already openable by name.

#![expect(unsafe_code, reason = "deep paths need Media Foundation byte streams")]

use std::path::Path;

use windows::Win32::Foundation::{
    ERROR_BAD_NETPATH, ERROR_FILENAME_EXCED_RANGE, ERROR_PATH_NOT_FOUND, MAX_PATH,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFSinkWriter, IMFSourceReader, MF_ACCESSMODE_READ, MF_ACCESSMODE_READWRITE,
    MF_FILEFLAGS_NONE, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_OPENMODE_RESET_IF_EXIST, MFCreateFile,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromByteStream, MFCreateSourceReaderFromURL,
};
use windows::core::{Error, HSTRING, PCWSTR, Result};

/// Keep ordinary errors, including full disks and sharing violations. Only
/// retry a path the resolver could not handle, in its extended-length form.
fn long_form(url: &HSTRING, error: Error) -> Result<HSTRING> {
    if ![
        ERROR_PATH_NOT_FOUND.to_hresult(),
        ERROR_FILENAME_EXCED_RANGE.to_hresult(),
        ERROR_BAD_NETPATH.to_hresult(),
    ]
    .contains(&error.code())
    {
        return Err(error);
    }
    let Ok(path) = std::fs::canonicalize(url.to_os_string()) else {
        return Err(error);
    };
    let name = HSTRING::from(path.as_os_str());
    // An already extended path can itself be mistaken for a network URL.
    if name.len() < MAX_PATH as usize && name != *url {
        return Err(error);
    }
    Ok(name)
}

pub(crate) fn reader(url: &HSTRING, attrs: Option<&IMFAttributes>) -> Result<IMFSourceReader> {
    // SAFETY: the strings, attributes and byte stream live through the calls.
    unsafe {
        MFCreateSourceReaderFromURL(url, attrs).or_else(|e| {
            let name = long_form(url, e)?;
            let file = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                &name,
            )?;
            MFCreateSourceReaderFromByteStream(&file, attrs)
        })
    }
}

/// The URL writer can create a file. The deep-path fallback only resets a file
/// already reserved by Core or the job. The attributes supply the container
/// type, so the byte-stream writer needs no URL or filename extension.
pub(crate) fn reserved_writer(path: &Path, attrs: &IMFAttributes) -> Result<IMFSinkWriter> {
    let url = HSTRING::from(path.as_os_str());
    // SAFETY: the strings, attributes and byte stream live through the calls.
    unsafe {
        MFCreateSinkWriterFromURL(&url, None, attrs).or_else(|e| {
            let name = long_form(&url, e)?;
            let file = MFCreateFile(
                MF_ACCESSMODE_READWRITE,
                MF_OPENMODE_RESET_IF_EXIST,
                MF_FILEFLAGS_NONE,
                &name,
            )?;
            MFCreateSinkWriterFromURL(PCWSTR::null(), &file, attrs)
        })
    }
}
