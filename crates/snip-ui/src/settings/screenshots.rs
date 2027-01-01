//! Screenshots: a summary card for where screenshots go (the folder, Change, and "…" with
//! the Windows folder and Open folder), then the flow in order: Capture, Saving, After a
//! capture, Editor (the preview and its notifications serve recordings too, so they are on
//! the General page); a setting that depends on a switch (or a choice) hangs under it in one
//! group, and folds away under it while it means nothing (its switch off). Labels
//! are Snipping Tool's where it has the setting (the tool names
//! and the colour formats as snip's capture bar has them).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, SharedString, Styled as _, div,
};
use snip_settings::{
    ImageFormat, MagnifierMode, ModeName, PickerCopyFormat, RectangleZones, Settings, StartTool,
    ZonesLight,
};
use std::path::{Component, Path, PathBuf};

use super::{Model, SELECT_WIDTH, setting_selector, switch_card, switch_card_disabled};
use crate::home::{MODES, mode_icon};
use crate::theme::TypeRamp as _;
use crate::widgets::card::{CardGroup, HeroState, SettingsCard, SummaryCard, section_header};
use crate::widgets::controls::PushButton;
use crate::widgets::facet_menu::{FacetSelect, MenuEntry, MenuItem};
use crate::widgets::icon::glyph;
use crate::widgets::info_bar::{Cause, DISK_FULL, Problem, SEE_THE_LOG};
use crate::widgets::menu_button::{MenuButton, MenuButtonKind};

/// Distinct Segoe Fluent Icons glyph (`Crop`) for snapping selection edges to nearby borders.
const SNAP_BORDERS_GLYPH: &str = "\u{E7A8}";

/// The tool a capture starts with; the tools as the capture bar names them.
const START_TOOLS: [(StartTool, &str); 6] = [
    (StartTool::Last, "Last used"),
    (StartTool::Select, "Select"),
    (StartTool::Pen, "Ballpoint pen"),
    (StartTool::Highlighter, "Highlighter"),
    (StartTool::Shapes, "Shapes"),
    (StartTool::Blur, "Blur"),
];

const FORMATS: [(ImageFormat, &str); 2] = [(ImageFormat::Png, "PNG"), (ImageFormat::Jpg, "JPG")];

/// When the magnifier shows while a zone is chosen.
const MAGNIFIER_MODES: [(MagnifierMode, &str); 3] = [
    (MagnifierMode::Off, "Off"),
    (MagnifierMode::Ctrl, "While Ctrl is held"),
    (MagnifierMode::Auto, "When dragging slowly"),
];

/// What a hover in Rectangle mode lights and a click takes.
const RECTANGLE_ZONES: [(RectangleZones, &str); 3] = [
    (RectangleZones::Parts, "Windows and parts"),
    (RectangleZones::Windows, "Windows only"),
    (RectangleZones::Off, "Off"),
];

/// The colour picker's formats (`ColorFormat/HEX/Name`, `ColorFormat/RGB/Name`).
const PICKER_FORMATS: [(PickerCopyFormat, &str); 3] = [
    (PickerCopyFormat::Last, "Last used"),
    (PickerCopyFormat::Hex, "HEX"),
    (PickerCopyFormat::Rgb, "RGB"),
];

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let s = m.settings();
    let sh = &s.screenshots;
    let ctrl_lens = sh.selection_magnifier == MagnifierMode::Ctrl;

    let capture = vec![
        switch_card(
            model,
            "screenshots.quick_markup",
            "Quick mark-up",
            |s| s.screenshots.quick_markup,
            |s, v| s.screenshots.quick_markup = v,
            cx,
        )
        .icon(glyph::EDIT)
        .description("Annotate the selection before capturing")
        .into_any_element(),
        switch_card(
            model,
            "screenshots.unified_overlay",
            "Combined capture mode",
            |s| s.screenshots.unified_overlay,
            |s, v| s.screenshots.unified_overlay = v,
            cx,
        )
        .icon(glyph::CAMERA)
        .description(m.combined_capture_description())
        .wrap_description()
        .into_any_element(),
        SettingsCard::new("screenshots.mode.card", "Screenshot area")
            .icon(glyph::SELECT_AREA)
            .description("Follows the mode you used last")
            .child(select_control(
                model,
                "screenshots.mode",
                "Screenshot area",
                &MODES,
                sh.area(),
                |s, v: ModeName| s.screenshots.set_area(v),
                Some(mode_icon),
                None,
                false,
            ))
            .into_any_element(),
        switch_card(
            model,
            "screenshots.pointer",
            "Mouse pointer",
            |s| s.screenshots.pointer,
            |s, v| s.screenshots.pointer = v,
            cx,
        )
        .icon(glyph::MOUSE)
        .description("Shown in screenshots")
        .into_any_element(),
        CardGroup::new()
            .row(
                SettingsCard::new(
                    "screenshots.selection_magnifier.card",
                    "Magnifier while selecting",
                )
                .icon(glyph::ZOOM)
                .wrap_narrow()
                .description("Zoom in on pixels around the selection corner")
                .child(select_control(
                    model,
                    "screenshots.selection_magnifier",
                    "Magnifier while selecting",
                    &MAGNIFIER_MODES,
                    sh.selection_magnifier,
                    |s, v| s.screenshots.selection_magnifier = v,
                    None,
                    None,
                    false,
                )),
            )
            // Only Ctrl's lens slows the pointer: the row folds away in the other modes.
            .row_if(
                switch_card_disabled(
                    model,
                    "screenshots.magnifier_slow_pointer",
                    "Slow the pointer while magnifying",
                    |s| s.screenshots.magnifier_slow_pointer,
                    |s, v| s.screenshots.magnifier_slow_pointer = v,
                    !ctrl_lens,
                    cx,
                )
                .dependent()
                .description("Move the pointer at quarter speed while holding Ctrl"),
                ctrl_lens,
            )
            .into_any_element(),
        switch_card(
            model,
            "screenshots.magnetic_edges",
            "Snap to borders",
            |s| s.screenshots.magnetic_edges,
            |s, v| s.screenshots.magnetic_edges = v,
            cx,
        )
        .icon(SNAP_BORDERS_GLYPH)
        .description("Hold Ctrl to move an edge without snapping")
        .into_any_element(),
        CardGroup::new()
            .row(
                SettingsCard::new(
                    "screenshots.rectangle_zones.card",
                    "Pick windows and parts with a click",
                )
                .icon(glyph::MOUSE)
                .wrap_narrow()
                .description("In Rectangle mode, click a highlighted area or drag to draw your own")
                .child(select_control(
                    model,
                    "screenshots.rectangle_zones",
                    "Pick windows and parts with a click",
                    &RECTANGLE_ZONES,
                    sh.rectangle_zones,
                    |s, v| s.screenshots.rectangle_zones = v,
                    None,
                    None,
                    false,
                )),
            )
            // With zones off there is nothing to light: the row folds away.
            .row_if(
                switch_card(
                    model,
                    "screenshots.zones_light",
                    "Wait before highlighting the first area",
                    |s| s.screenshots.zones_light == ZonesLight::Settled,
                    |s, v| {
                        s.screenshots.zones_light = if v {
                            ZonesLight::Settled
                        } else {
                            ZonesLight::Always
                        }
                    },
                    cx,
                )
                .dependent()
                .wrap_description()
                .description("The outline appears when the pointer slows, then follows it"),
                sh.rectangle_zones != RectangleZones::Off,
            )
            .into_any_element(),
        SettingsCard::new("screenshots.start_tool.card", "Start with")
            .wrap_narrow()
            .icon(glyph::SLIDERS)
            .description("Default tool in quick mark-up and the editor")
            .child(select_control(
                model,
                "screenshots.start_tool",
                "Start with",
                &START_TOOLS,
                sh.start_tool,
                |s, v| s.screenshots.start_tool = v,
                None,
                None,
                false,
            ))
            .into_any_element(),
    ];

    let saving = CardGroup::new()
        .row(
            switch_card(
                model,
                "screenshots.auto_save",
                "Automatically save original screenshots",
                |s| s.screenshots.auto_save,
                |s, v| s.screenshots.auto_save = v,
                cx,
            )
            .icon(glyph::SAVE)
            .description("Save to the folder above as well as copying"),
        )
        .row_if(
            SettingsCard::new("screenshots.format.card", "File format")
                .wrap_narrow()
                .dependent()
                .disabled(!sh.auto_save)
                .description("How screenshots are saved")
                .child(select_control(
                    model,
                    "screenshots.format",
                    "File format",
                    &FORMATS,
                    sh.format,
                    |s, v| s.screenshots.format = v,
                    None,
                    None,
                    !sh.auto_save,
                )),
            sh.auto_save,
        );

    let picker = CardGroup::new()
        .row(
            switch_card(
                model,
                "screenshots.picker_copy_on_click",
                "Colour picker: copy on click",
                |s| s.screenshots.picker_copy_on_click,
                |s, v| s.screenshots.picker_copy_on_click = v,
                cx,
            )
            .icon(glyph::EYEDROPPER)
            .description("Click any pixel to copy its colour immediately"),
        )
        .row_if(
            SettingsCard::new(
                "screenshots.picker_copy_format.card",
                "Default colour format",
            )
            .dependent()
            .disabled(!sh.picker_copy_on_click)
            .wrap_narrow()
            .description("Format copied on click")
            .child(select_control(
                model,
                "screenshots.picker_copy_format",
                "Default colour format",
                &PICKER_FORMATS,
                sh.picker_copy_format,
                |s, v| s.screenshots.picker_copy_format = v,
                None,
                None,
                !sh.picker_copy_on_click,
            )),
            sh.picker_copy_on_click,
        );

    let mut out = vec![folder_summary(model, m)];
    out.push(section_header("Capture", false, cx));
    out.extend(capture);
    out.push(section_header("Saving", false, cx));
    out.push(saving.into_any_element());
    out.push(section_header("After a capture", false, cx));
    out.push(
        switch_card(
            model,
            "screenshots.copied_toast",
            "Show \u{201c}copied\u{201d} messages",
            |s| s.screenshots.copied_toast,
            |s, v| s.screenshots.copied_toast = v,
            cx,
        )
        .icon(glyph::BELL)
        .description("Brief banner when a screenshot, text or colour is copied")
        .into_any_element(),
    );
    out.push(
        switch_card(
            model,
            "screenshots.sound",
            "Capture sound",
            |s| s.screenshots.sound,
            |s, v| s.screenshots.sound = v,
            cx,
        )
        .icon(glyph::VOLUME)
        .description("Play Windows\u{2019} notification sound on copy")
        .into_any_element(),
    );
    out.push(
        switch_card(
            model,
            "screenshots.pins",
            "Pin to screen",
            |s| s.screenshots.pins,
            |s, v| s.screenshots.pins = v,
            cx,
        )
        .icon(glyph::PIN)
        .wrap_description()
        .description("Keep screenshots on top of other windows. Off closes open pins")
        .into_any_element(),
    );
    out.push(section_header("Editor", false, cx));
    out.push(
        switch_card(
            model,
            "screenshots.auto_copy_edits",
            "Automatically copy changes",
            |s| s.screenshots.auto_copy_edits,
            |s, v| s.screenshots.auto_copy_edits = v,
            cx,
        )
        .icon(glyph::COPY)
        .description("Copy edited screenshots to the clipboard automatically")
        .into_any_element(),
    );
    out.push(picker.into_any_element());
    out
}

/// The folder as a title: its last two parts, `Pictures › Screenshots`.
pub(super) fn folder_title(path: &str) -> String {
    let mut prev2 = None;
    let mut prev1 = None;
    for c in Path::new(path).components() {
        if let Component::Normal(n) = c {
            prev2 = prev1;
            prev1 = Some(n);
        }
    }
    let raw = match (prev2, prev1) {
        (Some(a), Some(b)) => format!("{} \u{203a} {}", a.to_string_lossy(), b.to_string_lossy()),
        (None, Some(b)) => b.to_string_lossy().into_owned(),
        _ => path.to_owned(),
    };
    if raw.contains(" > ") {
        raw.replace(" > ", " \u{203a} ")
    } else {
        raw
    }
}

/// What the status line says first while auto-save is off.
pub(super) const AUTO_SAVE_OFF: &str = "Auto-save is off";

/// How the Screenshots summary card looks, and the words at the start of its line.
pub(super) fn screenshots_hero(s: &Settings) -> (HeroState, Option<&'static str>) {
    if s.screenshots.auto_save {
        (HeroState::Active, None)
    } else {
        (HeroState::Off, Some(AUTO_SAVE_OFF))
    }
}

/// The summary card for where screenshots go.
fn folder_summary(model: &Entity<Model>, m: &Model) -> AnyElement {
    let sh = &m.settings().screenshots;
    let custom = !sh.folder.is_empty();
    let (title, path) = m.screenshots_folder_display();
    let (state, reason) = screenshots_hero(m.settings());
    folder_card(
        model,
        FolderCard {
            key: "screenshots.folder",
            title,
            path,
            custom,
            state,
            reason,
            set: |s, folder| s.screenshots.folder = folder,
            clear: |s| s.screenshots.folder.clear(),
        },
    )
}

/// A save folder's summary card, as the Screenshots and Recording pages show it.
pub(super) struct FolderCard {
    /// The folder's setting (`screenshots.folder`); Change is found by tests under it,
    /// "…" under it with `_more`.
    pub key: &'static str,
    /// Cached summary title (`Pictures › Screenshots`).
    pub title: SharedString,
    /// The folder shown: the setting's, or the Windows folder while it is empty.
    pub path: SharedString,
    /// The setting names a folder of the user's own.
    pub custom: bool,
    /// How the card looks: Off while nothing is saved there.
    pub state: HeroState,
    /// Why, at the start of the line ("Auto-save is off").
    pub reason: Option<&'static str>,
    /// Makes a chosen folder the setting.
    pub set: fn(&mut Settings, String),
    /// Empties the setting: the Windows folder again.
    pub clear: fn(&mut Settings),
}

/// The summary card: where captures go (the folder as a title, the full path on one line),
/// Change, and "…" with the Windows folder and Open folder.
pub(super) fn folder_card(model: &Entity<Model>, card: FolderCard) -> AnyElement {
    let FolderCard {
        key,
        title,
        path,
        custom,
        state,
        reason,
        set,
        clear,
    } = card;
    let browse = model.clone();
    let more_path = path.clone();
    SummaryCard::new(ElementId::from((ElementId::from(key), "summary")), title)
        .tile(glyph::FOLDER)
        .state(state)
        .status(reason)
        .setting_selector_suffix(key, ".summary")
        .description(div().truncate().type_caption().child(path.clone()))
        .line_text(path)
        .child(
            // `AutoSaveLocationButton`.
            PushButton::new("folder-change")
                .label("Change")
                .setting_selector(key)
                .on_click(move |_, _, cx| choose_folder(&browse, set, cx)),
        )
        .child(folder_more(model, key, custom, more_path, clear))
        .into_any_element()
}

/// "…" beside Change: Facet's unified menu, with "Use the Windows folder" (for a folder of
/// the user's own) and "Open folder".
fn folder_more(
    model: &Entity<Model>,
    key: &'static str,
    custom: bool,
    path: SharedString,
    clear: fn(&mut Settings),
) -> AnyElement {
    let model = model.clone();
    MenuButton::new("folder-more", glyph::MORE, "More options for the folder")
        .kind(MenuButtonKind::Standard)
        .debug_selector(move || setting_selector(&format!("{key}_more")))
        .facet_menu(
            Anchor::TopRight,
            snip_geometry::design::menu::MORE_WIDTH,
            move |_| {
                let reset = model.clone();
                let open = model.clone();
                let path = PathBuf::from(path.as_ref());
                vec![
                    MenuEntry::Item(
                        MenuItem::new("Open folder")
                            .glyph(glyph::FOLDER_OPEN)
                            .on_select(move |_, cx| open_folder(&open, &path, cx)),
                    ),
                    MenuEntry::Item(
                        MenuItem::new("Use the Windows folder")
                            .glyph(glyph::FOLDER)
                            .disabled(!custom)
                            .on_select(move |_, cx| {
                                reset.update(cx, |m, cx| m.set(clear, cx));
                            }),
                    ),
                ]
            },
        )
        .into_any_element()
}

/// Opens the save folder in Explorer, making it first off the UI thread if it isn't there yet
/// (Facet would at the first save); one that can't be made says so.
fn open_folder(model: &Entity<Model>, path: &Path, cx: &mut App) {
    let path = path.to_path_buf();
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        let dir = path.clone();
        let created = cx
            .background_executor()
            .spawn(async move { std::fs::create_dir_all(&dir) })
            .await;
        match created {
            Ok(()) => {
                cx.update(|cx| cx.open_with_system(&path));
            }
            Err(e) => {
                tracing::warn!(
                    code = e.raw_os_error(),
                    "settings: cannot create screenshots folder"
                );
                let message = match Cause::of(&e) {
                    Cause::NoAccess => "Facet can\u{2019}t create it there. Choose another folder.",
                    Cause::DiskFull => DISK_FULL,
                    Cause::InUse | Cause::Unknown => SEE_THE_LOG,
                };
                let _ = model.update(cx, |m, cx| {
                    m.action_problem = Some(Problem {
                        title: "Couldn\u{2019}t open the folder",
                        message,
                    });
                    cx.notify();
                });
            }
        }
    })
    .detach();
}

#[cfg(test)]
#[gpui::test]
fn a_folder_error_leaves_try_again_for_an_unsaved_change(cx: &mut gpui::TestAppContext) {
    use super::{Change, RETRY_SELECTOR, audio_tests::open, unknown_folder};
    use crate::widgets::draw;

    cx.update(|cx| cx.set_reduce_motion(true));
    let (model, dir, cx) = open(cx, "folder-retry");
    let file = dir.join("settings.toml");
    std::fs::write(&file, "").unwrap();
    model.update(cx, |m, cx| {
        let seven = Change::Other(std::sync::Arc::new(|s| s.screenshots.preview_seconds = 7));
        m.not_written(&unknown_folder(), Some(vec![seven]));
        cx.notify();
    });
    // A file cannot also be a folder, so Explorer never opens.
    cx.update(|_, cx| open_folder(&model, &file, cx));
    draw(cx);
    assert!(cx.debug_bounds(RETRY_SELECTOR).is_some());
    assert!(cx.debug_bounds("settings-action").is_some());

    model.update(cx, |m, cx| m.retry_write(cx));
    draw(cx);
    let saved = snip_settings::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(saved.screenshots.preview_seconds, 7);
    assert!(cx.debug_bounds(RETRY_SELECTOR).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A Facet drop-down bound to one setting, opening directly over its field. Items are built
/// lazily only while the list is open (zero `Vec<MenuItem>` / closure allocations while closed).
#[allow(clippy::too_many_arguments)]
pub(super) fn select_control<T: Copy + PartialEq + Send + Sync + 'static>(
    model: &Entity<Model>,
    key: &'static str,
    title: &'static str,
    options: &'static [(T, &'static str)],
    current: T,
    set: fn(&mut Settings, T),
    svg_for: Option<fn(T) -> &'static [u8]>,
    placeholder: Option<SharedString>,
    disabled: bool,
) -> FacetSelect {
    let selected = options.iter().position(|(v, _)| *v == current);
    let label = selected.map(|ix| SharedString::new_static(options[ix].1));
    let model = model.clone();
    FacetSelect::new(key, title)
        .width(SELECT_WIDTH)
        .selected(selected)
        .disabled(disabled)
        .setting_selector(key)
        .when_some(placeholder, |this, p| this.placeholder(p))
        .lazy_items(label, move |_| {
            options
                .iter()
                .map(|(v, label)| {
                    let value = *v;
                    let model = model.clone();
                    let mut item = MenuItem::new(*label).on_select(move |_, cx| {
                        model.update(cx, |m, cx| m.set(move |s| set(s, value), cx));
                    });
                    if let Some(icon) = svg_for {
                        item = item.svg(icon(value));
                    }
                    item
                })
                .collect()
        })
}

/// Asks for a folder with Windows' folder picker and makes it the save folder (`set`).
fn choose_folder(model: &Entity<Model>, set: fn(&mut Settings, String), cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: None,
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = chosen.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let folder = path.display().to_string();
        model.update(cx, |m, cx| m.set(move |s| set(s, folder.clone()), cx));
    })
    .detach();
}
