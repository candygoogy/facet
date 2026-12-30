//! Serialize Explorer changes off the UI thread. A change during a write
//! updates the desired state. The same worker applies it before returning.
use super::*;
use snip_ipc::OpenWithState as State;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

struct Choice {
    wanted: bool,
    state: State,
}

#[derive(Default)]
pub(crate) struct Live {
    pub(crate) notify: Option<crate::AppHandle>,
    choice: Option<Arc<Mutex<Choice>>>,
    worker: Option<JoinHandle<()>>,
}

impl Live {
    pub(crate) fn apply(&mut self, on: bool) {
        if !cfg!(any(test, feature = "test-hooks")) {
            self.request(on, false, |on| apply(on, false));
        }
    }

    pub(crate) fn status(&mut self, retry: bool) -> State {
        let Some(choice) = &self.choice else {
            return State::Unavailable;
        };
        let (wanted, state) = {
            let c = choice.lock().unwrap_or_else(|e| e.into_inner());
            (c.wanted, c.state)
        };
        if retry
            && matches!(state, State::Failed | State::Unavailable)
            && !cfg!(any(test, feature = "test-hooks"))
        {
            self.request(wanted, true, |on| apply(on, true));
            return self.status(false);
        }
        state
    }

    fn request(
        &mut self,
        on: bool,
        retry: bool,
        mut run: impl FnMut(bool) -> State + Send + 'static,
    ) {
        let choice = self.choice.get_or_insert_with(|| {
            Arc::new(Mutex::new(Choice {
                wanted: on,
                state: State::Unavailable,
            }))
        });
        let mut current = choice.lock().unwrap_or_else(|e| e.into_inner());
        if current.state == State::Pending {
            current.wanted = on;
            return;
        }
        if self.worker.is_some() && on == current.wanted && !retry {
            return;
        }
        current.wanted = on;
        current.state = State::Pending;
        let shared = choice.clone();
        let notify = self.notify.clone();
        let spawned = std::thread::Builder::new()
            .name("facet-open-with".into())
            .spawn(move || {
                let mut next = on;
                loop {
                    let state =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(next)))
                            .unwrap_or(State::Failed);
                    let mut c = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if c.wanted == next {
                        c.state = state;
                        drop(c);
                        if state == State::Failed
                            && let Some(app) = notify
                        {
                            app.post(crate::App::open_with_failed);
                        }
                        break;
                    }
                    next = c.wanted;
                }
            });
        match spawned {
            Ok(worker) => self.worker = Some(worker),
            Err(_) => current.state = State::Failed,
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

fn apply(on: bool, retry: bool) -> State {
    let Ok(exe) = std::env::current_exe() else {
        return State::Failed;
    };
    // The first Core may start from [Run] before Setup publishes the icons.
    let installed =
        exe.with_file_name(FOLDER).is_dir() || exe.with_file_name("unins000.dat").is_file();
    // A retry can arrive after an external edit or a failed reload.
    if !installed || !open_with::normal_rights() || (retry && saved_choice() != Some(on)) {
        return State::Unavailable;
    }
    let mut store = crate::system_store();
    match associate(&exe, store.as_mut(), &mut Windows, on, retry) {
        Ok(()) if on => State::On,
        Ok(()) => State::Off,
        Err(reason) => {
            tracing::warn!(%reason,"Open with could not be changed");
            State::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn quick_changes_and_a_failed_write_end_with_the_last_choice() {
        let mut live = Live::default();
        let (entered, ready) = channel();
        let (finish, wait) = channel();
        let (calls, heard) = channel();
        let timeout = Duration::from_secs(5);
        live.request(true, false, move |on| {
            calls.send(on).expect("record");
            entered.send(()).expect("entry");
            wait.recv_timeout(timeout).expect("finish");
            State::Failed
        });
        ready.recv_timeout(timeout).expect("running");
        live.request(false, false, |_| unreachable!());
        live.request(true, false, |_| unreachable!());
        assert_eq!(live.status(false), State::Pending);
        finish.send(()).expect("release");
        live.worker.take().expect("worker").join().expect("ended");
        assert_eq!(heard.into_iter().collect::<Vec<_>>(), [true]);
        assert_eq!(live.status(false), State::Failed);
        live.request(true, true, |on| if on { State::On } else { State::Off });
        live.worker.take().expect("worker").join().expect("ended");
        assert_eq!(live.status(false), State::On);
    }

    #[test]
    fn a_change_during_a_slow_operation_runs_on_the_same_worker() {
        let mut live = Live::default();
        let (entered, ready) = channel();
        let (finish, wait) = channel();
        let timeout = Duration::from_secs(5);
        live.request(true, false, move |on| {
            entered.send(on).expect("entry");
            if on {
                wait.recv_timeout(timeout).expect("finish");
                State::On
            } else {
                State::Off
            }
        });
        assert!(ready.recv_timeout(timeout).expect("running"));
        live.request(false, false, |_| unreachable!());
        finish.send(()).expect("release");
        assert!(!ready.recv_timeout(timeout).expect("queued change"));
        drop(live);
    }
}
