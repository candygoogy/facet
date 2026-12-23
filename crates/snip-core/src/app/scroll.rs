//! The App's side of a scrolling capture: starting the session for the part the overlay
//! picked, passing on what the bar says, showing its one-line messages and opening the tall
//! picture in the editor. The session itself runs on its own thread
//! ([`crate::scroll_session`]).

use std::sync::Arc;

use snip_geometry::{Point, Rect};
use snip_render::{ToastKind, ToastSays};
use tracing::{debug, info, warn};

use super::{App, Event};
use crate::scroll_session::{self, Control, NOT_OFFERED, Options, Pick, ScrollEvent, Session};

/// A scrolling capture under way.
pub(super) struct Running {
    session: Session,
    /// Where its messages and its editor go: the picked zone, then the part itself.
    area: Rect,
}

impl App {
    /// Starts scrolling the part under the middle of `zone` (virtual-desktop pixels), with
    /// Facet scrolling first. One run at a time.
    pub(super) fn start_scroll(&mut self, zone: Rect) {
        if self.scroll.is_some() {
            return;
        }
        let middle = Point {
            x: zone.left + (zone.width() / 2) as i32,
            y: zone.top + (zone.height() / 2) as i32,
        };
        let monitor = snip_win::monitors()
            .ok()
            .and_then(|layout| layout.monitor_at(middle).cloned());
        let device = self.overlay.as_mut().and_then(|o| o.device().ok());
        let (Some(monitor), Some(device)) = (monitor, device) else {
            warn!("scroll: no monitor or no device for the pick");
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
            auto: true,
            max_height: self.settings.screenshots.scroll_max_height,
        };
        let pick = Pick {
            zone,
            monitor,
            device,
        };
        match scroll_session::start(pick, options, sink) {
            Some(session) => {
                self.scroll = Some(Running {
                    session,
                    area: zone,
                });
                // Esc is the run's while it lasts.
                self.sync_key_routing();
            }
            None => {
                warn!("scroll: the session's thread did not start");
                self.show_toast(zone, ToastSays::Say(ToastKind::Problem, NOT_OFFERED));
            }
        }
    }

    /// Passes the bar's or the keyboard's word on to the run, if one is under way.
    pub(super) fn tell_scroll(&self, control: Control) {
        if let Some(running) = &self.scroll {
            running.session.tell(control);
        }
    }

    /// One event from the session's thread.
    fn on_scroll_event(&mut self, event: ScrollEvent) {
        let Some(running) = self.scroll.as_mut() else {
            return;
        };
        let area = running.area;
        match event {
            ScrollEvent::Started { crop } => running.area = crop,
            ScrollEvent::Progress { height, mode } => debug!(height, ?mode, "scroll: progress"),
            ScrollEvent::Say(line) => {
                self.show_toast(area, ToastSays::Say(ToastKind::Problem, line));
            }
            ScrollEvent::Ended(outcome) => {
                self.scroll = None;
                self.sync_key_routing();
                info!(end = ?outcome.end, kept = outcome.picture.is_some(), "scroll: over");
                if let Some(line) = outcome.says {
                    self.show_toast(area, ToastSays::Say(ToastKind::Problem, line));
                }
                if let Some(picture) = outcome.picture
                    && let Err(e) = self.open_editor(Arc::new(picture), None, Some(area))
                {
                    warn!("scroll: cannot open the editor: {e}");
                }
            }
        }
    }
}
