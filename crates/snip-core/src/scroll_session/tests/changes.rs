//! Pages that change while they are scrolled, without a message at the end: then the picture
//! has to be right.

use snip_capture::scroll_report::ReportPart;

use super::*;

/// What a page shows late, unnamed by its report, is in the picture.
#[test]
fn what_loads_while_the_page_stands_is_in_the_picture() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(1200, &now, 2010);
    page.late_load = vec![(at(320), 130, 295)];
    let ran = go(&mut page, &[(60_000, Control::Done)], 30_000);
    let picture = ran.outcome.picture.expect("a picture").bgra;
    let rows = picture.chunks(W * 4).enumerate();
    let old: Vec<usize> = (rows.filter(|(y, row)| page.rows[*y] != *row))
        .map(|(y, _)| y)
        .collect();
    let (first, last) = (old.first(), old.last());
    assert_eq!((first, last), (None, None));
    assert_eq!(picture.len(), page.rows.concat().len());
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
    let options = Options { max_height: 30_000 };
    let outcome = run(&mut page, &mut timer, &rx, options, &mut |_| {});
    assert_eq!(outcome.end, End::Bottom);
    let picture = outcome.picture.expect("a picture").bgra;
    assert!(picture == page.sheet[300 * row..2100 * row]);
}
