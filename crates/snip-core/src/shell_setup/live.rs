//! Serialize Open with changes on one short-lived worker. Quit joins it
//! after it has seen the last choice, without waiting on the UI loop.
use super::*;
use snip_ipc::OpenWithState as State;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Choice {
    wanted: Option<bool>,
    state: Option<State>,
}

#[derive(Default)]
pub(crate) struct Live {
    choice: Arc<Mutex<Choice>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pub(crate) notify: Option<crate::AppHandle>,
}

impl Live {
    pub(crate) fn apply(&mut self, on: Option<bool>) {
        self.request(on, false, apply);
    }

    pub(crate) fn status(&mut self, refresh: bool) -> State {
        let c = self.choice.lock().unwrap_or_else(|e| e.into_inner());
        if !refresh {
            return c.state.unwrap_or(State::Unavailable);
        }
        let wanted = c.wanted;
        drop(c);
        self.request(wanted, true, apply);
        self.status(false)
    }

    fn request(
        &mut self,
        on: Option<bool>,
        force: bool,
        mut run: impl FnMut(bool) -> State + Send + 'static,
    ) {
        let mut c = self.choice.lock().unwrap_or_else(|e| e.into_inner());
        if c.wanted == on && !force {
            return;
        }
        c.wanted = on;
        if c.state == Some(State::Pending) {
            return;
        }
        let Some(mut next) = on else {
            c.state = None;
            return;
        };
        c.state = Some(State::Pending);
        let shared = self.choice.clone();
        let notify = self.notify.clone();
        let started = std::thread::Builder::new()
            .name("facet-open-with".into())
            .spawn(move || {
                loop {
                    let state =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(next)))
                            .unwrap_or(State::Failed);
                    let mut c = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(new) = c.wanted
                        && next != new
                    {
                        next = new;
                        continue;
                    }
                    c.state = c.wanted.map(|_| state);
                    drop(c);
                    if state == State::Failed
                        && let Some(app) = notify
                    {
                        app.post(crate::App::open_with_failed);
                    }
                    return;
                }
            });
        match started {
            Ok(worker) => self.worker = Some(worker),
            Err(_) => c.state = Some(State::Failed),
        }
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
    if cfg!(any(test, feature = "test-hooks")) {
        return State::Unavailable;
    }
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
    match open_with::apply(store.as_mut(), &exe, on, notify) {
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
    use std::sync::mpsc::channel;

    #[test]
    fn windows_review_quitting_finishes_the_last_saved_choice() {
        let (send, received) = channel();
        let (release, stalled) = channel();
        let mut live = Live::default();
        live.request(Some(true), false, move |on| {
            send.send(on).unwrap();
            if on {
                stalled
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
            }
            State::On
        });
        for on in [false, true, false] {
            live.request(Some(on), false, |_| unreachable!());
        }
        release.send(()).unwrap();
        drop(live);
        assert_eq!(received.into_iter().collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn windows_review_refresh_rechecks_after_success() {
        let mut live = Live::default();
        for state in [State::On, State::Failed, State::Unavailable] {
            live.request(Some(true), true, move |_| state);
            live.worker.take().unwrap().join().unwrap();
            assert_eq!(live.status(false), state);
            live.request(Some(true), false, |_| unreachable!());
            assert!(live.worker.is_none());
        }
        live.apply(None);
        assert_eq!(live.status(true), State::Unavailable);
    }
}
