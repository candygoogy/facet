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

use super::{App, Event};
use crate::scroll_bar_window::{BarAction, ScrollBar};
use crate::scroll_border_window::ScrollBorder;
use crate::scroll_session::{
    self, Control, Mode, NOT_OFFERED, Options, Pick, ScrollEvent, Session,
};

/// A scrolling capture: under way, or over with its bar and border still leaving.
pub(super) struct Running {
    /// The session, until it has ended.
    session: Option<Session>,
    /// Where its messages and its editor go: the picked zone, then the part itself.
    area: Rect,
    /// Its bar, from the moment the part is known.
    bar: Option<ScrollBar>,
    /// Its border, likewise.
    border: Option<ScrollBorder>,
}

impl Running {
    /// The compositor's clock for the bar and the border while they move.
    pub(super) fn frame_waits(&self) -> impl Iterator<Item = FrameWaits> + use<> {
        let bar = self.bar.as_ref().and_then(ScrollBar::frame_waits);
        let border = self.border.as_ref().and_then(ScrollBorder::frame_waits);
        bar.into_iter().chain(border)
    }

    /// The run is over and nothing of it shows any more.
    fn closed(&self) -> bool {
        self.session.is_none()
            && self.bar.as_ref().is_none_or(|b| !b.is_open())
            && self.border.as_ref().is_none_or(|b| !b.is_open())
    }
}

/// What the bar shows for `height` rows joined while `mode` moves the page.
fn bar_state(height: u32, mode: Mode, max_height: u32) -> snip_render::ScrollBarState {
    snip_render::ScrollBarState {
        height,
        who: match mode {
            Mode::Auto => snip_render::ScrollWho::Facet,
            Mode::Hand => snip_render::ScrollWho::Hand,
            Mode::Waiting => snip_render::ScrollWho::Waiting,
        },
        max_height,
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
        self.scroll.as_ref().is_some_and(|r| r.session.is_some())
    }

    /// Starts scrolling the part under the middle of `zone` (virtual-desktop pixels), with
    /// Facet scrolling first. One run at a time.
    pub(super) fn start_scroll(&mut self, zone: Rect) {
        if self.scroll_active() {
            return;
        }
        let monitor = snip_win::monitors()
            .ok()
            .and_then(|layout| layout.monitor_at(middle(zone)).cloned());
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
                // A bar and border still leaving from the run before go at once.
                self.scroll = Some(Running {
                    session: Some(session),
                    area: zone,
                    bar: None,
                    border: None,
                });
                // Esc and Enter are the run's while it lasts.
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
            bar.on_frame(signalled);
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
            warn!("scroll: no renderer for the bar");
            return;
        };
        let renderer = overlay.renderer();
        let tell = session.teller();
        match ScrollBar::show(
            &renderer,
            crop,
            bar_state(0, Mode::Auto, max_height),
            move |action| {
                tell(match action {
                    BarAction::ToggleAuto => Control::ToggleAuto,
                    BarAction::Done => Control::Done,
                    BarAction::Cancel => Control::Cancel,
                    BarAction::UserScrolled => Control::UserScrolled,
                });
            },
        ) {
            Ok(bar) => running.bar = Some(bar),
            Err(e) => warn!("scroll: cannot show the bar: {e}"),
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
    fn on_scroll_event(&mut self, event: ScrollEvent) {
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
                self.show_scroll_chrome(crop);
            }
            ScrollEvent::Progress {
                height,
                mode,
                from,
                top,
                total,
            } => {
                debug!(height, ?mode, top, total, "scroll: progress");
                if let Some(bar) = &running.bar {
                    bar.update(bar_state(height, mode, max_height));
                }
                if let Some(border) = running.border.as_mut() {
                    border.set_rail(snip_render::ScrollRail {
                        total,
                        from,
                        joined: height,
                        view_top: top,
                        view_height: area.height(),
                        waiting: mode == Mode::Waiting,
                    });
                }
            }
            ScrollEvent::Say(line) => {
                self.show_toast(area, ToastSays::Say(ToastKind::Problem, line));
            }
            ScrollEvent::Ended(outcome) => {
                running.session = None;
                if let Some(bar) = &running.bar {
                    bar.leave();
                }
                if let Some(border) = running.border.as_mut() {
                    border.leave();
                }
                if running.closed() {
                    self.scroll = None;
                }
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
