//! One record per generation. The overlay samples it without waiting for a worker.
//! No window identifiers, rectangles, strings from providers or user data.
use crate::Wake;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[derive(Default)]
pub(crate) struct Reads {
    pub started: AtomicU32,
    pub finished: AtomicU32,
    pub failed: AtomicU32,
    pub timeout: AtomicU32,
    pub retries: AtomicU32,
    pub no_client: AtomicBool,
    pub max_ms: AtomicU64,
}

impl Reads {
    pub fn snapshot(&self, queued: bool) -> ReadSummary {
        // Read finished before started so a concurrent read never reports done > reads.
        let finished = self.finished.load(Relaxed);
        let started = self.started.load(Relaxed);
        let (failed, timeout) = (self.failed.load(Relaxed), self.timeout.load(Relaxed));
        let status = if self.no_client.load(Relaxed) {
            "no_client"
        } else if started > finished {
            "pending"
        } else if started == 0 {
            if queued { "queued" } else { "none" }
        } else if timeout > 0 {
            "timeout"
        } else if failed > 0 {
            "com_error"
        } else {
            "ok"
        };
        ReadSummary {
            status,
            started,
            finished,
            failed,
            timeout,
            retries: self.retries.load(Relaxed),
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
    pub retries: u32,
    pub max_ms: u64,
}

impl fmt::Display for ReadSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} reads={} done={} failed={} timeout={} retries={} max_read_ms={}",
            self.status,
            self.started,
            self.finished,
            self.failed,
            self.timeout,
            self.retries,
            self.max_ms
        )
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub wake: OnceLock<Wake>,
    pub requested: OnceLock<Instant>,
    pub started: OnceLock<Instant>,
    pub ready: OnceLock<(usize, bool, usize)>,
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
    pub fn summary(&self, trigger: Instant) -> ZoneReport {
        let offset = |t: Instant| t.saturating_duration_since(trigger).as_millis();
        let ready = self.ready.get().copied();
        let accepted = self.accepted.get().copied();
        let cards = self.cards.get().copied();
        let popup_end = self.popup_end.get().copied();
        let requested = self.requested.get().is_some();
        let phase = if accepted.is_some() {
            "accepted"
        } else if self.failed.load(Relaxed) {
            "send_failed"
        } else if self.sent.get().is_some() {
            "sent"
        } else if ready.is_some() {
            "ready"
        } else if self.started.get().is_some() {
            "enum"
        } else if requested {
            "queued"
        } else {
            "off"
        };
        ZoneReport {
            source: if self.ahead {
                "ahead"
            } else if requested {
                "late"
            } else {
                "off"
            },
            phase,
            old_active: self.old_active,
            accepted: accepted.map(offset),
            windows: ready.map(|r| r.0),
            enum_ok: ready.map(|r| r.1),
            bands: ready.map(|r| r.2),
            popup_start: self.popup_start.get().copied().map(offset),
            popup_end: popup_end.map(|p| offset(p.0)),
            narrowed: popup_end.map(|p| p.1),
            worker_lost: self.worker_lost.load(Relaxed)
                || self.failed.load(Relaxed)
                || self.popup_failed.load(Relaxed),
            popup: Some(self.popup.snapshot(false)),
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
    pub(crate) accepted: Option<u128>,
    pub(crate) windows: Option<usize>,
    pub(crate) enum_ok: Option<bool>,
    pub(crate) bands: Option<usize>,
    pub(crate) popup_start: Option<u128>,
    pub(crate) popup_end: Option<u128>,
    pub(crate) narrowed: Option<usize>,
    pub(crate) cards: Option<u128>,
    pub(crate) cards_ok: Option<usize>,
    pub(crate) card_rects: Option<usize>,
    pub(crate) hover_band: Option<bool>,
    pub(crate) rejected: Option<usize>,
    pub(crate) readback_failed: bool,
    pub(crate) popup: Option<ReadSummary>,
    pub(crate) hover: Option<ReadSummary>,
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
        field!("accepted_ms", self.accepted);
        field!("windows", self.windows);
        field!("enum_ok", self.enum_ok);
        field!("popup_start_ms", self.popup_start);
        field!("popup_end_ms", self.popup_end);
        field!("narrowed", self.narrowed);
        field!("bands", self.bands);
        field!("cards_ms", self.cards);
        field!("cards_ok", self.cards_ok);
        field!("card_rects", self.card_rects);
        field!("hover_band", self.hover_band);
        field!("cards_rejected", self.rejected);
        write!(
            f,
            " worker_lost={} readback_failed={} children={} parts={} panels={}",
            self.worker_lost, self.readback_failed, self.children, self.parts, self.panels
        )?;
        for (name, reads) in [("popup", &self.popup), ("uia", &self.hover)] {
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
        let (windows, hug, ok, _) = crate::windows::enumerate_windows(false);
        let now = Instant::now();
        let _ = self
            .0
            .ready
            .set((windows.len(), ok, hug.as_ref().map_or(0, |h| h.cards.len())));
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
        let cards = crate::Hugged(unions.collect());
        let count = cards.0.len();
        let accepted = look.apply_cards(cards);
        let _ = self
            .0
            .cards
            .set((Instant::now(), accepted, count - accepted));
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
    pub fn report(&self, trigger: Instant, _now: Instant) -> ZoneReport {
        let mut report = self.0.summary(trigger);
        report.source = "window";
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(look.0.contains(&(1, start.union(&phone))));
        assert!(look.0.contains(&(2, other)));
        assert!(look.0.contains(&(3, start)));
    }

    #[test]
    fn zone_report_keeps_required_fields_order_and_failures() {
        let trigger = Instant::now();
        let at = |ms| trigger + std::time::Duration::from_millis(ms);

        let p = Progress {
            old_active: true,
            ahead: true,
            ..Default::default()
        };
        let _ = p.requested.set(at(5));
        let _ = p.started.set(at(10));
        let _ = p.ready.set((12, true, 1));
        let _ = p.sent.set(at(35));
        let _ = p.accepted.set(at(40));
        let _ = p.popup_start.set(at(45));
        let _ = p.popup_end.set((at(70), 1));
        let _ = p.cards.set((at(80), 2, 1));
        let _ = p.card_rects.set(3);
        p.readback_failed.store(true, Relaxed);
        p.popup.started.store(2, Relaxed);
        p.popup.finished.store(2, Relaxed);
        p.popup.failed.store(1, Relaxed);
        p.popup.timeout.store(1, Relaxed);
        p.popup.retries.store(1, Relaxed);
        p.popup.max_ms.store(18, Relaxed);

        let hover_reads = Reads::default();
        hover_reads.started.store(3, Relaxed);
        hover_reads.finished.store(3, Relaxed);
        hover_reads.retries.store(2, Relaxed);
        hover_reads.max_ms.store(27, Relaxed);

        let mut report = p.summary(trigger);
        report.hover_band = Some(true);
        report.hover = Some(hover_reads.snapshot(false));
        report.children = 4;
        report.parts = 9;
        report.panels = 2;

        assert_eq!(
            report.to_string(),
            "source=ahead list=accepted older_active=true accepted_ms=40 windows=12 enum_ok=true \
             popup_start_ms=45 popup_end_ms=70 narrowed=1 bands=1 cards_ms=80 cards_ok=2 \
             card_rects=3 hover_band=true cards_rejected=1 worker_lost=false readback_failed=true \
             children=4 parts=9 panels=2 \
             popup=[timeout reads=2 done=2 failed=1 timeout=1 retries=1 max_read_ms=18] \
             uia=[ok reads=3 done=3 failed=0 timeout=0 retries=2 max_read_ms=27]"
        );

        let p_popup_fail = Progress::default();
        let _ = p_popup_fail.requested.set(at(1));
        p_popup_fail.popup_failed.store(true, Relaxed);
        let r_popup_fail = p_popup_fail.summary(trigger);
        assert!(r_popup_fail.worker_lost);
        assert_eq!(
            r_popup_fail.to_string(),
            "source=late list=queued older_active=false worker_lost=true readback_failed=false \
             children=0 parts=0 panels=0 popup=none"
        );

        let p_send_fail = Progress {
            ahead: true,
            ..Default::default()
        };
        p_send_fail.failed.store(true, Relaxed);
        let r_send_fail = p_send_fail.summary(trigger);
        assert!(r_send_fail.worker_lost);
        assert_eq!(r_send_fail.phase, "send_failed");
        assert_eq!(
            r_send_fail.to_string(),
            "source=ahead list=send_failed older_active=false worker_lost=true \
             readback_failed=false children=0 parts=0 panels=0 popup=none"
        );

        let wp = WindowProgress::default();
        wp.failed_readback();
        let wr = wp.report(trigger, at(5));
        assert_eq!(
            wr.to_string(),
            "source=window list=off older_active=false worker_lost=false readback_failed=true \
             children=0 parts=0 panels=0 popup=none"
        );
    }

    #[test]
    fn reads_snapshot_status_precedence() {
        let r_nc = Reads::default();
        r_nc.no_client.store(true, Relaxed);
        r_nc.started.store(1, Relaxed);
        assert_eq!(r_nc.snapshot(true).status, "no_client");

        let r_pend = Reads::default();
        r_pend.started.store(2, Relaxed);
        r_pend.finished.store(1, Relaxed);
        assert_eq!(r_pend.snapshot(true).status, "pending");

        let r_none = Reads::default();
        assert_eq!(r_none.snapshot(false).status, "none");
        assert_eq!(r_none.snapshot(true).status, "queued");

        let r_to = Reads::default();
        r_to.started.store(1, Relaxed);
        r_to.finished.store(1, Relaxed);
        r_to.timeout.store(1, Relaxed);
        r_to.failed.store(1, Relaxed);
        assert_eq!(r_to.snapshot(false).status, "timeout");

        let r_err = Reads::default();
        r_err.started.store(1, Relaxed);
        r_err.finished.store(1, Relaxed);
        r_err.failed.store(1, Relaxed);
        assert_eq!(r_err.snapshot(false).status, "com_error");
    }
}
