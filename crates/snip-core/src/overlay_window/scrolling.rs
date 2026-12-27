//! Scrolling owns its own hover. The only thing shared with zones is the selection
//! rectangle that the overlay already knows how to light, hold and turn into a drag.
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use snip_capture::scroll_areas::{
    ASK_AGAIN as RETRY, NoArea, ScrollArea, innermost, min_frame_height, scroll_areas,
};
use snip_geometry::{Mode, Point, Rect, WindowInfo};
use snip_win::announce::{self, Urgency};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{OverlayResult, State, over_capture_bar};
use crate::scroll_pick::{Frame, WindowStamp, middle, window_stamp};

#[derive(Default)]
pub(super) struct Picker {
    pub(super) scroll_worker: Option<Worker>,
    pub(super) scrolling_next: bool,
    pub(super) last_scrolling: Option<bool>,
    pub(super) scroll_hint_shown: u8,
    pub(super) scroll_hint_changed: Option<u8>,
}

pub(super) const TIMER: usize = 0x534E_5343;
// Chromium can list an outer area several seconds before its children.
const COLD: Duration = Duration::from_secs(8);
const PICK_WAIT: Duration = Duration::from_millis(1600);
const HOW: &str = "Click the part to capture. Facet scrolls it for you";
const WAIT: &str = "Looking for a scrolling area…";
const NONE: &str = "Facet can’t scroll this part";
const SLOW: &str = "The app hasn’t reported a scrolling area yet";

type Areas = Result<Vec<ScrollArea>, NoArea>;
struct Answer {
    id: isize,
    window: Option<WindowStamp>,
    areas: Areas,
    took: Duration,
}

// A single worker for the overlay's lifetime. Each hover owns its reply
// channel. A cancelled hover cannot enqueue more work or leak a late reply.
#[derive(Clone)]
pub(super) struct Worker(mpsc::SyncSender<(isize, Sender<Answer>)>);

impl Worker {
    fn start() -> Option<Self> {
        let (ask, requests) = mpsc::sync_channel::<(isize, Sender<Answer>)>(0);
        std::thread::Builder::new()
            .name("scroll areas".into())
            .spawn(move || {
                for (id, reply) in requests {
                    let start = Instant::now();
                    let window = window_stamp(id);
                    let areas = window.ok_or(NoArea::Gone).and_then(|_| scroll_areas(id));
                    let _ = reply.send(Answer {
                        id,
                        window,
                        areas,
                        took: start.elapsed(),
                    });
                }
            })
            .map_err(|e| tracing::warn!("scroll: finder worker failed: {e}"))
            .ok()?;
        Some(Self(ask))
    }
}

struct Listing {
    answer: Answer,
    retry: Instant,
    cold_until: Instant,
    misses: u32,
}

fn same(a: Frame, b: Frame) -> bool {
    a.window == b.window
        && a.area.window == b.area.window
        && a.area.pid == b.area.pid
        && a.area.owner == b.area.owner
        && a.zone == b.zone
}

#[derive(Clone, Copy)]
struct Pick {
    point: Point,
    drawn: Option<Rect>,
    since: Instant,
}

#[derive(Default)]
pub(super) struct Hover {
    // Keep Rectangle's provider session and mute intact. The early list
    // can be polled even before begin_zones, including with zones off.
    pub(super) paused: super::ZoneHover,
    timer: Option<PollTimer>,
    worker: Option<Worker>,
    windows: Option<Vec<WindowInfo>>,
    asking: Option<Receiver<Answer>>,
    listings: std::collections::HashMap<isize, Listing>,
    last_point: Option<Point>,
    shown: Option<Frame>,
    seen: Option<Instant>,
    heights: Vec<(u32, u32)>,
    pending: Option<Pick>,
    lit: Option<(Point, Frame)>,
    pub(super) press: Option<Point>,
}

struct PollTimer(HWND);
impl Drop for PollTimer {
    fn drop(&mut self) {
        // SAFETY: the session owns this timer on its own window.
        let _ = unsafe { KillTimer(Some(self.0), TIMER) };
    }
}

impl Hover {
    pub(super) fn press(&mut self, point: Point, selection: &mut snip_geometry::Selection) {
        self.press = Some(point);
        // Keep the submitted highlight on screen for this press. Otherwise a
        // new listing can paint during the press, when submissions are frozen,
        // and leave nothing to repaint (or confirm) after release.
        if let Some(shown) = self.shown
            && shown.zone.contains(point)
        {
            selection.set_zone(Some(shown.zone));
        }
    }

    pub(super) fn cancel_pick(&mut self) {
        self.pending = None;
        self.press = None;
    }
    fn at(&self, p: Point) -> Option<isize> {
        self.windows
            .as_ref()?
            .iter()
            .find(|w| w.bounds.contains(p))
            .map(|w| w.id as isize)
    }

    pub(super) fn cancel_pending(&mut self) -> bool {
        self.pending.take().is_some()
    }

    pub(super) fn submitted(&mut self, rect: Option<Rect>, now: Instant) {
        if self.press.is_some() {
            return;
        }
        let next = self.lit.map(|(_, f)| f).filter(|f| Some(f.zone) == rect);
        if !self.shown.zip(next).is_some_and(|(a, b)| same(a, b)) {
            self.seen = next.map(|_| now);
        }
        self.shown = next;
    }

    fn poll(&mut self, now: Instant) {
        let Some(reply) = &self.asking else { return };
        match reply.try_recv() {
            Ok(answer) => {
                self.asking = None;
                let old = self.listings.get(&answer.id);
                let cold_until = old.map_or(now + COLD, |a| a.cold_until);
                let found = answer.areas.as_ref().is_ok_and(|list| {
                    self.last_point
                        .is_some_and(|p| innermost(list, p).is_some())
                });
                let misses = if found {
                    0
                } else {
                    old.map_or(1, |a| a.misses.saturating_add(1))
                };
                let wait = if misses > 3 {
                    Duration::from_secs(2)
                } else {
                    RETRY
                };
                self.listings.insert(
                    answer.id,
                    Listing {
                        answer,
                        retry: now + wait,
                        cold_until,
                        misses,
                    },
                );
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.asking = None;
                self.worker = None;
                tracing::warn!("scroll: finder worker disconnected");
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn find(
        &mut self,
        p: Point,
        layout: &snip_geometry::Layout,
        drawn: Option<Rect>,
        now: Instant,
    ) -> Option<Frame> {
        let id = self.at(p)?;
        let listing = self.listings.get(&id);
        let answer = listing.map(|l| &l.answer);
        let frame = answer.and_then(|a| {
            let area = innermost(a.areas.as_ref().ok()?, p)?;
            let monitor = layout.monitor_at(p)?;
            let scale = monitor.scale_percent;
            let height = if let Some((_, height)) = self.heights.iter().find(|(s, _)| *s == scale) {
                *height
            } else {
                let height = min_frame_height(scale);
                self.heights.push((scale, height));
                height
            };
            let frame = Frame::new(*area, a.window?, height, monitor, drawn)?;
            (area.window == id && frame.bounds.contains(p)).then_some(frame)
        });
        // Browser accessibility may take several seconds to fill in, even
        // after a positive first list. After that, rest until another move.
        let moved = self.last_point.replace(p) != Some(p);
        let due = listing.is_none_or(|l| {
            !matches!(l.answer.areas, Err(NoArea::Gone))
                && now >= l.retry
                && (now < l.cold_until
                    || (moved && frame.is_none() && now >= l.retry + Duration::from_secs(2)))
        });
        if due
            && self.asking.is_none()
            && let Some(worker) = &self.worker
        {
            let (send, receive) = mpsc::channel();
            match worker.0.try_send((id, send)) {
                Ok(()) => self.asking = Some(receive),
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => self.worker = None,
            }
        }
        frame
    }

    #[cfg(test)]
    pub(super) fn answer(&mut self, bounds: Rect, areas: Areas) {
        self.heights = vec![(100, 240), (200, 480)];
        self.windows = Some(vec![WindowInfo {
            id: 7,
            bounds,
            title: String::new(),
        }]);
        self.listings.insert(
            7,
            Listing {
                misses: 0,
                cold_until: Instant::now(),
                retry: Instant::now(),
                answer: Answer {
                    id: 7,
                    window: Some(WindowStamp { pid: 1, bounds }),
                    areas,
                    took: Duration::ZERO,
                },
            },
        );
    }
}

fn beside(hint: Rect, zone: Rect, bounds: Rect) -> Rect {
    if hint.intersect(&zone).is_none() {
        return hint;
    }
    [
        hint.translate(0, zone.top - hint.bottom - 4),
        hint.translate(0, zone.bottom - hint.top + 4),
        hint.translate(zone.left - hint.right - 4, 0),
        hint.translate(zone.right - hint.left + 4, 0),
    ]
    .into_iter()
    .find(|r| r.intersect(&bounds) == Some(*r))
    .unwrap_or(hint)
}

impl State {
    pub(super) fn release_scroll_target(&mut self, p: Point) -> Option<bool> {
        let s = self.session.as_mut()?;
        let hover = s.scroll.as_mut()?;
        let Some(at) = hover.press else {
            return Some(false);
        };
        let slop = super::zones::click_slop_px(self.layout.nearest(at).scale_percent)
            .max(snip_geometry::MIN_DRAG_PX.unsigned_abs());
        if at.x.abs_diff(p.x) < slop && at.y.abs_diff(p.y) < slop {
            return Some(false);
        }
        hover.press = None;
        Some(s.selection.release_zone(None))
    }

    fn scroll_hint(&mut self, text: &'static str, p: Point) {
        self.show_hint(text.into(), p, Duration::from_secs(4));
        if !self.test_mode
            && let Some(w) = self.windows.first()
            && announce::clients_listening()
        {
            announce::announce(w.hwnd, text, Urgency::Polite);
        }
    }

    /// Called after the first frame and on every change of capture mode or tool.
    pub(super) fn sync_scrolling(&mut self, chosen: bool) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !s.bar.scrolling() || !s.is_snip() {
            if let Some(hover) = s.scroll.take() {
                s.zones = hover.paused;
                s.selection.set_zone(None);
                self.hide_hint();
            }
            return;
        }
        if let Some(hover) = s.scroll.as_mut()
            && chosen
        {
            hover.cancel_pick();
        }
        if s.scroll.is_none() {
            s.magnetic.set_zone_rects(std::iter::empty());
            s.selection.set_zone(None);
            let mut hover = Hover {
                paused: std::mem::take(&mut s.zones),
                ..Hover::default()
            };
            if !self.test_mode
                && let Some(first) = self.windows.first()
            {
                let hwnd = first.hwnd;
                // SAFETY: our own window. No callback, just WM_TIMER on this thread.
                if unsafe { SetTimer(Some(hwnd), TIMER, 40, None) } != 0 {
                    hover.timer = Some(PollTimer(hwnd));
                    if self.picker_state.scroll_worker.is_none() {
                        self.picker_state.scroll_worker = Worker::start();
                    }
                    hover.worker = self.picker_state.scroll_worker.clone();
                } else {
                    tracing::warn!("scroll: cannot schedule area lookup");
                }
            }
            s.scroll = Some(Box::new(hover));
        } else if !chosen {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let p = s.last_pointer.unwrap_or_else(|| middle(s.bar.rect));
        let remembered = std::mem::take(&mut s.remembered_scroll);
        if chosen
            || (remembered
                && self.picker_state.scroll_hint_shown < 3
                && self.picker_state.scroll_hint_changed.is_none())
        {
            if !chosen {
                self.picker_state.scroll_hint_shown += 1;
                self.picker_state.scroll_hint_changed = Some(self.picker_state.scroll_hint_shown);
            }
            self.scroll_hint(HOW, p);
        }
        self.poll_scroll(Instant::now());
    }

    pub(super) fn hover_scroll(&mut self, p: Point) -> bool {
        let Some(s) = self.session.as_mut() else {
            return false;
        };
        let blocked =
            over_capture_bar(s, p) || s.bar.menu_open() || s.selection.keyboard_rect().is_some();
        let Some(hover) = s.scroll.as_mut() else {
            return false;
        };
        if s.press.is_some() || hover.pending.is_some() {
            return false;
        }
        hover.lit = if blocked {
            None
        } else {
            hover
                .find(p, &self.layout, None, Instant::now())
                .map(|frame| (p, frame))
        };
        let changed = s.selection.set_zone(hover.lit.map(|(_, frame)| frame.zone));
        // A provider can give a different owner the same painted bounds.
        // Keep the previous owner until a confirming click in that case.
        if let Some((_, current)) = hover.lit
            && let Some(previous) = hover.shown
            && current.zone == previous.zone
            && !same(previous, current)
        {
            hover.seen = None;
        }
        if let Some((_, frame)) = hover.lit
            && let Some((hint, _)) = &mut s.hint
        {
            match hint.text.as_ref() {
                SLOW | NONE | WAIT => self.hide_hint(),
                HOW => {
                    if hover
                        .seen
                        .is_some_and(|seen| seen.elapsed() >= Duration::from_millis(750))
                    {
                        self.hide_hint();
                    } else {
                        let old = hint.rect;
                        hint.rect = beside(old, frame.zone, self.layout.nearest(p).bounds);
                        return changed || old != hint.rect;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    pub(super) fn pick_scroll(&mut self, point: Point, drawn: Option<Rect>) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let Some(hover) = s.scroll.as_mut() else {
            return;
        };
        s.selection.set_mode(Mode::Rectangle);
        let now = Instant::now();
        hover.press = None;
        if drawn.is_none()
            && let Some(shown) = hover.shown
            && shown.zone.contains(point)
            && !hover.lit.is_some_and(|(_, f)| same(shown, f))
        {
            // A newer target was found but has not been submitted. Give the
            // user a chance to see it before accepting a new press.
            if let Some((_, target)) = hover.lit
                && target.zone == shown.zone
            {
                // Both owners have the exact same visible rectangle.
                hover.submitted(Some(target.zone), now);
            }
            self.hover_scroll(point);
            self.redraw();
            return;
        }
        // A cold provider may have completed again during the press. Preserve the
        // exact owner that was showing, including when a child covers its centre.
        if let Some((at, frame)) = hover.lit.take()
            && drawn.is_none()
            && point == at
        {
            if let Some(token) = self.guard_commit_result() {
                self.finish_result(OverlayResult::Scroll(frame), token);
            }
            return;
        }
        hover.pending = Some(Pick {
            point,
            drawn,
            since: now,
        });
        self.poll_scroll(now);
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.scroll.as_ref().is_some_and(|h| h.pending.is_some()))
        {
            self.scroll_hint(WAIT, point);
        }
    }

    pub(super) fn poll_scroll(&mut self, now: Instant) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let Some(hover) = s.scroll.as_mut() else {
            return;
        };
        if s.press.is_some() || !s.bar.scrolling() {
            return;
        }
        if hover.windows.is_none() {
            if !s.selection.windows().is_empty() {
                hover.windows = Some(s.selection.windows().to_vec());
            } else if let Some(source) = &mut self.zone_source {
                source.poll();
                hover.windows = source.windows().map(<[_]>::to_vec);
            }
        }
        hover.poll(now);
        let Some(pick) = hover.pending else {
            if let Some(p) = s.last_pointer
                && self.hover_scroll(p)
            {
                self.redraw();
            }
            return;
        };
        let p = pick.point;
        let elapsed = now.saturating_duration_since(pick.since);
        if elapsed < PICK_WAIT
            && let Some(frame) = hover.find(p, &self.layout, pick.drawn, now)
        {
            hover.pending = None;
            if let Some(token) = self.guard_commit_result() {
                self.finish_result(OverlayResult::Scroll(frame), token);
            }
            return;
        }
        let id = hover.at(p);
        let answer = id.and_then(|id| hover.listings.get(&id)).map(|l| &l.answer);
        let known = hover.windows.is_some()
            && (id.is_none()
                || answer.is_some_and(|a| {
                    matches!(&a.areas,Ok(list) if !list.is_empty())
                        || matches!(
                            a.areas,
                            Err(NoArea::Gone | NoArea::Unavailable | NoArea::NothingScrolls)
                        )
                }));
        if !known && elapsed < PICK_WAIT && (self.test_mode || hover.worker.is_some()) {
            return;
        }
        hover.pending = None;
        let reason = match answer.map(|a| &a.areas) {
            Some(Ok(list)) if list.is_empty() => "empty",
            Some(Ok(list)) if innermost(list, p).is_some() => "too small or scroll bar",
            Some(Ok(_)) => "outside area",
            Some(Err(e)) => match e {
                NoArea::NothingScrolls => "nothing scrolls",
                NoArea::TimedOut => "timed out",
                NoArea::Gone => "gone",
                NoArea::Unavailable => "unavailable",
            },
            None if known => "no window",
            None => "waiting for finder",
        };
        let monitor = self.layout.nearest(p).bounds;
        let area = answer
            .and_then(|a| a.areas.as_ref().ok())
            .and_then(|list| innermost(list, p))
            .map(|a| a.rect);
        let window = hover
            .windows
            .as_ref()
            .and_then(|ws| ws.iter().find(|w| w.bounds.contains(p)));
        let failed = !self.test_mode && hover.worker.is_none();
        let reason = if failed {
            "finder unavailable"
        } else if elapsed >= PICK_WAIT && area.is_some() {
            "late answer"
        } else {
            reason
        };
        tracing::info!(
            reason,
            ms = elapsed.as_millis(),
            read_ms = answer.map(|a| a.took.as_millis()),
            drawn = ?pick.drawn.map(|r| r.size()),
            window = ?window.map(|w| w.bounds.size()),
            area = ?area.map(|r| r.size()),
            monitor = ?monitor.size(),
            clipped = ?area.and_then(|r| r.intersect(&monitor)).map(|r| r.size()),
            "scroll: refused pick"
        );
        self.scroll_hint(
            if failed || (known && area.is_none_or(|_| elapsed < PICK_WAIT)) {
                NONE
            } else {
                SLOW
            },
            p,
        );
        self.redraw();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use snip_geometry::{Layout, Monitor, MonitorId};

    #[test]
    fn scrolling_only_one_request_at_a_time_retries_a_cold_browser_then_stops() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            hdr: false,
            scale_percent: 100,
        }])
        .unwrap();
        let point = Point { x: 300, y: 300 };
        let (ask, requests) = mpsc::sync_channel(1);
        let mut hover = Hover {
            worker: Some(Worker(ask)),
            windows: Some(vec![WindowInfo {
                id: 7,
                bounds,
                title: String::new(),
            }]),
            ..Default::default()
        };
        let mut now = Instant::now();
        hover.poll(now);
        for areas in [
            Err(NoArea::TimedOut),
            Ok(vec![]),
            Err(NoArea::NothingScrolls),
        ] {
            assert!(hover.find(point, &layout, None, now).is_none());
            let (id, send) = requests.try_recv().unwrap();
            assert_eq!(id, 7);
            assert!(hover.find(point, &layout, None, now + RETRY).is_none());
            assert!(
                requests.try_recv().is_err(),
                "no second call to a slow provider"
            );
            send.send(Answer {
                id: 7,
                window: Some(WindowStamp { pid: 1, bounds }),
                areas,
                took: RETRY,
            })
            .unwrap();
            hover.poll(now);
            assert!(hover.find(point, &layout, None, now).is_none());
            assert!(requests.try_recv().is_err(), "no busy retry");
            now += RETRY;
        }
        assert!(hover.find(point, &layout, None, now).is_none());
        let (id, send) = requests.try_recv().unwrap();
        assert_eq!(id, 7);
        send.send(Answer {
            id: 7,
            window: Some(WindowStamp { pid: 1, bounds }),
            areas: Ok(vec![ScrollArea {
                window: 7,
                pid: 1,
                owner: 9,
                rect: bounds,
                percent: 0.,
                view: 10.,
                depth: 0,
            }]),
            took: RETRY,
        })
        .unwrap();
        hover.poll(now);
        // The first list can be partial. Keep checking while the browser is cold.
        let frame = hover.find(point, &layout, None, now + RETRY).unwrap();
        assert_eq!(frame.area.owner, 9);
        let (id, send) = requests.try_recv().unwrap();
        assert_eq!(id, 7);
        send.send(Answer {
            id: 7,
            window: Some(frame.window),
            areas: Ok(vec![
                frame.area,
                ScrollArea {
                    owner: 11,
                    depth: 1,
                    ..frame.area
                },
            ]),
            took: RETRY,
        })
        .unwrap();
        hover.poll(now + RETRY);
        assert_eq!(
            hover
                .find(point, &layout, None, now + COLD)
                .unwrap()
                .area
                .owner,
            11
        );
        assert!(requests.try_recv().is_err());
        drop(hover);
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn a_closed_popup_does_not_expose_a_scroller_behind_it() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 900,
            bottom: 800,
        };
        let mut hover = Hover::default();
        hover.answer(bounds, Err(NoArea::Gone));
        hover.windows.as_mut().unwrap().push(WindowInfo {
            id: 42,
            bounds,
            title: String::new(),
        });
        let p = Point { x: 240, y: 180 };
        assert_eq!(hover.at(p), Some(7));
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            hdr: false,
            scale_percent: 100,
        }])
        .unwrap();
        let (send, requests) = mpsc::sync_channel(1);
        hover.worker = Some(Worker(send));
        assert!(hover.find(p, &layout, None, Instant::now()).is_none());
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn pick_review_negative_answers_stop_at_rest() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            hdr: false,
            scale_percent: 100,
        }])
        .unwrap();
        let point = Point { x: 300, y: 300 };
        let (ask, requests) = mpsc::sync_channel(1);
        let mut hover = Hover {
            worker: Some(Worker(ask)),
            windows: Some(vec![WindowInfo {
                id: 7,
                bounds,
                title: String::new(),
            }]),
            ..Default::default()
        };
        let mut now = Instant::now();
        hover.poll(now);

        assert!(hover.find(point, &layout, None, now).is_none());
        let (id, send) = requests.try_recv().unwrap();
        assert_eq!(id, 7);
        send.send(Answer {
            id: 7,
            window: Some(WindowStamp { pid: 1, bounds }),
            areas: Err(NoArea::NothingScrolls),
            took: RETRY,
        })
        .unwrap();
        hover.poll(now);
        now += COLD + Duration::from_secs(5);
        assert!(hover.find(point, &layout, None, now).is_none());
        assert!(
            requests.try_recv().is_err(),
            "resting over a permanent miss"
        );
        let moved = Point { x: 350, ..point };
        assert!(hover.find(moved, &layout, None, now).is_none());
        let (id, _) = requests.try_recv().unwrap();
        assert_eq!(id, 7);
    }
}

#[test]
fn the_instruction_sits_outside_the_lit_part_when_it_fits() {
    let bounds = Rect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 900,
    };
    let zone = Rect {
        left: 100,
        top: 180,
        right: 1190,
        bottom: 880,
    };
    let hint = Rect {
        left: 480,
        top: 360,
        right: 740,
        bottom: 392,
    };
    let moved = beside(hint, zone, bounds);
    assert_eq!(moved.intersect(&bounds), Some(moved));
    assert!(moved.intersect(&zone).is_none());
    assert_eq!(beside(hint, bounds, bounds), hint);
}
