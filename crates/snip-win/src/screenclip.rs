//! "Always use this tool for Win+Shift+S" (method 1).
//!
//! A normal program's keyboard hook can't see keys while an administrator window has the
//! focus. Windows itself then handles Win+Shift+S by opening an `ms-screenclip:` link
//! (`ms-screenclip:///?source=HotKey`) in the program chosen for that link type, at normal
//! rights. So snip registers itself as a handler of the link type for the current user,
//! and the user picks it once in Settings > Apps > Default apps (Windows protects that
//! choice; snip never writes it). The hook stays the fast path; the link covers only the
//! presses the hook can't see.
//!
//! Every value is written through the [`Journal`], so switching off (or uninstalling) puts
//! back exactly what was there, and the keys snip created go once they are empty.

use std::fmt;

use snip_settings::{ModeName, Shortcut, Shortcuts};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

use crate::{Journal, Store};

/// Facet's URL-protocol class for the link.
pub const PROGID: &str = "Facet.screenclip";

/// What the user still has to do after switching on.
pub const CHOOSE_SNIP: &str =
    "In Windows Settings \u{203a} Apps \u{203a} Default apps, choose Facet for MS-SCREENCLIP.";
/// What the user still has to do after switching off while Windows still opens the link in
/// snip. Snipping Tool may not be installed, so it is named only as an example.
pub const CHOOSE_SNIPPING_TOOL: &str = "In Windows Settings \u{203a} Apps \u{203a} Default apps, choose another app for MS-SCREENCLIP, such as Snipping Tool.";
/// Windows Settings at snip's page of Default apps (Default apps itself where Windows does
/// not know that query).
pub const DEFAULT_APPS_PAGE: &str = "ms-settings:defaultapps?registeredAppUser=Facet";

const CLASS: &str = r"HKCU\Software\Classes\Facet.screenclip";
const COMMAND: &str = r"HKCU\Software\Classes\Facet.screenclip\shell\open\command";
const CAPABILITIES: &str = r"HKCU\Software\Facet\Capabilities";
const URL_ASSOCIATIONS: &str = r"HKCU\Software\Facet\Capabilities\URLAssociations";
const REGISTERED_APPS: &str = r"HKCU\Software\RegisteredApplications";
/// Where Windows keeps the user's choice for the link type: the newer key first.
const USER_CHOICE: [&str; 2] = [
    r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\ms-screenclip\UserChoiceLatest",
    r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\ms-screenclip\UserChoice",
];

/// The keys Facet creates, deepest first: each goes once it is empty after switching off.
const OWN_KEYS: [&str; 7] = [
    COMMAND,
    r"HKCU\Software\Classes\Facet.screenclip\shell\open",
    r"HKCU\Software\Classes\Facet.screenclip\shell",
    CLASS,
    URL_ASSOCIATIONS,
    CAPABILITIES,
    r"HKCU\Software\Facet",
];

/// One value the switch writes: its journal id, key, value name and data.
struct Entry {
    id: &'static str,
    key: &'static str,
    value: &'static str,
    data: String,
}

/// Every value the switch writes, in order, for the program at `exe`.
fn entries(exe: &str) -> [Entry; 7] {
    let e = |id, key, value, data: &str| Entry {
        id,
        key,
        value,
        data: data.to_owned(),
    };
    [
        e("screenclip-class", CLASS, "", "URL:Facet screen clip"),
        e("screenclip-url-protocol", CLASS, "URL Protocol", ""),
        e(
            "screenclip-command",
            COMMAND,
            "",
            &format!("\"{exe}\" --uri \"%1\""),
        ),
        e(
            "screenclip-app-name",
            CAPABILITIES,
            "ApplicationName",
            "Facet",
        ),
        e(
            "screenclip-app-description",
            CAPABILITIES,
            "ApplicationDescription",
            "Screenshots and screen recordings",
        ),
        e(
            "screenclip-url-association",
            URL_ASSOCIATIONS,
            "ms-screenclip",
            PROGID,
        ),
        // The capabilities key, relative to the hive, as Windows expects it here.
        e(
            "screenclip-registered-app",
            REGISTERED_APPS,
            "Facet",
            r"Software\Facet\Capabilities",
        ),
    ]
}

/// Where the switch stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlwaysStatus {
    /// Not registered, and Windows does not open the link in snip.
    Off,
    /// Registered and chosen: Windows opens the link in snip.
    Active,
    /// Only the user can finish it, in Windows Settings; the text says how.
    NeedsUserStep(&'static str),
    /// A value could not be written or put back.
    Failed(String),
}

impl fmt::Display for AlwaysStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AlwaysStatus::Off => f.write_str("off"),
            AlwaysStatus::Active => f.write_str("on: Win + Shift + S opens Facet everywhere"),
            AlwaysStatus::NeedsUserStep(step) => write!(f, "waiting for you: {step}"),
            AlwaysStatus::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

/// The ids of the journal entries the switch owns.
pub fn journal_ids() -> impl Iterator<Item = &'static str> {
    entries("").into_iter().map(|e| e.id)
}

/// Every (journal id, key, value) the switch writes, for [`crate::legacy::reconcile`].
pub(crate) fn targets() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    entries("").into_iter().map(|e| (e.id, e.key, e.value))
}

/// What the switch touches, for the registry snapshot: every value it writes, every key it
/// creates, and the user's choice (read only: Windows protects it, snip never writes it).
pub(crate) fn footprint(fp: &mut crate::Footprint) {
    for e in entries("") {
        fp.value(e.key, e.value);
    }
    for key in OWN_KEYS {
        fp.key(key);
    }
    for key in USER_CHOICE {
        fp.key(key);
        fp.value(key, "ProgId");
        fp.value(key, "Hash");
    }
}

/// Registers snip (at `exe`) as a handler of `ms-screenclip:` links, through `journal`.
/// Values that already hold their data are left alone. If one fails, the ones written are
/// put back. Windows' choice is not touched: the result is [`AlwaysStatus::Active`] only
/// if the user had already chosen snip, and [`AlwaysStatus::NeedsUserStep`] otherwise.
pub fn enable(journal: &mut Journal, store: &mut dyn Store, exe: &str) -> AlwaysStatus {
    let mut changes = Vec::new();
    for e in entries(exe) {
        // Check the whole group before changing anything. On a read error even
        // disabling could write over an entry recorded on an earlier run.
        let old = match store.read_original(e.key, e.value, false) {
            Ok(old) => old,
            Err(err) => return AlwaysStatus::Failed(err.to_string()),
        };
        if journal.recorded(e.id).is_none() || old.0.as_deref() != Some(e.data.as_str()) {
            changes.push((e, old));
        }
    }
    // All seven values belong to Facet. Save any missing originals in one flush,
    // including when an older version stopped partway through registration.
    let targets = changes
        .iter_mut()
        .map(|(e, old)| (e.id, e.key, e.value, std::mem::take(old)));
    if let Err(err) = journal.record_originals(targets) {
        return AlwaysStatus::Failed(err.to_string());
    }
    for (e, _) in changes {
        if let Err(err) = journal.change(store, e.id, e.key, e.value, Some(&e.data)) {
            let _ = disable(journal, store);
            return AlwaysStatus::Failed(err.to_string());
        }
    }
    status(store)
}

/// Puts back every value [`enable`] wrote and removes the keys it created once they are
/// empty. Windows' choice is not touched: if it still names snip, the result asks the user
/// to choose Snipping Tool again.
pub fn disable(journal: &mut Journal, store: &mut dyn Store) -> AlwaysStatus {
    let targets = entries("");
    let first_error = if targets.iter().all(|e| {
        journal
            .recorded(e.id)
            .is_none_or(|target| target == (e.key, e.value))
    }) {
        // The same seven Facet-owned values whose originals were saved together.
        journal
            .restore_together(store, targets.iter().rev().map(|e| e.id))
            .err()
    } else {
        // An older installation can have recorded these ids for different keys.
        // Keep restoring those exactly as recorded, one checkpoint per value.
        let mut error = None;
        for e in targets.iter().rev() {
            if let Err(err) = journal.restore(store, e.id) {
                error.get_or_insert(err);
            }
        }
        error
    };
    remove_empty_keys(store);
    match first_error {
        Some(err) => AlwaysStatus::Failed(err.to_string()),
        None => status(store),
    }
}

pub(crate) fn remove_empty_keys(store: &mut dyn Store) {
    for key in OWN_KEYS {
        store.remove_empty_key(key);
    }
}

/// Whether snip's handler is registered (its command is there).
pub fn is_registered(store: &dyn Store) -> bool {
    store.read(COMMAND, "").is_some()
}

/// The program Windows opens `ms-screenclip:` links in, as the user chose it.
fn chosen(store: &dyn Store) -> Option<String> {
    USER_CHOICE.iter().find_map(|key| store.read(key, "ProgId"))
}

/// Where the switch stands: [`AlwaysStatus::Active`] only when snip is registered and the
/// user's choice for the link type names [`PROGID`].
pub fn status(store: &dyn Store) -> AlwaysStatus {
    let ours = chosen(store).is_some_and(|p| p.eq_ignore_ascii_case(PROGID));
    match (is_registered(store), ours) {
        (true, true) => AlwaysStatus::Active,
        (true, false) => AlwaysStatus::NeedsUserStep(CHOOSE_SNIP),
        (false, true) => AlwaysStatus::NeedsUserStep(CHOOSE_SNIPPING_TOOL),
        (false, false) => AlwaysStatus::Off,
    }
}

/// Where the switch stands against the state the settings ask for (`wanted`): a step is
/// asked of the user only on the way to that state. Switched on but not registered yet
/// (Core applies the switch only once first run is done) is [`AlwaysStatus::Off`], even
/// while Windows' remembered choice still names [`PROGID`] from an earlier install;
/// switched off while registered but not chosen is off as well.
pub fn status_toward(store: &dyn Store, wanted: bool) -> AlwaysStatus {
    match status(store) {
        AlwaysStatus::NeedsUserStep(CHOOSE_SNIPPING_TOOL) if wanted => AlwaysStatus::Off,
        AlwaysStatus::NeedsUserStep(CHOOSE_SNIP) if !wanted => AlwaysStatus::Off,
        other => other,
    }
}

/// Tells the shell that link and file associations changed, so Default apps lists snip at
/// once.
pub fn associations_changed() {
    // SAFETY: SHCNE_ASSOCCHANGED takes no items.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// What an `ms-screenclip:` link asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    /// The screenshot overlay: Win+Shift+S (`source=HotKey`), PrtScn while Windows' "Use the
    /// Print screen key to open screen capture" is on (`source=PrintScreen`), and any link
    /// that names no other kind.
    Screenshot,
    /// The Text extractor: Win+Shift+T (`source=TextExtractorHotKey`, `type=textExtractor`).
    TextExtractor,
    /// A screen recording: Win+Shift+R (`source=ScreenRecorderHotKey`, `type=recording`,
    /// the path `capture/video`).
    Recording,
    /// Nothing snip does: Snipping Tool's `discover` host.
    Other,
}

/// A capture request read from an `ms-screenclip:` link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipRequest {
    /// What to start.
    pub kind: ClipKind,
    /// The Win+Shift shortcut in a Windows key link. A link is untrusted:
    /// this can select a tool, never an instant capture or clipboard access.
    pub shortcut: Option<Shortcut>,
    /// The selection mode the link names, if any; otherwise the remembered one.
    pub mode: Option<ModeName>,
    /// Seconds to wait first: 0, 3, 5 or 10.
    pub delay_seconds: u8,
}

/// Reads an `ms-screenclip:` link, in the forms Windows and Snipping Tool use:
/// `ms-screenclip:///?source=HotKey` (Windows' keys), `ms-screenclip:?clippingMode=Window&
/// delayInSeconds=3` (the older form) and `ms-screenclip://capture/image?rectangle` (the
/// current protocol). Names and values are matched without regard to case; anything not
/// understood is left out. `None` for anything that is not an `ms-screenclip:` link.
///
/// The link comes from outside (any program can open one), so this never panics.
pub fn parse_screenclip_uri(uri: &str) -> Option<ClipRequest> {
    const SCHEME: &str = "ms-screenclip:";
    let uri = uri.trim();
    let head = uri.get(..SCHEME.len())?;
    if !head.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = &uri[SCHEME.len()..];
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let host = segments.next().unwrap_or("");
    let media = segments.next().unwrap_or("");

    let mut kind = if host.eq_ignore_ascii_case("discover") {
        ClipKind::Other
    } else if host.eq_ignore_ascii_case("capture") && media.eq_ignore_ascii_case("video") {
        ClipKind::Recording
    } else {
        ClipKind::Screenshot
    };
    let (mut mode, mut delay_seconds) = (None, 0);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = match pair.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (pair, None),
        };
        let is = |want: &str| name.eq_ignore_ascii_case(want);
        match value {
            // The current protocol's mode: a bare name.
            None => {
                if let Some(m) = mode_named(name) {
                    mode.get_or_insert(m);
                }
            }
            Some(v) if is("clippingMode") => {
                if let Some(m) = mode_named(v) {
                    mode.get_or_insert(m);
                }
            }
            Some(v) if is("delayInSeconds") => {
                if let Ok(n @ (3 | 5 | 10)) = v.parse::<u8>() {
                    delay_seconds = n;
                }
            }
            Some(v) if (is("source") || is("type")) && kind != ClipKind::Other => {
                if ["TextExtractorHotKey", "textExtractor"]
                    .iter()
                    .any(|k| v.eq_ignore_ascii_case(k))
                {
                    kind = ClipKind::TextExtractor;
                } else if ["ScreenRecorderHotKey", "recording"]
                    .iter()
                    .any(|k| v.eq_ignore_ascii_case(k))
                {
                    kind = ClipKind::Recording;
                }
            }
            Some(_) => {}
        }
    }
    // Only Windows' key form can follow a reassigned shortcut. A named
    // mode, delay, media path or type is an ordinary request for that tool.
    let shortcut = query.split_once('=').and_then(|(name, value)| {
        if !path.trim_matches('/').is_empty() || !name.eq_ignore_ascii_case("source") {
            return None;
        }
        let defaults = Shortcuts::default();
        [
            ("HotKey", defaults.screenshot),
            ("ScreenRecorderHotKey", defaults.record),
            ("TextExtractorHotKey", defaults.text_extractor),
        ]
        .into_iter()
        .find_map(|(source, key)| source.eq_ignore_ascii_case(value).then_some(key))
    });
    Some(ClipRequest {
        kind,
        shortcut,
        mode,
        delay_seconds,
    })
}

/// The selection mode a link names: `rectangle`, `freeform`, `window` or `fullscreen`.
fn mode_named(name: &str) -> Option<ModeName> {
    [
        ("rectangle", ModeName::Rectangle),
        ("freeform", ModeName::Freeform),
        ("window", ModeName::Window),
        ("fullscreen", ModeName::FullScreen),
    ]
    .into_iter()
    .find_map(|(n, m)| name.eq_ignore_ascii_case(n).then_some(m))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use proptest::prelude::*;

    const EXE: &str = r"D:\Tools\Facet\facet.exe";

    #[derive(Debug, Clone, Default, PartialEq)]
    struct FakeStore(BTreeMap<(String, String), String>);

    impl Store for FakeStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0.get(&(key.to_owned(), value.to_owned())).cloned()
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let k = (key.to_owned(), value.to_owned());
            match data {
                Some(d) => self.0.insert(k, d.to_owned()),
                None => self.0.remove(&k),
            };
        }
    }

    /// A journal file of its own for each test, under the workspace target folder on D:.
    struct TempJournal(PathBuf);

    impl TempJournal {
        fn new(test: &str) -> Self {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!("snip-win-screenclip-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            TempJournal(dir.join("journal.toml"))
        }
        fn open(&self) -> Journal {
            Journal::open(&self.0).unwrap()
        }
    }

    impl Drop for TempJournal {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn choose(store: &mut FakeStore, key: usize, progid: &str) {
        store.write(USER_CHOICE[key], "ProgId", Some(progid));
    }

    #[test]
    fn a_failed_read_refuses_the_whole_registration_even_after_a_partial_install() {
        struct Refused(FakeStore);
        impl Store for Refused {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.0.read(key, value)
            }
            fn read_registration(
                &self,
                key: &str,
                value: &str,
            ) -> Result<Option<String>, crate::WinError> {
                if key == REGISTERED_APPS {
                    return Err(crate::WinError::failed("read refused"));
                }
                Ok(self.read(key, value))
            }
            fn write(&mut self, _: &str, _: &str, _: Option<&str>) {
                unreachable!("no write or rollback before the whole group is known");
            }
        }
        let file = TempJournal::new("refused-read");
        let mut journal = file.open();
        let mut store = FakeStore::default();
        let first = &entries(EXE)[0];
        journal
            .change(
                &mut store,
                first.id,
                first.key,
                first.value,
                Some(&first.data),
            )
            .unwrap();
        let before = std::fs::read(&file.0).unwrap();
        assert!(matches!(
            enable(&mut journal, &mut Refused(store), EXE),
            AlwaysStatus::Failed(_)
        ));
        assert_eq!(journal.pending(), [first.id]);
        assert_eq!(std::fs::read(&file.0).unwrap(), before);
    }

    // Keep only what would survive a crash: the file and the store at each write.
    struct Snapshots<'a> {
        file: &'a TempJournal,
        store: FakeStore,
        cuts: Vec<(Vec<u8>, FakeStore)>,
    }
    impl Store for Snapshots<'_> {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.store.read(key, value)
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let bytes = std::fs::read(&self.file.0).unwrap();
            if self.cuts.is_empty() {
                self.cuts.push((bytes.clone(), self.store.clone()));
            }
            self.store.write(key, value, data);
            self.cuts.push((bytes, self.store.clone()));
        }
    }

    #[test]
    fn every_interruption_of_registration_can_be_undone_from_disk() {
        let file = TempJournal::new("interrupt");
        let mut original = FakeStore::default();
        for e in entries(EXE).iter().step_by(2) {
            original.write(e.key, e.value, Some(e.id));
        }
        choose(&mut original, 0, "Other");
        let mut recording = Snapshots {
            file: &file,
            store: original.clone(),
            cuts: Vec::new(),
        };
        assert_eq!(
            enable(&mut file.open(), &mut recording, EXE),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIP)
        );
        assert_eq!(recording.cuts.len(), 1 + entries(EXE).len());
        let complete = std::fs::read(&file.0).unwrap();
        for (written, (bytes, mut store)) in recording.cuts.into_iter().enumerate() {
            assert!(
                bytes == complete,
                "incomplete journal after {written} writes"
            );
            std::fs::write(&file.0, bytes).unwrap();
            assert!(!matches!(
                disable(&mut file.open(), &mut store),
                AlwaysStatus::Failed(_)
            ));
            assert_eq!(store, original, "crash after {written} writes");
            assert!(file.open().pending().is_empty());
        }
    }

    #[test]
    fn every_interruption_of_removal_keeps_the_complete_set_of_originals_until_verified() {
        let file = TempJournal::new("interrupt-removal");
        let mut store = FakeStore::default();
        for e in entries(EXE).iter().step_by(2) {
            store.write(e.key, e.value, Some(e.id));
        }
        choose(&mut store, 0, "Other");
        let mut journal = file.open();
        journal
            .change(&mut store, "other", "unrelated", "value", Some("still set"))
            .unwrap();
        let original = store.clone();
        assert!(!matches!(
            enable(&mut journal, &mut store, EXE),
            AlwaysStatus::Failed(_)
        ));
        let complete = std::fs::read(&file.0).unwrap();
        let mut removal = Snapshots {
            file: &file,
            store,
            cuts: Vec::new(),
        };
        assert!(!matches!(
            disable(&mut journal, &mut removal),
            AlwaysStatus::Failed(_)
        ));
        assert_eq!(removal.store, original);
        assert_eq!(file.open().pending(), ["other"]);
        assert_eq!(removal.cuts.len(), 1 + entries(EXE).len());
        for (written, (bytes, mut store)) in removal.cuts.into_iter().enumerate() {
            assert!(bytes == complete, "early checkpoint after {written} writes");
            std::fs::write(&file.0, bytes).unwrap();
            assert!(!matches!(
                disable(&mut file.open(), &mut store),
                AlwaysStatus::Failed(_)
            ));
            assert_eq!(store, original, "crash after {written} writes");
            assert_eq!(file.open().pending(), ["other"]);
        }
    }

    #[test]
    fn removal_can_retry_a_failed_save_then_just_the_value_that_did_not_take() {
        struct BusyCommand(FakeStore);
        impl Store for BusyCommand {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.0.read(key, value)
            }
            fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
                if key != COMMAND {
                    self.0.write(key, value, data);
                }
            }
        }

        let file = TempJournal::new("retry-removal");
        let mut journal = file.open();
        let mut store = FakeStore::default();
        store.write(REGISTERED_APPS, "Facet", Some("prior"));
        let original = store.clone();
        assert!(!matches!(
            enable(&mut journal, &mut store, EXE),
            AlwaysStatus::Failed(_)
        ));
        let recorded = journal.pending();
        let tmp = file.0.with_extension("toml.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let mut busy = BusyCommand(store);
        assert!(matches!(
            disable(&mut journal, &mut busy),
            AlwaysStatus::Failed(_)
        ));
        assert_eq!(journal.pending(), recorded);
        assert_eq!(file.open().pending(), recorded);

        std::fs::remove_dir(tmp).unwrap();
        assert!(matches!(
            disable(&mut journal, &mut busy),
            AlwaysStatus::Failed(_)
        ));
        assert_eq!(journal.pending(), ["screenclip-command"]);
        assert_eq!(file.open().pending(), journal.pending());
        assert_eq!(disable(&mut file.open(), &mut busy.0), AlwaysStatus::Off);
        assert_eq!(busy.0, original);
        assert!(file.open().pending().is_empty());
    }

    #[test]
    fn failed_registration_save_leaves_no_changes_and_retry_records_fresh_values() {
        let file = TempJournal::new("refused-save");
        let mut journal = file.open();
        let mut store = FakeStore::default();
        let tmp = file.0.with_extension("toml.tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(matches!(
            enable(&mut journal, &mut store, EXE),
            AlwaysStatus::Failed(_)
        ));
        assert!(journal.pending().is_empty());
        assert_eq!(store, FakeStore::default());
        assert!(!file.0.exists());

        std::fs::remove_dir(tmp).unwrap();
        store.write(REGISTERED_APPS, "Facet", Some("prior"));
        let original = store.clone();
        // A previous version could also have stopped after the first value.
        let first = &entries(EXE)[0];
        journal
            .change(
                &mut store,
                first.id,
                first.key,
                first.value,
                Some(&first.data),
            )
            .unwrap();
        assert_eq!(
            enable(&mut journal, &mut store, EXE),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIP)
        );
        file.open().restore_all(&mut store).unwrap();
        assert_eq!(store, original);
    }

    #[test]
    fn the_link_feasibility_recorded_opens_the_overlay_in_the_remembered_mode() {
        // Recorded in the feasibility round: the link Windows opens for Win+Shift+S over an administrator window.
        assert_eq!(
            parse_screenclip_uri("ms-screenclip:///?source=HotKey"),
            Some(ClipRequest {
                kind: ClipKind::Screenshot,
                shortcut: Some(Shortcuts::default().screenshot),
                mode: None,
                delay_seconds: 0,
            })
        );
    }

    #[test]
    fn only_a_windows_shortcut_can_select_a_rebound_tool() {
        for (link, key) in [
            ("ms-screenclip:///?source=HotKey", Some("Win+Shift+S")),
            (
                "MS-SCREENCLIP:?SOURCE=screenrecorderhotkey",
                Some("Win+Shift+R"),
            ),
            (
                "ms-screenclip:?source=TextExtractorHotKey",
                Some("Win+Shift+T"),
            ),
            ("ms-screenclip:?source=PrintScreen", None),
            ("ms-screenclip:?type=recording", None),
            ("ms-screenclip:?source=HotKey&window", None),
            ("ms-screenclip:?source=HotKey&delayInSeconds=3", None),
            ("ms-screenclip://capture/video?source=HotKey", None),
            ("ms-screenclip://discover?source=HotKey", None),
        ] {
            assert_eq!(
                parse_screenclip_uri(link).unwrap().shortcut,
                key.map(|s| s.parse().unwrap()),
                "{link}"
            );
        }
    }

    #[test]
    fn links_name_their_kind_mode_and_delay() {
        let p = |s| parse_screenclip_uri(s).unwrap();
        assert_eq!(
            p("ms-screenclip:?source=TextExtractorHotKey").kind,
            ClipKind::TextExtractor
        );
        assert_eq!(
            p("MS-SCREENCLIP:///?Source=screenrecorderhotkey").kind,
            ClipKind::Recording
        );
        assert_eq!(
            p("ms-screenclip://capture/video?user-agent=x").kind,
            ClipKind::Recording
        );
        assert_eq!(
            p("ms-screenclip://discover?source=HotKey").kind,
            ClipKind::Other
        );
        assert_eq!(
            p("ms-screenclip:?source=PrintScreen").kind,
            ClipKind::Screenshot
        );
        assert_eq!(
            p("ms-screenclip://capture/image?window&redirect-uri=a://b").mode,
            Some(ModeName::Window)
        );
        let legacy = p("ms-screenclip:?clippingMode=Freeform&delayInSeconds=5");
        assert_eq!(
            (legacy.mode, legacy.delay_seconds),
            (Some(ModeName::Freeform), 5)
        );
    }

    #[test]
    fn an_unknown_mode_gives_no_mode() {
        let r = parse_screenclip_uri("ms-screenclip:?clippingMode=Hexagon&delayInSeconds=4");
        assert_eq!(r.map(|r| (r.mode, r.delay_seconds)), Some((None, 0)));
    }

    #[test]
    fn other_links_are_not_read() {
        for s in [
            "",
            "ms-screensketch:edit",
            "https://example.com",
            "ms-screenclip",
            "é",
        ] {
            assert_eq!(parse_screenclip_uri(s), None, "{s:?}");
        }
    }

    proptest! {
        #[test]
        fn any_text_parses_without_panic_to_an_allowed_delay(s in "\\PC*") {
            if let Some(r) = parse_screenclip_uri(&s) {
                prop_assert!([0, 3, 5, 10].contains(&r.delay_seconds));
            }
        }

        #[test]
        fn any_link_parses_without_panic_to_an_allowed_delay(
            parts in proptest::collection::vec(
                prop_oneof![
                    proptest::sample::select(vec![
                        "/", "?", "&", "=", "#", "delayInSeconds", "clippingMode", "source",
                        "capture", "video", "discover", "window", "TextExtractorHotKey",
                    ])
                    .prop_map(str::to_owned),
                    "[0-9]{1,4}",
                    "\\PC{0,6}",
                ],
                0..16,
            )
        ) {
            let link = format!("ms-screenclip:{}", parts.concat());
            let r = parse_screenclip_uri(&link);
            prop_assert!(r.is_some());
            prop_assert!(r.is_some_and(|r| [0, 3, 5, 10].contains(&r.delay_seconds)));
        }
    }

    #[test]
    fn enable_then_disable_leaves_the_store_as_it_was() {
        let file = TempJournal::new("round-trip");
        let mut store = FakeStore::default();
        // Another program's registration, which must stay.
        store.write(
            REGISTERED_APPS,
            "Other",
            Some(r"Software\Other\Capabilities"),
        );
        choose(&mut store, 1, "AppXfeq5vwnakrw6cy02kzhq8ekhhsremh62");
        let start = store.clone();
        let mut journal = file.open();
        assert_eq!(
            enable(&mut journal, &mut store, EXE),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIP)
        );
        assert_eq!(
            store.read(COMMAND, "").as_deref(),
            Some(r#""D:\Tools\Facet\facet.exe" --uri "%1""#)
        );
        assert_eq!(
            store.read(URL_ASSOCIATIONS, "ms-screenclip").as_deref(),
            Some(PROGID)
        );
        // A second enable (Core starting again) changes nothing.
        let enabled = store.clone();
        enable(&mut journal, &mut store, EXE);
        assert_eq!(store, enabled);
        assert_eq!(disable(&mut journal, &mut store), AlwaysStatus::Off);
        assert_eq!(store, start);
        assert!(journal.pending().is_empty());
    }

    #[test]
    fn status_is_active_only_with_snips_progid() {
        let file = TempJournal::new("status");
        let mut store = FakeStore::default();
        assert_eq!(status(&store), AlwaysStatus::Off);
        let mut journal = file.open();
        enable(&mut journal, &mut store, EXE);
        assert_eq!(status(&store), AlwaysStatus::NeedsUserStep(CHOOSE_SNIP));
        choose(&mut store, 1, "AppXfeq5vwnakrw6cy02kzhq8ekhhsremh62");
        assert_eq!(status(&store), AlwaysStatus::NeedsUserStep(CHOOSE_SNIP));
        choose(&mut store, 1, PROGID);
        assert_eq!(status(&store), AlwaysStatus::Active);
        // The newer key wins over the older one.
        choose(&mut store, 0, "AppXfeq5vwnakrw6cy02kzhq8ekhhsremh62");
        assert_eq!(status(&store), AlwaysStatus::NeedsUserStep(CHOOSE_SNIP));
        choose(&mut store, 0, PROGID);
        // Switched off while Windows still opens the link in snip: the user is told.
        assert_eq!(
            disable(&mut journal, &mut store),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIPPING_TOOL)
        );
    }

    #[test]
    fn the_step_shown_leads_to_the_state_the_switch_asks_for() {
        let file = TempJournal::new("status-toward");
        let mut store = FakeStore::default();
        // Windows still remembers Facet from an earlier install; Facet isn't registered.
        choose(&mut store, 1, PROGID);
        assert_eq!(
            status_toward(&store, false),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIPPING_TOOL)
        );
        // Switched on but not applied yet: never "choose Snipping Tool again".
        assert_eq!(status_toward(&store, true), AlwaysStatus::Off);
        let mut journal = file.open();
        enable(&mut journal, &mut store, EXE);
        assert_eq!(status_toward(&store, true), AlwaysStatus::Active);
        // Registered, chosen elsewhere, and switched off (not applied yet): no step either.
        choose(&mut store, 1, "AppXfeq5vwnakrw6cy02kzhq8ekhhsremh62");
        assert_eq!(status_toward(&store, false), AlwaysStatus::Off);
        assert_eq!(
            status_toward(&store, true),
            AlwaysStatus::NeedsUserStep(CHOOSE_SNIP)
        );
    }
}
