//! `facet.exe`'s command line, and the two mode types.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use snip_geometry::Mode;
use snip_settings::ModeName;
use snip_win::notification::{EMBEDDING_ARG, TOAST_ACTIVATED_ARG};
use snip_win::screenclip::{ClipRequest, parse_screenclip_uri};

/// What a launch of `facet.exe` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// No argument: start Core, or do nothing if it runs.
    Start,
    /// `capture [rectangle|window|full-screen|freeform] [--delay 3|5|10]`: a screenshot,
    /// in the given mode (otherwise the remembered one), after the delay in seconds.
    Capture {
        /// The mode to open in.
        mode: Option<Mode>,
        /// Seconds to wait before the screen is frozen.
        delay: Option<u8>,
    },
    /// `record [rectangle|window|full-screen]`: the overlay on its Record side, in the given
    /// mode (otherwise the remembered one).
    Record {
        /// The mode to open in.
        mode: Option<ModeName>,
    },
    /// `pause`: hand every key back to Windows.
    Pause,
    /// `resume`: take the keys again.
    Resume,
    /// `quit`: end Core.
    Quit,
    /// `--uri <link>`, or the bare link: an `ms-screenclip:` link Windows opened in snip
    ///, for a key the keyboard hook could not see.
    Link(ClipRequest),
    /// `screenclip on|off|status`: the "Always use this tool for Win+Shift+S" switch.
    Screenclip(Switch),
    /// `home` or `settings`: open that window of the windows helper, `facet-ui.exe`, started
    /// from facet.exe's own folder with the same word.
    Window(UiWindow),
    /// `open <file>`: open a PNG, JPG, BMP or WebP picture in the editor.
    Open(PathBuf),
    /// An Explorer document or an explicit taskbar task.
    Shell(crate::shell_launch::Action),
    /// `uninstall-cleanup`: what the uninstaller runs first. Ends the
    /// running Core, puts back every Windows setting the journal records, and exits. Run by
    /// its own launch, never handed to Core.
    UninstallCleanup,
}

/// A window of the windows helper that `facet.exe` can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiWindow {
    /// The home window: `facet-ui.exe home`.
    Home,
    /// After an interactive install only. The new Home stays in the background.
    Updated,
    /// The settings window: `facet-ui.exe settings`.
    Settings,
    /// The first-run page: `facet-ui.exe first-run`. Core starts it itself while first run
    /// is not done; no `facet.exe` word asks for it.
    FirstRun,
    /// No window: `facet-ui.exe warm` starts the helper ahead of a likely window (the tray
    /// menu opened), when it does not run; a running one takes the GPU ahead. Core asks for
    /// it itself; no `facet.exe` word does.
    Warm,
    /// No window: `cool`, the tray menu closed; a running helper lets the GPU it took for
    /// `warm` go if no window came. Never starts the helper. Core's own, as `Warm`.
    Cool,
}

impl UiWindow {
    /// The word on both programs' command lines.
    pub fn word(self) -> &'static str {
        match self {
            UiWindow::Home => "home",
            UiWindow::Updated => concat!("--after-update=", env!("CARGO_PKG_VERSION")),
            UiWindow::Settings => "settings",
            UiWindow::FirstRun => "first-run",
            UiWindow::Warm => "warm",
            UiWindow::Cool => "cool",
        }
    }
}

/// What `facet.exe screenclip` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// Turn the switch on (`[shortcuts] always_win_shift_s = true`).
    On,
    /// Turn it off.
    Off,
    /// Only print where it stands.
    Status,
}

/// How long to allow for Windows to open a link for a key the hook already took.
/// The caller checks the shortcut first. Two different keys can be pressed much
/// closer together than this.
pub const LINK_ECHO: Duration = Duration::from_millis(500);

/// Whether a link arriving `now` is the echo of the key the hook took at `last_hook`.
pub fn link_is_echo(last_hook: Option<Instant>, now: Instant) -> bool {
    last_hook.is_some_and(|t| now.saturating_duration_since(t) < LINK_ECHO)
}

/// The usage line shown for a command line that cannot be read.
pub const USAGE: &str = "usage: facet [capture [rectangle|window|full-screen|freeform] \
                         [--delay 3|5|10] | record [rectangle|window|full-screen] | open <file> \
                         | pause | resume | quit | screenclip on|off|status \
                         | --uri <ms-screenclip link> | uninstall-cleanup]";

/// Whether `command` is taken when it arrives through the single-instance window, which
/// cannot tell who sent it (any program on the desktop, another account's too, can send
/// to it). What a link launch or a plain start needs is; quitting, pausing, opening a file
/// and the Win+Shift+S switch come only over the pipe, which checks the sender. A later launch
/// sends those over the pipe first, and waits for it while Core is starting.
pub fn window_may_carry(command: &Command) -> bool {
    !matches!(
        command,
        Command::Pause
            | Command::Resume
            | Command::Quit
            | Command::Open(_)
            | Command::Shell(_)
            | Command::Screenclip(Switch::On | Switch::Off)
    )
}

/// Reads the arguments after the program name.
pub fn parse_command(args: &[String]) -> Result<Command, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] => Ok(Command::Start),
        ["--task" | "--open-with", ..] => crate::shell_launch::Action::parse(args)
            .map(Command::Shell)
            .map_err(String::from),
        // A click on a notification while Core is not running: Windows starts the
        // activator's command line, and COM adds `-Embedding`. Core starts and registers
        // the activator; Windows then hands it the click.
        [first, rest @ ..]
            if *first == TOAST_ACTIVATED_ARG
                && rest.iter().all(|w| {
                    w.eq_ignore_ascii_case(EMBEDDING_ARG) || w.eq_ignore_ascii_case("/Embedding")
                }) =>
        {
            Ok(Command::Start)
        }
        ["pause"] => Ok(Command::Pause),
        ["resume"] => Ok(Command::Resume),
        ["quit"] => Ok(Command::Quit),
        ["home"] => Ok(Command::Window(UiWindow::Home)),
        ["settings"] => Ok(Command::Window(UiWindow::Settings)),
        ["open", file] if !file.is_empty() => Ok(Command::Open(PathBuf::from(file))),
        ["open"] => Err("open takes a picture file".to_owned()),
        ["open", ..] => Err("open takes one picture file".to_owned()),
        ["uninstall-cleanup"] => Ok(Command::UninstallCleanup),
        ["screenclip", "on"] => Ok(Command::Screenclip(Switch::On)),
        ["screenclip", "off"] => Ok(Command::Screenclip(Switch::Off)),
        ["screenclip", "status"] => Ok(Command::Screenclip(Switch::Status)),
        ["record"] => Ok(Command::Record { mode: None }),
        // Recording has no Freeform.
        ["record", name] => match mode_from_text(name) {
            Some(m) if m != Mode::Freeform => Ok(Command::Record {
                mode: Some(name_from_mode(m)),
            }),
            _ => Err(format!("unknown recording mode {name:?}")),
        },
        ["--uri", link] => link_command(link),
        [link] if is_link(link) => link_command(link),
        ["capture", rest @ ..] => {
            let (mut mode, mut delay) = (None, None);
            let mut i = 0;
            while let Some(word) = rest.get(i) {
                match *word {
                    "--delay" => {
                        let seconds = match rest.get(i + 1).map(|s| s.parse::<u8>()) {
                            Some(Ok(n @ (3 | 5 | 10))) => n,
                            _ => return Err("--delay takes 3, 5 or 10".to_owned()),
                        };
                        if delay.replace(seconds).is_some() {
                            return Err("--delay given twice".to_owned());
                        }
                        i += 2;
                    }
                    name => {
                        let m =
                            mode_from_text(name).ok_or_else(|| format!("unknown mode {name:?}"))?;
                        if mode.replace(m).is_some() {
                            return Err("more than one mode".to_owned());
                        }
                        i += 1;
                    }
                }
            }
            Ok(Command::Capture { mode, delay })
        }
        _ => Err(format!("unknown command {:?}", args.join(" "))),
    }
}

/// Whether a lone argument is a link rather than a command word.
fn is_link(word: &str) -> bool {
    word.get(..14)
        .is_some_and(|h| h.eq_ignore_ascii_case("ms-screenclip:"))
}

fn link_command(link: &str) -> Result<Command, String> {
    parse_screenclip_uri(link)
        .map(Command::Link)
        .ok_or_else(|| format!("not an ms-screenclip link: {link:?}"))
}

fn mode_from_text(text: &str) -> Option<Mode> {
    Some(match text {
        "rectangle" => Mode::Rectangle,
        "window" => Mode::Window,
        "full-screen" => Mode::FullScreen,
        "freeform" => Mode::Freeform,
        _ => return None,
    })
}

/// The selection mode a settings mode names.
pub fn mode_from_name(m: ModeName) -> Mode {
    match m {
        ModeName::Rectangle => Mode::Rectangle,
        ModeName::Window => Mode::Window,
        ModeName::FullScreen => Mode::FullScreen,
        ModeName::Freeform => Mode::Freeform,
    }
}

/// The settings name of a selection mode.
pub fn name_from_mode(m: Mode) -> ModeName {
    match m {
        Mode::Rectangle => ModeName::Rectangle,
        Mode::Window => ModeName::Window,
        Mode::FullScreen => ModeName::FullScreen,
        Mode::Freeform => ModeName::Freeform,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn the_window_carries_links_and_starts_but_not_quit_pause_or_the_switch() {
        for line in ["", "capture", "record", "home", "--uri ms-screenclip:"] {
            assert!(
                window_may_carry(&parse_command(&args(line)).unwrap()),
                "{line}"
            );
        }
        for line in [
            "quit",
            "pause",
            "resume",
            "open photo.png",
            "screenclip on",
            "screenclip off",
        ] {
            assert!(
                !window_may_carry(&parse_command(&args(line)).unwrap()),
                "{line}"
            );
        }
    }

    #[test]
    fn open_command_is_read() {
        assert_eq!(
            parse_command(&["open".to_owned(), r"D:\Photos\Harbour 1.png".to_owned()]),
            Ok(Command::Open(PathBuf::from(r"D:\Photos\Harbour 1.png")))
        );
        assert!(parse_command(&args("open")).is_err());
        assert!(parse_command(&["open".to_owned(), String::new()]).is_err());
        assert!(parse_command(&args("open a.png b.png")).is_err());
    }

    #[test]
    fn commands_are_read() {
        assert_eq!(parse_command(&[]), Ok(Command::Start));
        for activation in [
            "-ToastActivated",
            "-ToastActivated -Embedding",
            "-ToastActivated /Embedding",
        ] {
            assert_eq!(
                parse_command(&args(activation)),
                Ok(Command::Start),
                "{activation}"
            );
        }
        assert!(parse_command(&args("-ToastActivated quit")).is_err());
        assert_eq!(parse_command(&args("pause")), Ok(Command::Pause));
        assert_eq!(parse_command(&args("resume")), Ok(Command::Resume));
        assert_eq!(parse_command(&args("quit")), Ok(Command::Quit));
        assert_eq!(
            parse_command(&args("capture freeform --delay 5")),
            Ok(Command::Capture {
                mode: Some(Mode::Freeform),
                delay: Some(5)
            })
        );
        assert_eq!(
            parse_command(&args("capture")),
            Ok(Command::Capture {
                mode: None,
                delay: None
            })
        );
        assert!(parse_command(&args("capture --delay 4")).is_err());
        assert!(parse_command(&args("capture window window")).is_err());
        assert_eq!(
            parse_command(&args("record")),
            Ok(Command::Record { mode: None })
        );
        assert_eq!(
            parse_command(&args("record window")),
            Ok(Command::Record {
                mode: Some(ModeName::Window)
            })
        );
        assert!(parse_command(&args("record freeform")).is_err());
        assert!(parse_command(&args("record window window")).is_err());
    }

    #[test]
    fn the_helper_windows_are_read() {
        assert_eq!(
            parse_command(&args("home")),
            Ok(Command::Window(UiWindow::Home))
        );
        assert_eq!(
            parse_command(&args("settings")),
            Ok(Command::Window(UiWindow::Settings))
        );
        assert!(parse_command(&args("settings general")).is_err());
        assert!(parse_command(&args("home now")).is_err());
        assert_eq!(
            parse_command(&args("uninstall-cleanup")),
            Ok(Command::UninstallCleanup)
        );
        assert!(parse_command(&args("uninstall-cleanup now")).is_err());
        assert_eq!(UiWindow::Home.word(), "home");
        assert_eq!(UiWindow::Settings.word(), "settings");
        assert_eq!(UiWindow::FirstRun.word(), "first-run");
        assert_eq!(UiWindow::Warm.word(), "warm");
        assert_eq!(UiWindow::Cool.word(), "cool");
    }

    #[test]
    fn links_and_the_switch_are_read() {
        use snip_win::screenclip::ClipKind;
        let hotkey = Command::Link(ClipRequest {
            kind: ClipKind::Screenshot,
            shortcut: Some(snip_settings::Shortcuts::default().screenshot),
            mode: None,
            delay_seconds: 0,
        });
        // The registered command, and the bare link.
        let link = "ms-screenclip:///?source=HotKey".to_owned();
        assert_eq!(
            parse_command(&["--uri".to_owned(), link.clone()]),
            Ok(hotkey.clone())
        );
        assert_eq!(parse_command(&[link]), Ok(hotkey));
        assert!(parse_command(&args("--uri https://example.com")).is_err());
        assert!(parse_command(&args("--uri")).is_err());
        for (command, switch) in [
            ("screenclip on", Switch::On),
            ("screenclip off", Switch::Off),
            ("screenclip status", Switch::Status),
        ] {
            assert_eq!(
                parse_command(&args(command)),
                Ok(Command::Screenclip(switch)),
                "{command}"
            );
        }
        assert!(parse_command(&args("screenclip maybe")).is_err());
    }

    #[test]
    fn a_link_soon_after_a_hooked_key_is_its_echo() {
        let t = Instant::now();
        assert!(!link_is_echo(None, t));
        assert!(link_is_echo(Some(t), t + Duration::from_millis(120)));
        assert!(!link_is_echo(Some(t), t + LINK_ECHO));
        // A hook time read just after the link's (two threads' clocks) still counts.
        assert!(link_is_echo(Some(t + Duration::from_millis(5)), t));
    }

    #[test]
    fn modes_map_both_ways() {
        for (mode, name) in [
            (Mode::Rectangle, ModeName::Rectangle),
            (Mode::Window, ModeName::Window),
            (Mode::FullScreen, ModeName::FullScreen),
            (Mode::Freeform, ModeName::Freeform),
        ] {
            assert_eq!(name_from_mode(mode), name);
            assert_eq!(mode_from_name(name), mode);
        }
    }
}
