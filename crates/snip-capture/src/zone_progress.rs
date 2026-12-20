//! One record per generation. The overlay samples it without waiting for a worker.
//! No window identifiers, rectangles, strings from providers or user data.
use crate::Wake;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[derive(Default)]
pub(crate) struct Reads {
    pub started: AtomicU32,
    pub finished: AtomicU32,
    pub failed: AtomicU32,
    pub timeout: AtomicU32,
    pub late: AtomicU32,
    pub expired: AtomicU32,
    pub capped: AtomicU32,
    pub retries: AtomicU32,
    pub no_client: AtomicBool,
    pub configured: AtomicBool,
    pub hr: AtomicI32,
    pub max_ms: AtomicU64,
    pub empty: AtomicBool,
}

impl Reads {
    pub fn snapshot(&self) -> ReadSummary {
        let finished = self.finished.load(Relaxed);
        let started = self.started.load(Relaxed);
        let failed = self.failed.load(Relaxed);
        let timeout = self.timeout.load(Relaxed);
        let late = self.late.load(Relaxed);
        let expired = self.expired.load(Relaxed);
        let capped = self.capped.load(Relaxed);
        let status = if self.no_client.load(Relaxed) {
            "no_client"
        } else if started > finished {
            "pending"
        } else if started == 0 {
            "none"
        } else if timeout > 0 {
            "timeout"
        } else if late > 0 {
            "late"
        } else if expired > 0 {
            "expired_before"
        } else if failed > 0 {
            "com_error"
        } else if capped > 0 {
            "capped"
        } else if self.empty.load(Relaxed) {
            "empty"
        } else {
            "ok"
        };
        ReadSummary {
            status,
            started,
            finished,
            failed,
            timeout,
            late,
            expired,
            capped,
            retries: self.retries.load(Relaxed),
            configured: self.configured.load(Relaxed),
            hr: self.hr.load(Relaxed),
            max_ms: self.max_ms.load(Relaxed),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReadSummary {
    pub status: &'static str,
    pub started: u32,
    pub finished: u32,
    pub failed: u32,
    pub timeout: u32,
    pub late: u32,
    pub expired: u32,
    pub capped: u32,
    pub retries: u32,
    pub configured: bool,
    pub hr: i32,
    pub max_ms: u64,
}

impl ReadSummary {
    // Only never-hovered prefetches are combined. A demand window has its own record.
    pub fn combine(mut self, other: Self) -> Self {
        if self.started == 0 && self.status == "none" {
            return other;
        }
        if other.started == 0 && other.status == "none" {
            return self;
        }
        self.started += other.started;
        self.finished += other.finished;
        self.failed += other.failed;
        self.timeout += other.timeout;
        self.late += other.late;
        self.expired += other.expired;
        self.capped += other.capped;
        self.retries += other.retries;
        self.configured &= other.configured;
        if self.hr == 0 {
            self.hr = other.hr;
        }
        self.max_ms = self.max_ms.max(other.max_ms);
        if self.status != other.status {
            self.status = "mixed";
        }
        self
    }
}

impl fmt::Display for ReadSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} reads={} done={} failed={} timeout={} late={} expired={} capped={} retries={} timeout_configured={} hr={} max_read_ms={}",
            self.status,
            self.started,
            self.finished,
            self.failed,
            self.timeout,
            self.late,
            self.expired,
            self.capped,
            self.retries,
            self.configured,
            self.hr,
            self.max_ms
        )
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub wake: OnceLock<Wake>,
    pub requested: OnceLock<Instant>,
    pub started: OnceLock<Instant>,
    pub ready: OnceLock<(Instant, usize, bool, usize, usize)>,
    pub sent: OnceLock<Instant>,
    pub failed: AtomicBool,
    pub worker_lost: AtomicBool,
    pub accepted: OnceLock<Instant>,
    pub old_active: bool,
    pub ahead: bool,
    pub popup_start: OnceLock<Instant>,
    pub popup_end: OnceLock<(Instant, usize)>,
    pub popup_failed: AtomicBool,
    pub popup: std::sync::Arc<Reads>,
    pub cards: OnceLock<(Instant, usize, usize)>,
    // Each accepted host may contain more than one visible card.
    pub card_rects: OnceLock<usize>,
    pub readback_failed: AtomicBool,
}

impl Progress {
    pub fn summary(&self, trigger: Instant, now: Instant) -> ZoneReport {
        let offset = |t: Instant| t.saturating_duration_since(trigger).as_millis();
        let delta = |a: Instant, b: Instant| b.saturating_duration_since(a).as_millis();
        let request = self.requested.get().copied();
        let start = self.started.get().copied();
        let ready = self.ready.get().copied();
        let sent = self.sent.get().copied();
        let accepted = self.accepted.get().copied();
        let cards = self.cards.get().copied();
        let popup_start = self.popup_start.get().copied();
        let popup_end = self.popup_end.get().copied();
        let phase = if accepted.is_some() {
            "accepted"
        } else if self.failed.load(Relaxed) {
            "send_failed"
        } else if sent.is_some() {
            "sent"
        } else if ready.is_some() {
            "ready"
        } else if start.is_some() {
            "enum"
        } else if request.is_some() {
            "queued"
        } else {
            "off"
        };
        ZoneReport {
            source: if self.ahead {
                "ahead"
            } else if request.is_some() {
                "late"
            } else {
                "off"
            },
            phase,
            old_active: self.old_active,
            age: accepted
                .or(sent)
                .or(ready.map(|r| r.0))
                .or(start)
                .or(request)
                .map(|t| delta(t, now)),
            requested: request.map(offset),
            started: start.map(offset),
            queue: request.zip(start).map(|(a, b)| delta(a, b)),
            enumeration: start.zip(ready).map(|(a, b)| delta(a, b.0)),
            ready: ready.map(|r| offset(r.0)),
            sent: sent.map(offset),
            accepted: accepted.map(offset),
            windows: ready.map(|r| r.1),
            enum_ok: ready.map(|r| r.2),
            popups: ready.map(|r| r.3),
            bands: ready.map(|r| r.4),
            popup_start: popup_start.map(offset),
            popup_end: popup_end.map(|p| offset(p.0)),
            narrowed: popup_end.map(|p| p.1),
            popup_ms: popup_start.map(|s| delta(s, popup_end.map_or(now, |p| p.0))),
            worker_lost: self.worker_lost.load(Relaxed)
                || self.failed.load(Relaxed)
                || self.popup_failed.load(Relaxed),
            popup_failed: self.popup_failed.load(Relaxed),
            popup: Some(self.popup.snapshot()),
            cards: cards.map(|c| offset(c.0)),
            cards_ok: cards.map(|c| c.1),
            card_rects: self.card_rects.get().copied(),
            rejected: cards.map(|c| c.2),
            readback_failed: self.readback_failed.load(Relaxed),
            ..Default::default()
        }
    }
}

/// A frozen, content-free snapshot taken before invalidating the workers.
#[derive(Debug, Default)]
pub struct ZoneReport {
    /// A worker queue disconnected during the session.
    pub worker_lost: bool,
    pub(crate) source: &'static str,
    pub(crate) phase: &'static str,
    pub(crate) old_active: bool,
    pub(crate) requested: Option<u128>,
    pub(crate) started: Option<u128>,
    pub(crate) queue: Option<u128>,
    pub(crate) enumeration: Option<u128>,
    pub(crate) ready: Option<u128>,
    pub(crate) sent: Option<u128>,
    pub(crate) accepted: Option<u128>,
    pub(crate) age: Option<u128>,
    pub(crate) windows: Option<usize>,
    pub(crate) enum_ok: Option<bool>,
    pub(crate) popups: Option<usize>,
    pub(crate) bands: Option<usize>,
    pub(crate) popup_start: Option<u128>,
    pub(crate) popup_end: Option<u128>,
    pub(crate) narrowed: Option<usize>,
    pub(crate) popup_ms: Option<u128>,
    pub(crate) popup_failed: bool,
    pub(crate) cards: Option<u128>,
    pub(crate) cards_ok: Option<usize>,
    pub(crate) card_rects: Option<usize>,
    pub(crate) hover_band: Option<bool>,
    pub(crate) rejected: Option<usize>,
    pub(crate) readback_failed: bool,
    pub(crate) popup: Option<ReadSummary>,
    pub(crate) hover: Option<ReadSummary>,
    pub(crate) prefetch: Option<ReadSummary>,
    pub(crate) children: usize,
    pub(crate) parts: usize,
    pub(crate) panels: usize,
}

impl fmt::Display for ZoneReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "source={} list={} older_active={}",
            self.source, self.phase, self.old_active
        )?;
        macro_rules! field {
            ($name:literal,$value:expr) => {
                if let Some(value) = $value {
                    write!(f, concat!(" ", $name, "={}"), value)?;
                }
            };
        }
        field!("request_ms", self.requested);
        field!("start_ms", self.started);
        field!("queue_ms", self.queue);
        field!("enum_ms", self.enumeration);
        field!("ready_ms", self.ready);
        field!("sent_ms", self.sent);
        field!("accepted_ms", self.accepted);
        field!("phase_age_ms", self.age);
        field!("windows", self.windows);
        field!("enum_ok", self.enum_ok);
        field!("popups", self.popups);
        field!("popup_start_ms", self.popup_start);
        field!("popup_end_ms", self.popup_end);
        field!("popup_ms", self.popup_ms);
        field!("narrowed", self.narrowed);
        field!("bands", self.bands);
        field!("cards_ms", self.cards);
        field!("cards_ok", self.cards_ok);
        field!("card_rects", self.card_rects);
        field!("hover_band", self.hover_band);
        field!("cards_rejected", self.rejected);
        write!(
            f,
            " worker_lost={} readback_failed={} popup_send_failed={} children={} parts={} panels={}",
            self.worker_lost,
            self.readback_failed,
            self.popup_failed,
            self.children,
            self.parts,
            self.panels
        )?;
        for (name, reads) in [
            ("popup", &self.popup),
            ("uia", &self.hover),
            ("prefetch", &self.prefetch),
        ] {
            if let Some(reads) = reads {
                if reads.started > 0 || reads.status != "none" {
                    write!(f, " {name}=[{reads}]")?;
                } else {
                    write!(f, " {name}=none")?;
                }
            }
        }
        Ok(())
    }
}

/// Window mode lists synchronously. Its separate popup worker shares only
/// milestones with the overlay, even if the overlay closes before delivery.
#[derive(Clone, Default)]
pub struct WindowProgress(std::sync::Arc<Progress>);

impl WindowProgress {
    /// Enumerate once and retain the actual outcome, including partial lists.
    pub fn list(&self) -> (Vec<snip_geometry::WindowInfo>, Option<crate::Hug>) {
        let start = Instant::now();
        let _ = self.0.requested.set(start);
        let _ = self.0.started.set(start);
        let (windows, hug, ok) = crate::windows::window_snapshot_status();
        let now = Instant::now();
        let _ = self.0.ready.set((
            now,
            windows.len(),
            ok,
            hug.as_ref().map_or(0, |h| h.asked.len()),
            hug.as_ref().map_or(0, |h| h.cards.len()),
        ));
        let _ = self.0.accepted.set(now);
        (windows, hug)
    }

    /// Run on the popup thread. The UIA clock excludes waiting for pixels.
    pub fn narrow(&self, hug: crate::Hug) -> crate::Hugged {
        let _ = self.0.popup_start.set(Instant::now());
        let result = snip_win::with_mta(|| hug.run_on(&mut None, || true, &self.0.popup));
        let _ = self.0.popup_end.set((Instant::now(), result.0.len()));
        result
    }

    /// Count accepted fits separately from rejected cards.
    pub fn cards(&self, look: &mut crate::Hugged, cards: crate::Hugged) {
        let count = cards.0.len();
        let accepted = look.apply_cards(cards);
        let _ = self
            .0
            .cards
            .set((Instant::now(), accepted, count - accepted));
    }

    /// Window mode selects the union. Keep the individual cards of an
    /// accepted pair for Rectangle mode, without scanning the grid again.
    pub fn read_cards(
        &self,
        look: &mut crate::Hugged,
        hug: &crate::Hug,
        grid: &crate::LumaGrid,
        bounds: snip_geometry::Rect,
    ) -> Vec<(u64, Vec<snip_geometry::Rect>)> {
        self.accept_cards(look, crate::windows::find_cards(&hug.cards, grid, bounds))
    }

    fn accept_cards(
        &self,
        look: &mut crate::Hugged,
        mut found: Vec<(u64, Vec<snip_geometry::Rect>)>,
    ) -> Vec<(u64, Vec<snip_geometry::Rect>)> {
        let unions = found
            .iter()
            .filter_map(|(id, cards)| Some((*id, crate::windows::cards_union(cards)?)));
        self.cards(look, crate::Hugged(unions.collect()));
        found.retain(|(id, cards)| {
            cards.len() > 1
                && crate::windows::cards_union(cards)
                    .is_some_and(|union| look.0.contains(&(*id, union)))
        });
        if let Some(&(_, hosts, _)) = self.0.cards.get() {
            let extra = found
                .iter()
                .map(|(_, cards)| cards.len() - 1)
                .sum::<usize>();
            let _ = self.0.card_rects.set(hosts + extra);
        }
        found
    }

    /// The overlay could not read back the frozen pixels.
    pub fn failed_readback(&self) {
        self.0.readback_failed.store(true, Relaxed);
    }

    /// Snapshot without waiting for the popup worker.
    pub fn report(&self, trigger: Instant, now: Instant) -> ZoneReport {
        let mut report = self.0.summary(trigger, now);
        report.source = "window";
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_accepted_pairs_supply_rectangle_levels() {
        let start = snip_geometry::Rect {
            left: 100,
            top: 100,
            right: 600,
            bottom: 700,
        };
        let phone = snip_geometry::Rect {
            left: 610,
            right: 850,
            ..start
        };
        let other = snip_geometry::Rect {
            left: 900,
            right: 1100,
            ..start
        };
        let mut look = crate::Hugged(vec![(2, other)]);
        let pair = vec![start, phone];
        let progress = WindowProgress::default();
        let kept = progress.accept_cards(
            &mut look,
            vec![(1, pair.clone()), (2, pair.clone()), (3, vec![start])],
        );
        assert_eq!(kept, [(1, pair)]);
        let now = Instant::now();
        let report = progress.report(now, now);
        assert_eq!((report.cards_ok, report.card_rects), (Some(2), Some(3)));
        assert!(look.0.contains(&(1, start.union(&phone))));
        assert!(look.0.contains(&(2, other)));
        assert!(look.0.contains(&(3, start)));
    }

    #[test]
    fn cancellation_keeps_current_phase_and_unknown_counts_absent() {
        let start = Instant::now();
        let now = start + Duration::from_millis(100);
        let p = Progress::default();
        let _ = p.requested.set(start);
        assert_eq!(p.summary(start, now).phase, "queued");
        let _ = p.started.set(start + Duration::from_millis(15));
        let r = p.summary(start, now);
        assert_eq!(r.phase, "enum");
        assert_eq!(r.age, Some(85));
        assert_eq!(r.queue, Some(15));
        assert!(!r.to_string().contains("windows="));
        let _ = p.ready.set((now, 0, false, 0, 0));
        let _ = p.sent.set(now);
        assert_eq!(p.summary(start, now).phase, "sent");
        let _ = p.accepted.set(now);
        let r = p.summary(start, now);
        assert_eq!(r.phase, "accepted");
        assert_eq!(r.windows, Some(0));
        assert_eq!(r.enum_ok, Some(false));
        assert_eq!(r.accepted, Some(100));
    }

    #[test]
    fn provider_outcomes_remain_distinct() {
        for (status, counter) in [
            ("expired_before", 0),
            ("late", 1),
            ("timeout", 2),
            ("com_error", 3),
            ("capped", 4),
        ] {
            let r = Reads::default();
            r.started.store(1, Relaxed);
            assert_eq!(r.snapshot().status, "pending");
            [&r.expired, &r.late, &r.timeout, &r.failed, &r.capped][counter].store(1, Relaxed);
            r.finished.store(1, Relaxed);
            assert_eq!(r.snapshot().status, status);
        }
        let r = Reads::default();
        r.started.store(1, Relaxed);
        r.finished.store(1, Relaxed);
        r.empty.store(true, Relaxed);
        assert_eq!(r.snapshot().status, "empty");
        r.no_client.store(true, Relaxed);
        assert_eq!(r.snapshot().status, "no_client");
    }
}
