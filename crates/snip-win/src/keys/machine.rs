//! Pure decision logic for the low-level keyboard hook: which key events to pass, which to
//! swallow, and when a binding fires. No Windows calls.

use snip_settings::Shortcut;

/// What a key binding starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// Take a screenshot: the overlay opens to pick what.
    Screenshot,
    /// Take a screenshot of the whole virtual screen at once, with no overlay, as Windows'
    /// own PrtScn does.
    FullScreenNow,
    /// Take a screenshot of the active window at once, with no overlay (Alt+PrtScn).
    WindowNow,
    /// Start a screen recording.
    Record,
    /// The Text extractor: the overlay opens for a rectangle whose text is
    /// recognised.
    TextExtractor,
    /// The colour picker: the overlay opens straight in it.
    ColorPicker,
    /// Pin from clipboard: the picture on the clipboard is pinned to the screen.
    PinClipboard,
}

/// One key event as the hook sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    /// The virtual-key code; left and right modifier keys have their own codes.
    pub vk: u16,
    /// True for a key-down (also an auto-repeat), false for a key-up.
    pub down: bool,
    /// True for keys this program injected itself, such as the dummy key.
    pub injected_by_us: bool,
}

/// A key press for an overlay that does not have the keyboard focus (opened over a
/// full-screen program, see [`KeyMachine::set_routing`]), with the modifiers held at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayKey {
    /// The virtual-key code.
    pub vk: u16,
    /// Ctrl was held, either side.
    pub ctrl: bool,
    /// Another key already used this hold of Ctrl, even if it went to the foreground app.
    pub ctrl_used: bool,
    /// Shift was held, either side.
    pub shift: bool,
    /// Alt was held, either side.
    pub alt: bool,
}

/// What the hook does with one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Hand the event on to Windows.
    Pass,
    /// Drop the event.
    Swallow,
    /// Drop the event and start the trigger.
    SwallowAndTrigger(Trigger),
    /// Send the dummy key [`DUMMY_VK`] first, then hand the event on. Used for the Win key-up
    /// after a Win binding fired, so the Start menu does not open.
    PassAfterDummy,
    /// Drop the event and hand the press to the overlay (routing is on).
    SwallowAndForward(OverlayKey),
    /// Hand the event on: it is Windows' own Alt+PrtScn (Alt alone, either side), which
    /// copies the active window. The hook reports it, so Core can show its toast once the
    /// copy reaches the clipboard. Only a fresh press: auto-repeats just pass.
    PassWindowCopy,
}

/// An unassigned virtual-key code. Pressing it between Win down and Win up keeps the Start
/// menu closed, and no program reacts to it.
pub const DUMMY_VK: u16 = 0xE8;

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;
const VK_SNAPSHOT: u16 = 0x2C;

/// The modifier keys with their own codes, and the bit each sets in `KeyMachine::held`.
const SIDED: [(u16, u8); 8] = [
    (VK_LWIN, WIN_L),
    (VK_RWIN, WIN_R),
    (VK_LCONTROL, CTRL_L),
    (VK_RCONTROL, CTRL_R),
    (VK_LMENU, ALT_L),
    (VK_RMENU, ALT_R),
    (VK_LSHIFT, SHIFT_L),
    (VK_RSHIFT, SHIFT_R),
];
const WIN_L: u8 = 1;
const WIN_R: u8 = 1 << 1;
const CTRL_L: u8 = 1 << 2;
const CTRL_R: u8 = 1 << 3;
const ALT_L: u8 = 1 << 4;
const ALT_R: u8 = 1 << 5;
const SHIFT_L: u8 = 1 << 6;
const SHIFT_R: u8 = 1 << 7;
const WIN: u8 = WIN_L | WIN_R;
const CTRL: u8 = CTRL_L | CTRL_R;
const ALT: u8 = ALT_L | ALT_R;
const SHIFT: u8 = SHIFT_L | SHIFT_R;

/// The bit of a modifier key, or `None` for other keys. The side-less codes, which injected
/// input may use, count as the left key.
fn modifier_bit(vk: u16) -> Option<u8> {
    match vk {
        VK_SHIFT => Some(SHIFT_L),
        VK_CONTROL => Some(CTRL_L),
        VK_MENU => Some(ALT_L),
        _ => SIDED
            .iter()
            .find(|(code, _)| *code == vk)
            .map(|(_, bit)| *bit),
    }
}

/// Whether the overlay acts on `vk` pressed with the modifiers `held` (see `on_key` in
/// snip-core's overlay): Esc, Enter, Space, Tab and Shift+Tab, the arrows without Ctrl or
/// Alt (the mode menu, the pointer's nudge in Rectangle and Freeform modes, keyboard
/// selection) and Alt+Down, Ctrl+C, Ctrl+S, Ctrl+T (pins on), Ctrl+E and Quick markup's Ctrl+Z, Ctrl+Y,
/// Ctrl+U (Blur), Ctrl+W (Select) and Delete. With `selecting` (the overlay's keyboard
/// selection runs) Ctrl+arrows too, its 10 px steps. Never with Win held (Windows' own
/// shortcuts), and not Tab with Alt held (Alt+Tab stays Windows').
fn is_overlay_key(vk: u16, held: u8, selecting: bool, pins: bool) -> bool {
    let (win, ctrl, alt) = (held & WIN != 0, held & CTRL != 0, held & ALT != 0);
    if win {
        return false;
    }
    match vk {
        VK_ESCAPE | VK_RETURN | VK_SPACE | VK_DELETE => true,
        // The nudge and the mode menu take plain and Shift arrows, the menu Alt+Down too,
        // keyboard selection Ctrl+arrows as well; otherwise Ctrl+arrows and Alt with another
        // arrow stay the program's.
        VK_LEFT | VK_UP | VK_RIGHT => (!ctrl || selecting) && !alt,
        VK_DOWN => !ctrl || (selecting && !alt),
        VK_TAB => !alt,
        _ if vk == u16::from(b'T') => pins && ctrl && !alt && held & SHIFT == 0,
        _ if ctrl && !alt => b"CSEZYUW".iter().any(|c| u16::from(*c) == vk),
        _ => false,
    }
}

/// True for Win, Ctrl, Alt and Shift, either side.
pub(crate) fn is_modifier(vk: u16) -> bool {
    modifier_bit(vk).is_some()
}

#[derive(Debug, Clone)]
struct Swallowed {
    vk: u16,
    modifiers: u8,
    last_down: u32,
}

/// Decides each key event for the hook.
///
/// A binding fires on the key-down of its key while exactly its modifiers are held. That
/// key-down and the matching key-up are swallowed, and so are auto-repeat key-downs in
/// between, without a second trigger. After a Win binding fired, the next Win key-up gets
/// [`Decision::PassAfterDummy`]. While routing is on ([`KeyMachine::set_routing`]), a press
/// of a key the overlay uses is swallowed and forwarded, its repeats too except C/S/T, Enter and Space, and its key-up
/// swallowed. A fresh Alt+PrtScn that no binding takes passes as
/// [`Decision::PassWindowCopy`]. Events we injected ourselves always pass, and so does
/// everything else.
#[derive(Debug, Clone)]
pub struct KeyMachine {
    bindings: Vec<(Shortcut, Trigger)>,
    /// Modifier keys held, one bit each.
    held: u8,
    /// Keys whose key-down was swallowed and whose key-up has not come yet.
    swallowing: Vec<Swallowed>,
    time: u32,
    /// Modifier releases we have yet to see followed by a fresh hold.
    released: u8,
    /// A Win binding fired and Win has not been released since.
    win_fired: bool,
    /// An Alt binding fired and Alt has not been released since.
    alt_fired: bool,
    /// The overlay is open without the focus: its keys come from the hook.
    routing: bool,
    /// A recording counts down: only Esc comes from the hook (it discards), every other
    /// key goes on to the program in front.
    escape_only: bool,
    /// The overlay's keyboard selection runs: while routing, Ctrl+arrows are its too.
    keyboard_selection: bool,
    /// Pin to screen is on: while routing, plain Ctrl+T is the overlay's too.
    pins: bool,
    /// Another key, wherever it went, was pressed during this hold of Ctrl
    /// ([`OverlayKey::ctrl_used`]). Cleared as Ctrl goes up.
    ctrl_used: bool,
    /// Other keys whose key-down was handed on and whose key-up has not come yet: their
    /// auto-repeats are handed on too, also once routing starts.
    passed: Vec<u16>,
    /// The capture prefix as last reported by [`KeyMachine::take_prefix_change`].
    prefix: bool,
}

impl KeyMachine {
    /// A machine for these bindings, with no key held.
    pub fn new(bindings: Vec<(Shortcut, Trigger)>) -> Self {
        KeyMachine {
            bindings,
            held: 0,
            swallowing: Vec::new(),
            time: 0,
            released: 0,
            win_fired: false,
            alt_fired: false,
            routing: false,
            escape_only: false,
            keyboard_selection: false,
            pins: false,
            ctrl_used: false,
            passed: Vec::new(),
            prefix: false,
        }
    }

    /// Whether the modifiers of a capture binding with Win (Win+Shift for Win+Shift+S) are
    /// held exactly, with no other key down and no Win binding fired since Win went down:
    /// the binding's own key is likely next. Record and Pin from clipboard bindings do not
    /// count: they capture nothing a warm-up could serve.
    fn prefix_now(&self) -> bool {
        self.held & WIN != 0
            && !self.win_fired
            && self.swallowing.is_empty()
            && self.passed.is_empty()
            && self.bindings.iter().any(|(s, t)| {
                s.win
                    && !matches!(t, Trigger::Record | Trigger::PinClipboard)
                    && self.modifiers_match(s)
            })
    }

    /// `Some(true)` when the capture prefix ([`KeyMachine::prefix_now`]) has started since
    /// the last call, `Some(false)` when it has ended without its binding firing, `None`
    /// otherwise. A binding that fires ends the prefix silently: the trigger itself tells
    /// the capture that the prefix was used, so nothing drops what was made ahead before
    /// the trigger takes it. Call it after each event.
    pub fn take_prefix_change(&mut self) -> Option<bool> {
        let now = self.prefix_now();
        (now != self.prefix).then(|| {
            self.prefix = now;
            now
        })
    }

    /// Turns the forwarding of the overlay's keys on or off. A key already swallowed keeps
    /// its key-up swallowed after routing ends, so the program behind never sees half a
    /// press.
    pub fn set_routing(&mut self, on: bool) {
        self.routing = on;
    }

    /// Takes only Esc (without Win) while on: a recording's countdown, which Esc discards.
    /// As with [`KeyMachine::set_routing`], a swallowed press keeps its key-up swallowed.
    pub fn set_escape_only(&mut self, on: bool) {
        self.escape_only = on;
    }

    /// The overlay's keyboard selection runs (`on`) or not: while it runs, routing takes
    /// Ctrl+arrows too (its 10 px steps), which otherwise stay the program's. As with
    /// [`KeyMachine::set_routing`], a swallowed press keeps its key-up swallowed.
    pub fn set_keyboard_selection(&mut self, on: bool) {
        self.keyboard_selection = on;
    }

    /// Whether plain Ctrl+T belongs to the overlay while routing.
    pub fn set_pins(&mut self, on: bool) {
        self.pins = on;
    }

    /// The press of `vk` for the overlay, when routing is on and the overlay uses it (or
    /// Esc, while only Esc is taken).
    fn for_overlay(&self, vk: u16, ctrl_used: bool) -> Option<OverlayKey> {
        let escape = self.escape_only && vk == VK_ESCAPE && self.held & WIN == 0;
        ((self.routing && is_overlay_key(vk, self.held, self.keyboard_selection, self.pins))
            || escape)
            .then_some(OverlayKey {
                vk,
                ctrl: self.held & CTRL != 0,
                ctrl_used,
                shift: self.held & SHIFT != 0,
                alt: self.held & ALT != 0,
            })
    }

    /// Decides one event and updates the state.
    pub fn on_event(&mut self, ev: KeyEvent) -> Decision {
        self.on_event_with(ev, || true)
    }

    /// [`KeyMachine::on_event`], asking `can_take_window` only when a fresh press matches
    /// [`Trigger::WindowNow`] (and routing is off). When `can_take_window` returns false
    /// (for example the desktop is in front or no usable window exists), the event is not
    /// swallowed and falls through to Windows as [`Decision::PassWindowCopy`] (for
    /// Alt+PrtScn) or [`Decision::Pass`].
    pub fn on_event_with(
        &mut self,
        ev: KeyEvent,
        can_take_window: impl FnOnce() -> bool,
    ) -> Decision {
        if ev.injected_by_us {
            return Decision::Pass;
        }
        if let Some(bit) = modifier_bit(ev.vk) {
            if ev.down {
                // Shift can still complete Ctrl+Shift+C on a painted zone.
                if bit & (CTRL | SHIFT) == 0 && self.held & CTRL != 0 {
                    self.ctrl_used = true;
                }
                self.held |= bit;
                return Decision::Pass;
            }
            self.held &= !bit;
            self.released |= bit;
            if self.held & CTRL == 0 {
                self.ctrl_used = false;
            } else if bit & SHIFT != 0 {
                self.ctrl_used = true;
            }
            if bit & WIN != 0 && self.win_fired {
                self.win_fired = false;
                return Decision::PassAfterDummy;
            }
            if bit & ALT != 0 && self.alt_fired {
                self.alt_fired = false;
                return Decision::PassAfterDummy;
            }
            return Decision::Pass;
        }
        if !ev.down {
            self.passed.retain(|vk| *vk != ev.vk);
            return match self.swallowing.iter().position(|key| key.vk == ev.vk) {
                Some(i) => {
                    self.swallowing.swap_remove(i);
                    Decision::Swallow
                }
                None => Decision::Pass,
            };
        }
        let ctrl_used = std::mem::replace(&mut self.ctrl_used, self.held & CTRL != 0);
        if let Some(key) = self.swallowing.iter_mut().find(|key| key.vk == ev.vk) {
            key.last_down = self.time;
            // One press of Enter or Space is one action, as in the overlay's own window.
            if b"CST".iter().any(|&letter| ev.vk == u16::from(letter))
                || ev.vk == VK_RETURN
                || ev.vk == VK_SPACE
            {
                return Decision::Swallow;
            }
            // An auto-repeat: the overlay gets it too (holding Tab or Down moves on).
            return match self.for_overlay(ev.vk, ctrl_used) {
                Some(key) => Decision::SwallowAndForward(key),
                None => Decision::Swallow,
            };
        }
        if self.passed.contains(&ev.vk) {
            // An auto-repeat of a press the program behind already has: it stays the
            // program's, whatever the modifiers now.
            return Decision::Pass;
        }
        let matched = self
            .bindings
            .iter()
            .find(|(s, _)| self.matches(s, ev.vk))
            .copied();
        let Some((shortcut, trigger)) = matched else {
            return match self.for_overlay(ev.vk, ctrl_used) {
                Some(key) => {
                    self.swallow(ev.vk);
                    Decision::SwallowAndForward(key)
                }
                None => {
                    self.passed.push(ev.vk);
                    if ev.vk == VK_SNAPSHOT && self.held & ALT != 0 && self.held & !ALT == 0 {
                        Decision::PassWindowCopy
                    } else {
                        Decision::Pass
                    }
                }
            };
        };
        if trigger == Trigger::WindowNow && !self.routing && !can_take_window() {
            self.passed.push(ev.vk);
            return if ev.vk == VK_SNAPSHOT && self.held & ALT != 0 && self.held & !ALT == 0 {
                Decision::PassWindowCopy
            } else {
                Decision::Pass
            };
        }
        self.swallow(ev.vk);
        if shortcut.win {
            self.win_fired = true;
        }
        if shortcut.alt {
            self.alt_fired = true;
        }
        // Used, not released: see `take_prefix_change`.
        self.prefix = false;
        if trigger == Trigger::WindowNow && self.routing {
            return Decision::Swallow;
        }
        Decision::SwallowAndTrigger(trigger)
    }

    fn swallow(&mut self, vk: u16) {
        self.swallowing.push(Swallowed {
            vk,
            modifiers: self.held,
            last_down: self.time,
        });
    }

    /// Before each non-modifier down, reconcile the hook's millisecond timestamp
    /// and Windows' key state with the presses whose releases we are waiting for.
    pub fn sync_modifiers(&mut self, time: u32, is_down: impl Fn(u16) -> bool) {
        self.time = time;
        self.passed.retain(|vk| is_down(*vk));
        let before = self.held;
        self.held = SIDED
            .iter()
            .filter(|(vk, _)| is_down(*vk))
            .fold(0, |acc, (_, bit)| acc | bit);
        if self.held & WIN == 0 {
            self.win_fired = false;
        }
        if self.held & ALT == 0 {
            self.alt_fired = false;
        }
        // Windows never saw a swallowed down, and the hook has no repeat bit. Allow the
        // one-second initial repeat delay plus slack. A missed modifier release or a fresh
        // hold ends the original chord. An Alt+PrtScn lasts as long as its Alt.
        let ended = (before & !self.held) | (self.released & self.held);
        self.released &= !self.held;
        self.swallowing.retain(|key| {
            (key.vk == VK_SNAPSHOT && self.alt_fired)
                || (key.modifiers & ended == 0 && time.wrapping_sub(key.last_down) <= 1_500)
                || is_down(key.vk)
        });
        if self.held & CTRL == 0 {
            self.ctrl_used = false;
        }
    }

    pub(super) fn matches(&self, s: &Shortcut, vk: u16) -> bool {
        s.key.vk() == Some(vk) && self.modifiers_match(s)
    }

    /// Exactly the modifiers of `s` are held, either side.
    fn modifiers_match(&self, s: &Shortcut) -> bool {
        let held = |mask: u8| self.held & mask != 0;
        s.win == held(WIN) && s.ctrl == held(CTRL) && s.alt == held(ALT) && s.shift == held(SHIFT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const S: u16 = b'S' as u16;

    fn machine() -> KeyMachine {
        KeyMachine::new(vec![
            ("Win+Shift+S".parse().unwrap(), Trigger::Screenshot),
            ("Win+Shift+R".parse().unwrap(), Trigger::Record),
        ])
    }

    fn down(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            down: true,
            injected_by_us: false,
        }
    }

    fn up(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            down: false,
            injected_by_us: false,
        }
    }

    fn run(m: &mut KeyMachine, events: &[KeyEvent]) -> Vec<Decision> {
        events.iter().map(|e| m.on_event(*e)).collect()
    }

    use Decision::*;

    #[test]
    fn win_shift_s_triggers_once_and_is_swallowed() {
        for (win, shift) in [(VK_LWIN, VK_LSHIFT), (VK_RWIN, VK_RSHIFT)] {
            let mut m = machine();
            assert_eq!(
                run(&mut m, &[down(win), down(shift), down(S)]),
                [Pass, Pass, SwallowAndTrigger(Trigger::Screenshot)]
            );
            assert_eq!(run(&mut m, &[down(S), up(S)]), [Swallow, Swallow]);
            // Suppress the Start menu only on the release that ends this chord.
            assert_eq!(
                run(&mut m, &[up(shift), up(win), down(win), up(win)]),
                [Pass, PassAfterDummy, Pass, Pass]
            );
        }
    }

    #[test]
    fn win_shift_t_starts_the_text_extractor_with_the_screenshot_key_bound_too() {
        let mut m = KeyMachine::new(vec![
            ("Win+Shift+S".parse().unwrap(), Trigger::Screenshot),
            ("Win+Shift+T".parse().unwrap(), Trigger::TextExtractor),
        ]);
        let t = b'T' as u16;
        assert_eq!(
            run(
                &mut m,
                &[
                    down(VK_LWIN),
                    down(VK_LSHIFT),
                    down(t),
                    up(t),
                    up(VK_LSHIFT),
                    up(VK_LWIN)
                ]
            ),
            [
                Pass,
                Pass,
                SwallowAndTrigger(Trigger::TextExtractor),
                Swallow,
                Pass,
                PassAfterDummy
            ]
        );
    }

    #[test]
    fn win_s_alone_passes() {
        let mut m = machine();
        assert_eq!(run(&mut m, &[down(VK_LWIN), down(S)]), [Pass, Pass]);
    }

    #[test]
    fn extra_modifier_does_not_match() {
        let mut m = machine();
        assert_eq!(
            run(
                &mut m,
                &[down(VK_LWIN), down(VK_LSHIFT), down(VK_LCONTROL), down(S)]
            ),
            [Pass, Pass, Pass, Pass]
        );
    }

    #[test]
    fn our_own_injected_keys_pass() {
        let mut m = machine();
        run(&mut m, &[down(VK_LWIN), down(VK_LSHIFT)]);
        for vk in [S, DUMMY_VK, VK_LWIN] {
            for is_down in [true, false] {
                let ev = KeyEvent {
                    vk,
                    down: is_down,
                    injected_by_us: true,
                };
                assert_eq!(m.on_event(ev), Pass);
            }
        }
    }

    #[test]
    fn sync_clears_a_modifier_whose_key_up_was_missed() {
        let mut m = machine();
        run(&mut m, &[down(VK_LWIN), down(VK_LSHIFT)]);
        // Win's key-up happened on the lock screen; only Shift is still down.
        m.sync_modifiers(0, |vk| vk == VK_LSHIFT);
        assert_eq!(m.on_event(down(S)), Pass);
    }

    #[test]
    fn sync_prunes_stale_swallowed_keys_and_win_fired_after_missed_key_ups() {
        let mut m = machine();
        assert_eq!(
            run(&mut m, &[down(VK_LWIN), down(VK_LSHIFT), down(S)]),
            [Pass, Pass, SwallowAndTrigger(Trigger::Screenshot)]
        );
        // S is still physically down: sync keeps it swallowed so auto-repeat does not leak.
        m.sync_modifiers(0, |vk| matches!(vk, VK_LWIN | VK_LSHIFT | S));
        assert_eq!(m.on_event(down(S)), Swallow);

        // Key-ups for S, Shift and Win were missed over an elevated / anti-cheat transition.
        m.sync_modifiers(0, |_| false);
        // Plain S now passes to the game instead of staying permanently swallowed.
        assert_eq!(m.on_event(down(S)), Pass);
        assert_eq!(m.on_event(up(S)), Pass);
        // win_fired was cleared too, so a plain Win tap does not inject a dummy key.
        assert_eq!(run(&mut m, &[down(VK_LWIN), up(VK_LWIN)]), [Pass, Pass]);
    }

    const PRT_SCN: u16 = 0x2C;

    /// The default bindings: Win+Shift+S, Win+Shift+R and plain PrtScn.
    fn with_prt_scn() -> KeyMachine {
        let mut m = machine();
        m.bindings
            .push(("PrtScn".parse().unwrap(), Trigger::Screenshot));
        m
    }

    #[test]
    fn plain_prt_scn_triggers_and_is_swallowed() {
        let mut m = with_prt_scn();
        assert_eq!(
            run(&mut m, &[down(PRT_SCN), down(PRT_SCN), up(PRT_SCN)]),
            [SwallowAndTrigger(Trigger::Screenshot), Swallow, Swallow]
        );
    }

    #[test]
    fn prt_scn_with_any_modifier_passes_untouched() {
        // Win+PrtScn is Windows' own; Ctrl and Shift belong to apps. Alt: see below.
        for modifier in [
            VK_LWIN,
            VK_RWIN,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_CONTROL,
            VK_SHIFT,
        ] {
            let mut m = with_prt_scn();
            assert_eq!(
                run(
                    &mut m,
                    &[
                        down(modifier),
                        down(PRT_SCN),
                        down(PRT_SCN),
                        up(PRT_SCN),
                        up(modifier)
                    ]
                ),
                [Pass, Pass, Pass, Pass, Pass],
                "modifier {modifier:#x}"
            );
            assert_eq!(
                m.on_event(down(PRT_SCN)),
                SwallowAndTrigger(Trigger::Screenshot),
                "plain PrtScn after modifier {modifier:#x}"
            );
        }
    }

    #[test]
    fn alt_prt_scn_passes_and_is_reported_once_per_press() {
        // Windows copies the active window; the hook only says it went by, with or
        // without snip's PrtScn binding.
        for m in [&mut machine(), &mut with_prt_scn()] {
            for alt in [VK_LMENU, VK_RMENU, VK_MENU] {
                assert_eq!(
                    run(
                        m,
                        &[
                            down(alt),
                            down(PRT_SCN),
                            down(PRT_SCN),
                            up(PRT_SCN),
                            up(alt)
                        ]
                    ),
                    [Pass, PassWindowCopy, Pass, Pass, Pass],
                    "alt {alt:#x}"
                );
            }
        }
        // Alt with another modifier (Alt+Shift+PrtScn is High Contrast) is not reported.
        let mut m = with_prt_scn();
        assert_eq!(
            run(&mut m, &[down(VK_LMENU), down(VK_LSHIFT), down(PRT_SCN)]),
            [Pass, Pass, Pass]
        );
    }

    /// Default bindings with Alt+PrtScn taken over by Facet (`take_window_key = true`).
    fn with_alt_prt_scn() -> KeyMachine {
        let mut m = with_prt_scn();
        m.bindings
            .push(("Alt+PrtScn".parse().unwrap(), Trigger::WindowNow));
        m
    }

    #[test]
    fn alt_prt_scn_when_taken_triggers_for_left_right_and_sideless_alt_and_masks_menu() {
        for alt in [VK_LMENU, VK_RMENU, VK_MENU] {
            let mut m = with_alt_prt_scn();
            assert_eq!(
                run(
                    &mut m,
                    &[
                        down(alt),
                        down(PRT_SCN),
                        // Auto-repeat stays swallowed without a second trigger.
                        down(PRT_SCN),
                        up(PRT_SCN),
                        up(alt),
                        // Subsequent plain Alt tap passes without dummy injection.
                        down(alt),
                        up(alt),
                    ]
                ),
                [
                    Pass,
                    SwallowAndTrigger(Trigger::WindowNow),
                    Swallow,
                    Swallow,
                    PassAfterDummy,
                    Pass,
                    Pass,
                ],
                "alt {alt:#x}"
            );
        }
    }

    #[test]
    fn alt_prt_scn_repeat_survives_the_hooks_async_key_check() {
        let mut m = with_alt_prt_scn();
        let trigger = SwallowAndTrigger(Trigger::WindowNow);
        assert_eq!(m.on_event(down(VK_LMENU)), Pass);
        // The hook synchronises before each down. Windows never received
        // the swallowed PrtScn, so its async state shows only Alt.
        for expected in [trigger, Swallow, Swallow] {
            m.sync_modifiers(0, |vk| vk == VK_LMENU);
            assert_eq!(m.on_event(down(PRT_SCN)), expected);
        }
        assert_eq!(m.on_event(up(PRT_SCN)), Swallow);
        m.sync_modifiers(0, |vk| vk == VK_LMENU);
        assert_eq!(m.on_event(down(PRT_SCN)), trigger);

        // If its release was missed, a new Alt hold must still work.
        assert_eq!(m.on_event(up(VK_LMENU)), PassAfterDummy);
        assert_eq!(m.on_event(down(VK_LMENU)), Pass);
        m.sync_modifiers(0, |vk| vk == VK_LMENU);
        assert_eq!(m.on_event(down(PRT_SCN)), trigger);
    }

    #[test]
    fn alt_held_allows_a_second_prt_scn_press_and_only_masks_alt_release_once() {
        let mut m = with_alt_prt_scn();
        assert_eq!(
            run(
                &mut m,
                &[
                    down(VK_LMENU),
                    down(PRT_SCN),
                    up(PRT_SCN),
                    down(PRT_SCN),
                    down(PRT_SCN),
                    up(PRT_SCN),
                    up(VK_LMENU),
                ]
            ),
            [
                Pass,
                SwallowAndTrigger(Trigger::WindowNow),
                Swallow,
                SwallowAndTrigger(Trigger::WindowNow),
                Swallow,
                Swallow,
                PassAfterDummy,
            ]
        );
    }

    #[test]
    fn alt_prt_scn_with_other_modifiers_or_altgr_passes_untouched() {
        // Alt+Shift+PrtScn (High Contrast), Ctrl+Alt+PrtScn, Win+Alt+PrtScn, and AltGr
        // (left Ctrl + right Alt + PrtScn) must all pass untouched.
        for mods in [
            vec![VK_LMENU, VK_LSHIFT],
            vec![VK_RMENU, VK_RSHIFT],
            vec![VK_LMENU, VK_LCONTROL],
            vec![VK_LCONTROL, VK_RMENU], // AltGr
            vec![VK_LMENU, VK_LWIN],
            vec![VK_RMENU, VK_RWIN],
        ] {
            let mut m = with_alt_prt_scn();
            for &mk in &mods {
                assert_eq!(m.on_event(down(mk)), Pass);
            }
            assert_eq!(m.on_event(down(PRT_SCN)), Pass, "mods {mods:?}");
            assert_eq!(m.on_event(down(PRT_SCN)), Pass, "repeat mods {mods:?}");
            assert_eq!(m.on_event(up(PRT_SCN)), Pass, "up mods {mods:?}");
            for &mk in mods.iter().rev() {
                assert_eq!(m.on_event(up(mk)), Pass, "mod up {mods:?}");
            }
        }
    }

    #[test]
    fn alt_prt_scn_falls_back_to_windows_when_no_usable_window_exists() {
        let mut m = with_alt_prt_scn();
        assert_eq!(m.on_event_with(down(VK_LMENU), || false), Pass);
        // Unusable window: not swallowed, reported as PassWindowCopy so Windows copies it
        // and repeats/key-up also pass; releasing Alt needs no dummy key.
        assert_eq!(m.on_event_with(down(PRT_SCN), || false), PassWindowCopy);
        assert_eq!(m.on_event_with(down(PRT_SCN), || false), Pass);
        assert_eq!(m.on_event_with(up(PRT_SCN), || false), Pass);
        assert_eq!(m.on_event_with(up(VK_LMENU), || false), Pass);
    }

    #[test]
    fn alt_prt_scn_does_not_probe_window_for_plain_prt_scn_or_win_shift_s() {
        let mut m = with_alt_prt_scn();
        let mut probed = 0usize;
        assert_eq!(
            m.on_event_with(down(PRT_SCN), || {
                probed += 1;
                true
            }),
            SwallowAndTrigger(Trigger::Screenshot)
        );
        assert_eq!(m.on_event(up(PRT_SCN)), Swallow);
        assert_eq!(m.on_event(down(VK_LWIN)), Pass);
        assert_eq!(m.on_event(down(VK_LSHIFT)), Pass);
        assert_eq!(
            m.on_event_with(down(S), || {
                probed += 1;
                true
            }),
            SwallowAndTrigger(Trigger::Screenshot)
        );
        assert_eq!(probed, 0, "Win+Shift+S and plain PrtScn must not probe");
    }

    #[test]
    fn sync_modifiers_clears_alt_fired_after_missed_alt_up() {
        let mut m = with_alt_prt_scn();
        assert_eq!(
            run(&mut m, &[down(VK_LMENU), down(PRT_SCN), up(PRT_SCN)]),
            [Pass, SwallowAndTrigger(Trigger::WindowNow), Swallow]
        );
        m.sync_modifiers(0, |_| false);
        assert_eq!(run(&mut m, &[down(VK_LMENU), up(VK_LMENU)]), [Pass, Pass]);
    }

    #[test]
    fn alt_prt_scn_while_routing_swallows_without_falling_back_to_windows() {
        let mut m = with_alt_prt_scn();
        m.set_routing(true);
        assert_eq!(m.on_event_with(down(VK_LMENU), || false), Pass);
        // Even if the overlay closes before Core drains its queue, this press belongs
        // to the overlay. It must not enqueue a capture with no target window.
        assert_eq!(
            m.on_event_with(down(PRT_SCN), || panic!("probed the overlay")),
            Swallow
        );
        assert_eq!(m.on_event(up(PRT_SCN)), Swallow);
        assert_eq!(m.on_event(up(VK_LMENU)), PassAfterDummy);
    }

    #[test]
    fn prt_scn_reads_the_modifiers_held_at_its_key_down() {
        // The machine missed Alt's key-down (an elevated window had the focus), but
        // Windows' key state at PrtScn's key-down says Alt is held: it passes.
        let mut m = with_prt_scn();
        m.sync_modifiers(0, |vk| vk == VK_LMENU);
        assert_eq!(m.on_event(down(PRT_SCN)), PassWindowCopy);
        // Alt is let go; the next plain press is ours.
        m.sync_modifiers(0, |_| false);
        assert_eq!(
            m.on_event(down(PRT_SCN)),
            SwallowAndTrigger(Trigger::Screenshot)
        );
    }

    #[test]
    fn a_modifier_pressed_while_prt_scn_is_down_changes_nothing() {
        // The decision is taken at the key-down; its key-up stays swallowed.
        let mut m = with_prt_scn();
        assert_eq!(
            run(
                &mut m,
                &[down(PRT_SCN), down(VK_LMENU), up(PRT_SCN), up(VK_LMENU)]
            ),
            [SwallowAndTrigger(Trigger::Screenshot), Pass, Swallow, Pass]
        );
        // And a held PrtScn auto-repeating after Alt went down triggers nothing more.
        let mut m = with_prt_scn();
        assert_eq!(
            run(&mut m, &[down(PRT_SCN), down(VK_LMENU), down(PRT_SCN)]),
            [SwallowAndTrigger(Trigger::Screenshot), Pass, Swallow]
        );
    }

    const ESC: u16 = 0x1B;
    const TAB: u16 = 0x09;
    const DOWN: u16 = 0x28;
    const C: u16 = b'C' as u16;
    const DELETE: u16 = 0x2E;

    fn key(vk: u16, ctrl: bool, shift: bool, alt: bool) -> OverlayKey {
        OverlayKey {
            vk,
            ctrl,
            ctrl_used: false,
            shift,
            alt,
        }
    }

    fn routed() -> KeyMachine {
        let mut m = with_prt_scn();
        m.set_routing(true);
        m
    }

    #[test]
    fn during_a_countdown_only_esc_is_taken() {
        let mut m = with_prt_scn();
        m.set_escape_only(true);
        let esc = SwallowAndForward(key(ESC, false, false, false));
        assert_eq!(run(&mut m, &[down(ESC), up(ESC)]), [esc, Swallow]);
        assert_eq!(
            run(
                &mut m,
                &[
                    down(TAB),
                    up(TAB),
                    down(VK_LCONTROL),
                    down(C),
                    up(C),
                    up(VK_LCONTROL)
                ]
            ),
            [Pass, Pass, Pass, Pass, Pass, Pass]
        );
        assert_eq!(run(&mut m, &[down(0x0D), up(0x0D)]), [Pass, Pass]);
    }

    #[test]
    fn routing_switches_overlay_keys_from_pass_to_forward_and_swallow() {
        let mut m = with_prt_scn();
        assert_eq!(
            run(&mut m, &[down(ESC), up(ESC), down(TAB), up(TAB)]),
            [Pass, Pass, Pass, Pass]
        );
        m.set_routing(true);
        let esc = SwallowAndForward(key(ESC, false, false, false));
        assert_eq!(
            run(&mut m, &[down(ESC), down(ESC), up(ESC)]),
            [esc, esc, Swallow]
        );
        assert_eq!(
            run(
                &mut m,
                &[down(VK_LCONTROL), down(C), up(C), up(VK_LCONTROL)]
            ),
            [
                Pass,
                SwallowAndForward(key(C, true, false, false)),
                Swallow,
                Pass
            ]
        );
        assert_eq!(
            run(
                &mut m,
                &[down(VK_LSHIFT), down(TAB), up(TAB), up(VK_LSHIFT)]
            ),
            [
                Pass,
                SwallowAndForward(key(TAB, false, true, false)),
                Swallow,
                Pass
            ]
        );
        assert_eq!(
            run(&mut m, &[down(VK_LMENU), down(DOWN), up(DOWN)]),
            [
                Pass,
                SwallowAndForward(key(DOWN, false, false, true)),
                Swallow
            ]
        );
        // The arrows nudge the pointer, Shift+arrow by ten.
        let mut m = routed();
        assert_eq!(
            run(&mut m, &[down(VK_LSHIFT), down(VK_LEFT), up(VK_LEFT)]),
            [
                Pass,
                SwallowAndForward(key(VK_LEFT, false, true, false)),
                Swallow
            ]
        );
    }

    #[test]
    fn image_shortcuts_forward_only_the_first_down_but_arrows_repeat() {
        let mut m = routed();
        let arrow = SwallowAndForward(key(VK_LEFT, false, false, false));
        assert_eq!(
            run(&mut m, &[down(VK_LEFT), down(VK_LEFT), up(VK_LEFT)]),
            [arrow, arrow, Swallow]
        );
        for vk in [C, S, u16::from(b'T')] {
            let mut m = routed();
            m.set_pins(true);
            assert_eq!(
                run(&mut m, &[down(VK_LCONTROL), down(vk), down(vk), up(vk)]),
                [
                    Pass,
                    SwallowAndForward(key(vk, true, false, false)),
                    Swallow,
                    Swallow
                ]
            );
        }
        for vk in [VK_RETURN, VK_SPACE] {
            let mut m = routed();
            assert_eq!(
                run(&mut m, &[down(vk), down(vk), up(vk), down(vk)]),
                [
                    SwallowAndForward(key(vk, false, false, false)),
                    Swallow,
                    Swallow,
                    SwallowAndForward(key(vk, false, false, false))
                ]
            );
        }
    }

    #[test]
    fn png_file_shortcut_reaches_the_overlay_once_in_either_order() {
        for (first, second) in [(VK_LCONTROL, VK_LSHIFT), (VK_RSHIFT, VK_RCONTROL)] {
            let mut m = routed();
            assert_eq!(
                run(
                    &mut m,
                    &[down(first), down(second), down(C), down(C), up(C)]
                ),
                [
                    Pass,
                    Pass,
                    SwallowAndForward(key(C, true, true, false)),
                    Swallow,
                    Swallow
                ]
            );
        }
        let mut m = routed();
        run(&mut m, &[down(VK_LCONTROL), down(VK_LSHIFT), up(VK_LSHIFT)]);
        assert_eq!(
            m.on_event(down(C)),
            SwallowAndForward(OverlayKey {
                ctrl_used: true,
                ..key(C, true, false, false)
            })
        );
    }

    #[test]
    fn a_previous_chord_counts_even_when_it_was_not_routed() {
        let mut m = routed();
        let t = u16::from(b'T');
        assert_eq!(
            run(&mut m, &[down(VK_LCONTROL), down(t), up(t)]),
            [Pass, Pass, Pass]
        );
        m.set_pins(true);
        assert_eq!(
            run(&mut m, &[down(VK_LSHIFT), down(t), up(t), up(VK_LSHIFT)]),
            [Pass, Pass, Pass, Pass]
        );
        assert_eq!(
            m.on_event(down(C)),
            SwallowAndForward(OverlayKey {
                ctrl_used: true,
                ..key(C, true, false, false)
            })
        );
        assert_eq!(
            run(
                &mut m,
                &[up(C), up(VK_LCONTROL), down(VK_RCONTROL), down(t)]
            ),
            [
                Swallow,
                Pass,
                Pass,
                SwallowAndForward(key(t, true, false, false))
            ]
        );
    }

    #[test]
    fn with_routing_quick_markup_s_keys_are_forwarded() {
        // Quick markup's undo, redo, blur tool (Ctrl+U), Select tool (Ctrl+W) and delete,
        // over a full-screen game.
        let mut m = routed();
        for letter in *b"ZYUW" {
            let vk = u16::from(letter);
            assert_eq!(
                run(
                    &mut m,
                    &[down(VK_LCONTROL), down(vk), up(vk), up(VK_LCONTROL)]
                ),
                [
                    Pass,
                    SwallowAndForward(key(vk, true, false, false)),
                    Swallow,
                    Pass
                ],
                "Ctrl+{}",
                char::from(letter)
            );
        }
        assert_eq!(
            run(&mut m, &[down(DELETE), up(DELETE)]),
            [SwallowAndForward(key(DELETE, false, false, false)), Swallow]
        );
        // Without Ctrl, Z and Y stay the program's.
        assert_eq!(run(&mut m, &[down(b'Z' as u16)]), [Pass]);
    }

    #[test]
    fn with_routing_other_keys_and_windows_shortcuts_pass() {
        // Letters without Ctrl, and Ctrl with a letter the overlay does not use.
        let mut m = routed();
        assert_eq!(run(&mut m, &[down(C), up(C)]), [Pass, Pass]);
        assert_eq!(
            run(
                &mut m,
                &[down(VK_LCONTROL), down(b'A' as u16), up(b'A' as u16)]
            ),
            [Pass, Pass, Pass]
        );
        // Alt+Tab and anything with Win stay Windows'.
        let mut m = routed();
        assert_eq!(run(&mut m, &[down(VK_LMENU), down(TAB)]), [Pass, Pass]);
        let mut m = routed();
        assert_eq!(run(&mut m, &[down(VK_LWIN), down(ESC)]), [Pass, Pass]);
    }

    /// Only the arrows the overlay uses are taken: plain and Shift (the nudge, the menu) and
    /// Alt+Down; Ctrl+arrows and Alt with another arrow stay the program's.
    #[test]
    fn with_routing_only_the_arrows_the_overlay_uses_are_taken() {
        for (modifier, arrow) in [
            (VK_LCONTROL, VK_LEFT),
            (VK_LCONTROL, DOWN),
            (VK_LMENU, VK_LEFT),
            (VK_LMENU, VK_RIGHT),
            (VK_LMENU, VK_UP),
        ] {
            let mut m = routed();
            assert_eq!(
                run(&mut m, &[down(modifier), down(arrow), up(arrow)]),
                [Pass, Pass, Pass],
                "{modifier:#x} {arrow:#x}"
            );
        }
        let mut m = routed();
        assert_eq!(
            run(&mut m, &[down(VK_UP), up(VK_UP)]),
            [SwallowAndForward(key(VK_UP, false, false, false)), Swallow]
        );
    }

    /// During the overlay's keyboard selection Ctrl+arrows (10 px steps, Shift too to
    /// resize) are the overlay's as well; Alt with an arrow other than Down stays the
    /// program's, and so does Ctrl+arrow again once keyboard selection ends.
    #[test]
    fn with_routing_ctrl_arrows_are_taken_only_during_keyboard_selection() {
        let mut m = routed();
        m.set_keyboard_selection(true);
        assert_eq!(
            run(&mut m, &[down(VK_LCONTROL), down(VK_LEFT), up(VK_LEFT)]),
            [
                Pass,
                SwallowAndForward(key(VK_LEFT, true, false, false)),
                Swallow
            ]
        );
        assert_eq!(
            run(&mut m, &[down(VK_LSHIFT), down(DOWN), up(DOWN)]),
            [
                Pass,
                SwallowAndForward(OverlayKey {
                    ctrl_used: true,
                    ..key(DOWN, true, true, false)
                }),
                Swallow
            ]
        );
        let mut m = routed();
        m.set_keyboard_selection(true);
        assert_eq!(
            run(&mut m, &[down(VK_LMENU), down(VK_RIGHT), up(VK_RIGHT)]),
            [Pass, Pass, Pass]
        );
        m.set_keyboard_selection(false);
        assert_eq!(
            run(
                &mut m,
                &[up(VK_LMENU), down(VK_LCONTROL), down(VK_UP), up(VK_UP)]
            ),
            [Pass, Pass, Pass, Pass]
        );
        // Without routing nothing is taken, keyboard selection or not.
        let mut m = with_prt_scn();
        m.set_keyboard_selection(true);
        assert_eq!(
            run(&mut m, &[down(VK_LCONTROL), down(VK_LEFT), up(VK_LEFT)]),
            [Pass, Pass, Pass]
        );
    }

    #[test]
    fn with_routing_the_bindings_still_fire() {
        let mut m = routed();
        assert_eq!(
            run(&mut m, &[down(VK_LWIN), down(VK_LSHIFT), down(S)]),
            [Pass, Pass, SwallowAndTrigger(Trigger::Screenshot)]
        );
    }

    #[test]
    fn a_forwarded_press_keeps_its_key_up_swallowed_after_routing_ends() {
        let mut m = routed();
        assert_eq!(
            m.on_event(down(ESC)),
            SwallowAndForward(key(ESC, false, false, false))
        );
        // Esc closed the overlay: routing ends while the key is still down.
        m.set_routing(false);
        assert_eq!(run(&mut m, &[down(ESC), up(ESC)]), [Swallow, Swallow]);
        // The next press is the program's again.
        assert_eq!(m.on_event(down(ESC)), Pass);
    }

    #[test]
    fn a_key_held_before_routing_started_stays_the_programs() {
        let mut m = with_prt_scn();
        assert_eq!(m.on_event(down(ESC)), Pass);
        m.set_routing(true);
        // Its auto-repeats and its key-up reach the program, which saw the key-down.
        assert_eq!(run(&mut m, &[down(ESC), up(ESC)]), [Pass, Pass]);
        // A new press goes to the overlay.
        assert_eq!(
            m.on_event(down(ESC)),
            SwallowAndForward(key(ESC, false, false, false))
        );
    }

    #[test]
    fn a_missed_key_up_does_not_keep_a_key_from_the_overlay() {
        let mut m = with_prt_scn();
        assert_eq!(m.on_event(down(ESC)), Pass);
        // Esc's key-up happened on the lock screen.
        m.set_routing(true);
        m.sync_modifiers(0, |_| false);
        assert_eq!(
            m.on_event(down(ESC)),
            SwallowAndForward(key(ESC, false, false, false))
        );
    }

    /// Runs `events` and collects the prefix change reported after each one.
    fn prefix_changes(m: &mut KeyMachine, events: &[KeyEvent]) -> Vec<Option<bool>> {
        events
            .iter()
            .map(|e| {
                m.on_event(*e);
                m.take_prefix_change()
            })
            .collect()
    }

    #[test]
    fn win_and_shift_held_start_the_prefix_and_s_uses_it_silently() {
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(
                &mut m,
                &[down(VK_LWIN), down(VK_LSHIFT), down(VK_LSHIFT), down(S)]
            ),
            // Win alone is no prefix; Shift's auto-repeat changes nothing; S fires the
            // binding, which ends the prefix without a release.
            [None, Some(true), None, None]
        );
        // Letting go after the capture reports nothing either, and Win stays used until it
        // is released: Shift again is no new prefix.
        assert_eq!(
            prefix_changes(
                &mut m,
                &[
                    up(S),
                    up(VK_LSHIFT),
                    down(VK_LSHIFT),
                    up(VK_LSHIFT),
                    up(VK_LWIN)
                ]
            ),
            [None, None, None, None, None]
        );
        // A new press of both starts a new prefix.
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_RSHIFT), down(VK_RWIN)]),
            [None, Some(true)]
        );
    }

    #[test]
    fn the_prefix_ends_when_a_modifier_is_released() {
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_LSHIFT), down(VK_LWIN), up(VK_LSHIFT)]),
            [None, Some(true), Some(false)]
        );
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_LWIN), down(VK_LSHIFT), up(VK_LWIN)]),
            [None, Some(true), Some(false)]
        );
    }

    #[test]
    fn another_key_or_modifier_ends_the_prefix() {
        const LEFT: u16 = 0x25;
        // Win+Shift+Left (move the window to the next monitor) is Windows' own.
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(
                &mut m,
                &[down(VK_LWIN), down(VK_LSHIFT), down(LEFT), up(LEFT)]
            ),
            // Released at the arrow; back once nothing but Win+Shift is held again.
            [None, Some(true), Some(false), Some(true)]
        );
        // Ctrl as well makes Win+Ctrl+Shift, which no capture binding uses.
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_LWIN), down(VK_LSHIFT), down(VK_LCONTROL)]),
            [None, Some(true), Some(false)]
        );
    }

    #[test]
    fn a_key_already_down_keeps_the_prefix_from_starting() {
        let mut m = with_prt_scn();
        assert_eq!(
            prefix_changes(&mut m, &[down(b'A' as u16), down(VK_LWIN), down(VK_LSHIFT)]),
            [None, None, None]
        );
    }

    #[test]
    fn only_capture_bindings_with_win_have_a_prefix() {
        // Plain PrtScn has no modifiers, Ctrl+PrtScn none with Win: Ctrl alone, held all the
        // time for copy and paste, is no prefix. Record bindings do not count either.
        let mut m = KeyMachine::new(vec![
            ("PrtScn".parse().unwrap(), Trigger::FullScreenNow),
            ("Ctrl+PrtScn".parse().unwrap(), Trigger::Screenshot),
            ("Win+Alt+R".parse().unwrap(), Trigger::Record),
        ]);
        assert_eq!(
            prefix_changes(
                &mut m,
                &[
                    down(VK_LCONTROL),
                    up(VK_LCONTROL),
                    down(VK_LWIN),
                    down(VK_LMENU)
                ]
            ),
            [None, None, None, None]
        );
        // Nor do Pin from clipboard bindings: they capture nothing.
        let mut m = KeyMachine::new(vec![("Win+Alt+V".parse().unwrap(), Trigger::PinClipboard)]);
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_LWIN), down(VK_LMENU)]),
            [None, None]
        );
        // The user's own Win binding has its own prefix.
        let mut m = KeyMachine::new(vec![("Win+Alt+A".parse().unwrap(), Trigger::Screenshot)]);
        assert_eq!(
            prefix_changes(&mut m, &[down(VK_LMENU), down(VK_LWIN), down(b'A' as u16)]),
            [None, Some(true), None]
        );
    }

    #[test]
    fn a_missed_key_up_found_by_the_sync_ends_the_prefix() {
        let mut m = with_prt_scn();
        prefix_changes(&mut m, &[down(VK_LWIN), down(VK_LSHIFT)]);
        // Shift's key-up happened while an elevated window had the focus.
        m.sync_modifiers(0, |vk| vk == VK_LWIN);
        assert_eq!(m.take_prefix_change(), Some(false));
        assert_eq!(m.take_prefix_change(), None);
    }

    fn any_event() -> impl Strategy<Value = KeyEvent> {
        let keys = prop::sample::select(vec![
            VK_LWIN,
            VK_RWIN,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LCONTROL,
            VK_LMENU,
            S,
            b'R' as u16,
            b'A' as u16,
            PRT_SCN,
        ]);
        prop_oneof![
            8 => (keys, any::<bool>()).prop_map(|(vk, down)| KeyEvent { vk, down, injected_by_us: false }),
            1 => any::<bool>().prop_map(|down| KeyEvent { vk: DUMMY_VK, down, injected_by_us: true }),
        ]
    }

    proptest! {
        #[test]
        fn prefix_changes_alternate_and_a_trigger_never_reports_a_release(
            events in prop::collection::vec(any_event(), 0..80)
        ) {
            // Held and released alternate, starting with held, a fired binding counting as
            // the release; and no release is reported for the event that fires a binding
            // (it would drop what the trigger is about to use).
            let mut m = with_prt_scn();
            let mut last = false;
            for ev in &events {
                let d = m.on_event(*ev);
                let change = m.take_prefix_change();
                if matches!(d, SwallowAndTrigger(_)) {
                    prop_assert_eq!(change, None);
                    last = false;
                    continue;
                }
                if let Some(held) = change {
                    prop_assert_ne!(held, last);
                    last = held;
                }
            }
        }

        #[test]
        fn every_swallowed_key_down_has_its_key_up_swallowed(
            events in prop::collection::vec(any_event(), 0..60)
        ) {
            let mut m = with_prt_scn();
            let decisions = run(&mut m, &events);
            for (i, (ev, d)) in events.iter().zip(&decisions).enumerate() {
                if !ev.down || !matches!(d, Swallow | SwallowAndTrigger(_)) {
                    continue;
                }
                let next_up = events[i + 1..]
                    .iter()
                    .zip(&decisions[i + 1..])
                    .find(|(e, _)| e.vk == ev.vk && !e.down && !e.injected_by_us);
                if let Some((_, d_up)) = next_up {
                    prop_assert_eq!(*d_up, Swallow);
                }
            }
        }

        #[test]
        fn routing_never_splits_a_press(
            events in prop::collection::vec(any_event(), 0..60),
            switches in prop::collection::vec(any::<bool>(), 60)
        ) {
            // Routing goes on and off at random between events: every key-up gets the same
            // fate as its key-down, so neither the program nor the overlay sees half a press.
            let mut m = with_prt_scn();
            let mut decisions = Vec::new();
            for (ev, on) in events.iter().zip(&switches) {
                m.set_routing(*on);
                decisions.push(m.on_event(*ev));
            }
            for (i, (ev, d)) in events.iter().zip(&decisions).enumerate() {
                if !ev.down || ev.injected_by_us || is_modifier(ev.vk) {
                    continue;
                }
                let first = !events[..i]
                    .iter()
                    .rev()
                    .take_while(|e| !(e.vk == ev.vk && !e.down))
                    .any(|e| e.vk == ev.vk && e.down);
                if !first {
                    continue;
                }
                let next_up = events[i + 1..]
                    .iter()
                    .zip(&decisions[i + 1..])
                    .find(|(e, _)| e.vk == ev.vk && !e.down && !e.injected_by_us);
                if let Some((_, d_up)) = next_up {
                    let swallowed = matches!(d, Swallow | SwallowAndTrigger(_) | SwallowAndForward(_));
                    prop_assert_eq!(*d_up == Swallow, swallowed);
                }
            }
        }

        #[test]
        fn a_new_prt_scn_press_with_a_modifier_held_always_passes(
            events in prop::collection::vec(any_event(), 0..60),
            held in prop::sample::subsequence(SIDED.map(|(vk, _)| vk).to_vec(), 1..=8)
        ) {
            let mut m = with_prt_scn();
            run(&mut m, &events);
            let already_held_down = m.swallowing.iter().any(|key| key.vk == PRT_SCN);
            m.sync_modifiers(0, |vk| held.contains(&vk));
            let d = m.on_event(down(PRT_SCN));
            if !already_held_down {
                // Alt alone: passed, and reported as Windows' window copy.
                prop_assert!(matches!(d, Pass | PassWindowCopy), "{:?}", d);
            }
        }
    }
}
