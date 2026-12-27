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
