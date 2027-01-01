//! The settings file: schema, defaults, parsing and shortcut text. Pure apart from the
//! writer's lock (`lock`, a named mutex), the crate's only Windows calls.

#![deny(unsafe_code)]

pub mod frame;
#[expect(unsafe_code, reason = "settings writes take a named Win32 mutex")]
mod lock;
mod paths;
mod schema;
mod shortcut;
mod write;
mod writer;

pub use paths::{data_dir, legacy_data_dir, legacy_settings_dir, settings_file};
pub use schema::{
    AfterStop, FirstRun, GameHudMode, General, ImageFormat, MagnifierMode, MenuKeys, ModeName,
    Notification, Online, PickerCopyFormat, Reading, Recording, RectangleZones, Screenshots,
    Settings, SettingsError, Shortcuts, StartTool, TextRecognition, ToolName, ZonesLight,
    first_run, parse, read, remove_value, set_value, to_toml,
};
pub use shortcut::{Key, Shortcut, ShortcutError};
pub use write::{Edit, WriteError, edits_between, write_values};
pub use writer::{Flusher, Writer};
