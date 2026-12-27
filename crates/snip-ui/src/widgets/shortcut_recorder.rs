//! Recording a shortcut from the keys the user presses (the Shortcuts page), and finding
//! settings that hold the same shortcut. The logic is pure: the page turns key events into
//! [`RecorderEvent`]s and shows the [`RecorderState`].
//!
//! Escape cancels and keeps the old value; Backspace clears it. Modifiers are collected
//! while held; the result is fixed on the first other key pressed. A key with no modifier
//! is refused unless it is PrtScn or F1 to F24, as a shortcut's text is
//! ([`snip_settings::Shortcut`]).

use snip_settings::{Key, Settings, Shortcut};

/// What the recorder is told: a key went down or up (a Windows virtual-key code, `VK_*`),
/// or Escape or Backspace was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderEvent {
    /// A key went down.
    KeyDown(u16),
    /// A key went up.
    KeyUp(u16),
    /// Escape: cancel, keep the old value.
    Escape,
    /// Backspace: clear the value.
    Backspace,
}

impl RecorderEvent {
    /// Escape: the recording is cancelled, the value left as it is.
    pub fn cancels(self) -> bool {
        matches!(
            self,
            RecorderEvent::Escape | RecorderEvent::KeyDown(VK_ESCAPE)
        )
    }
}

/// Where a recording stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderState {
    /// Not recording; the value shown (`None`: no shortcut).
    Idle(Option<Shortcut>),
    /// Waiting for a key; `preview` names the modifiers held, such as `Win+Shift+`, or is
    /// empty.
    Listening {
        /// The modifiers held so far.
        preview: String,
    },
    /// A shortcut was pressed; it stays fixed whatever comes next.
    Done(Shortcut),
    /// The key pressed can't make a shortcut; the next key tries again.
    Rejected(&'static str),
}

/// A letter or digit pressed with no modifier.
pub const NEEDS_MODIFIER: &str = "Add Ctrl, Alt, Shift or Win";
/// A key a shortcut can't use (Space, an arrow, Tab...).
pub const UNSUPPORTED_KEY: &str = "Use a letter, a digit, F1 to F24 or PrtScn";

const VK_BACK: u16 = 0x08;
const VK_ESCAPE: u16 = 0x1B;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_F1: u16 = 0x70;
const VK_F24: u16 = 0x87;

/// A modifier, as the shortcut's text names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modifier {
    Win,
    Ctrl,
    Alt,
    Shift,
}

/// The modifier keys by virtual-key code: the generic and the left and right codes.
const MODIFIER_KEYS: [(u16, Modifier); 11] = [
    (0x10, Modifier::Shift), // VK_SHIFT
    (0x11, Modifier::Ctrl),  // VK_CONTROL
    (0x12, Modifier::Alt),   // VK_MENU
    (0x5B, Modifier::Win),   // VK_LWIN
    (0x5C, Modifier::Win),   // VK_RWIN
    (0xA0, Modifier::Shift), // VK_LSHIFT
    (0xA1, Modifier::Shift), // VK_RSHIFT
    (0xA2, Modifier::Ctrl),  // VK_LCONTROL
    (0xA3, Modifier::Ctrl),  // VK_RCONTROL
    (0xA4, Modifier::Alt),   // VK_LMENU
    (0xA5, Modifier::Alt),   // VK_RMENU
];

/// Records one shortcut.
#[derive(Debug, Clone)]
pub struct Recorder {
    /// The value before recording, which Escape gives back.
    old: Option<Shortcut>,
    /// The modifier keys held, one bit per entry of [`MODIFIER_KEYS`].
    held: u16,
    /// Escape or Backspace ended the recording.
    over: bool,
    state: RecorderState,
}

impl Recorder {
    /// A recorder showing `current`, waiting for keys.
    pub fn new(current: Option<Shortcut>) -> Recorder {
        Recorder {
            old: current,
            held: 0,
            over: false,
            state: RecorderState::Idle(current),
        }
    }

    /// The state now.
    pub fn state(&self) -> &RecorderState {
        &self.state
    }

    /// Takes `e` and returns the new state. Once a shortcut is [`RecorderState::Done`],
    /// or the recording was cancelled or cleared ([`RecorderState::Idle`] after a key),
    /// nothing changes it any more.
    pub fn on_event(&mut self, e: RecorderEvent) -> &RecorderState {
        if self.finished() {
            return &self.state;
        }
        match e {
            RecorderEvent::Escape | RecorderEvent::KeyDown(VK_ESCAPE) => {
                self.state = RecorderState::Idle(self.old);
                self.over = true;
            }
            RecorderEvent::Backspace | RecorderEvent::KeyDown(VK_BACK) => {
                self.state = RecorderState::Idle(None);
                self.over = true;
            }
            RecorderEvent::KeyDown(vk) => match modifier_bit(vk) {
                Some(bit) => {
                    self.held |= bit;
                    self.listen();
                }
                None => self.key(vk),
            },
            RecorderEvent::KeyUp(vk) => {
                if let Some(bit) = modifier_bit(vk) {
                    self.held &= !bit;
                    // A refusal stays shown until the next key goes down.
                    if !matches!(self.state, RecorderState::Rejected(_)) {
                        self.listen();
                    }
                }
            }
        }
        &self.state
    }

    /// True once the result can't change any more.
    fn finished(&self) -> bool {
        self.over || matches!(self.state, RecorderState::Done(_))
    }

    fn held(&self, m: Modifier) -> bool {
        MODIFIER_KEYS
            .iter()
            .enumerate()
            .any(|(i, (_, k))| *k == m && self.held & (1 << i) != 0)
    }

    fn listen(&mut self) {
        let mut preview = String::new();
        for (m, name) in [
            (Modifier::Win, "Win"),
            (Modifier::Ctrl, "Ctrl"),
            (Modifier::Alt, "Alt"),
            (Modifier::Shift, "Shift"),
        ] {
            if self.held(m) {
                preview.push_str(name);
                preview.push('+');
            }
        }
        self.state = RecorderState::Listening { preview };
    }

    /// A key that is not a modifier went down.
    fn key(&mut self, vk: u16) {
        let Some(key) = key_of(vk) else {
            self.state = RecorderState::Rejected(UNSUPPORTED_KEY);
            return;
        };
        let shortcut = Shortcut {
            ctrl: self.held(Modifier::Ctrl),
            alt: self.held(Modifier::Alt),
            shift: self.held(Modifier::Shift),
            win: self.held(Modifier::Win),
            key,
        };
        // The text form decides what may stand alone, so a result always reads back.
        self.state = match shortcut.to_string().parse::<Shortcut>() {
            Ok(s) => RecorderState::Done(s),
            Err(_) => RecorderState::Rejected(NEEDS_MODIFIER),
        };
    }
}

fn modifier_bit(vk: u16) -> Option<u16> {
    MODIFIER_KEYS
        .iter()
        .position(|(k, _)| *k == vk)
        .map(|i| 1 << i)
}

/// The shortcut key of a virtual-key code: A to Z, 0 to 9, F1 to F24, PrtScn.
fn key_of(vk: u16) -> Option<Key> {
    let byte = u8::try_from(vk).ok()?;
    match vk {
        0x41..=0x5A => Some(Key::Letter(char::from(byte))),
        0x30..=0x39 => Some(Key::Digit(byte - 0x30)),
        VK_F1..=VK_F24 => Some(Key::F(byte - 0x6F)),
        VK_SNAPSHOT => Some(Key::PrintScreen),
        _ => None,
    }
}

/// The Print screen key alone, as the PrtScn take-over binds it.
const PLAIN_PRINT_SCREEN: Shortcut = Shortcut {
    ctrl: false,
    alt: false,
    shift: false,
    win: false,
    key: Key::PrintScreen,
};

/// Pairs of settings (by key name, such as `screenshot` and `extra_record`) that hold the
/// same shortcut, in the order the settings file lists them (plain PrtScn as
/// `PrtScn`). Only keys in use can clash: a
/// key whose take-over switch is off is Windows', and so is the Text extractor's while text
/// recognition is off, and the recording keys are while recording is off.
pub fn conflicts(s: &Settings) -> Vec<(String, String)> {
    let k = &s.shortcuts;
    let recording = s.recording_offered();
    let live = |on: bool, key: Shortcut| on.then_some(key);
    let shortcuts = [
        ("screenshot", live(k.take_screenshot_key, k.screenshot)),
        // Plain PrtScn while Facet takes it over; the hook takes the first match, so a
        // shortcut set to it would leave one of the two dead.
        ("PrtScn", live(k.take_print_screen, PLAIN_PRINT_SCREEN)),
        // Hidden while recording is off, and left alone by Core meanwhile.
        ("record", live(recording && k.take_record_key, k.record)),
        (
            "text_extractor",
            live(k.take_text_key && s.text.enabled, k.text_extractor),
        ),
        ("color_picker", live(k.take_picker_key, k.color_picker)),
        (
            "pin_clipboard",
            k.pin_clipboard
                .filter(|_| k.take_pin_clipboard_key && s.screenshots.pins),
        ),
        ("extra_screenshot", k.extra_screenshot),
        ("extra_record", k.extra_record.filter(|_| recording)),
    ];
    // Each live key is compared with the remaining ones, in settings-file order.
    let mut held = shortcuts
        .iter()
        .filter_map(|&(name, shortcut)| shortcut.map(|sc| (name, sc)));
    let mut pairs = Vec::new();
    while let Some((a, sa)) = held.next() {
        for (b, sb) in held.clone() {
            if sa == sb {
                pairs.push((a.to_owned(), b.to_owned()));
            }
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const LWIN: u16 = 0x5B;
    const SHIFT: u16 = 0x10;
    const F9: u16 = 0x78;

    fn vk(c: char) -> u16 {
        c as u16
    }

    fn shortcut(text: &str) -> Shortcut {
        text.parse().unwrap()
    }

    fn feed(r: &mut Recorder, events: &[RecorderEvent]) -> RecorderState {
        for e in events {
            r.on_event(*e);
        }
        r.state().clone()
    }

    #[test]
    fn records_win_shift_s() {
        let mut r = Recorder::new(None);
        let state = feed(
            &mut r,
            &[
                RecorderEvent::KeyDown(LWIN),
                RecorderEvent::KeyDown(SHIFT),
                RecorderEvent::KeyDown(vk('S')),
            ],
        );
        let RecorderState::Done(s) = state else {
            panic!("not done: {state:?}");
        };
        assert_eq!(s.to_string(), "Win+Shift+S");
    }

    #[test]
    fn function_key_alone_is_accepted() {
        let mut r = Recorder::new(None);
        assert_eq!(
            r.on_event(RecorderEvent::KeyDown(F9)),
            &RecorderState::Done(shortcut("F9"))
        );
    }

    #[test]
    fn escape_keeps_old_and_backspace_clears() {
        let old = shortcut("Ctrl+Alt+F10");
        let mut r = Recorder::new(Some(old));
        r.on_event(RecorderEvent::KeyDown(SHIFT));
        assert_eq!(
            r.on_event(RecorderEvent::Escape),
            &RecorderState::Idle(Some(old))
        );
        // Over: a later key changes nothing.
        assert_eq!(
            r.on_event(RecorderEvent::KeyDown(F9)),
            &RecorderState::Idle(Some(old))
        );

        let mut r = Recorder::new(Some(old));
        assert_eq!(
            r.on_event(RecorderEvent::Backspace),
            &RecorderState::Idle(None)
        );
    }

    /// While recording is off its keys are hidden and Core leaves them alone, so no line
    /// may name them: an extra screenshot key on Win+Shift+R clashes with nothing.
    #[test]
    fn hidden_recording_keys_clash_with_nothing() {
        let mut s = Settings::default();
        s.shortcuts.extra_screenshot = Some(s.shortcuts.record);
        s.shortcuts.extra_record = Some(s.shortcuts.screenshot);
        assert_eq!(conflicts(&s).len(), 2, "{:?}", conflicts(&s));
        s.recording.enabled = false;
        assert!(conflicts(&s).is_empty(), "{:?}", conflicts(&s));
    }

    #[test]
    fn keys_left_to_windows_do_not_clash() {
        let mut s = Settings::default();
        assert!(conflicts(&s).is_empty());
        s.shortcuts.extra_screenshot = Some(s.shortcuts.text_extractor);
        let conflict = [("text_extractor".to_owned(), "extra_screenshot".to_owned())];
        assert_eq!(conflicts(&s), conflict);

        s.shortcuts.extra_screenshot = Some(s.shortcuts.screenshot);
        s.shortcuts.take_screenshot_key = false;
        assert!(conflicts(&s).is_empty());

        s.shortcuts.extra_screenshot = Some(s.shortcuts.text_extractor);
        assert_eq!(conflicts(&s), conflict);
        s.text.enabled = false;
        assert!(conflicts(&s).is_empty());
        s.text.enabled = true;
        s.shortcuts.take_text_key = false;
        assert!(conflicts(&s).is_empty());
    }

    #[test]
    fn three_matching_keys_list_each_pair_once_in_file_order() {
        let mut s = Settings::default();
        s.shortcuts.screenshot = PLAIN_PRINT_SCREEN;
        s.shortcuts.take_print_screen = true;
        s.shortcuts.extra_screenshot = Some(PLAIN_PRINT_SCREEN);
        assert_eq!(
            conflicts(&s),
            [
                ("screenshot".to_owned(), "PrtScn".to_owned()),
                ("screenshot".to_owned(), "extra_screenshot".to_owned()),
                ("PrtScn".to_owned(), "extra_screenshot".to_owned()),
            ]
        );
    }

    #[test]
    fn plain_print_screen_clashes_while_facet_takes_it() {
        let mut s = Settings::default();
        s.shortcuts.take_print_screen = true;
        s.shortcuts.extra_screenshot = Some(PLAIN_PRINT_SCREEN);
        assert_eq!(
            conflicts(&s),
            [("PrtScn".to_owned(), "extra_screenshot".to_owned())]
        );
        s.shortcuts.take_print_screen = false;
        assert!(conflicts(&s).is_empty());
    }

    #[test]
    fn a_rejection_waits_for_the_next_key() {
        let mut r = Recorder::new(None);
        assert_eq!(
            r.on_event(RecorderEvent::KeyDown(vk('S'))),
            &RecorderState::Rejected("Add Ctrl, Alt, Shift or Win")
        );
        r.on_event(RecorderEvent::KeyDown(0xA2)); // left Ctrl
        assert_eq!(
            r.state(),
            &RecorderState::Listening {
                preview: "Ctrl+".into()
            }
        );
        assert_eq!(
            r.on_event(RecorderEvent::KeyDown(vk('4'))),
            &RecorderState::Done(shortcut("Ctrl+4"))
        );
    }

    fn event() -> impl Strategy<Value = RecorderEvent> {
        // Mostly the keys that matter, sometimes any code at all.
        let interesting = prop::sample::select(vec![
            0x10u16, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x41, 0x5A, 0x30,
            0x39, 0x70, 0x87, 0x2C, 0x20, 0x08, 0x1B,
        ]);
        let code = prop_oneof![3 => interesting, 1 => any::<u16>()];
        prop_oneof![
            4 => code.clone().prop_map(RecorderEvent::KeyDown),
            3 => code.prop_map(RecorderEvent::KeyUp),
            1 => Just(RecorderEvent::Escape),
            1 => Just(RecorderEvent::Backspace),
        ]
    }

    proptest! {
        #[test]
        fn any_events_never_panic_and_done_reads_back(
            events in prop::collection::vec(event(), 0..40)
        ) {
            let mut r = Recorder::new(None);
            for e in events {
                if let RecorderState::Done(s) = r.on_event(e) {
                    let text = s.to_string();
                    prop_assert_eq!(text.parse::<Shortcut>().ok(), Some(*s));
                }
            }
        }
    }
}
