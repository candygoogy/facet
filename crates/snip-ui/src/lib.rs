//! snip's windows helper, `facet-ui.exe`: the main window (Home, and Settings in
//! the same window, as Snipping Tool's) and the first-run page, built with GPUI. Once its last window closes it lets the GPU go
//! and stays [`LINGER`] (3 minutes) without any window, so the next window opens warm, then
//! exits.
//!
//! `snip-ui [home | settings [general|shortcuts|screenshots|recording|text|about] |
//! first-run | warm | cool | uninstall]`; no word opens the home window. `warm` opens nothing: Core starts
//! the helper so when its tray menu opens, and that copy exits after [`WARM_LINGER`] unless a
//! window is asked for. One copy runs per data folder (Core's `SNIP_DATA_DIR` rule): a
//! later launch hands its words to it and exits (Core hands them over itself when a copy
//! runs), and the copy that runs brings that window forward (turned to the view asked
//! for), or opens it. So each window exists once; `warm` to an idle copy that runs takes
//! the GPU back ahead of the window, for at most [`WARM_LINGER`]. `cool` (Core: the tray
//! menu closed) lets a GPU held for no window go at once; it starts no copy.
//!
//! With `SNIP_UI_MEASURE=<ms>` set, each window asked for prints, with its first two frames,
//! whether it opened cold or warm and the times of its phases (see [`measure`]), ending with
//! `first_frame_unix_us=<n>` and `presented_unix_us=<n>` (microseconds since 1970, the clock
//! `GetSystemTimePreciseAsFileTime` reads) on standard output, and the window closes `<ms>`
//! after its first frame: the open measurement reads them. `SNIP_UI_LINGER_MS=<ms>`
//! replaces [`LINGER`] (tests and measurements that want the program to end with its
//! window use 0).

#![forbid(unsafe_code)]

mod app;
pub mod client;
pub mod first_run;
pub mod home;
pub mod main_window;
pub mod measure;
pub mod open_picture;
pub mod powertoys;
pub mod settings;
pub mod theme;
pub mod updates;
pub mod widgets;

pub use app::{LINGER, ReadAhead, WARM_LINGER, init_keyboard, read_ahead, run};

/// A kind of window; each exists at most once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The main window: Home, or Settings in the same window.
    Main,
    /// The first-run page.
    FirstRun,
}

/// A page of the settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// General.
    General,
    /// Shortcuts.
    Shortcuts,
    /// Screenshots.
    Screenshots,
    /// Recording.
    Recording,
    /// Text recognition.
    Text,
    /// About.
    About,
}

impl Page {
    /// The word that names the page on the command line.
    pub fn word(self) -> &'static str {
        match self {
            Page::General => "general",
            Page::Shortcuts => "shortcuts",
            Page::Screenshots => "screenshots",
            Page::Recording => "recording",
            Page::Text => "text",
            Page::About => "about",
        }
    }

    fn from_word(word: &str) -> Option<Page> {
        Some(match word {
            "general" => Page::General,
            "shortcuts" => Page::Shortcuts,
            "screenshots" => Page::Screenshots,
            "recording" => Page::Recording,
            "text" => Page::Text,
            "about" => Page::About,
            _ => return None,
        })
    }
}

/// What a launch asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Open {
    /// `home`, or no word.
    Home,
    /// `settings [page]`: the main window turned to Settings, at `page` if given.
    Settings(Option<Page>),
    /// `first-run`.
    FirstRun,
}

impl Open {
    /// The window it opens: Home and Settings share one.
    pub fn kind(self) -> Kind {
        match self {
            Open::Home | Open::Settings(_) => Kind::Main,
            Open::FirstRun => Kind::FirstRun,
        }
    }

    /// The title of the window it opens.
    pub fn title(self) -> &'static str {
        match self {
            Open::Home | Open::Settings(_) => main_window::View::of(self).title(),
            Open::FirstRun => "Welcome - Facet",
        }
    }
}

/// What a launch asks of the copy that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// A window.
    Open(Open),
    /// Reopen Home without foreground activation after installing this version.
    Updated,
    /// `warm`: no window; be ready for one.
    Warm,
    /// `cool`: no window came of the last `warm`; the GPU held for it may go.
    Cool,
    /// Cleanup asks the helper to exit once its settings writes finish.
    Uninstall,
}

/// The usage line shown for a command line that cannot be read.
pub const USAGE: &str = "usage: facet-ui [home | settings \
                         [general|shortcuts|screenshots|recording|text|about] | first-run \
                         | warm | cool | uninstall]";

/// Reads the arguments after the program name, `warm` and `cool` included.
pub fn parse_ask(args: &[String]) -> Result<Ask, String> {
    match args {
        [word] if word == concat!("--after-update=", env!("CARGO_PKG_VERSION")) => Ok(Ask::Updated),
        [word] if word == "warm" => Ok(Ask::Warm),
        [word] if word == "cool" => Ok(Ask::Cool),
        [word] if word == "uninstall" => Ok(Ask::Uninstall),
        _ => parse_args(args).map(Ask::Open),
    }
}

/// Reads the arguments after the program name that ask for a window.
pub fn parse_args(args: &[String]) -> Result<Open, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["home"] => Ok(Open::Home),
        ["settings"] => Ok(Open::Settings(None)),
        ["settings", page] => Page::from_word(page)
            .map(|p| Open::Settings(Some(p)))
            .ok_or_else(|| format!("unknown settings page {page:?}")),
        ["first-run"] => Ok(Open::FirstRun),
        _ => Err(format!("unknown command {:?}", args.join(" "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn commands_are_read() {
        assert_eq!(parse_args(&[]), Ok(Open::Home));
        assert_eq!(parse_args(&args("home")), Ok(Open::Home));
        assert_eq!(parse_args(&args("settings")), Ok(Open::Settings(None)));
        assert_eq!(
            parse_args(&args("settings shortcuts")),
            Ok(Open::Settings(Some(Page::Shortcuts)))
        );
        assert_eq!(parse_args(&args("first-run")), Ok(Open::FirstRun));
        assert!(parse_args(&args("settings nowhere")).is_err());
        assert!(parse_args(&args("settings general more")).is_err());
        assert!(parse_args(&args("home settings")).is_err());
        assert!(parse_args(&args("capture")).is_err());
    }

    #[test]
    fn home_and_settings_share_one_window() {
        assert_eq!(Open::Home.kind(), Kind::Main);
        assert_eq!(Open::Settings(None).kind(), Kind::Main);
        assert_eq!(Open::Settings(Some(Page::About)).kind(), Kind::Main);
        assert_ne!(Open::FirstRun.kind(), Kind::Main);
        assert_eq!(Open::Home.title(), "Facet");
        assert_eq!(Open::Settings(None).title(), "Facet Settings");
    }

    #[test]
    fn only_a_matching_install_can_ask_for_a_passive_home() {
        let own = concat!("--after-update=", env!("CARGO_PKG_VERSION"));
        assert_eq!(parse_ask(&args(own)), Ok(Ask::Updated));
        assert!(
            parse_args(&args(own)).is_err(),
            "never an ordinary active window"
        );
        for wrong in [
            "--after-update",
            "--after-update=",
            "--after-update=0.0.0",
            "--after-update=other",
        ] {
            assert!(parse_ask(&args(wrong)).is_err(), "{wrong}");
        }
        assert!(parse_ask(&args(&format!("{own} home"))).is_err());
    }

    proptest::proptest! {
        #[test]
        fn extra_text_never_changes_a_version_into_a_relaunch(suffix in ".{1,40}") {
            let word = format!("--after-update={}{}", env!("CARGO_PKG_VERSION"), suffix);
            proptest::prop_assert!(parse_ask(&[word]).is_err());
        }
    }

    #[test]
    fn warm_is_read_beside_the_windows() {
        assert_eq!(parse_ask(&args("warm")), Ok(Ask::Warm));
        assert_eq!(parse_ask(&args("cool")), Ok(Ask::Cool));
        assert_eq!(parse_ask(&args("home")), Ok(Ask::Open(Open::Home)));
        assert_eq!(parse_ask(&[]), Ok(Ask::Open(Open::Home)));
        assert!(parse_ask(&args("warm home")).is_err());
        assert!(parse_args(&args("warm")).is_err(), "not a window");
    }

    #[test]
    fn page_words_read_back() {
        for page in [
            Page::General,
            Page::Shortcuts,
            Page::Screenshots,
            Page::Recording,
            Page::Text,
            Page::About,
        ] {
            assert_eq!(Page::from_word(page.word()), Some(page));
        }
    }
}
