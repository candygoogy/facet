//! The App's side of a scrolling capture: starting the session for the part the overlay
//! picked, showing its bar and border, passing on what the bar and the keyboard say, showing
//! its one-line messages and opening the tall picture in the editor. The session itself
//! runs on its own thread ([`crate::scroll_session`]).

use std::sync::Arc;

use snip_geometry::{Point, Rect};
use snip_render::window::transient::FrameWaits;
use snip_render::{ToastKind, ToastSays};
use tracing::{debug, info, warn};
use windows::Win32::Foundation::HANDLE;

use super::{App, Event, scroll_frame::Ready};
use crate::overlay_window::{CloseReason, Overlay};
use crate::scroll_bar_window::ScrollBar;
use crate::scroll_border_window::ScrollBorder;
use crate::scroll_pick::Frame;
use crate::scroll_session::{
    self, Control, FAILED, NOT_OFFERED, Options, Pick, ScrollEvent, Session,
};
use crate::scroll_shield_window::ScrollShield;

/// A scrolling capture: under way, or over with its bar and border still leaving.
pub(super) struct Running {
    pub(super) ready: Option<Ready>,
    /// The session, until it has ended.
    session: Option<Session>,
    /// Before Started the hook consumes Enter without finishing the run.
    pub(super) started: bool,
    /// Where its messages and its editor go: the picked zone, then the part itself.
    area: Rect,
    /// Its bar, from the moment the part is known.
    pub(super) bar: Option<ScrollBar>,
    /// Its border, likewise.
    pub(super) border: Option<ScrollBorder>,
    /// What keeps the page from seeing the pointer while Facet scrolls, likewise.
    shield: Option<ScrollShield>,
    /// Quit was asked while it ran: it was told to end as Done ends it, and what happens
    /// next waits for what it kept.
    quit_asked: bool,
}

impl Running {
    pub(super) fn framed(
        ready: Ready,
        bar: Option<ScrollBar>,
        border: Option<ScrollBorder>,
    ) -> Self {
        Self {
            session: None,
            started: false,
            area: ready.frame.zone,
            ready: Some(ready),
            bar,
            border,
            shield: None,
            quit_asked: false,
        }
    }

    /// A run with no thread behind it, and what its session is told: for the App's tests.
    #[cfg(test)]
    pub(super) fn for_test(zone: Rect) -> (Running, std::sync::mpsc::Receiver<Control>) {
        let (session, heard) = Session::for_test();
        let running = Running {
            ready: None,
            session: Some(session),
            started: true,
            area: zone,
            bar: None,
            border: None,
            shield: None,
            quit_asked: false,
        };
        (running, heard)
    }

    /// The compositor's clock for the bar and the border while they move.
    pub(super) fn frame_waits(&self) -> impl Iterator<Item = FrameWaits> + use<> {
        let bar = self.bar.as_ref().and_then(ScrollBar::frame_waits);
        let border = self.border.as_ref().and_then(ScrollBorder::frame_waits);
        bar.into_iter().chain(border)
    }

    /// The run is over and nothing of it shows any more.
    fn closed(&self) -> bool {
        self.ready.is_none()
            && self.session.is_none()
            && self.bar.as_ref().is_none_or(|b| !b.is_open())
            && self.border.as_ref().is_none_or(|b| !b.is_open())
    }
}

/// What the bar shows for the rows joined so far.
fn bar_state(height: u32, max_height: u32) -> snip_render::ScrollBarState {
    snip_render::ScrollBarState { height, max_height }
}

/// What follows a run that Quit ended: the line to show when it kept a picture (Core then
/// stays, and Quit again closes it), or nothing when it kept none (the quit goes ahead: no
/// line may say that something was kept).
pub(super) fn after_quit_asked(kept: bool) -> Option<&'static str> {
    kept.then_some(crate::scroll_session::QUIT_HELD)
}

/// One toast replaces the previous one. When Quit ends the run, keep the
/// picture's warning in the same line, also for the bar's announcement.
fn end_line(says: Option<&'static str>, quit: bool, kept: bool) -> Option<&'static str> {
    if !quit || !kept {
        return says;
    }
    match says {
        Some(line) => Some(
            snip_render::kept_line(format!("{line}. Quit again to close Facet")).unwrap_or(line),
        ),
        None => after_quit_asked(kept),
    }
}

/// The middle of `r`.
fn middle(r: Rect) -> Point {
    Point {
        x: r.left + (r.width() / 2) as i32,
        y: r.top + (r.height() / 2) as i32,
    }
}

impl App {
    /// A scrolling capture is under way (not merely leaving).
    pub(super) fn scroll_active(&self) -> bool {
        self.scroll
            .as_ref()
            .is_some_and(|r| r.session.is_some() || r.ready.is_some())
    }

    pub(super) fn framing_scroll(&self) -> bool {
        self.scroll.as_ref().is_some_and(|r| r.ready.is_some())
    }

    /// Only the session owns global keys. The waiting bar has ordinary focus.
    pub(super) fn scroll_takes_enter(&self) -> bool {
        self.scroll.as_ref().is_some_and(|r| r.session.is_some())
    }

    /// Windows locked, disconnected, went to sleep, turned the display off or changed the
    /// monitors (`reason`): a scrolling capture under way ends with what it has joined, as
    /// its early stop does, and says so (after the unlock, when it was a lock: toasts are
    /// held until then). Another window coming to the front is no reason.
    pub(super) fn halt_scroll_for(&mut self, reason: CloseReason) {
        if reason == CloseReason::ForegroundChanged || !self.scroll_active() {
            return;
        }
        info!(?reason, "scroll: ends with what it has");
        if self.framing_scroll() {
            self.close_frame(None);
        } else {
            self.tell_scroll(Control::Halt);
        }
    }

    /// Quit was asked while a scrolling capture runs. Quitting would throw the joined part
    /// away (its picture opens in an editor, and Core would be gone). So the run is told to
    /// end as Done ends it, and what follows depends on what it kept ([`after_quit_asked`]):
    /// with a picture, that opens, one line says so and Core stays (Quit again closes it);
    /// with nothing joined yet there is nothing to keep, and the quit goes ahead.
    pub(super) fn keep_scroll_before_quit(&mut self) {
        let Some(running) = self.scroll.as_mut() else {
            return;
        };
        info!("scroll: quit asked during a run; it ends as Done does first");
        running.quit_asked = true;
        self.tell_scroll(Control::Done);
    }

    /// Only Start crosses this boundary. Drop the edge windows before starting.
    pub(super) fn start_scroll(&mut self, frame: Frame) {
        let zone = frame.zone;
        let elapsed = self
            .scroll
            .as_ref()
            .and_then(|r| r.ready.as_ref())
            .map(|r| r.since.elapsed().as_millis());
        let monitor = snip_win::monitors()
            .ok()
            .and_then(|layout| layout.monitor_at(middle(zone)).cloned());
        let device = self.overlay.as_mut().and_then(|o| o.device().ok());
        let (Some(monitor), Some(device)) = (monitor, device) else {
            self.close_frame(None);
            warn!(ms=elapsed,size=?zone.size(),"scroll: no monitor or no device for the pick");
            self.show_toast(zone, ToastSays::Say(ToastKind::Problem, NOT_OFFERED));
            return;
        };
        let mailbox = self.mailbox.clone();
        let sink = move |event: ScrollEvent| {
            mailbox.send(Event::Call(Box::new(move |app: &mut App| {
                app.on_scroll_event(event);
            })));
        };
        let options = Options {
            max_height: self.settings.screenshots.scroll_max_height,
        };
        let pick = Pick {
            area: frame.area,
            frame: zone,
            monitor,
            device,
        };
        // The worker can read the first frame as soon as it starts. Drop
        // all grips and route both keys before giving the page its focus.
        // Leave the visible marks in place until Started or Ended.
        if let Some(r) = self.scroll.as_mut() {
            r.ready = None;
            r.area = zone;
            if let Some(bar) = &r.bar {
                bar.leave();
            }
        }
        self.route_keys(true);
        crate::overlay_window::restore_foreground_window(frame.area.window);
        match scroll_session::start(pick, options, sink) {
            Some(session) => {
                if let Some(r) = self.scroll.as_mut() {
                    r.session = Some(session);
                }
            }
            None => {
                if let Some(border) = self.scroll.as_mut().and_then(|r| r.border.as_mut()) {
                    border.leave();
                }
                self.sync_key_routing();
                warn!(ms=elapsed,size=?zone.size(),"scroll: the session's thread did not start");
                self.show_toast(zone, ToastSays::Say(ToastKind::Problem, NOT_OFFERED));
            }
        }
    }

    /// Passes the bar's or the keyboard's word on to the run, if one is under way.
    pub(super) fn tell_scroll(&self, control: Control) {
        if let Some(session) = self.scroll.as_ref().and_then(|r| r.session.as_ref()) {
            session.tell(control);
        }
    }

    /// One frame of the bar's and the border's motion; once the run is over and both have
    /// left, nothing of it is kept.
    pub(super) fn scroll_on_frame(&mut self, signalled: Option<HANDLE>) {
        let Some(running) = self.scroll.as_mut() else {
            return;
        };
        if let Some(bar) = &running.bar {
            let renderer = self.overlay.as_ref().map(Overlay::renderer);
            bar.on_frame(signalled, renderer.as_deref());
        }
        if let Some(border) = running.border.as_mut() {
            border.on_frame(signalled);
        }
        if running.closed() {
            self.scroll = None;
        }
    }

    /// The bar and the border for the part `crop`, once the session has found it.
    fn show_scroll_chrome(&mut self, crop: Rect) {
        let max_height = self.settings.screenshots.scroll_max_height;
        let Some(running) = self.scroll.as_mut() else {
            return;
        };
        let Some(session) = running.session.as_ref() else {
            return;
        };
        let Some(overlay) = self.overlay.as_ref() else {
            // As below: no bar, no run.
            warn!("scroll: no renderer for the bar");
            session.tell(Control::Cancel);
            let area = running.area;
            self.show_toast(area, ToastSays::Say(ToastKind::Problem, FAILED));
            return;
        };
        let renderer = overlay.renderer();
        // Made before the bar, so that the bar lies above it. Without it the run goes on:
        // what the page shows under a resting pointer is then waited out as a cover.
        let take_over = session.teller();
        let shield = ScrollShield::new(crop, move || take_over(Control::UserScrolled))
            .map_err(|e| warn!("scroll: no pointer shield: {e}"))
            .ok();
        let tell = session.teller();
        match ScrollBar::show(&renderer, crop, bar_state(0, max_height), move |action| {
            if let Some(control) = action.control() {
                tell(control);
            }
        }) {
            Ok(bar) => {
                running.bar = Some(bar);
                if let Some(shield) = &shield {
                    shield.show();
                }
                running.shield = shield;
            }
            Err(e) => {
                // Without its bar a run could not be seen or finished by the
                // mouse: it ends here, and says so.
                warn!("scroll: cannot show the bar: {e}");
                session.tell(Control::Cancel);
                drop(renderer);
                let area = running.area;
                self.show_toast(area, ToastSays::Say(ToastKind::Problem, FAILED));
                return;
            }
        }
        let monitor = snip_win::monitors()
            .ok()
            .and_then(|layout| layout.monitor_at(middle(crop)).cloned());
        if let Some(monitor) = monitor {
            match ScrollBorder::show(&renderer, crop, monitor.bounds, monitor.scale_percent) {
                Ok(border) => running.border = Some(border),
                Err(e) => warn!("scroll: cannot show the border: {e}"),
            }
        }
    }

    /// One event from the session's thread.
    pub(super) fn on_scroll_event(&mut self, event: ScrollEvent) {
        let Some(running) = self.scroll.as_mut() else {
            return;
        };
        if running.session.is_none() {
            return;
        }
        let area = running.area;
        let max_height = self.settings.screenshots.scroll_max_height;
        match event {
            ScrollEvent::Started { crop } => {
                running.area = crop;
                running.started = true;
                self.show_scroll_chrome(crop);
                // Enter is the run's now that its bar shows.
                self.sync_key_routing();
            }
            ScrollEvent::Progress {
                height,

                from,
                top,
                total,
            } => {
                debug!(height, top, total, "scroll: progress");
                if let Some(bar) = &running.bar {
                    bar.update(bar_state(height, max_height));
                }
                if let Some(border) = running.border.as_mut() {
                    border.set_rail(snip_render::ScrollRail {
                        total,
                        from,
                        joined: height,
                        view_top: top,
                        view_height: area.height(),
                    });
                }
            }
            ScrollEvent::Say(line) => {
                if let Some(bar) = &running.bar {
                    bar.say(line);
                }
                self.show_toast(area, ToastSays::Say(ToastKind::Problem, line));
            }
            ScrollEvent::Ended(outcome) => {
                running.session = None;
                running.shield = None;
                let quit_asked = std::mem::take(&mut running.quit_asked);
                let kept = outcome.picture.is_some();
                let line = end_line(outcome.says, quit_asked, kept);
                if let Some(bar) = &running.bar {
                    if let Some(line) = line {
                        bar.say(line);
                    }
                    bar.leave();
                }
                if let Some(border) = running.border.as_mut() {
                    border.leave();
                }
                if running.closed() {
                    self.scroll = None;
                }
                self.sync_key_routing();
                info!(end = ?outcome.end, kept, "scroll: over");
                if let Some(line) = line {
                    self.show_toast(area, ToastSays::Say(ToastKind::Problem, line));
                }
                if let Some(picture) = outcome.picture
                    && let Err(e) = self.open_editor(Arc::new(picture), None, Some(area))
                {
                    warn!("scroll: cannot open the editor: {e}");
                }
                if quit_asked && !kept {
                    self.ask_unsaved_editors(true);
                }
            }
        }
    }
}

#[test]
fn quitting_does_not_replace_the_scroll_warning() {
    let warning = crate::scroll_session::HELD_BACK;
    let line = end_line(Some(warning), true, true).unwrap();
    assert!(line.starts_with(warning));
    assert!(line.ends_with("Quit again to close Facet"));
    assert_eq!(end_line(Some(warning), false, true), Some(warning));
    assert_eq!(end_line(None, true, false), None);
}
