//! Explorer's two launch verbs. The pipe accepts the same narrow language
//! as the launching process. Setup and general commands cannot reach it.

use std::path::{Path, PathBuf};

use snip_win::open_with::media;
use snip_win::taskbar::{self, Task};

use crate::App;

/// A validated user request. Keep the original argument text through IPC.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// A single file from Explorer's Document selection model.
    OpenWith(String),
    /// A task on the pinned shortcut.
    Task(Task),
}

impl Action {
    /// Read exactly two words, including the verb. No disk or shell calls.
    pub fn parse(args: &[String]) -> Result<Self, &'static str> {
        if let Some(task) = Task::parse(args) {
            return Ok(Self::Task(task));
        }
        if let [verb, file] = args
            && verb == "--open-with"
        {
            let path = Path::new(file);
            if path.is_absolute() && !file.contains(['"', '\0']) && media(path).is_some() {
                return Ok(Self::OpenWith(file.clone()));
            }
            return Err("Choose a picture or an MP4");
        }
        Err("Couldn’t open this shortcut")
    }

    /// The two verb arguments for the authenticated pipe.
    pub(crate) fn arguments(&self) -> [String; 2] {
        match self {
            Self::OpenWith(file) => ["--open-with".into(), file.clone()],
            Self::Task(task) => ["--task".into(), task.word().into()],
        }
    }

    /// Only the launching process can wait here, before either cold or warm
    /// dispatch. Do not block a running Core's UI or an ordinary capture.
    pub fn before_launch(&self) -> Result<(), &'static str> {
        self.settle(taskbar::wait_for_menu)
    }

    fn settle<E>(&self, wait: impl FnOnce() -> Result<(), E>) -> Result<(), &'static str> {
        if matches!(
            self,
            Self::Task(Task::Screenshot | Task::Recording | Task::Colour)
        ) {
            wait().map_err(|_| "Close the taskbar menu and try again")?;
        }
        Ok(())
    }

    /// Run once on Core's UI thread. The clip callback must dispatch to the
    /// separate read-only video command and must never call open_clip.
    pub fn run(
        self,
        app: &mut App,
        external: fn(&mut App, PathBuf) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        match self {
            Self::OpenWith(path) => app.open_from_shell(PathBuf::from(path), external),
            Self::Task(task) => app.task_from_shell(task),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_task_that_uses_the_screen_waits_and_a_stuck_menu_refuses_it() {
        let calls = Cell::new(0);
        let wait = || {
            calls.set(calls.get() + 1);
            Err(())
        };
        for task in Task::ALL {
            let action = Action::Task(task);
            assert_eq!(Action::parse(&action.arguments()), Ok(action.clone()));
            assert_eq!(action.settle(wait).is_ok(), task == Task::Settings);
        }
        let name = format!(r"D:\{}Fête 中 🐈.MP4", "dir with spaces\\".repeat(55));
        let action = Action::OpenWith(name);
        assert_eq!(Action::parse(&action.arguments()), Ok(action.clone()));
        assert!(action.settle(wait).is_ok());
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn the_pipe_does_not_dispatch_other_commands_or_accept_trailing_words() {
        for args in [
            vec!["--register-shell"],
            vec!["quit"],
            vec!["--open-with", "cat.png"],
            vec!["--open-with", r"D:\cat.gif"],
            vec!["--open-with", r"D:\a.jpg", r"D:\b.mp4"],
            vec!["--task", "settings", "quit"],
            vec!["--task", "uninstall-cleanup"],
        ] {
            assert!(
                Action::parse(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).is_err()
            );
        }
    }
}
