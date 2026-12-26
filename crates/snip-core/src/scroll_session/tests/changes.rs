//! Pages that change while they are scrolled, without a message at the end: then the picture
//! has to be right.

use snip_capture::scroll_report::ReportPart;

use super::*;

/// What a page shows late, unnamed by its report, is in the picture, in Facet's own run and by
/// hand.
#[test]
fn what_loads_while_the_page_stands_is_in_the_picture() {
    for auto in [true, false] {
        let now = clock();
        let start = now.get();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut page = Fake::new(if auto { 1200 } else { 1300 }, &now, 2010);
        if auto {
            page.late_load = vec![(at(320), 130, 295)];
        } else {
            page.late_load = (0..5)
                .map(|i| {
                    (
                        at(550 + i * 1000),
                        110 + i as usize * 200,
                        290 + i as usize * 200,
                    )
                })
                .collect();
            page.user = (1..=5).map(|i| (at(i * 1000), 200.0)).collect();
        }
        let ends = if auto { 60_000 } else { 6200 };
        let ran = go(&mut page, &[(ends, Control::Done)], auto, 30_000);
        let picture = ran.outcome.picture.expect("a picture").bgra;
        let rows = picture.chunks(W * 4).enumerate();
        let old: Vec<usize> = (rows.filter(|(y, row)| page.rows[*y] != *row))
            .map(|(y, _)| y)
            .collect();
        let (first, last) = (old.first(), old.last());
        assert_eq!((first, last), (None, None), "auto {auto}");
        assert_eq!(picture.len(), page.rows.concat().len(), "auto {auto}");
    }
}

/// Entries of a list whose length stays the same: one comes in while the page stands, and the
/// last drops out.
struct Swap {
    list: Fake,
    new: Vec<Vec<u8>>,
    came: bool,
}

impl Page for Swap {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        if !self.came && self.list.now.get() - self.list.start >= Duration::from_millis(580) {
            self.came = true;
            self.list.rows.splice(200..200, self.new.drain(..));
            self.list.rows.truncate(900);
        }
        let mut report = self.list.read()?;
        for entry in 0..9 {
            let id = match entry {
                2 if self.came => 10,
                3.. if self.came => entry - 1,
                _ => entry,
            };
            let top = 200 + 100 * entry - self.list.position as i32;
            let rect = Rect {
                left: 100,
                right: 100 + W as i32,
                top,
                bottom: top + 100,
            };
            if rect.intersect(&report.rect).is_some() {
                report.parts.push(ReportPart {
                    id: id as u64 + 1,
                    rect,
                    media: false,
                    control: 50026,
                });
            }
        }
        Ok(report)
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.list.frame()
    }

    fn crop(&self) -> Rect {
        self.list.crop()
    }

    fn routes(&mut self) -> Routes {
        self.list.routes()
    }

    fn covered(&mut self) -> bool {
        false
    }

    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        self.list.scroll(report, plan)
    }
}

#[test]
fn an_entry_that_comes_into_a_list_doubles_no_other() {
    let now = clock();
    let at = |ms: u64| now.get() + Duration::from_millis(ms);
    let mut page = Swap {
        list: Fake::new(900, &now, 3),
        new: rows(1200).drain(900..1000).collect(),
        came: false,
    };
    page.list.user = (1..=4).map(|i| (at(1200 * i), 150.0)).collect();
    let mut timer = Fixed {
        now: Rc::clone(&now),
        script: vec![(at(6200), Control::Done)],
    };
    let (_tx, rx) = channel();
    let options = Options {
        auto: false,
        max_height: 30_000,
    };
    let outcome = run(&mut page, &mut timer, &rx, options, &mut |_| {});
    let picture = outcome.picture.expect("a picture").bgra;
    assert!(picture == page.list.rows.concat());
}

/// Cards that all look alike, with a picture as tall as one of them coming above the view
/// during the first step.
struct Cards {
    now: Rc<Cell<Instant>>,
    sheet: Vec<u8>,
    at: usize,
    came: bool,
}

impl Cards {
    const W: usize = 256;
    const H: usize = 900;
}

impl Page for Cards {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        let above = if self.came { 200 } else { 0 };
        let extent = (1200 + above) as f64;
        let parts = (0..10)
            .map(|card| (card, 240 + 200 * card - self.at as i32))
            .filter(|(_, top)| top + 200 > 0 && *top < Self::H as i32)
            .map(|(card, top)| ReportPart {
                id: card as u64,
                rect: Rect {
                    left: 0,
                    right: Self::W as i32,
                    top,
                    bottom: top + 200,
                },
                media: false,
                control: 50026,
            });
        Ok(ScrollReport {
            owner: 1,
            rect: self.crop(),
            percent: 100.0 * (self.at + above) as f64 / extent,
            view: 100.0 * 900.0 / (extent + 900.0),
            parts: parts.collect(),
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.now.set(self.now.get() + Duration::from_millis(12));
        let row = Self::W * 4;
        Some(self.sheet[row * self.at..row * (self.at + Self::H)].to_vec())
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 0,
            right: Self::W as i32,
            top: 0,
            bottom: Self::H as i32,
        }
    }

    fn routes(&mut self) -> Routes {
        Routes {
            wheel_message: true,
            wheel_input: false,
            percent: Percent::NotTimed,
        }
    }

    fn covered(&mut self) -> bool {
        false
    }

    fn scroll(&mut self, _: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        let Plan::Wheel(notches) = plan else {
            unreachable!("only the wheel moves this page")
        };
        self.at = (self.at as i32 + notches * 267).clamp(0, 1200) as usize;
        self.came = true;
        Ok(())
    }
}

#[test]
fn a_picture_above_cards_that_look_alike_adds_no_card() {
    let now = clock();
    let row = Cards::W * 4;
    let mut sheet: Vec<u8> = rows(2100 * row / (W * 4)).concat();
    for y in 440..1240 {
        let like = (240 + y % 200) * row;
        sheet.copy_within(like..like + row, y * row);
    }
    let mut page = Cards {
        now: Rc::clone(&now),
        sheet,
        at: 300,
        came: false,
    };
    let mut timer = Fixed {
        now: Rc::clone(&now),
        script: vec![(now.get() + Duration::from_secs(30), Control::Done)],
    };
    let (_tx, rx) = channel();
    let options = Options {
        auto: true,
        max_height: 30_000,
    };
    let outcome = run(&mut page, &mut timer, &rx, options, &mut |_| {});
    assert_eq!(outcome.end, End::Bottom);
    let picture = outcome.picture.expect("a picture").bgra;
    assert!(picture == page.sheet[300 * row..2100 * row]);
}
