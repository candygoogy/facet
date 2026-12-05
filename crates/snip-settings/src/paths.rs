//! Where the settings file and the data folder live.
//!
//! The caller passes the Windows folders in (`%APPDATA%`, `%LOCALAPPDATA%`), so this module
//! makes no Windows calls.

use std::path::{Path, PathBuf};

/// The folder name under `%APPDATA%` and `%LOCALAPPDATA%`.
const FOLDER: &str = "Facet";
/// The folder name the copy installed under the working name used; Facet moves its folders
/// on start (`snip_win::legacy::migrate_folder`).
const LEGACY_FOLDER: &str = "snip";

/// The settings file: `<appdata>\Facet\settings.toml`.
pub fn settings_file(appdata: &Path) -> PathBuf {
    appdata.join(FOLDER).join("settings.toml")
}

/// The folder for the program's own data, such as logs and the settings-change journal:
/// `<local_appdata>\Facet`.
pub fn data_dir(local_appdata: &Path) -> PathBuf {
    local_appdata.join(FOLDER)
}

/// The folder of the settings file before the rename: `<appdata>\snip`.
pub fn legacy_settings_dir(appdata: &Path) -> PathBuf {
    appdata.join(LEGACY_FOLDER)
}

/// The data folder before the rename: `<local_appdata>\snip`.
pub fn legacy_data_dir(local_appdata: &Path) -> PathBuf {
    local_appdata.join(LEGACY_FOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_sit_under_a_facet_folder_and_the_old_ones_under_snip() {
        let (roaming, local) = (
            Path::new(r"C:\Users\u\AppData\Roaming"),
            Path::new(r"C:\Users\u\AppData\Local"),
        );
        assert_eq!(
            settings_file(roaming),
            Path::new(r"C:\Users\u\AppData\Roaming\Facet\settings.toml")
        );
        assert_eq!(
            data_dir(local),
            Path::new(r"C:\Users\u\AppData\Local\Facet")
        );
        assert_eq!(
            legacy_settings_dir(roaming),
            Path::new(r"C:\Users\u\AppData\Roaming\snip")
        );
        assert_eq!(
            legacy_data_dir(local),
            Path::new(r"C:\Users\u\AppData\Local\snip")
        );
    }
}
