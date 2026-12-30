//! Core owns the preference. Keep only the latest choice until the
//! capture ends and any previous change has reported back.
use super::*;
use snip_ipc::OpenWithState as State;

#[derive(Default)]
pub(crate) struct Live {
    wanted: Option<bool>,
    pub(crate) queued: bool,
    state: Option<State>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Live {
    pub(crate) fn apply(&mut self, on: Option<bool>) {
        if self.wanted != on {
            self.wanted = on;
            self.queued = on.is_some();
        }
    }

    pub(crate) fn status(&mut self, refresh: bool) -> State {
        if self.wanted.is_none() {
            return State::Unavailable;
        }
        if refresh && self.state != Some(State::Pending) {
            self.queued = true;
        }
        if self.queued {
            State::Pending
        } else {
            self.state.unwrap_or(State::Unavailable)
        }
    }

    pub(crate) fn next(&mut self, capturing: bool) -> Option<bool> {
        if !self.queued || self.state == Some(State::Pending) || capturing {
            return None;
        }
        self.queued = false;
        self.state = Some(State::Pending);
        self.wanted
    }

    pub(crate) fn start(&mut self, on: bool, app: crate::AppHandle) {
        if cfg!(any(test, feature = "test-hooks")) {
            self.finish(on, State::Unavailable);
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("facet-open-with".into())
            .spawn(move || {
                let state = std::panic::catch_unwind(|| apply(on)).unwrap_or(State::Failed);
                app.post(move |a| a.open_with_finished(on, state));
            });
        match spawned {
            Ok(worker) => self.worker = Some(worker),
            Err(_) => self.finish(on, State::Failed),
        }
    }

    pub(crate) fn finish(&mut self, on: bool, state: State) {
        self.state = Some(state);
        self.queued = self.wanted.is_some_and(|wanted| wanted != on);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn apply(on: bool) -> State {
    let Ok(exe) = std::env::current_exe() else {
        return State::Failed;
    };
    // Setup can start Core before publishing the task icons.
    let installed =
        exe.with_file_name(FOLDER).is_dir() || exe.with_file_name("unins000.dat").is_file();
    if !installed || !open_with::normal_rights() {
        return State::Unavailable;
    }
    let mut store = crate::system_store();
    let notify = screenclip::associations_changed;
    match open_with::apply(store.as_mut(), &exe, on, false, notify) {
        Ok(()) if on => State::On,
        Ok(()) => State::Off,
        Err(reason) => {
            tracing::warn!(%reason, "Open with could not be changed");
            State::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_review_refresh_rechecks_after_success() {
        let mut live = Live::default();
        for state in [State::On, State::Failed, State::Unavailable] {
            live.apply(Some(true));
            assert_eq!(live.next(true), None);
            assert_eq!(live.next(false), Some(true));
            live.apply(Some(false));
            live.apply(Some(true));
            assert_eq!(live.next(false), None);
            live.finish(true, state);
            assert_eq!(live.status(false), state);
            assert_eq!(live.status(true), State::Pending);
        }
        live.apply(None);
        assert_eq!(live.status(true), State::Unavailable);
        assert_eq!(live.next(false), None);
        live.apply(Some(true));
        assert_eq!(live.next(false), Some(true));
        live.apply(Some(false));
        assert_eq!(live.next(false), None);
        live.finish(true, State::On);
        assert_eq!(live.next(true), None);
        assert_eq!(live.next(false), Some(false));
        live.finish(false, State::Off);
        live.apply(Some(false));
        assert_eq!(live.next(false), None);
    }
}
