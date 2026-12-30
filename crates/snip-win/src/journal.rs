//! The settings-change journal: every Windows setting snip changes, with its old value, so
//! each can be put back when its feature is switched off or snip is removed, even after a
//! crash.
//!
//! The old value reaches the journal file before the new value reaches the setting.

use std::io::Write;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_QWORD, REG_SZ, REG_VALUE_TYPE,
    RRF_NOEXPAND, RRF_RT_ANY, RegCloseKey, RegDeleteKeyValueW, RegDeleteKeyW, RegDeleteTreeW,
    RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetKeyValueW,
};
use windows::core::{Owned, PCWSTR, PWSTR};

use crate::system::wide;
use crate::{PRINT_SCREEN, STARTUP, SystemSetting, WinError};

/// The registry types whose original bytes the journal can reconstruct from text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RegistryType {
    /// An unsigned 32-bit integer.
    #[serde(rename = "REG_DWORD")]
    Dword,
    /// An unsigned 64-bit integer.
    #[serde(rename = "REG_QWORD")]
    Qword,
    /// Literal text.
    #[serde(rename = "REG_SZ")]
    String,
    /// Text whose environment variables Windows expands on use.
    #[serde(rename = "REG_EXPAND_SZ")]
    ExpandString,
}

impl RegistryType {
    fn raw(self) -> REG_VALUE_TYPE {
        match self {
            Self::Dword => REG_DWORD,
            Self::Qword => REG_QWORD,
            Self::String => REG_SZ,
            Self::ExpandString => REG_EXPAND_SZ,
        }
    }
}

/// A missing value has neither text nor type. Text-only stores supply no type.
type Original = (Option<String>, Option<RegistryType>);

/// Where settings live: a key holds named values, each with text data.
pub trait Store {
    /// The data of `value` under `key`, or `None` if it is absent.
    fn read(&self, key: &str, value: &str) -> Option<String>;
    /// Only a missing value may give `Ok(None)`. A fallible store must override
    /// this for journal writes and verification.
    fn read_checked(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        Ok(self.read(key, value))
    }
    /// A damaged command is not an owner. An inaccessible one might be.
    fn read_command(&self, key: &str) -> Result<Option<String>, WinError> {
        self.read_checked(key, "")
    }
    /// Reads an original for a text registration. Only a missing value may
    /// give `Ok(None)`. Stores with fallible reads or non-text values must override this.
    fn read_registration(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        self.read_checked(key, value)
    }
    /// Reads the text and its type together. A command may replace only text.
    fn read_original(&self, key: &str, value: &str, numbers: bool) -> Result<Original, WinError> {
        let data = if numbers {
            self.read_checked(key, value)?
        } else {
            self.read_registration(key, value)?
        };
        Ok((data, None))
    }
    /// Preserve the recorded type even if the value has disappeared. A text-only
    /// store cannot safely restore a typed value. The journal verifies each write.
    fn write_typed(
        &mut self,
        key: &str,
        value: &str,
        data: Option<&str>,
        original: Option<RegistryType>,
    ) {
        if original.is_none() {
            self.write(key, value, data);
        }
    }
    /// Sets the data of `value` under `key`; `None` deletes the value.
    fn write(&mut self, key: &str, value: &str, data: Option<&str>);
    /// Whether `key` exists. A store that only holds values cannot tell and says yes.
    fn has_key(&self, _key: &str) -> bool {
        true
    }
    /// Deletes `key` itself if it holds no value and no subkey, so a key a feature created
    /// goes once its values are put back. A store that only holds values does nothing.
    fn remove_empty_key(&mut self, _key: &str) {}
    /// Leave other people's contents alone. Report a refused empty-key removal.
    fn prune_owned(&mut self, key: &str) -> Result<(), WinError> {
        self.remove_empty_key(key);
        Ok(())
    }
    /// The names of `key`'s direct subkeys (none when it is missing). A store that only
    /// holds values has none.
    fn subkeys(&self, _key: &str) -> Vec<String> {
        Vec::new()
    }
    /// Deletes `key` with every value and subkey under it. For records Windows keeps about
    /// snip under keys of their own, which uninstalling removes whole. A store that only
    /// holds values does nothing.
    fn remove_key_tree(&mut self, _key: &str) {}
}

/// The registry of the current user. Keys are written `HKCU\...` (or `HKEY_CURRENT_USER\...`);
/// any other key reads as absent and is never written.
///
/// Data is text. A DWORD or QWORD reads as its decimal number; REG_SZ and REG_EXPAND_SZ read
/// as their text, unexpanded. Other types read as absent. A write keeps the value's current
/// type when the data fits it; a new value becomes a DWORD when the data is a decimal number
/// that fits 32 bits, and REG_SZ otherwise.
#[derive(Debug, Clone, Copy, Default)]
pub struct RegistryStore;

impl Store for RegistryStore {
    fn read_command(&self, key: &str) -> Result<Option<String>, WinError> {
        let subkey = hkcu_subkey(key).ok_or_else(|| WinError::failed("invalid command key"))?;
        Ok(reg_read_checked(subkey, "")?.and_then(|raw| journal_data(raw, false).ok()))
    }

    fn prune_owned(&mut self, key: &str) -> Result<(), WinError> {
        self.remove_empty_key(key);
        if hkcu_subkey(key).and_then(key_counts) == Some((0, 0)) {
            return Err(WinError::failed(
                "Windows could not remove an empty application key",
            ));
        }
        Ok(())
    }

    fn read_original(&self, key: &str, value: &str, numbers: bool) -> Result<Original, WinError> {
        let subkey = hkcu_subkey(key).ok_or_else(|| WinError::failed("invalid journal key"))?;
        journal_original(reg_read_checked(subkey, value)?, numbers)
    }

    fn read_checked(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        self.read_original(key, value, true).map(|(data, _)| data)
    }

    fn read_registration(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        let subkey =
            hkcu_subkey(key).ok_or_else(|| WinError::failed("invalid registration key"))?;
        let prog_id = key.ends_with(r"\OpenWithProgids") && !value.is_empty();
        registration_data(reg_read_checked(subkey, value)?, prog_id)
    }

    fn read(&self, key: &str, value: &str) -> Option<String> {
        let (ty, bytes) = reg_read(hkcu_subkey(key)?, value)?;
        match ty {
            REG_DWORD => Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?).to_string()),
            REG_QWORD => Some(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?).to_string()),
            REG_SZ | REG_EXPAND_SZ => {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .take_while(|u| *u != 0)
                    .collect();
                Some(String::from_utf16_lossy(&units))
            }
            _ => None,
        }
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        self.write_typed(key, value, data, None);
    }

    fn write_typed(
        &mut self,
        key: &str,
        value: &str,
        data: Option<&str>,
        original: Option<RegistryType>,
    ) {
        let Some(subkey) = hkcu_subkey(key) else {
            return;
        };
        // A failed type lookup must not silently change a value's type.
        let current = if data.is_some() || original.is_some() {
            let Ok(raw) = reg_read_checked(subkey, value) else {
                return;
            };
            raw.map(|(ty, _)| ty)
        } else {
            None
        };
        let Ok(raw) = registry_write(current, original, data) else {
            return;
        };
        let (subkey_w, value_w) = (wide(subkey), wide(value));
        let Some((ty, bytes)) = raw else {
            // SAFETY: both names are NUL-terminated. A missing value is not an error here.
            let _ = unsafe {
                RegDeleteKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey_w.as_ptr()),
                    PCWSTR(value_w.as_ptr()),
                )
            };
            return;
        };
        let Ok(size) = u32::try_from(bytes.len()) else {
            return;
        };
        // SAFETY: both names are NUL-terminated; the data buffer holds `size` bytes. The key
        // is created if it is missing.
        let _ = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                PCWSTR(value_w.as_ptr()),
                ty.0,
                Some(bytes.as_ptr().cast()),
                size,
            )
        };
    }

    fn has_key(&self, key: &str) -> bool {
        hkcu_subkey(key).is_none_or(|subkey| keep_key(open_key(subkey)))
    }

    fn remove_empty_key(&mut self, key: &str) {
        let Some(subkey) = hkcu_subkey(key).filter(|s| !s.is_empty()) else {
            return;
        };
        if key_counts(subkey) != Some((0, 0)) {
            return;
        }
        let name = wide(subkey);
        // SAFETY: the name is NUL-terminated. RegDeleteKeyW never deletes a key that has
        // subkeys; a value written into it since the look above would go with it, which
        // only another program writing our own keys at that moment could cause.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr())) };
    }

    fn subkeys(&self, key: &str) -> Vec<String> {
        let Some(subkey) = hkcu_subkey(key) else {
            return Vec::new();
        };
        let name = wide(subkey);
        let mut opened = HKEY::default();
        // SAFETY: the name is NUL-terminated; `opened` receives the handle, closed below.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(name.as_ptr()),
                None,
                KEY_READ,
                &mut opened,
            )
        };
        if status != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut names = Vec::new();
        // A key name is at most 255 characters.
        let mut buf = [0u16; 256];
        for index in 0u32.. {
            let mut len = buf.len() as u32;
            // SAFETY: `opened` is open; the buffer holds `len` characters, which the call is told.
            let status = unsafe {
                RegEnumKeyExW(
                    opened,
                    index,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        // SAFETY: opened above and not used afterwards.
        let _ = unsafe { RegCloseKey(opened) };
        names
    }

    fn remove_key_tree(&mut self, key: &str) {
        // Never the hive itself, nor a key directly under it (`Software`, `Control Panel`).
        let Some(subkey) = hkcu_subkey(key).filter(|s| s.trim_matches('\\').contains('\\')) else {
            return;
        };
        let name = wide(subkey);
        // SAFETY: the name is NUL-terminated. With a subkey named, the key itself goes too;
        // a missing key is not an error here.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr())) };
    }
}

/// The registry of the current user moved under `HKCU\Software\snip-test\<tag>`: every
/// `HKCU\X` is read and written as `HKCU\Software\snip-test\<tag>\X`, with
/// [`RegistryStore`]'s rules. For test copies of snip (`SNIP_TEST_REGISTRY`), which then
/// never touch the user's own settings. Keys outside the current user's hive read as absent
/// and are never written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRegistryStore {
    /// `HKCU\Software\snip-test\<tag>`.
    root: String,
}

impl TestRegistryStore {
    /// The key every test store lives under.
    pub const PARENT: &str = r"HKCU\Software\snip-test";

    /// The store under [`Self::PARENT`]`\<tag>`. Only ASCII letters, digits, `-` and `_` of
    /// `tag` are kept (an empty result becomes `default`), so the store never leaves its key.
    pub fn new(tag: &str) -> TestRegistryStore {
        let mut safe: String = tag
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if safe.is_empty() {
            safe.push_str("default");
        }
        TestRegistryStore {
            root: format!(r"{}\{safe}", Self::PARENT),
        }
    }

    /// The store's own key, `HKCU\Software\snip-test\<tag>`.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Where `key` lives in this store; `None` for keys outside the current user's hive.
    fn map(&self, key: &str) -> Option<String> {
        hkcu_subkey(key).map(|rest| format!(r"{}\{rest}", self.root))
    }
}

impl Store for TestRegistryStore {
    fn read_original(&self, key: &str, value: &str, numbers: bool) -> Result<Original, WinError> {
        let mapped = self
            .map(key)
            .ok_or_else(|| WinError::failed("invalid test key"))?;
        RegistryStore.read_original(&mapped, value, numbers)
    }

    fn write_typed(
        &mut self,
        key: &str,
        value: &str,
        data: Option<&str>,
        original: Option<RegistryType>,
    ) {
        if let Some(key) = self.map(key) {
            RegistryStore.write_typed(&key, value, data, original);
        }
    }

    fn read_checked(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        let mapped = self
            .map(key)
            .ok_or_else(|| WinError::failed("invalid test key"))?;
        RegistryStore.read_checked(&mapped, value)
    }

    fn read_registration(&self, key: &str, value: &str) -> Result<Option<String>, WinError> {
        let mapped = self
            .map(key)
            .ok_or_else(|| WinError::failed("invalid test key"))?;
        RegistryStore.read_registration(&mapped, value)
    }

    fn read(&self, key: &str, value: &str) -> Option<String> {
        RegistryStore.read(&self.map(key)?, value)
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        if let Some(key) = self.map(key) {
            RegistryStore.write(&key, value, data);
        }
    }

    fn has_key(&self, key: &str) -> bool {
        self.map(key).is_none_or(|key| RegistryStore.has_key(&key))
    }

    fn remove_empty_key(&mut self, key: &str) {
        if let Some(key) = self.map(key) {
            RegistryStore.remove_empty_key(&key);
        }
    }

    fn subkeys(&self, key: &str) -> Vec<String> {
        self.map(key)
            .map(|key| RegistryStore.subkeys(&key))
            .unwrap_or_default()
    }

    fn remove_key_tree(&mut self, key: &str) {
        // Only below the store's own key: never the root itself.
        if let Some(key) = self.map(key).filter(|k| k.len() > self.root.len() + 1) {
            RegistryStore.remove_key_tree(&key);
        }
    }
}

/// Only a missing key can belong to this change. A refused open or a
/// transient error must never mark an existing key for later removal.
fn keep_key(opened: Result<Owned<HKEY>, WIN32_ERROR>) -> bool {
    !matches!(opened, Err(ERROR_FILE_NOT_FOUND))
}

fn open_key(subkey: &str) -> Result<Owned<HKEY>, WIN32_ERROR> {
    // An empty name would give us the predefined handle itself.
    if subkey.is_empty() || subkey.contains('\0') {
        return Err(ERROR_INVALID_DATA);
    }
    let name = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: the name is NUL-terminated; `key` receives the opened handle.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(name.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return Err(opened);
    }
    // SAFETY: RegOpenKeyExW succeeded with a non-empty name. This is
    // our handle, released by RegCloseKey when the owner drops.
    Ok(unsafe { Owned::new(key) })
}

/// How many subkeys and values `subkey` (under HKEY_CURRENT_USER) holds; `None` when it
/// cannot be opened (it does not exist, for one).
pub(crate) fn key_counts(subkey: &str) -> Option<(u32, u32)> {
    let key = open_key(subkey).ok()?;
    let (mut subkeys, mut values) = (0u32, 0u32);
    // SAFETY: `key` is open; only the two counts are asked for, into live locals.
    let queried = unsafe {
        RegQueryInfoKeyW(
            *key,
            None,
            None,
            None,
            Some(&mut subkeys),
            None,
            None,
            Some(&mut values),
            None,
            None,
            None,
            None,
        )
    };
    (queried == ERROR_SUCCESS).then_some((subkeys, values))
}

/// `HKCU\Software\x` -> `Software\x`; `None` for keys outside the current user's hive.
pub(crate) fn hkcu_subkey(key: &str) -> Option<&str> {
    ["HKCU\\", "HKEY_CURRENT_USER\\"].iter().find_map(|prefix| {
        let head = key.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| &key[prefix.len()..])
    })
}

/// Text as UTF-16 bytes with the closing NUL, as REG_SZ stores it.
fn utf16_bytes(text: &str) -> Vec<u8> {
    wide(text).iter().flat_map(|u| u.to_le_bytes()).collect()
}

type RawValue = (REG_VALUE_TYPE, Vec<u8>);

/// Decimal text that the registry writer can store as a number.
fn registry_number(data: &str) -> Option<u64> {
    data.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| data.parse().ok())
        .flatten()
}

fn registry_data(current: Option<REG_VALUE_TYPE>, data: &str) -> Option<RawValue> {
    let number = registry_number(data);
    let dword = number.and_then(|n| u32::try_from(n).ok());
    Some(match (current, dword, number) {
        (Some(REG_DWORD), Some(n), _) | (None, Some(n), _) => (REG_DWORD, n.to_le_bytes().to_vec()),
        (Some(REG_QWORD), _, Some(n)) => (REG_QWORD, n.to_le_bytes().to_vec()),
        (Some(REG_EXPAND_SZ), _, _) => (REG_EXPAND_SZ, utf16_bytes(data)),
        (Some(REG_SZ) | None, _, _) => (REG_SZ, utf16_bytes(data)),
        // The value can change type even after we read the original. Never
        // replace a number that cannot hold the new data, or an unknown type.
        _ => return None,
    })
}

/// A value deleted since recording still has a known type. A different live
/// type may belong to another writer and must be left alone for a retry.
fn registry_write(
    current: Option<REG_VALUE_TYPE>,
    original: Option<RegistryType>,
    data: Option<&str>,
) -> Result<Option<RawValue>, WinError> {
    let saved = original.map(RegistryType::raw);
    if current.zip(saved).is_some_and(|(a, b)| a != b) {
        return Err(WinError::failed("journal: the registry type changed"));
    }
    data.map(|s| {
        registry_data(current.or(saved), s)
            .ok_or_else(|| WinError::failed("journal: the value does not fit its registry type"))
    })
    .transpose()
}

// Explorer accepts an empty REG_NONE for an OpenWithProgids name only.
fn registration_data(raw: Option<RawValue>, prog_id: bool) -> Result<Option<String>, WinError> {
    match raw {
        Some((windows::Win32::System::Registry::REG_NONE, data)) if prog_id && data.is_empty() => {
            Ok(Some(String::new()))
        }
        raw => journal_original(raw, false).map(|(data, _)| data),
    }
}

/// Keep read errors distinct from absent values, both before a change and when
/// checking that a restoration really took. Never save a lossy original.
fn journal_original(raw: Option<RawValue>, numbers: bool) -> Result<Original, WinError> {
    let Some(raw) = raw else {
        return Ok((None, None));
    };
    let kind = match raw.0 {
        REG_DWORD => RegistryType::Dword,
        REG_QWORD => RegistryType::Qword,
        REG_SZ => RegistryType::String,
        REG_EXPAND_SZ => RegistryType::ExpandString,
        _ => return Err(WinError::failed("journal: cannot preserve setting value")),
    };
    Ok((Some(journal_data(raw, numbers)?), Some(kind)))
}

fn journal_data((ty, bytes): RawValue, numbers: bool) -> Result<String, WinError> {
    let invalid = WinError::failed("journal: cannot preserve setting value");
    match ty {
        REG_DWORD if numbers => {
            Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| invalid)?).to_string())
        }
        REG_QWORD if numbers => {
            Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| invalid)?).to_string())
        }
        REG_SZ | REG_EXPAND_SZ if bytes.len().is_multiple_of(2) => {
            let units: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            let text = units.strip_suffix(&[0]).ok_or(invalid)?;
            if text.contains(&0) {
                return Err(invalid);
            }
            String::from_utf16(text).map_err(|_| invalid)
        }
        _ => Err(invalid),
    }
}

/// The type and raw bytes of a value under HKEY_CURRENT_USER.
pub(crate) fn reg_read(subkey: &str, value: &str) -> Option<RawValue> {
    reg_read_checked(subkey, value).ok().flatten()
}

fn reg_read_checked(subkey: &str, value: &str) -> Result<Option<RawValue>, WinError> {
    let (subkey, value) = (wide(subkey), wide(value));
    // The value may grow between the size query and the read; try a few times.
    for attempt in 0..3 {
        let mut ty = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        // SAFETY: both names are NUL-terminated; with no buffer, only the type and size are
        // written.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_ANY | RRF_NOEXPAND,
                Some(&mut ty),
                None,
                Some(&mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND && attempt == 0 {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(WinError::from_win32("RegGetValueW: size", status));
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: as above; the buffer holds `size` bytes, which RegGetValueW is told.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_ANY | RRF_NOEXPAND,
                Some(&mut ty),
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status == ERROR_SUCCESS {
            buf.truncate(size as usize);
            return Ok(Some((ty, buf)));
        }
        if status != ERROR_MORE_DATA {
            return Err(WinError::from_win32("RegGetValueW: data", status));
        }
    }
    Err(WinError::from_win32("RegGetValueW: data", ERROR_MORE_DATA))
}

/// One changed setting and what it was before.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Entry {
    id: String,
    key: String,
    value: String,
    /// The data before the first change; absent when the value did not exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old: Option<String>,
    /// Absent in older journals and for stores with text values only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_type: Option<RegistryType>,
    /// The key did not exist either: it goes again with the value, if nothing else is in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    new_key: bool,
}

/// The journal file: `[[change]]` tables.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct FileForm {
    #[serde(default, rename = "change")]
    changes: Vec<Entry>,
}

const FILE_HEADER: &str = "# Windows settings Facet has changed, with their old values.\n\
                           # Facet puts each back when its feature is switched off. Do not edit.\n\n";

/// The settings snip has changed and not yet put back.
#[derive(Debug)]
pub struct Journal {
    file: PathBuf,
    entries: Vec<Entry>,
}

/// Distinct targets in removal order. The link handler owns and cleans its
/// keys itself. Track whether other keys were created, including the Run key.
/// Print Screen is shared with Windows, so restore it immediately before the
/// checkpoint and take its original last on installation.
fn installation(
    links: bool,
    notices: bool,
    startup: bool,
    print_screen: bool,
) -> Vec<(SystemSetting, bool)> {
    let mut targets = Vec::new();
    if links {
        for (id, key, value) in crate::screenclip::targets() {
            targets.push((SystemSetting { id, key, value }, false));
        }
        targets.reverse();
    }
    if notices {
        for (id, key, value) in crate::notification::targets() {
            targets.push((SystemSetting { id, key, value }, true));
        }
    }
    if startup {
        targets.push((STARTUP, true));
    }
    if print_screen {
        targets.push((PRINT_SCREEN, true));
    }
    targets
}

/// Verify both fields from a single read. A journal written before types were
/// recorded can only verify the text.
fn write_and_verify(
    store: &mut dyn Store,
    key: &str,
    value: &str,
    data: Option<&str>,
    original: Option<RegistryType>,
    failure: &'static str,
) -> Result<(), WinError> {
    store.write_typed(key, value, data, original);
    let (actual, kind) = store.read_original(key, value, true)?;
    if actual.as_deref() != data || (data.is_some() && original.is_some() && kind != original) {
        return Err(WinError::failed(failure));
    }
    Ok(())
}

impl Journal {
    /// Reads the journal file (normally `<data_dir>\journal.toml`). A missing file is an
    /// empty journal; a file that cannot be read or parsed is an error, so old values are
    /// never silently lost.
    pub fn open(file: &Path) -> Result<Journal, WinError> {
        let entries = match std::fs::read_to_string(file) {
            Ok(text) => {
                toml::from_str::<FileForm>(&text)
                    .map_err(|_| {
                        WinError::from_win32("journal: parse the file", ERROR_INVALID_DATA)
                    })?
                    .changes
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(WinError::from_io("journal: read the file", &e)),
        };
        if entries
            .iter()
            .any(|e| e.old_type.is_some() && e.old.is_none())
        {
            return Err(WinError::from_win32(
                "journal: missing original data",
                ERROR_INVALID_DATA,
            ));
        }
        Ok(Journal {
            file: file.to_path_buf(),
            entries,
        })
    }

    /// Before changing several settings on first start, save all their originals
    /// in one durable write. A previous installation keeps its original entries.
    /// If one value cannot be read, leave the independent checks to each switch.
    /// A failed journal write must stop the installation before any store write.
    pub fn record_first_start(
        &mut self,
        store: &dyn Store,
        links: bool,
        notices: bool,
        startup: bool,
        print_screen: bool,
    ) -> Result<(), WinError> {
        if !self.entries.is_empty()
            || [links, notices, startup, print_screen]
                .into_iter()
                .filter(|on| *on)
                .count()
                < 2
        {
            return Ok(());
        }
        let mut originals = Vec::new();
        for (setting, track_key) in installation(links, notices, startup, print_screen) {
            let SystemSetting { id, key, value } = setting;
            let Ok(old) = store.read_original(key, value, id == PRINT_SCREEN.id) else {
                // In particular, do not treat an unreadable command as absent. The
                // normal per-feature path still checks it before changing anything.
                return Ok(());
            };
            let new_key = track_key && old.0.is_none() && !store.has_key(key);
            originals.push((id, key, value, old, new_key));
        }
        self.record(originals.into_iter())
    }

    /// Restore a current installation at uninstall. All originals stay on disk
    /// through the last verification. Return `None` if an old or unrelated entry
    /// needs its own checkpoint and ordering instead.
    pub fn restore_installation(&mut self, store: &mut dyn Store) -> Option<Result<(), WinError>> {
        let targets: Vec<_> = installation(true, true, true, true)
            .into_iter()
            .filter_map(|(s, _)| (self.recorded(s.id) == Some((s.key, s.value))).then_some(s.id))
            .collect();
        // One exact match per entry also excludes duplicate ids in a hand-edited file.
        if targets.len() != self.entries.len() {
            return None;
        }
        let restored = self.restore_together(store, targets);
        crate::screenclip::remove_empty_keys(store);
        crate::notification::remove_empty_keys(store);
        Some(restored)
    }

    /// Save a feature's originals together before its first write. After a crash the
    /// journal can include values not reached yet. Putting their originals back is
    /// harmless for a group of distinct values owned by that feature.
    pub(crate) fn record_originals<'a>(
        &mut self,
        targets: impl IntoIterator<Item = (&'a str, &'a str, &'a str, Original)>,
    ) -> Result<(), WinError> {
        self.record(
            targets
                .into_iter()
                .map(|(id, key, value, old)| (id, key, value, old, false)),
        )
    }

    /// [`Journal::record_originals`], with whether the key is missing too.
    fn record<'a>(
        &mut self,
        targets: impl Iterator<Item = (&'a str, &'a str, &'a str, Original, bool)>,
    ) -> Result<(), WinError> {
        let before = self.entries.len();
        for (id, key, value, (old, old_type), new_key) in targets {
            match self.recorded(id) {
                Some(target) if target != (key, value) => {
                    self.entries.truncate(before);
                    return Err(WinError::failed(
                        "journal: the id is recorded for another setting",
                    ));
                }
                Some(_) => {}
                None => self.entries.push(Entry {
                    id: id.to_string(),
                    key: key.to_string(),
                    value: value.to_string(),
                    old,
                    old_type,
                    new_key,
                }),
            }
        }
        if self.entries.len() != before
            && let Err(e) = self.save()
        {
            self.entries.truncate(before);
            return Err(e);
        }
        Ok(())
    }

    /// Changes `value` under `key` to `new` (`None` deletes it) and records the change as
    /// `id`. The first change of an id records the old data and saves the journal before
    /// the store is touched; later changes of the same id keep that first old data.
    ///
    /// Fails if the journal cannot be saved (then the store is untouched), if `id` is
    /// already recorded for another key or value, or if the store does not hold `new`
    /// afterwards.
    pub fn change(
        &mut self,
        store: &mut dyn Store,
        id: &str,
        key: &str,
        value: &str,
        new: Option<&str>,
    ) -> Result<(), WinError> {
        let prior = self.entries.iter().find(|e| e.id == id);
        let (original, new_key) = if prior.is_none() {
            // A command cannot replace a numeric original. Read both the
            // data and its type before the journal reaches disk.
            let numbers = new.is_none_or(|s| registry_number(s).is_some());
            let original = store.read_original(key, value, numbers)?;
            // An existing value already proves the key exists.
            let new_key = original.0.is_none() && !store.has_key(key);
            (original, new_key)
        } else {
            ((None, None), false)
        };
        let kind = prior.map_or(original.1, |e| e.old_type);
        self.record([(id, key, value, original, new_key)].into_iter())?;
        write_and_verify(
            store,
            key,
            value,
            new,
            kind,
            "journal: the new value did not take",
        )
    }

    /// Puts back the old data of `id` and drops it from the journal; a key the change made
    /// goes too once it is empty. Nothing happens for an id that is not recorded. If the
    /// store does not take the old data, the id stays recorded.
    pub fn restore(&mut self, store: &mut dyn Store, id: &str) -> Result<(), WinError> {
        self.restore_together(store, [id])
    }

    /// Restore distinct values in order. A crash can replay earlier writes,
    /// so only Facet-owned values may precede the final setting. Keep every
    /// original on disk until the last verification.
    pub(crate) fn restore_together<'a>(
        &mut self,
        store: &mut dyn Store,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), WinError> {
        let mut first_error = None;
        let mut restored = Vec::new();
        for id in ids {
            let Some(i) = self.entries.iter().position(|e| e.id == id) else {
                continue;
            };
            let e = &self.entries[i];
            if let Err(err) = write_and_verify(
                store,
                &e.key,
                &e.value,
                e.old.as_deref(),
                e.old_type,
                "journal: the old value did not take",
            ) {
                first_error.get_or_insert(err);
                continue;
            }
            if e.new_key {
                store.remove_empty_key(&e.key);
            }
            restored.push((i, self.entries.remove(i)));
        }
        if !restored.is_empty()
            && let Err(err) = self.save()
        {
            // The old file is still in force. Undo removals in reverse order
            // so even an interleaved entry for another feature keeps its place.
            for (i, entry) in restored.into_iter().rev() {
                self.entries.insert(i, entry);
            }
            first_error.get_or_insert(err);
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Restores every recorded id. Goes on after a failure and returns the first one.
    pub fn restore_all(&mut self, store: &mut dyn Store) -> Result<(), WinError> {
        let mut first_error = None;
        for id in self.pending() {
            if let Err(e) = self.restore(store, &id) {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// The key and value name `id` is recorded for, if it is recorded.
    pub fn recorded(&self, id: &str) -> Option<(&str, &str)> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| (e.key.as_str(), e.value.as_str()))
    }

    /// The ids changed and not restored, oldest first.
    pub fn pending(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.id.clone()).collect()
    }

    /// Writes the journal to a temporary file, flushes it to disk, then renames it over the
    /// journal file, so the file on disk is always either the old or the new journal.
    fn save(&self) -> Result<(), WinError> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| WinError::from_io("journal: create the folder", &e))?;
        }
        let body = toml::to_string(&FileForm {
            changes: self.entries.clone(),
        })
        .map_err(|_| WinError::failed("journal: encode"))?;
        let mut tmp_name = self.file.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(".tmp");
        let tmp = self.file.with_file_name(tmp_name);
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(FILE_HEADER.as_bytes())?;
            f.write_all(body.as_bytes())?;
            f.sync_all()
        });
        written.map_err(|e| WinError::from_io("journal: write", &e))?;
        std::fs::rename(&tmp, &self.file)
            .map_err(|e| WinError::from_io("journal: replace the file", &e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const KEY: &str = r"HKCU\Control Panel\Keyboard";
    const VALUE: &str = "PrintScreenKeyForSnippingEnabled";

    #[derive(Default)]
    struct FakeStore(HashMap<(String, String), String>);

    impl FakeStore {
        fn with(data: &str) -> Self {
            let mut s = FakeStore::default();
            s.write(KEY, VALUE, Some(data));
            s
        }
    }

    impl Store for FakeStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0.get(&(key.to_string(), value.to_string())).cloned()
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let k = (key.to_string(), value.to_string());
            match data {
                Some(d) => self.0.insert(k, d.to_string()),
                None => self.0.remove(&k),
            };
        }
    }

    /// A journal file of its own for each test, removed when dropped.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(test: &str) -> Self {
            // Under the workspace target folder on D:, never the C: temp folder.
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!("snip-win-journal-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            TempFile(dir.join("journal.toml"))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn only_a_missing_key_may_be_marked_for_removal() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

        assert!(!keep_key(Err(ERROR_FILE_NOT_FOUND)));
        assert!(keep_key(Ok(Owned::default())));
        assert!(keep_key(Err(ERROR_ACCESS_DENIED)));
        assert!(keep_key(Err(ERROR_INVALID_DATA)));
        assert!(keep_key(Err(ERROR_MORE_DATA)));
    }

    #[test]
    fn the_test_store_stays_under_snip_test() {
        let s = TestRegistryStore::new(r"cleanup-1\..\x y");
        assert_eq!(s.root(), r"HKCU\Software\snip-test\cleanup-1xy");
        assert_eq!(
            s.map(KEY).as_deref(),
            Some(r"HKCU\Software\snip-test\cleanup-1xy\Control Panel\Keyboard")
        );
        assert_eq!(
            s.map(r"HKEY_CURRENT_USER\Software\snip").as_deref(),
            Some(r"HKCU\Software\snip-test\cleanup-1xy\Software\snip")
        );
        assert_eq!(s.map(r"HKLM\Software\snip"), None);
        assert_eq!(
            TestRegistryStore::new(r"\\").root(),
            r"HKCU\Software\snip-test\default"
        );
    }

    #[test]
    fn second_change_keeps_first_old_value_across_reopen() {
        let file = TempFile::new("twice");
        let mut store = FakeStore::with("1");
        let mut j = Journal::open(&file.0).unwrap();
        j.change(&mut store, "print-screen", KEY, VALUE, Some("0"))
            .unwrap();
        j.change(&mut store, "print-screen", KEY, VALUE, Some("5"))
            .unwrap();
        assert_eq!(store.read(KEY, VALUE).as_deref(), Some("5"));
        assert_eq!(j.pending(), ["print-screen"]);
        drop(j);
        let mut j = Journal::open(&file.0).unwrap();
        assert_eq!(j.pending(), ["print-screen"]);
        j.restore(&mut store, "print-screen").unwrap();
        assert_eq!(store.read(KEY, VALUE).as_deref(), Some("1"));
        assert!(Journal::open(&file.0).unwrap().pending().is_empty());
    }

    #[test]
    fn windows_review_only_empty_prog_ids_allow_reg_none() {
        use windows::Win32::System::Registry::{REG_BINARY, REG_MULTI_SZ, REG_NONE};
        let raw = Some((REG_NONE, Vec::new()));
        assert!(journal_original(raw.clone(), false).is_err());
        assert!(registration_data(raw.clone(), false).is_err());
        assert_eq!(registration_data(raw, true).unwrap().as_deref(), Some(""));
        for ty in [REG_NONE, REG_BINARY, REG_MULTI_SZ, REG_DWORD, REG_QWORD] {
            assert!(registration_data(Some((ty, vec![0; 8])), true).is_err());
        }
    }

    /// Raw registry values in memory. All calls use the production conversions.
    #[derive(Default)]
    struct TypedStore(HashMap<(String, String), RawValue>);

    impl Store for TypedStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0
                .get(&(key.to_owned(), value.to_owned()))
                .map(|raw| journal_data(raw.clone(), true).unwrap())
        }

        fn read_original(
            &self,
            key: &str,
            value: &str,
            numbers: bool,
        ) -> Result<Original, WinError> {
            journal_original(
                self.0.get(&(key.to_owned(), value.to_owned())).cloned(),
                numbers,
            )
        }

        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            self.write_typed(key, value, data, None);
        }

        fn write_typed(
            &mut self,
            key: &str,
            value: &str,
            data: Option<&str>,
            original: Option<RegistryType>,
        ) {
            let at = (key.to_owned(), value.to_owned());
            let current = self.0.get(&at).map(|(ty, _)| *ty);
            match registry_write(current, original, data) {
                Ok(Some(raw)) => self.0.insert(at, raw),
                Ok(None) => self.0.remove(&at),
                Err(_) => None,
            };
        }
    }

    #[test]
    fn a_deleted_value_gets_its_original_type_back_after_reopening() {
        let file = TempFile::new("deleted");
        let at = (KEY.to_owned(), VALUE.to_owned());
        let mut mismatches = Vec::new();
        for (ty, text) in [
            (REG_DWORD, "1"),
            (REG_QWORD, "1"),
            (REG_QWORD, "4294967296"),
            (REG_SZ, "1"),
            (REG_SZ, "café"),
            (REG_EXPAND_SZ, r"%USERPROFILE%\📷"),
        ] {
            let original = registry_data(Some(ty), text).unwrap();
            let mut store = TypedStore::default();
            store.0.insert(at.clone(), original.clone());
            Journal::open(&file.0)
                .unwrap()
                .change(&mut store, "switch", KEY, VALUE, Some("0"))
                .unwrap();
            assert_eq!(store.0.get(&at), registry_data(Some(ty), "0").as_ref());
            // Another program deletes the value before Facet restores it.
            store.0.clear();
            Journal::open(&file.0)
                .unwrap()
                .restore(&mut store, "switch")
                .unwrap();
            assert!(Journal::open(&file.0).unwrap().pending().is_empty());
            if store.0.get(&at) != Some(&original) {
                mismatches.push((ty, text, store.0.get(&at).map(|(ty, _)| *ty)));
            }
        }
        assert!(mismatches.is_empty(), "{mismatches:?}");
    }

    #[test]
    fn a_different_type_stays_untouched_and_pending_even_if_the_text_matches() {
        let file = TempFile::new("type-conflict");
        let at = (KEY.to_owned(), VALUE.to_owned());
        let mut store = TypedStore::default();
        let original = registry_data(Some(REG_QWORD), "1").unwrap();
        store.0.insert(at.clone(), original.clone());
        let mut j = Journal::open(&file.0).unwrap();
        j.change(&mut store, "switch", KEY, VALUE, Some("0"))
            .unwrap();
        for text in ["1", "2"] {
            let other = registry_data(Some(REG_SZ), text).unwrap();
            store.0.insert(at.clone(), other.clone());
            assert!(j.restore(&mut store, "switch").is_err());
            assert_eq!(store.0[&at], other);
            j = Journal::open(&file.0).unwrap();
            assert_eq!(j.pending(), ["switch"]);
        }
        store.0.clear();
        j.restore(&mut store, "switch").unwrap();
        assert_eq!(store.0[&at], original);
    }

    #[test]
    fn writing_again_after_deletion_keeps_the_first_original_type() {
        let file = TempFile::new("typed-again");
        let at = (KEY.to_owned(), VALUE.to_owned());
        let mut store = TypedStore::default();
        let original = registry_data(Some(REG_SZ), "2").unwrap();
        store.0.insert(at.clone(), original.clone());
        let mut j = Journal::open(&file.0).unwrap();
        j.change(&mut store, "switch", KEY, VALUE, None).unwrap();
        assert!(store.0.is_empty());
        j = Journal::open(&file.0).unwrap();
        j.change(&mut store, "switch", KEY, VALUE, Some("1"))
            .unwrap();
        assert_eq!(store.0[&at].0, REG_SZ);
        j.restore(&mut store, "switch").unwrap();
        assert_eq!(store.0[&at], original);
    }

    #[test]
    fn first_start_and_removal_keep_original_types_and_survive_failed_checkpoints() {
        let file = TempFile::new("first-start");
        let mut j = Journal::open(&file.0).unwrap();
        let mut store = TypedStore::default();
        for (i, (s, _)) in installation(true, true, true, true).into_iter().enumerate() {
            let raw = if s.id == PRINT_SCREEN.id {
                registry_data(Some(REG_QWORD), "4294967297")
            } else if i % 2 == 0 {
                registry_data(Some(REG_SZ), "1")
            } else {
                registry_data(Some(REG_EXPAND_SZ), r"%USERPROFILE%\old")
            };
            store.0.insert((s.key.into(), s.value.into()), raw.unwrap());
        }
        let originals = store.0.clone();
        let tmp = file.0.with_extension("toml.tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(
            j.record_first_start(&store, true, true, true, true)
                .is_err()
        );
        assert!(j.pending().is_empty());
        assert!(!file.0.exists());
        assert_eq!(store.0, originals);
        std::fs::remove_dir(&tmp).unwrap();
        j.record_first_start(&store, true, true, true, true)
            .unwrap();
        let order = j.pending();
        assert_eq!(order.len(), 10);
        let all = std::fs::read(&file.0).unwrap();
        store.0.clear();
        // Another start must not replace the first originals with missing values.
        j.record_first_start(&store, true, true, true, true)
            .unwrap();
        std::fs::create_dir(&tmp).unwrap();
        assert!(j.restore_installation(&mut store).unwrap().is_err());
        assert_eq!(store.0, originals);
        assert_eq!(j.pending(), order);
        assert_eq!(std::fs::read(&file.0).unwrap(), all);
        std::fs::remove_dir(&tmp).unwrap();
        // A conflicting type blocks only this restore. Keep it recorded for retry.
        let at = (STARTUP.key.to_owned(), STARTUP.value.to_owned());
        let different = registry_data(Some(REG_DWORD), "1").unwrap();
        store.0.clear();
        store.0.insert(at.clone(), different.clone());
        let mut j = Journal::open(&file.0).unwrap();
        assert!(j.restore_installation(&mut store).unwrap().is_err());
        assert_eq!(j.pending(), [STARTUP.id]);
        assert_eq!(store.0.remove(&at), Some(different));
        assert_eq!(store.0.len(), originals.len() - 1);
        let mut j = Journal::open(&file.0).unwrap();
        j.restore_installation(&mut store).unwrap().unwrap();
        assert_eq!(store.0, originals);
        assert!(Journal::open(&file.0).unwrap().pending().is_empty());
    }

    #[test]
    fn a_partial_or_legacy_journal_cannot_be_replaced_by_first_start() {
        let file = TempFile::new("older-keys");
        let mut j = Journal::open(&file.0).unwrap();
        let mut store = FakeStore::default();
        j.change(
            &mut store,
            STARTUP.id,
            "old key",
            "old value",
            Some("prior"),
        )
        .unwrap();
        let before = std::fs::read(&file.0).unwrap();
        j.record_first_start(&store, true, true, true, true)
            .unwrap();
        assert!(j.restore_installation(&mut store).is_none());
        assert_eq!(std::fs::read(&file.0).unwrap(), before);
        assert_eq!(store.read("old key", "old value").as_deref(), Some("prior"));
        j.restore_all(&mut store).unwrap();
        assert!(store.0.is_empty());
    }

    #[test]
    fn a_grouped_registration_restores_the_types_of_deleted_values() {
        use crate::screenclip::{self, AlwaysStatus};

        let file = TempFile::new("typed-group");
        let mut store = TypedStore::default();
        for (i, (_, key, name)) in screenclip::targets().enumerate() {
            let raw = if i % 2 == 0 {
                registry_data(Some(REG_SZ), "1")
            } else {
                registry_data(Some(REG_EXPAND_SZ), r"%USERPROFILE%\old")
            };
            store
                .0
                .insert((key.to_owned(), name.to_owned()), raw.unwrap());
        }
        let originals = store.0.clone();
        let before = screenclip::status(&store);
        let mut j = Journal::open(&file.0).unwrap();
        assert!(matches!(
            screenclip::enable(&mut j, &mut store, r"D:\Example\Facet.exe"),
            AlwaysStatus::NeedsUserStep(_)
        ));
        assert_eq!(j.pending().len(), originals.len());
        store.0.clear();
        j = Journal::open(&file.0).unwrap();
        assert_eq!(screenclip::disable(&mut j, &mut store), before);
        assert!(j.pending().is_empty());
        assert_eq!(store.0, originals);
    }

    #[test]
    fn text_only_journals_still_restore_using_the_live_type() {
        let file = TempFile::new("legacy-type");
        let mut j = Journal::open(&file.0).unwrap();
        j.change(&mut FakeStore::with("1"), "switch", KEY, VALUE, Some("0"))
            .unwrap();
        assert!(
            !std::fs::read_to_string(&file.0)
                .unwrap()
                .contains("old_type")
        );
        let at = (KEY.to_owned(), VALUE.to_owned());
        let mut store = TypedStore::default();
        store
            .0
            .insert(at.clone(), registry_data(Some(REG_QWORD), "0").unwrap());
        Journal::open(&file.0)
            .unwrap()
            .restore(&mut store, "switch")
            .unwrap();
        assert_eq!(store.0[&at], registry_data(Some(REG_QWORD), "1").unwrap());
    }

    #[test]
    fn an_unknown_or_orphaned_type_cannot_turn_a_restore_into_a_deletion() {
        let file = TempFile::new("bad-type");
        std::fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        for change in [
            "old_type = 'REG_QWORD'",
            "old_type = 'REG_BINARY'\nold = 'ab'",
        ] {
            std::fs::write(
                &file.0,
                format!("[[change]]\nid = 'id'\nkey = 'key'\nvalue = 'value'\n{change}\n"),
            )
            .unwrap();
            assert!(Journal::open(&file.0).is_err());
        }
    }

    #[test]
    fn a_command_must_not_turn_a_numeric_original_into_text() {
        struct Numeric(FakeStore);

        impl Store for Numeric {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.0.read(key, value)
            }
            fn read_registration(&self, _: &str, _: &str) -> Result<Option<String>, WinError> {
                Err(WinError::failed("numeric original"))
            }
            fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
                self.0.write(key, value, data);
            }
        }

        let file = TempFile::new("numeric-original");
        let mut j = Journal::open(&file.0).unwrap();
        let mut store = Numeric(FakeStore::with("1"));
        let cmd = r#""D:\Tools\Facet.exe""#;
        assert!(
            j.change(&mut store, "startup", KEY, VALUE, Some(cmd))
                .is_err()
        );
        assert_eq!(store.read(KEY, VALUE).as_deref(), Some("1"));
        assert!(j.pending().is_empty());
        assert!(!file.0.exists());

        // A numeric switch still changes and restores a number.
        j.change(&mut store, "print-screen", KEY, VALUE, Some("0"))
            .unwrap();
        j.restore(&mut store, "print-screen").unwrap();
        assert_eq!(store.read(KEY, VALUE).as_deref(), Some("1"));
    }

    /// A failed query looks like a missing value to a best-effort reader.
    struct Unreadable {
        data: FakeStore,
        writable: bool,
    }

    impl Store for Unreadable {
        fn read(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn read_checked(&self, _: &str, _: &str) -> Result<Option<String>, WinError> {
            Err(WinError::failed("read refused"))
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            if self.writable {
                self.data.write(key, value, data);
            }
        }
    }

    #[test]
    fn a_failed_original_read_leaves_the_store_and_journal_untouched() {
        let file = TempFile::new("unreadable-original");
        let mut j = Journal::open(&file.0).unwrap();
        let mut store = Unreadable {
            data: FakeStore::with("1"),
            writable: true,
        };
        assert!(
            j.change(&mut store, "print-screen", KEY, VALUE, Some("0"))
                .is_err()
        );
        assert_eq!(store.data.read(KEY, VALUE).as_deref(), Some("1"));
        assert!(j.pending().is_empty());
        assert!(!file.0.exists());
    }

    #[test]
    fn a_failed_read_cannot_confirm_that_a_restored_value_is_absent() {
        let file = TempFile::new("unreadable-restore");
        let mut j = Journal::open(&file.0).unwrap();
        let mut data = FakeStore::default();
        j.change(&mut data, "print-screen", KEY, VALUE, Some("0"))
            .unwrap();
        let mut store = Unreadable {
            data,
            writable: false,
        };
        assert!(j.restore(&mut store, "print-screen").is_err());
        assert_eq!(store.data.read(KEY, VALUE).as_deref(), Some("0"));
        assert_eq!(j.pending(), ["print-screen"]);
        let mut retry = Journal::open(&file.0).unwrap();
        assert_eq!(retry.pending(), ["print-screen"]);
        retry.restore(&mut store.data, "print-screen").unwrap();
        assert_eq!(store.data.read(KEY, VALUE), None);
        assert!(Journal::open(&file.0).unwrap().pending().is_empty());
    }

    #[test]
    fn a_type_change_between_journalling_and_writing_cannot_destroy_that_type() {
        for ty in [REG_DWORD, REG_QWORD] {
            assert!(registry_data(Some(ty), "command").is_none());
            assert_eq!(registry_data(Some(ty), "0").unwrap().0, ty);
        }
        assert!(registry_data(Some(REG_DWORD), "4294967296").is_none());
        assert_eq!(
            registry_data(Some(REG_QWORD), "4294967296").unwrap().0,
            REG_QWORD
        );
        assert!(registry_data(Some(REG_VALUE_TYPE(0)), "text").is_none());
        for ty in [REG_SZ, REG_EXPAND_SZ] {
            assert_eq!(registry_data(Some(ty), "0").unwrap().0, ty);
            assert_eq!(registry_data(Some(ty), "command").unwrap().0, ty);
        }
        assert_eq!(registry_data(None, "0").unwrap().0, REG_DWORD);
        assert_eq!(registry_data(None, "command").unwrap().0, REG_SZ);
    }

    #[test]
    fn only_lossless_originals_can_reach_the_journal() {
        for ty in [REG_SZ, REG_EXPAND_SZ] {
            for text in ["", "café", "%USERPROFILE%\\📷"] {
                let raw = (ty, utf16_bytes(text));
                assert_eq!(journal_data(raw.clone(), true).unwrap(), text);
                assert_eq!(journal_data(raw, false).unwrap(), text);
            }
            for invalid in [
                vec![],
                vec![0],
                vec![65, 0],
                vec![0, 0, 0, 0],
                vec![0, 216, 0, 0],
            ] {
                assert!(journal_data((ty, invalid), true).is_err());
            }
        }
        for (ty, bytes, expected) in [
            (
                REG_DWORD,
                u32::MAX.to_le_bytes().to_vec(),
                u32::MAX.to_string(),
            ),
            (
                REG_QWORD,
                u64::MAX.to_le_bytes().to_vec(),
                u64::MAX.to_string(),
            ),
        ] {
            assert_eq!(journal_data((ty, bytes.clone()), true).unwrap(), expected);
            assert!(journal_data((ty, bytes[1..].to_vec()), true).is_err());
            assert!(journal_data((ty, bytes), false).is_err());
        }
        assert!(journal_data((REG_VALUE_TYPE(0), vec![0, 0]), true).is_err());
    }

    struct PanickingStore(FakeStore);

    impl Store for PanickingStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0.read(key, value)
        }
        fn write(&mut self, _: &str, _: &str, _: Option<&str>) {
            panic!("the store was written");
        }
    }

    #[test]
    fn old_value_is_on_disk_before_the_store_is_written() {
        let file = TempFile::new("crash");
        let mut store = PanickingStore(FakeStore::with("1"));
        let mut j = Journal::open(&file.0).unwrap();
        let crashed = catch_unwind(AssertUnwindSafe(|| {
            j.change(&mut store, "print-screen", KEY, VALUE, Some("0"))
        }));
        assert!(crashed.is_err());
        let reopened = Journal::open(&file.0).unwrap();
        assert_eq!(reopened.pending(), ["print-screen"]);
        let mut plain = store.0;
        let mut reopened = reopened;
        plain.write(KEY, VALUE, Some("0"));
        reopened.restore(&mut plain, "print-screen").unwrap();
        assert_eq!(plain.read(KEY, VALUE).as_deref(), Some("1"));
    }
}
