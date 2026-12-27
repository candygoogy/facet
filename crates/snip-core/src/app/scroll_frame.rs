//! The page stays live between selection and Start. The marks are click-through.
//! Eight thin input windows cover just the edges, below the Start bar.
use std::time::Instant;

use snip_geometry::{Handle, Point, Rect, dip_to_px};
use snip_render::{Renderer, ToastKind, ToastSays};
use snip_win::WinError;
use tracing::{info, warn};

use super::{App, Event, scroll::Running};
use crate::overlay_window::HANDLE_REACH_DIP;
use crate::scroll_bar_window::{BarAction, ScrollBar};
use crate::scroll_border_window::ScrollBorder;
use crate::scroll_pick::{Frame, middle};
use crate::scroll_session::{Control, FAILED};
use crate::scroll_shield_window::{EdgeEvent, ScrollShield};

const CHANGED: &str = "The window moved, changed size or closed. Pick the part again";

pub(super) struct Ready {
    pub frame: Frame,
    pub since: Instant,
    edges: Vec<ScrollShield>,
    pub drag: Option<(Handle, Point, Rect)>,
}

fn edges(f: Frame) -> [(Handle, Rect); 8] {
    use Handle::*;
    let z = f.zone;
    let d = dip_to_px(HANDLE_REACH_DIP, f.scale).min((z.width().min(z.height()) / 3) as i32);
    let [l, t, r, b] = [z.left, z.top, z.right, z.bottom];
    let edge = |h, left, top, right, bottom| {
        (
            h,
            Rect {
                left,
                top,
                right,
                bottom,
            },
        )
    };
    [
        edge(NW, l - d, t - d, l + d, t + d),
        edge(N, l + d, t - d, r - d, t + d),
        edge(NE, r - d, t - d, r + d, t + d),
        edge(W, l - d, t + d, l + d, b - d),
        edge(E, r - d, t + d, r + d, b - d),
        edge(SW, l - d, b - d, l + d, b + d),
        edge(S, l + d, b - d, r - d, b + d),
        edge(SE, r - d, b - d, r + d, b + d),
    ]
}

impl App {
    pub(super) fn frame_scroll(&mut self, frame: Frame) {
        if self.scroll_active() {
            return;
        }
        let zone = frame.zone;
        let began = Instant::now();
        if !frame.still_there() {
            warn!(ms=began.elapsed().as_millis(),size=?zone.size(),"scroll: window changed before framing");
            self.show_toast(zone, ToastSays::Say(ToastKind::Problem, CHANGED));
            return;
        }
        let made = self
            .overlay
            .as_ref()
            .map(|overlay| self.make_frame(frame, &overlay.renderer()));
        match made {
            Some(Ok(running)) => {
                self.scroll = Some(running);
                self.sync_key_routing();
            }
            error => {
                warn!(ms=began.elapsed().as_millis(),size=?zone.size(),why=?error.and_then(Result::err),"scroll: could not show the frame");
                self.show_toast(zone, ToastSays::Say(ToastKind::Problem, FAILED));
            }
        }
    }

    fn make_frame(&self, frame: Frame, renderer: &Renderer) -> Result<Running, WinError> {
        let zone = frame.zone;
        let monitors = snip_win::monitors()?;
        let monitor = monitors
            .monitor_at(middle(zone))
            .ok_or_else(|| WinError::new("scroll: monitor gone", 0))?;
        let since = Instant::now();
        let mut grips = Vec::with_capacity(8);
        let focus = std::rc::Rc::new(std::cell::Cell::new(0isize));
        for (h, r) in edges(frame) {
            let mailbox = self.mailbox.clone();
            let start_bar = focus.clone();
            grips.push(ScrollShield::edge(r, h, move |event| {
                if matches!(event, EdgeEvent::Down(_)) {
                    // A background window can only capture within its bounds.
                    // Give our thread the foreground before SetCapture.
                    crate::overlay_window::restore_foreground_window(start_bar.get());
                }
                mailbox.send(Event::Call(Box::new(move |app: &mut App| {
                    if let Some(r) = &mut app.scroll
                        && let (Some(ready), Some(bar), Some(border)) =
                            (&mut r.ready, &r.bar, &mut r.border)
                        && ready.since == since
                    {
                        if let Err(e) = ready.adjust(h, event, bar, border) {
                            warn!("scroll: could not resize frame: {e}");
                            app.close_frame(Some(FAILED));
                        }
                    }
                })));
            })?);
        }
        let d = snip_render::selection_marks_reach(frame.scale);
        let layer = Rect {
            left: (frame.bounds.left - d).max(monitor.bounds.left),
            top: (frame.bounds.top - d).max(monitor.bounds.top),
            right: (frame.bounds.right + d).min(monitor.bounds.right),
            bottom: (frame.bounds.bottom + d).min(monitor.bounds.bottom),
        };
        let border = ScrollBorder::before_start(renderer, zone, layer, frame.scale)?;
        let mailbox = self.mailbox.clone();
        let bar = ScrollBar::before_start(renderer, zone, move |action| {
            mailbox.send(Event::Call(Box::new(move |app: &mut App| {
                if app
                    .scroll
                    .as_ref()
                    .and_then(|r| r.ready.as_ref())
                    .is_some_and(|r| r.since == since)
                {
                    app.scroll_action(action);
                }
            })));
        })?;
        focus.set(bar.hwnd().0 as isize);
        for grip in &grips {
            grip.show();
        }
        bar.say("Scrolling capture. Start with Enter or cancel with Escape");
        Ok(Running::framed(
            Ready {
                frame,
                since,
                edges: grips,
                drag: None,
            },
            Some(bar),
            Some(border),
        ))
    }

    pub(super) fn scroll_action(&mut self, action: BarAction) {
        let Some(ready) = self.scroll.as_ref().and_then(|r| r.ready.as_ref()) else {
            if let Some(control) = action.control() {
                self.tell_scroll(control);
            }
            return;
        };
        let frame = ready.frame;
        if action == BarAction::Cancel {
            self.close_frame(None);
        } else if !frame.still_there() {
            info!(size=?frame.zone.size(),ms=ready.since.elapsed().as_millis(),"scroll: window changed while framing");
            self.close_frame(Some(CHANGED));
        } else if action == BarAction::Start && ready.drag.is_none() {
            self.start_scroll(frame);
        }
    }

    pub(super) fn close_frame(&mut self, line: Option<&'static str>) {
        self.leave_frame(line);
        self.sync_key_routing();
    }

    fn leave_frame(&mut self, line: Option<&'static str>) {
        let Some(r) = self.scroll.as_mut() else {
            return;
        };
        let Some(ready) = r.ready.take() else { return };
        if let Some(bar) = &r.bar {
            if let Some(text) = line {
                bar.say(text);
            }
            bar.leave();
        }
        if let Some(border) = &mut r.border {
            border.leave();
        }
        if let Some(text) = line {
            self.show_toast(ready.frame.zone, ToastSays::Say(ToastKind::Problem, text));
        }
    }
}

impl Ready {
    #[cfg(test)]
    pub(super) fn for_test(zone: Rect) -> Self {
        let area = snip_capture::scroll_areas::ScrollArea {
            window: 0,
            pid: 1,
            owner: 3,
            rect: zone,
            percent: 0.,
            view: 10.,
            depth: 1,
        };
        Self {
            frame: Frame {
                area,
                window: crate::scroll_pick::WindowStamp {
                    pid: 1,
                    bounds: zone,
                },
                min_height: 64,
                bounds: zone,
                zone,
                scale: 100,
            },
            edges: Vec::new(),
            drag: None,
            since: Instant::now(),
        }
    }

    fn resize(&mut self, grip: Handle, event: EdgeEvent) {
        match event {
            EdgeEvent::Down(at) => self.drag = Some((grip, at, self.frame.zone)),
            EdgeEvent::Lost => self.drag = None,
            EdgeEvent::Move(at) | EdgeEvent::Up(at) => {
                if let Some((handle, start, original)) = self.drag {
                    self.frame.resize(handle, start, at, original);
                }
                if matches!(event, EdgeEvent::Up(_)) {
                    self.drag = None;
                }
            }
        }
    }

    fn adjust(
        &mut self,
        grip: Handle,
        event: EdgeEvent,
        bar: &ScrollBar,
        border: &mut ScrollBorder,
    ) -> Result<(), WinError> {
        let old = self.frame.zone;
        self.resize(grip, event);
        let zone = self.frame.zone;
        if old != zone {
            for (grip, (_, rect)) in self.edges.iter().zip(edges(self.frame)) {
                grip.follow(rect)?;
            }
            border.follow(zone);
            bar.follow(zone)?;
        }
        Ok(())
    }
}

impl BarAction {
    pub(super) fn control(self) -> Option<Control> {
        match self {
            Self::Cancel => Some(Control::Cancel),
            Self::Done => Some(Control::Done),
            Self::UserScrolled => Some(Control::UserScrolled),
            Self::CheckFrame | Self::Start => None,
        }
    }
}

#[test]
fn resize_ends_at_button_up_even_with_a_later_move() {
    let zone = Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    let mut ready = Ready::for_test(zone);
    let at = |x| Point { x, y: 200 };
    for event in [
        EdgeEvent::Down(at(0)),
        EdgeEvent::Move(at(50)),
        EdgeEvent::Up(at(90)),
        EdgeEvent::Move(at(220)),
    ] {
        ready.resize(Handle::W, event);
    }
    assert_eq!(ready.frame.zone.left, 90);
    assert!(ready.drag.is_none());
}
