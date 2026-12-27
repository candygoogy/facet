//! The same row oracle and seeded pages as the long replay. The viewport paints
//! at 30 or 60 Hz. Reports still arrive at their own times, even mid-frame.

use super::*;

struct Stream {
    page: Real,
    hz: u64,
    frames: usize,
    torn: usize,
    before: Option<f64>,
    playing: bool,
}

impl Stream {
    fn new(seed: usize, hz: u64, playing: bool) -> Self {
        let mut page = make_page(
            seed,
            Setting {
                w: 640,
                h: 1000,
                views: 10,
                late: 0,
                stall: 0,
                longest: 800,
            },
        );
        page.notch = 267;
        if playing {
            // Reserve the same side strip as the bubble in the row oracle.
            page.sheet.bubble = Some(60);
        }
        Self {
            page,
            hz,
            frames: 0,
            torn: 0,
            before: None,
            playing,
        }
    }
}

impl Page for Stream {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        let report = self.page.read()?;
        if let Some(at) = self.before.take() {
            self.torn += usize::from(report.position() != Some(at));
        } else {
            self.before = report.position();
        }
        Ok(report)
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        let now = self.page.now.get();
        let elapsed = now.duration_since(self.page.start);
        let tick = (elapsed.as_secs_f64() * self.hz as f64).floor();
        self.page
            .now
            .set(self.page.start + Duration::from_secs_f64(tick / self.hz as f64));
        let mut pixels = self.page.frame()?;
        self.page.now.set(now + ms(12.));
        self.frames += 1;
        if self.playing {
            let stride = self.page.set.w * 4;
            for row in pixels.chunks_exact_mut(stride).skip(240).take(300) {
                row[stride - 380..stride - 40].fill((self.frames % 251) as u8);
            }
        }
        Some(pixels)
    }

    fn crop(&self) -> Rect {
        self.page.crop()
    }
    fn covered(&mut self) -> bool {
        false
    }
    fn routes(&mut self) -> Routes {
        self.page.routes()
    }

    fn scroll(&mut self, _: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        let Plan::Wheel(n) = plan else { unreachable!() };
        let duration = [160., 200., 230., 185.][self.page.glides.len() % 4];
        self.page
            .go(f64::from(n) * self.page.notch as f64, duration);
        Ok(())
    }
}

#[test]
fn replay_motion() {
    for (seed, hz, playing) in [(80004, 30, false), (80006, 60, true), (80003, 60, false)] {
        let mut stream = Stream::new(seed, hz, playing);
        let mut clock = Fixed {
            now: Rc::clone(&stream.page.now),
            script: vec![],
        };
        let (_tx, rx) = channel();
        let outcome = run(
            &mut stream,
            &mut clock,
            &rx,
            Options { max_height: 30_000 },
            &mut |_| {},
        );
        let elapsed = clock.now().duration_since(stream.page.start);
        let picture = outcome.picture.expect("first view");
        let (wrong, missing, _) = stream.page.check(&picture.bgra);
        let speed = (picture.size.h - 1000) as f64 / elapsed.as_secs_f64();
        println!(
            "seed {seed} {hz} Hz, {} frames, {} torn, {elapsed:?}, {speed:.0} px/s, {:?}, {} wrong, {missing} missing, warning {:?}",
            stream.frames,
            stream.torn,
            outcome.end,
            wrong.len(),
            outcome.says
        );
        assert!(stream.torn > 0);
        assert_eq!(outcome.end, End::Bottom);
        assert!(wrong.is_empty() && missing == 0);
        assert!(
            elapsed < Duration::from_secs(20),
            "seed {seed}: {elapsed:?}"
        );
    }
}

/// A touchpad glides down, reverses and goes on. A flick beyond the
/// overlap must leave the height alone until the user scrolls back.
#[test]
fn follow_by_hand_and_recover_after_a_flick() {
    for flick in [false, true] {
        let mut stream = Stream::new(80004, 60, false);
        let start = stream.page.start;
        for (when, from, to, long) in [
            (100, 0, 900, 1100),
            (1300, 900, 500, 300),
            (1700, 500, 1250, 800),
            (2800, 1250, if flick { 3000 } else { 1450 }, 30),
            (3150, if flick { 3000 } else { 1450 }, 1250, 100),
            (3300, 1250, 2000, 800),
        ] {
            stream.page.glides.push(Glide {
                start: start + ms(when as f64),
                from: from as f64,
                to: to as f64,
                long: long as f64,
            });
        }
        let mut clock = Fixed {
            now: Rc::clone(&stream.page.now),
            script: vec![(start + ms(4550.), Control::Done)],
        };
        let (tx, updates) = channel();
        let follow = Tracking {
            automatic: Default::default(),
            update: Box::new(move |p| tx.send(p).unwrap()),
        };
        let (_tx, rx) = channel();
        let outcome = run_tracked(
            &mut stream,
            &mut clock,
            &rx,
            Options { max_height: 30_000 },
            &mut |_| {},
            Some(&follow),
        );
        let updates: Vec<_> = updates.try_iter().collect();
        assert!(updates.len() <= stream.frames);
        assert!(updates.windows(2).all(|p| p[0].height <= p[1].height));
        assert!(updates.windows(2).any(|p| p[1].view_top < p[0].view_top));
        assert_eq!(updates.iter().any(|p| p.status == Status::Lost), flick);
        assert_eq!(updates.last().unwrap().status, Status::Following);
        assert_eq!(
            stream.page.glides.len(),
            6,
            "a manual run sent a wheel turn"
        );
        assert_eq!(outcome.end, End::Done);
        let picture = outcome.picture.unwrap();
        assert_eq!(picture.size.h, 3000);
        assert!(stream.page.check(&picture.bgra).0.is_empty());
        assert_eq!(outcome.says, None);
    }
}

#[test]
fn takeover_before_a_late_turn_never_finishes_silently_short() {
    for (distance, expected) in [(240., Some(1240)), (2000., None)] {
        let mut stream = Stream::new(80004, 30, false);
        let start = stream.page.start;
        stream.page.glides.push(Glide {
            start: start + ms(150.),
            from: 0.,
            to: distance,
            long: 100.,
        });
        let mut clock = Fixed {
            now: Rc::clone(&stream.page.now),
            script: vec![
                (start + ms(65.), Control::UserScrolled),
                (start + ms(100.), Control::Done),
            ],
        };
        let follow = Tracking {
            automatic: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            update: Box::new(|_| {}),
        };
        let (_tx, rx) = channel();
        let outcome = run_tracked(
            &mut stream,
            &mut clock,
            &rx,
            Options { max_height: 30_000 },
            &mut |_| {},
            Some(&follow),
        );
        assert!(!follow.automatic());
        assert_eq!(stream.page.glides.len(), 1);
        assert_eq!(outcome.end, End::Done);
        let picture = outcome.picture.unwrap();
        assert!(stream.page.check(&picture.bgra).0.is_empty());
        match expected {
            Some(h) => {
                assert_eq!(picture.size.h, h);
                assert_eq!(outcome.says, None);
            }
            None => {
                assert_eq!(picture.size.h, 1000);
                assert!(outcome.says.is_some());
            }
        }
    }
}
