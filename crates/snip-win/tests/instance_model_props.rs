//! Pure abstract state-machine property tests modeling `snip_win::instance`'s two-process
//! startup/shutdown race protocol:
//! - Named mutex claim (`try_claim_mutex`)
//! - Hidden message-window registration (`InstanceGuard::start` / `create_window`)
//! - Graceful shutdown (`InstanceGuard::drop`: window closes before mutex handle is dropped)
//! - Process crash (OS closes window and frees mutex atomically)
//! - Later-launch retry loop (`single_instance`: retry mutex claim + `FindWindowExW` +
//!   `send_to_window` until `FIND_TIMEOUT`)
//! - Non-blocking probe (`forward_to_running`)

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pid {
    A,
    B,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcState {
    /// Has not called `single_instance` yet.
    NotStarted,
    /// Inside `single_instance` loop, waiting to claim mutex or forward to window.
    Polling { ticks: u32 },
    /// `try_claim_mutex` succeeded; `window_thread` has not finished `create_window` yet.
    ClaimedMutex,
    /// `Launch::First`: mutex held and `HWND_MESSAGE` window is open and accepting `WM_COPYDATA`.
    Registered { received: Vec<Vec<String>> },
    /// `InstanceGuard::drop` in progress: window closed (stops accepting `WM_COPYDATA`), mutex
    /// still held until thread join finishes and `_mutex` drops.
    ClosingWindow { received: Vec<Vec<String>> },
    /// `Launch::Forwarded`: delivered args to the running copy and exited cleanly.
    Forwarded,
    /// `single_instance` failed after exhausting `FIND_TIMEOUT` (timeout or send error).
    TimedOut,
    /// Exited cleanly after being `First`, or crashed (holds neither mutex nor window).
    Exited { received: Vec<Vec<String>> },
}

impl ProcState {
    fn is_active_first(&self) -> bool {
        matches!(
            self,
            ProcState::ClaimedMutex
                | ProcState::Registered { .. }
                | ProcState::ClosingWindow { .. }
        )
    }

    fn is_terminal(&self) -> bool {
        matches!(
            self,
            ProcState::Forwarded | ProcState::TimedOut | ProcState::Exited { .. }
        )
    }
}

/// Pure model of Windows kernel mutex + `HWND_MESSAGE` window + two racing processes.
#[derive(Debug, Clone)]
struct InstanceModel {
    mutex_owner: Option<Pid>,
    window_owner: Option<Pid>,
    deadline_ticks: u32,
    a: ProcState,
    b: ProcState,
    args_a: Vec<String>,
    args_b: Vec<String>,
}

impl InstanceModel {
    fn new(deadline_ticks: u32, args_a: Vec<String>, args_b: Vec<String>) -> Self {
        InstanceModel {
            mutex_owner: None,
            window_owner: None,
            deadline_ticks,
            a: ProcState::NotStarted,
            b: ProcState::NotStarted,
            args_a,
            args_b,
        }
    }

    fn proc(&self, pid: Pid) -> &ProcState {
        match pid {
            Pid::A => &self.a,
            Pid::B => &self.b,
        }
    }

    fn proc_mut(&mut self, pid: Pid) -> &mut ProcState {
        match pid {
            Pid::A => &mut self.a,
            Pid::B => &mut self.b,
        }
    }

    fn args(&self, pid: Pid) -> Vec<String> {
        match pid {
            Pid::A => self.args_a.clone(),
            Pid::B => self.args_b.clone(),
        }
    }

    /// Models one iteration of `single_instance`'s loop for `pid`.
    /// If `send_races_close` is true and the window is found, simulates `send_to_window` failing
    /// because the owner closed its window mid-send (`WM_COPYDATA` failure).
    fn step_launch(&mut self, pid: Pid, send_races_close: bool) {
        let ticks = match *self.proc(pid) {
            ProcState::NotStarted => 0,
            ProcState::Polling { ticks } => ticks,
            _ => return,
        };

        // 1. `try_claim_mutex`: succeeds atomically if no process currently holds the mutex.
        if self.mutex_owner.is_none() {
            self.mutex_owner = Some(pid);
            *self.proc_mut(pid) = ProcState::ClaimedMutex;
            return;
        }

        // 2. `instance_window`: look up the running copy's `HWND_MESSAGE` window.
        if let Some(owner) = self.window_owner {
            if !send_races_close {
                let args = self.args(pid);
                if let ProcState::Registered { received } = self.proc_mut(owner) {
                    received.push(args);
                    *self.proc_mut(pid) = ProcState::Forwarded;
                    return;
                }
            }
            // `send_to_window` returned `Err`: fail if deadline reached, else sleep & retry.
            if ticks >= self.deadline_ticks {
                *self.proc_mut(pid) = ProcState::TimedOut;
            } else {
                *self.proc_mut(pid) = ProcState::Polling { ticks: ticks + 1 };
            }
            return;
        }

        // 3. Mutex held, window absent (owner is still starting or already closing).
        if ticks >= self.deadline_ticks {
            *self.proc_mut(pid) = ProcState::TimedOut;
        } else {
            *self.proc_mut(pid) = ProcState::Polling { ticks: ticks + 1 };
        }
    }

    /// Models `window_thread` completing `create_window` and sending `Ok(hwnd)` back to
    /// `InstanceGuard::start`.
    fn register_window(&mut self, pid: Pid) {
        if matches!(self.proc(pid), ProcState::ClaimedMutex) {
            self.window_owner = Some(pid);
            *self.proc_mut(pid) = ProcState::Registered {
                received: Vec::new(),
            };
        }
    }

    /// Models `InstanceGuard::drop` posting `WM_CLOSE` (window destroyed while `_mutex` is still
    /// held until the window thread joins).
    fn begin_graceful_exit(&mut self, pid: Pid) {
        if let ProcState::Registered { received } = self.proc_mut(pid) {
            let taken = std::mem::take(received);
            if self.window_owner == Some(pid) {
                self.window_owner = None;
            }
            *self.proc_mut(pid) = ProcState::ClosingWindow { received: taken };
        }
    }

    /// Models `InstanceGuard::drop` finishing `thread.join()` and dropping `_mutex`.
    fn finish_graceful_exit(&mut self, pid: Pid) {
        if let ProcState::ClosingWindow { received } = self.proc_mut(pid) {
            let taken = std::mem::take(received);
            if self.mutex_owner == Some(pid) {
                self.mutex_owner = None;
            }
            *self.proc_mut(pid) = ProcState::Exited { received: taken };
        }
    }

    /// Models a sudden process crash: Windows closes the window and frees the mutex handle
    /// atomically from any active `First` state.
    fn crash(&mut self, pid: Pid) {
        let taken = match self.proc_mut(pid) {
            ProcState::ClaimedMutex => Vec::new(),
            ProcState::Registered { received } | ProcState::ClosingWindow { received } => {
                std::mem::take(received)
            }
            _ => return,
        };
        if self.window_owner == Some(pid) {
            self.window_owner = None;
        }
        if self.mutex_owner == Some(pid) {
            self.mutex_owner = None;
        }
        *self.proc_mut(pid) = ProcState::Exited { received: taken };
    }

    /// Models `forward_to_running(name, args)` (non-blocking fallback IPC probe).
    fn forward_to_running(&mut self, args: Vec<String>) -> Result<bool, &'static str> {
        if self.mutex_owner.is_none() {
            return Ok(false);
        }
        let Some(owner) = self.window_owner else {
            return Ok(false);
        };
        if let ProcState::Registered { received } = self.proc_mut(owner) {
            received.push(args);
            Ok(true)
        } else {
            Err("window gone mid-send")
        }
    }

    /// Core global invariants that must hold after every single transition.
    fn check_invariants(&self) -> Result<(), String> {
        // (1) At most one process is ever active as `First` simultaneously.
        if self.a.is_active_first() && self.b.is_active_first() {
            return Err(format!(
                "both A and B active as First: A={:?}, B={:?}",
                self.a, self.b
            ));
        }
        // (2) Active `First` matches mutex ownership exactly.
        let expected_mutex = if self.a.is_active_first() {
            Some(Pid::A)
        } else if self.b.is_active_first() {
            Some(Pid::B)
        } else {
            None
        };
        if self.mutex_owner != expected_mutex {
            return Err(format!(
                "mutex_owner {:?} != expected {:?}",
                self.mutex_owner, expected_mutex
            ));
        }
        // (3) Window owner, when present, must be `Registered` and must own the mutex.
        if let Some(w) = self.window_owner {
            if self.mutex_owner != Some(w) {
                return Err(format!(
                    "window owner {w:?} does not own mutex {:?}",
                    self.mutex_owner
                ));
            }
            if !matches!(self.proc(w), ProcState::Registered { .. }) {
                return Err(format!(
                    "window owner {w:?} is not Registered: {:?}",
                    self.proc(w)
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum Event {
    StepA { send_races_close: bool },
    StepB { send_races_close: bool },
    Register(Pid),
    BeginExit(Pid),
    FinishExit(Pid),
    Crash(Pid),
    ProbeForward,
}

fn pid_strategy() -> impl Strategy<Value = Pid> {
    prop_oneof![Just(Pid::A), Just(Pid::B)]
}

fn event_strategy() -> impl Strategy<Value = Event> {
    prop_oneof![
        3 => any::<bool>().prop_map(|send_races_close| Event::StepA { send_races_close }),
        3 => any::<bool>().prop_map(|send_races_close| Event::StepB { send_races_close }),
        2 => pid_strategy().prop_map(Event::Register),
        1 => pid_strategy().prop_map(Event::BeginExit),
        1 => pid_strategy().prop_map(Event::FinishExit),
        1 => pid_strategy().prop_map(Event::Crash),
        1 => Just(Event::ProbeForward),
    ]
}

proptest! {
    /// Safety invariant (a): over arbitrary interleavings of two racing processes and IPC probes,
    /// at most one process is ever active as `First` simultaneously, and mutex/window ownership
    /// remain consistent at every step.
    #[test]
    fn at_most_one_active_first_under_arbitrary_interleavings(
        deadline in 1u32..=12,
        events in prop::collection::vec(event_strategy(), 1..=60),
    ) {
        let mut model = InstanceModel::new(
            deadline,
            vec!["capture".to_owned()],
            vec!["settings".to_owned()],
        );
        for ev in events {
            match ev {
                Event::StepA { send_races_close } => model.step_launch(Pid::A, send_races_close),
                Event::StepB { send_races_close } => model.step_launch(Pid::B, send_races_close),
                Event::Register(p) => model.register_window(p),
                Event::BeginExit(p) => model.begin_graceful_exit(p),
                Event::FinishExit(p) => model.finish_graceful_exit(p),
                Event::Crash(p) => model.crash(p),
                Event::ProbeForward => {
                    let was_registered = model.window_owner.is_some();
                    let res = model.forward_to_running(vec!["home".to_owned()]);
                    prop_assert_eq!(res, Ok(was_registered));
                }
            }
            prop_assert!(
                model.check_invariants().is_ok(),
                "{:?}",
                model.check_invariants()
            );
        }
    }

    /// Liveness invariant (b): if process A is exiting or crashes before B exhausts its deadline
    /// (whether A was still starting, registered, or closing its window), B promotes cleanly to
    /// `First` and becomes the sole owner.
    #[test]
    fn b_promotes_to_first_when_a_exits_before_deadline(
        deadline in 2u32..=15,
        a_started_registered in any::<bool>(),
        a_graceful in any::<bool>(),
        b_polls_before_a_closes in 0u32..=14,
        b_polls_during_close in 0u32..=14,
    ) {
        let mut model = InstanceModel::new(deadline, vec![], vec!["capture".to_owned()]);
        model.step_launch(Pid::A, false);
        if a_started_registered {
            model.register_window(Pid::A);
        }

        // Constrain total polls before A drops the mutex to strictly less than `deadline`.
        let pre_close = b_polls_before_a_closes % deadline;
        let max_during = (deadline - 1).saturating_sub(pre_close);
        let during_close = if max_during == 0 {
            0
        } else {
            b_polls_during_close % (max_during + 1)
        };

        // B polls while A still holds the mutex (if A is registered, simulate send racing close).
        for _ in 0..pre_close {
            model.step_launch(Pid::B, true);
            prop_assert!(model.check_invariants().is_ok());
        }

        if a_graceful && a_started_registered {
            // A closes its window first while still holding the mutex.
            model.begin_graceful_exit(Pid::A);
            prop_assert!(model.check_invariants().is_ok());
            for _ in 0..during_close {
                model.step_launch(Pid::B, false);
                prop_assert!(model.check_invariants().is_ok());
            }
            model.finish_graceful_exit(Pid::A);
        } else {
            model.crash(Pid::A);
        }
        prop_assert!(model.check_invariants().is_ok());

        // Next poll from B must claim the mutex and promote to `First`.
        model.step_launch(Pid::B, false);
        prop_assert!(matches!(model.b, ProcState::ClaimedMutex));
        model.register_window(Pid::B);
        prop_assert!(
            matches!(model.b, ProcState::Registered { .. }),
            "expected B Registered, got {:?}",
            model.b
        );
        prop_assert_eq!(model.mutex_owner, Some(Pid::B));
        prop_assert_eq!(model.window_owner, Some(Pid::B));
        prop_assert!(model.check_invariants().is_ok());
    }

    /// Liveness invariant (c): if A claims the mutex and registers before B's deadline and stays
    /// registered, B forwards its exact arguments cleanly and exits while A stays `First`.
    #[test]
    fn b_forwards_cleanly_when_a_stays_registered(
        deadline in 2u32..=15,
        b_polls_before_register in 0u32..=14,
        args_b in prop::collection::vec("[a-z0-9-]{1,12}", 0..=4),
    ) {
        let mut model = InstanceModel::new(deadline, vec![], args_b.clone());
        model.step_launch(Pid::A, false);
        let early_polls = b_polls_before_register % deadline;
        for _ in 0..early_polls {
            model.step_launch(Pid::B, false);
            prop_assert!(
                matches!(model.b, ProcState::Polling { .. }),
                "expected B Polling, got {:?}",
                model.b
            );
            prop_assert!(model.check_invariants().is_ok());
        }

        // A finishes creating its message window and stays alive.
        model.register_window(Pid::A);
        prop_assert!(model.check_invariants().is_ok());

        // B's next step finds A's window and forwards cleanly.
        model.step_launch(Pid::B, false);
        prop_assert_eq!(&model.b, &ProcState::Forwarded);
        prop_assert_eq!(model.mutex_owner, Some(Pid::A));
        prop_assert_eq!(model.window_owner, Some(Pid::A));
        let ProcState::Registered { received } = &model.a else {
            return Err(TestCaseError::fail(format!(
                "A should remain Registered: {:?}",
                model.a
            )));
        };
        prop_assert_eq!(received, &vec![args_b]);
        prop_assert!(model.check_invariants().is_ok());
    }

    /// Bounded waiting: if A stalls holding the mutex without registering a window (or stuck in
    /// `ClosingWindow`) past B's deadline, B terminates cleanly with `TimedOut` and never steals
    /// `First`.
    #[test]
    fn b_times_out_when_a_stalls_past_deadline(
        deadline in 1u32..=12,
        stall_in_closing in any::<bool>(),
    ) {
        let mut model = InstanceModel::new(deadline, vec![], vec!["quit".to_owned()]);
        model.step_launch(Pid::A, false);
        if stall_in_closing {
            model.register_window(Pid::A);
            model.begin_graceful_exit(Pid::A);
        }

        for _ in 0..=deadline {
            model.step_launch(Pid::B, false);
            prop_assert!(model.check_invariants().is_ok());
        }
        prop_assert_eq!(&model.b, &ProcState::TimedOut);
        prop_assert_eq!(model.mutex_owner, Some(Pid::A));
    }

    /// Symmetric cold-start race: when A and B launch simultaneously without crashing, arbitrary
    /// fair interleavings always produce exactly one `First` (holding mutex + window) and one
    /// `Forwarded` whose exact arguments reached the winner.
    #[test]
    fn symmetric_cold_start_yields_exactly_one_first_and_one_forwarded(
        schedule in prop::collection::vec(pid_strategy(), 1..=30),
        args_a in prop::collection::vec("[a-z]{1,8}", 0..=3),
        args_b in prop::collection::vec("[a-z]{1,8}", 0..=3),
    ) {
        let mut model = InstanceModel::new(40, args_a.clone(), args_b.clone());
        for pid in schedule {
            match model.proc(pid) {
                ProcState::NotStarted | ProcState::Polling { .. } => {
                    model.step_launch(pid, false);
                }
                ProcState::ClaimedMutex => model.register_window(pid),
                _ => {}
            }
            prop_assert!(model.check_invariants().is_ok());
        }
        // Drive both processes fairly to completion without crashes.
        for _ in 0..10 {
            for pid in [Pid::A, Pid::B] {
                match model.proc(pid) {
                    ProcState::NotStarted | ProcState::Polling { .. } => {
                        model.step_launch(pid, false);
                    }
                    ProcState::ClaimedMutex => model.register_window(pid),
                    _ => {}
                }
                prop_assert!(model.check_invariants().is_ok());
            }
            if !matches!(model.a, ProcState::NotStarted | ProcState::Polling { .. } | ProcState::ClaimedMutex)
                && !matches!(model.b, ProcState::NotStarted | ProcState::Polling { .. } | ProcState::ClaimedMutex)
            {
                break;
            }
        }

        match (&model.a, &model.b) {
            (ProcState::Registered { received }, ProcState::Forwarded) => {
                prop_assert_eq!(received, &vec![args_b]);
                prop_assert_eq!(model.mutex_owner, Some(Pid::A));
                prop_assert!(!model.a.is_terminal() && model.b.is_terminal());
            }
            (ProcState::Forwarded, ProcState::Registered { received }) => {
                prop_assert_eq!(received, &vec![args_a]);
                prop_assert_eq!(model.mutex_owner, Some(Pid::B));
                prop_assert!(model.a.is_terminal() && !model.b.is_terminal());
            }
            other => {
                prop_assert!(false, "expected one Registered and one Forwarded, got {other:?}");
            }
        }
    }
}
