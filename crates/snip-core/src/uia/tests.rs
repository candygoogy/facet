use snip_draw::{Tool, default_style};
use snip_geometry::{Mode, Monitor, MonitorId};
use snip_render::{RecordAction, TextTools, ToolbarKind, capture_bar, markup_toolbar};

use super::*;

impl Uia {
    pub(crate) fn pattern<T: windows::core::Interface>(
        &self,
        hwnd: HWND,
        uid: i32,
        pattern: UIA_PATTERN_ID,
    ) -> T {
        use windows::core::Interface;
        let simple: IRawElementProviderSimple = node(&self.shared, hwnd.0 as isize, uid).into();
        // SAFETY: the provider reads the hidden window's live model.
        unsafe { simple.GetPatternProvider(pattern) }
            .unwrap()
            .cast()
            .unwrap()
    }
}

fn monitor() -> Monitor {
    Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
        scale_percent: 100,
        hdr: false,
    }
}

fn inputs<'a>(bar: Option<&'a Bar>, toolbar: Option<&'a Bar>, video: bool) -> Inputs<'a> {
    Inputs {
        bar,
        video,
        toolbar,
        focus: None,
        window: None,
    }
}

fn names(t: &Tree) -> Vec<&str> {
    t.elements.iter().map(|e| e.name.as_ref()).collect()
}

fn get<'a>(t: &'a Tree, name: &str) -> &'a Element {
    t.elements.iter().find(|e| e.name == name).unwrap()
}

#[test]
fn accessibility_picker_reads_the_displayed_colour_and_format() {
    use snip_render::{ColorFormat, color_picker_bar};
    for (format, value, label) in [
        (
            ColorFormat::Hex,
            "Copy #123456",
            "Default colour format, HEX",
        ),
        (
            ColorFormat::Rgb,
            "Copy rgb(18, 52, 86)",
            "Default colour format, RGB",
        ),
    ] {
        let bar = color_picker_bar(&monitor(), [86, 52, 18, 255], format, false);
        let t = tree(&inputs(Some(&bar), None, false));
        assert!(names(&t).contains(&value), "{:?}", names(&t));
        assert_eq!(get(&t, label).expanded, Some(false));
        assert_eq!(get(&t, "Close").access_key, None);
        let live = color_picker_bar(&monitor(), [0; 4], format, false);
        let t = tree(&inputs(Some(&live), None, false));
        assert!(!get(&t, "Copy").enabled);
    }
}

#[test]
fn flyout_focus_reports_the_current_value_and_switch_state() {
    use snip_render::{FlyoutKind, flyout};
    let bounds = monitor().bounds;
    let make = |kind| flyout(kind, Rect::default(), bounds, 100, &default_style());
    let mut t = Tree::default();
    let mut pen = make(FlyoutKind::Pen);
    pen.slider.as_mut().unwrap().value = 7.;
    t.flyout(&pen, Some(ControlId::Thickness));
    assert_eq!(t.flyout_item.as_deref(), Some("Thickness, 7 pixels"));
    let mut redact = make(FlyoutKind::Redact {
        emails: true,
        phones: false,
    });
    let id = ControlId::RedactEmails;
    t.flyout(&redact, Some(id));
    assert_eq!(t.flyout_item.as_deref(), Some("Redact email addresses, on"));
    assert_eq!(redact.toggle(id), Some(false));
    t.flyout(&redact, Some(id));
    assert_eq!(
        t.flyout_item.as_deref(),
        Some("Redact email addresses, off")
    );
    let mut zoom = make(FlyoutKind::Zoom);
    zoom.set_zoom(100.0, 800);
    t.flyout(&zoom, Some(ControlId::ZoomLevel));
    assert_eq!(t.flyout_item.as_deref(), Some("Zoom, 800%"));
    zoom.set_zoom(0.0, 50);
    t.flyout(&zoom, Some(ControlId::ZoomLevel));
    assert_eq!(t.flyout_item.as_deref(), Some("Zoom, 50%"));
}

#[test]
fn the_capture_bar_reads_with_the_sheets_names_roles_states_and_bounds() {
    let bar = capture_bar(&monitor(), Mode::Rectangle, true, true, false, false);
    let t = tree(&inputs(Some(&bar), None, false));
    assert_eq!(
        names(&t),
        [
            OVERLAY_TOOLBAR,
            "Screenshot Area Drop-down Menu",
            "Screenshot",
            "Record",
            "Quick mark-up",
            "More tools",
            "Close",
        ]
    );
    let toolbar = &t.elements[0];
    assert_eq!(
        (toolbar.role, toolbar.parent, toolbar.rect),
        (Role::ToolBar, None, bar.rect)
    );
    assert!(t.elements[1..].iter().all(|e| e.parent == Some(0)));
    let mode = get(&t, "Screenshot Area Drop-down Menu");
    assert_eq!((mode.role, mode.expanded), (Role::ComboBox, Some(false)));
    assert_eq!(mode.access_key_text().as_deref(), Some("Alt, A"));
    let quick = get(&t, "Quick mark-up");
    assert_eq!((quick.role, quick.checked), (Role::Toggle, Some(true)));
    assert_eq!(quick.accelerator.as_deref(), Some("Ctrl + E"));
    assert_eq!(quick.help, Some("Use shortcut"));
    assert_eq!(get(&t, "Screenshot").checked, Some(true));
    assert_eq!(get(&t, "Record").checked, Some(false));
    assert_eq!(get(&t, "More tools").role, Role::MenuButton);
    let close = get(&t, "Close");
    let drawn = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::Close)
        .unwrap();
    assert_eq!((close.role, close.rect), (Role::Button, drawn.rect));
    assert_eq!(close.accelerator.as_deref(), Some("Esc"));
    assert_eq!(close.access_key_text().as_deref(), Some("Alt, X"));
    assert_eq!(t.focus, None);
}

#[test]
fn a_tool_that_opens_from_anywhere_says_its_key() {
    let keys = snip_render::ToolKeys {
        text_extractor: vec!["Win".into(), "Shift".into(), "T".into()],
        color_picker: Vec::new(),
    };
    let bar = capture_bar(&monitor(), Mode::Rectangle, true, false, false, true)
        .with_tool_keys(&std::sync::Arc::new(keys), &monitor());
    let t = tree(&inputs(Some(&bar), None, false));
    let tool = get(&t, "Text extractor");
    assert_eq!(tool.accelerator.as_deref(), Some("Win + Shift + T"));
    assert_eq!(get(&t, "More tools").accelerator, None);
}

#[test]
fn the_open_menu_hangs_under_its_button_and_its_highlight_has_the_focus() {
    let mut bar = capture_bar(&monitor(), Mode::Window, false, false, false, false);
    bar.menu.open = true;
    bar.menu.highlight = Some(ControlId::ModeFullScreen);
    let mut i = inputs(Some(&bar), None, false);
    i.focus = Some(ControlId::ModeMenu);
    let t = tree(&i);
    let button = t
        .find(Key::Control(Group::Bar, ControlId::ModeMenu))
        .unwrap();
    assert_eq!(t.elements[button].expanded, Some(true));
    let items: Vec<&str> = t
        .children(Some(button), Rect::default())
        .iter()
        .map(|&j| t.elements[j].name.as_ref())
        .collect();
    assert_eq!(items, ["Rectangle", "Window", "Full screen", "Freeform"]);
    assert_eq!(get(&t, "Window").checked, Some(true));
    assert_eq!(get(&t, "Window").role, Role::MenuItem);
    assert_eq!(
        t.focus,
        t.find(Key::Control(Group::Menu, ControlId::ModeFullScreen))
    );
}

#[test]
fn the_quick_markup_toolbar_reads_each_button_and_follows_the_focus() {
    let bar = capture_bar(&monitor(), Mode::Rectangle, true, false, false, false);
    let toolbar = markup_toolbar(
        ToolbarKind::Overlay,
        100,
        Tool::Pen,
        &default_style(),
        false,
        true,
        TextTools::Hidden,
        RecordAction::Hidden,
    );
    let mut i = inputs(Some(&bar), Some(&toolbar), false);
    i.focus = Some(ControlId::Undo);
    let t = tree(&i);
    let top = t.find(Key::Bar(Group::Toolbar)).unwrap();
    let buttons: Vec<&str> = t
        .children(Some(top), Rect::default())
        .iter()
        .map(|&j| t.elements[j].name.as_ref())
        .collect();
    assert_eq!(
        buttons,
        [
            "Select",
            "Ballpoint pen",
            "Highlighter",
            "Eraser",
            "Shapes",
            "Add text",
            "Blur",
            "Undo",
            "Redo",
            "Pin to screen",
            "Copy",
            "Save as",
            "Discard screenshot",
        ]
    );
    assert_eq!(t.elements[top].name, MARKUP_TOOLBAR);
    let pen = get(&t, "Ballpoint pen");
    assert_eq!((pen.role, pen.checked), (Role::Toggle, Some(true)));
    assert_eq!(pen.access_key_text().as_deref(), Some("Alt, B"));
    assert_eq!(
        get(&t, "Pin to screen").access_key_text().as_deref(),
        Some("Alt, I")
    );
    assert_eq!(
        get(&t, "Eraser").access_key_text().as_deref(),
        Some("Alt, E, R")
    );
    let add_text = get(&t, "Add text");
    assert_eq!(
        (add_text.role, add_text.checked),
        (Role::Toggle, Some(false))
    );
    assert_eq!(add_text.access_key_text().as_deref(), Some("Alt, T, A"));
    assert_eq!(get(&t, "Highlighter").checked, Some(false));
    let undo = get(&t, "Undo");
    assert_eq!(
        (undo.enabled, undo.accelerator.as_deref()),
        (false, Some("Ctrl + Z"))
    );
    assert!(get(&t, "Redo").enabled);
    assert_eq!(get(&t, "Copy").accelerator.as_deref(), Some("Ctrl + C"));
    assert_eq!(
        t.focus,
        t.find(Key::Control(Group::Toolbar, ControlId::Undo))
    );
}

#[test]
fn window_mode_reads_the_highlighted_window_by_its_title_and_focuses_it() {
    let w = WindowInfo {
        id: 42,
        bounds: Rect {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        },
        title: "Untitled - Notepad".into(),
    };
    let mut i = inputs(None, None, false);
    i.window = Some(&w);
    let t = tree(&i);
    assert_eq!(names(&t), ["Untitled - Notepad button"]);
    assert_eq!(
        (t.elements[0].role, t.elements[0].rect),
        (Role::Placeholder, w.bounds)
    );
    assert_eq!(t.focus, Some(0));
}

#[test]
fn each_window_holds_the_elements_on_it_and_a_hit_finds_the_control_before_its_bar() {
    let bar = capture_bar(&monitor(), Mode::Rectangle, false, false, false, false);
    let t = tree(&inputs(Some(&bar), None, false));
    let left = monitor().bounds;
    let right = Rect {
        left: 1920,
        right: 3840,
        ..left
    };
    assert_eq!(t.children(None, left), [0]);
    assert!(t.children(None, right).is_empty());
    let close = t.find(Key::Control(Group::Bar, ControlId::Close)).unwrap();
    let at = t.elements[close].rect.centre();
    assert_eq!(t.hit(at, left), Some(close));
    assert_eq!(t.hit(at, right), None);
    let windows = [(1, left), (2, right)];
    assert_eq!(t.window_of(close, &windows), Some(1));
}

#[test]
fn the_model_is_kept_only_while_a_client_listens_asked_at_most_once_a_second() {
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    let asks = std::cell::Cell::new(0);
    let listening = |answer: bool| {
        asks.set(asks.get() + 1);
        answer
    };
    let mut g = ListenGate::default();
    // A client that asked counts as listening, without a check, for a second.
    g.asked(ms(0));
    assert!(g.keep(ms(999), || listening(false)));
    assert_eq!(asks.get(), 0);
    // Then it is asked again: still listening, trusted for another second.
    assert!(g.keep(ms(1000), || listening(true)));
    assert!(g.keep(ms(1500), || listening(false)));
    assert_eq!(asks.get(), 1);
    // A session's start asks at once.
    g.recheck();
    assert!(!g.keep(ms(1600), || listening(false)));
    // No client any more: every sync asks until one comes back (the roots are gone
    // by then, so no sync runs until the next WM_GETOBJECT).
    assert!(!g.keep(ms(1601), || listening(false)));
    assert_eq!(asks.get(), 3);
}

fn size(w: u32, h: u32) -> Option<SelSize> {
    Some(SelSize {
        width: w,
        height: h,
        freeform: false,
    })
}

#[test]
fn a_drag_announces_its_size_at_most_twice_a_second_and_its_last_size_on_release() {
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    let mut a = SizeAnnouncer::default();
    // The first change at once, then nothing for 500 ms however often it changes.
    assert_eq!(a.changed(size(10, 10), ms(0)), size(10, 10));
    for (i, n) in (16..500).step_by(16).enumerate() {
        let side = 11 + i as u32;
        assert_eq!(a.changed(size(side, side), ms(n)), None);
    }
    // Past 500 ms the size at that moment.
    assert_eq!(a.changed(size(50, 50), ms(500)), size(50, 50));
    // Held back, then said on release.
    assert_eq!(a.changed(size(60, 40), ms(600)), None);
    assert_eq!(a.settle(ms(610)), size(60, 40));
    // Nothing waits after that, and an unchanged size is never said again.
    assert_eq!(a.settle(ms(620)), None);
    assert_eq!(a.changed(size(60, 40), ms(2000)), None);
    // A new selection starts afresh.
    assert_eq!(a.changed(None, ms(2100)), None);
    assert_eq!(a.changed(size(60, 40), ms(2110)), size(60, 40));
}

#[test]
fn instant_record_badge_is_excluded_from_uia_tree() {
    let bar = capture_bar(&monitor(), Mode::Rectangle, false, false, true, false);
    assert!(
        bar.controls
            .iter()
            .any(|c| c.id == ControlId::InstantRecordBadge),
        "test expects instant-record bar to contain the badge"
    );
    let t = tree(&inputs(Some(&bar), None, true));
    assert!(
        t.find(Key::Control(Group::Bar, ControlId::InstantRecordBadge))
            .is_none(),
        "non-interactive InstantRecordBadge must not be exposed as a UIA button"
    );
}
