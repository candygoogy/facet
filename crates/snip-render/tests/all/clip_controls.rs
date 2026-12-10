//! The clip window's controls: the timeline, the trim strip, the clip
//! bar, the volume flyout, the GIF panel and the too-long dialog. Pictures, off-screen on
//! the software backend, at 100 %.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::rect;
use snip_geometry::{Bitmap, Size};
use snip_render::{
    Backdrop, Backend, CLIP_DELETE_FOR_GOOD, ClipBarState, ClipLook, ControlId, ControlState,
    DialogContent, GifPanelState, Image, Motion, Renderer, TimelineView, assert_picture, clip_bar,
    content_dialog, gif_panel, gif_too_long_dialog, paint_clip_bar, paint_content_dialog,
    paint_gif_panel, paint_gif_too_long_dialog, paint_timeline_bar, paint_tooltip,
    paint_volume_flyout, timeline_bar, tooltip_above, volume_flyout,
};

/// Everything at rest.
static SETTLED: Motion = Motion::SETTLED;

const THEMES: [(bool, &str); 2] = [(true, "dark"), (false, "light")];

fn accent(dark: bool) -> [u8; 4] {
    if dark {
        [0xff, 0xc2, 0x4c, 0xff]
    } else {
        [0xb8, 0x5c, 0x00, 0xff]
    }
}

/// The window's Mica, as a flat colour.
fn mica(dark: bool) -> [u8; 4] {
    if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xf3, 0xf3, 0xf3, 0xff]
    }
}

fn look<'a>(dark: bool, focus: Option<ControlId>, backdrop: &'a Backdrop) -> ClipLook<'a> {
    ClipLook {
        dark,
        accent: accent(dark),
        focus,
        motion: &SETTLED,
        backdrop,
        behind: None,
    }
}

/// Twelve frames of a clip: a blue to violet backdrop with a white window on it, the
/// window moving a little from frame to frame.
fn frames(r: &Renderer) -> Vec<Image> {
    (0..12u32)
        .map(|i| {
            let size = Size { w: 96, h: 54 };
            let mut b = Bitmap::new(size);
            for (n, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (n as u32 % size.w, n as u32 / size.w);
                let window = (14 + i..62 + i).contains(&x) && (10..44).contains(&y);
                *px = if window {
                    if y < 15 {
                        [0xee, 0xe8, 0xe8, 0xff]
                    } else {
                        [0xff, 0xff, 0xff, 0xff]
                    }
                } else {
                    let t = (x + i * 6) as f32 / 160.0;
                    [
                        0xf0,
                        (0x80 as f32 - t * 40.0) as u8,
                        (0x60 as f32 + t * 90.0) as u8,
                        0xff,
                    ]
                };
            }
            r.image(&b).unwrap()
        })
        .collect()
}

#[test]
fn timeline_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 680, h: 76 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let view = TimelineView {
            dark,
            accent: accent(dark),
            scale_percent: 100,
            hovered: false,
            thumb: ControlState::Normal,
            focus: None,
            frames: &[],
            frames_opacity: 1.0,
            readouts: None,
        };
        // At rest, then under the pointer with the thumb hovered.
        let rest = timeline_bar(rect(24, 10, 656, 34), 600, 174, None);
        paint_timeline_bar(&mut p, &rest, &view);
        let hovered = timeline_bar(rect(24, 42, 656, 66), 600, 312, None);
        let hover_view = TimelineView {
            hovered: true,
            thumb: ControlState::Hovered,
            ..view
        };
        paint_timeline_bar(&mut p, &hovered, &hover_view);
        p.finish().unwrap();
        assert_picture(&format!("clip-timeline-{theme}"), &t.read_back().unwrap());
    }
}

/// The timeline under the pointer with the time there in its tooltip, to the hundredth
/// ("0:18.40" over a 42 s clip paused at 0:12), and under it a timeline whose
/// thumb has the keyboard focus (the bars' focus ring, round).
#[test]
fn timeline_tooltip_and_focus_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    for (dark, theme) in THEMES {
        let size = Size { w: 680, h: 112 };
        let mut t = r.offscreen(size).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let hovered = TimelineView {
            dark,
            accent: accent(dark),
            scale_percent: 100,
            hovered: true,
            thumb: ControlState::Normal,
            focus: None,
            frames: &[],
            frames_opacity: 1.0,
            readouts: None,
        };
        // 42 s at 60 fps, the playhead at 0:12, the pointer at 0:18.40.
        let row = rect(24, 44, 656, 68);
        let line = timeline_bar(row, 2520, 720, None);
        paint_timeline_bar(&mut p, &line, &hovered);
        let pointer_x = line.track.left + (632.0 * 1104.0 / 2519.0_f32).round() as i32;
        let tip = tooltip_above(
            "0:18.40",
            pointer_x,
            (row.top, row.bottom),
            100,
            rect(0, 0, 680, 112),
        );
        paint_tooltip(&mut p, &tip, dark, 100, 1.0);
        let focused = timeline_bar(rect(24, 80, 656, 104), 2520, 720, None);
        let focus_view = TimelineView {
            hovered: false,
            focus: Some(ControlId::ClipTimeline),
            ..hovered
        };
        paint_timeline_bar(&mut p, &focused, &focus_view);
        p.finish().unwrap();
        assert_picture(
            &format!("clip-timeline-tip-{theme}"),
            &t.read_back().unwrap(),
        );
    }
}

/// At position 0 the played part is empty: no accent shows outside the thumb (no sliver at
/// the track's left end), at 100 % and 150 %, dark and light.
#[test]
fn timeline_at_its_start_shows_no_accent_outside_the_thumb() {
    let r = Renderer::new(Backend::Software).unwrap();
    for (dark, _) in THEMES {
        for scale in [100u32, 150] {
            let mut t = r.offscreen(Size { w: 200, h: 60 }).unwrap();
            let mut p = t.begin().unwrap();
            p.clear(mica(dark));
            let view = TimelineView {
                dark,
                accent: accent(dark),
                scale_percent: scale,
                hovered: false,
                thumb: ControlState::Normal,
                focus: None,
                frames: &[],
                frames_opacity: 1.0,
                readouts: None,
            };
            let line = timeline_bar(rect(40, 18, 180, 42), 600, 0, None);
            paint_timeline_bar(&mut p, &line, &view);
            p.finish().unwrap();
            let b = t.read_back().unwrap();
            let radius = 10.0 * scale as f32 / 100.0 + 0.75;
            let a = accent(dark);
            for (n, px) in b.bgra.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = ((n as u32 % b.size.w) as f32, (n as u32 / b.size.w) as f32);
                let (dx, dy) = (x + 0.5 - 40.0, y + 0.5 - 30.0);
                if (dx * dx + dy * dy).sqrt() <= radius {
                    continue;
                }
                let near = px
                    .iter()
                    .zip(a)
                    .take(3)
                    .all(|(c, a)| (i32::from(*c) - i32::from(a)).abs() < 40);
                assert!(
                    !near,
                    "accent at ({x}, {y}): {px:?} (dark {dark}, {scale} %)"
                );
            }
        }
    }
}

#[test]
fn trim_strip_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let images = frames(&r);
    let refs: Vec<&Image> = images.iter().collect();
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 680, h: 124 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let strip = timeline_bar(rect(40, 48, 640, 108), 1800, 666, Some((324, 1160)));
        let view = TimelineView {
            dark,
            accent: accent(dark),
            scale_percent: 100,
            hovered: false,
            thumb: ControlState::Normal,
            focus: Some(ControlId::TrimStart),
            frames: &refs,
            frames_opacity: 1.0,
            readouts: Some([("0:05.400", "frame 324"), ("0:19.333", "frame 1160")]),
        };
        paint_timeline_bar(&mut p, &strip, &view);
        p.finish().unwrap();
        assert_picture(&format!("clip-trim-{theme}"), &t.read_back().unwrap());
    }
}

/// Trim mode at the clip's start, a short part kept (the readouts held inside the strip and
/// apart), over the bar in trim mode: the playhead's time to the millisecond, "Keeps …"
/// before Cancel and Apply; under it the bar while the trim runs.
#[test]
fn trim_mode_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let images = frames(&r);
    let refs: Vec<&Image> = images.iter().collect();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 680, h: 210 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let strip = timeline_bar(rect(30, 44, 650, 104), 1800, 20, Some((0, 39)));
        let view = TimelineView {
            dark,
            accent: accent(dark),
            scale_percent: 100,
            hovered: false,
            thumb: ControlState::Normal,
            focus: None,
            frames: &refs,
            frames_opacity: 1.0,
            readouts: Some([("0:00.000", "frame 0"), ("0:00.650", "frame 39")]),
        };
        paint_timeline_bar(&mut p, &strip, &view);
        let trim = ClipBarState {
            playing: false,
            muted: false,
            volume: 1.0,
            position_ms: 333,
            duration_ms: 30_000,
            trimming: true,
            busy: None,
            kept_ms: 667,
            kept_frames: 40,
            temporary: false,
        };
        let bar = clip_bar(rect(16, 112, 664, 156), 100, &trim);
        paint_clip_bar(&mut p, &bar, &trim, &look(dark, None, &backdrop));
        let busy = ClipBarState {
            busy: Some("Trimming 40%".into()),
            ..trim
        };
        let bar = clip_bar(rect(16, 160, 664, 204), 100, &busy);
        paint_clip_bar(&mut p, &bar, &busy, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(&format!("clip-trim-mode-{theme}"), &t.read_back().unwrap());
    }
}

#[test]
fn clip_bar_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 680, h: 230 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let paused = ClipBarState {
            playing: false,
            muted: false,
            volume: 0.72,
            position_ms: 12_400,
            duration_ms: 42_000,
            trimming: false,
            busy: None,
            kept_ms: 0,
            kept_frames: 0,
            temporary: false,
        };
        // Paused, Trim under the pointer, Play with the keyboard focus.
        let mut bar = clip_bar(rect(16, 10, 664, 54), 100, &paused);
        bar.controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipTrim)
            .unwrap()
            .state = ControlState::Hovered;
        paint_clip_bar(
            &mut p,
            &bar,
            &paused,
            &look(dark, Some(ControlId::ClipPlay), &backdrop),
        );
        // Playing, the volume flyout open over Volume.
        let playing = ClipBarState {
            playing: true,
            ..paused.clone()
        };
        // Delete under the pointer, as its neighbours look hovered.
        let mut bar = clip_bar(rect(16, 118, 664, 162), 100, &playing);
        bar.controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipDelete)
            .unwrap()
            .state = ControlState::Hovered;
        let volume = bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipVolume)
            .unwrap();
        volume.state = ControlState::Pressed;
        let flyout = volume_flyout(volume.rect, 100, playing.volume, false);
        paint_clip_bar(&mut p, &bar, &playing, &look(dark, None, &backdrop));
        paint_volume_flyout(&mut p, &flyout, &look(dark, None, &backdrop));
        // Trimming: the work in place of the time, Apply disabled.
        let busy = ClipBarState {
            trimming: true,
            busy: Some("Trimming 40%".into()),
            ..paused.clone()
        };
        let bar = clip_bar(rect(16, 176, 664, 220), 100, &busy);
        paint_clip_bar(&mut p, &bar, &busy, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(&format!("clip-bar-{theme}"), &t.read_back().unwrap());
    }
}

/// A temporary clip's bar (auto-save off): no folder and no Delete, Save as at the right
/// edge, the divider between Create GIF and Copy kept.
#[test]
fn clip_bar_temporary_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 680, h: 64 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let temporary = ClipBarState {
            playing: false,
            muted: false,
            volume: 0.72,
            position_ms: 12_400,
            duration_ms: 42_000,
            trimming: false,
            busy: None,
            kept_ms: 0,
            kept_frames: 0,
            temporary: true,
        };
        let mut bar = clip_bar(rect(16, 10, 664, 54), 100, &temporary);
        bar.controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipSaveAs)
            .unwrap()
            .state = ControlState::Hovered;
        paint_clip_bar(&mut p, &bar, &temporary, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(
            &format!("clip-bar-temporary-{theme}"),
            &t.read_back().unwrap(),
        );
    }
}

#[test]
fn clip_bar_picture_at_150_percent() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let mut t = r.offscreen(Size { w: 1000, h: 250 }).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(mica(true));
    let paused = ClipBarState {
        playing: false,
        muted: false,
        volume: 0.72,
        position_ms: 12_400,
        duration_ms: 42_000,
        trimming: false,
        busy: None,
        kept_ms: 0,
        kept_frames: 0,
        temporary: false,
    };
    let mut bar = clip_bar(rect(24, 15, 976, 81), 150, &paused);
    bar.controls
        .iter_mut()
        .find(|c| c.id == ControlId::ClipGif)
        .unwrap()
        .state = ControlState::Hovered;
    paint_clip_bar(
        &mut p,
        &bar,
        &paused,
        &look(true, Some(ControlId::ClipCopy), &backdrop),
    );
    let playing = ClipBarState {
        playing: true,
        muted: true,
        ..paused.clone()
    };
    let bar = clip_bar(rect(24, 170, 976, 236), 150, &playing);
    let volume = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::ClipVolume)
        .unwrap();
    let flyout = volume_flyout(volume.rect, 150, 0.0, true);
    paint_clip_bar(&mut p, &bar, &playing, &look(true, None, &backdrop));
    paint_volume_flyout(&mut p, &flyout, &look(true, None, &backdrop));
    p.finish().unwrap();
    assert_picture("clip-bar-150-dark", &t.read_back().unwrap());
}

#[test]
fn gif_panel_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 708, h: 448 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let idle = GifPanelState {
            quality: 24,
            width: 640,
            seconds: 12,
            size: Size { w: 640, h: 360 },
            bytes: Some(3_250_586),
            size_unknown: false,
            progress: None,
            size_fade: 1.0,
            size_was: None,
            dims_fade: 1.0,
            size_was_opacity: 1.0,
            work_fade: 1.0,
        };
        let mut panel = gif_panel(rect(300, 432, 346, 440), 100, &idle);
        panel
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::GifLow)
            .unwrap()
            .state = ControlState::Hovered;
        paint_gif_panel(
            &mut p,
            &panel,
            &idle,
            &look(dark, Some(ControlId::GifExport), &backdrop),
        );
        let exporting = GifPanelState {
            progress: Some((false, 42)),
            ..idle
        };
        let panel = gif_panel(rect(650, 432, 692, 440), 100, &exporting);
        paint_gif_panel(&mut p, &panel, &exporting, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(&format!("gif-panel-{theme}"), &t.read_back().unwrap());
    }
}

/// The panel as the clip window drives it, settled: left, idle with 800 px
/// greyed out for a clip 700 px wide, its size estimated; right, copying.
#[test]
fn clip_gif_panel_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 708, h: 448 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let idle = GifPanelState {
            quality: 12,
            width: 640,
            seconds: 30,
            size: Size { w: 640, h: 366 },
            bytes: Some(812_000),
            size_unknown: false,
            progress: None,
            size_fade: 1.0,
            size_was: None,
            dims_fade: 1.0,
            size_was_opacity: 1.0,
            work_fade: 1.0,
        };
        let mut panel = gif_panel(rect(300, 432, 346, 440), 100, &idle);
        panel
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::GifWidth(800))
            .unwrap()
            .state = ControlState::Disabled;
        paint_gif_panel(&mut p, &panel, &idle, &look(dark, None, &backdrop));
        let copying = GifPanelState {
            progress: Some((true, 63)),
            ..idle
        };
        let panel = gif_panel(rect(650, 432, 692, 440), 100, &copying);
        paint_gif_panel(&mut p, &panel, &copying, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(&format!("clip-gif-panel-{theme}"), &t.read_back().unwrap());
    }
}

#[test]
fn gif_too_long_dialog_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let images = frames(&r);
    for (dark, theme) in THEMES {
        let window = rect(0, 0, 600, 340);
        let mut t = r.offscreen(Size { w: 600, h: 340 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        // The video behind, so the smoke shows.
        p.bitmap(
            &images[3],
            rect(0, 0, 12, 54),
            snip_geometry::RectF {
                left: 16.0,
                top: 16.0,
                right: 584.0,
                bottom: 336.0,
            },
        );
        let dialog = gif_too_long_dialog(window, 100);
        paint_gif_too_long_dialog(
            &mut p,
            &dialog,
            window,
            &look(dark, Some(ControlId::GifContinue), &backdrop),
        );
        p.finish().unwrap();
        assert_picture(&format!("gif-too-long-{theme}"), &t.read_back().unwrap());
    }
}

/// Delete's question when the Recycle Bin cannot take the clip: the content dialog over the
/// clip, Delete the accent one, focused here.
#[test]
fn clip_delete_for_good_dialog_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let images = frames(&r);
    for (dark, theme) in THEMES {
        let window = rect(0, 0, 600, 340);
        let mut t = r.offscreen(Size { w: 600, h: 340 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        // The video behind, so the smoke shows.
        p.bitmap(
            &images[3],
            rect(0, 0, 12, 54),
            snip_geometry::RectF {
                left: 16.0,
                top: 16.0,
                right: 584.0,
                bottom: 336.0,
            },
        );
        let dialog = content_dialog(window, 100, &CLIP_DELETE_FOR_GOOD);
        paint_content_dialog(
            &mut p,
            &dialog,
            window,
            &CLIP_DELETE_FOR_GOOD,
            &look(dark, Some(ControlId::DialogPrimary), &backdrop),
        );
        p.finish().unwrap();
        assert_picture(
            &format!("clip-delete-for-good-{theme}"),
            &t.read_back().unwrap(),
        );
    }
}

/// The editor's unsaved-changes question: the same content dialog with three buttons and
/// a one-line message, Save the accent one, focused here.
#[test]
fn unsaved_question_dialog_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    const UNSAVED: DialogContent = DialogContent {
        title: snip_win::UNSAVED_TITLE,
        message: snip_win::UNSAVED_TEXT,
        lines: 1,
        buttons: &[
            (ControlId::DialogPrimary, snip_win::SAVE_LABEL),
            (ControlId::DialogSecondary, snip_win::DISCARD_LABEL),
            (ControlId::DialogClose, snip_win::CANCEL_LABEL),
        ],
    };
    for (dark, theme) in THEMES {
        let window = rect(0, 0, 600, 300);
        let mut t = r.offscreen(Size { w: 600, h: 300 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let dialog = content_dialog(window, 100, &UNSAVED);
        paint_content_dialog(
            &mut p,
            &dialog,
            window,
            &UNSAVED,
            &look(dark, Some(ControlId::DialogPrimary), &backdrop),
        );
        p.finish().unwrap();
        assert_picture(
            &format!("unsaved-question-{theme}"),
            &t.read_back().unwrap(),
        );
    }
}

/// The panel whose size estimate failed: "Size unknown" where the size goes.
#[test]
fn gif_panel_size_unknown_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    for (dark, theme) in THEMES {
        let mut t = r.offscreen(Size { w: 520, h: 448 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(dark));
        let state = GifPanelState {
            quality: 24,
            width: 640,
            seconds: 30,
            size: Size { w: 640, h: 360 },
            bytes: None,
            size_unknown: true,
            progress: None,
            size_fade: 1.0,
            size_was: None,
            dims_fade: 1.0,
            size_was_opacity: 1.0,
            work_fade: 1.0,
        };
        let panel = gif_panel(rect(470, 432, 516, 440), 100, &state);
        paint_gif_panel(&mut p, &panel, &state, &look(dark, None, &backdrop));
        p.finish().unwrap();
        assert_picture(
            &format!("gif-panel-size-unknown-{theme}"),
            &t.read_back().unwrap(),
        );
    }
}

/// The size line's "W × H px" cross-fades from the old width's size to the new one's, and
/// the chosen quality dims with the work's cross-fade instead of at once.
#[test]
fn gif_panel_line_and_dim_follow_their_fades() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let idle = GifPanelState {
        quality: 24,
        width: 640,
        seconds: 12,
        size: Size { w: 640, h: 360 },
        bytes: Some(3_250_586),
        size_unknown: false,
        progress: None,
        size_fade: 1.0,
        size_was: None,
        dims_fade: 1.0,
        size_was_opacity: 1.0,
        work_fade: 1.0,
    };
    let paint = |s: &GifPanelState| {
        let panel = gif_panel(rect(300, 432, 346, 440), 100, s);
        let mut t = r.offscreen(Size { w: 360, h: 448 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(mica(true));
        paint_gif_panel(&mut p, &panel, s, &look(true, None, &backdrop));
        p.finish().unwrap();
        (t.read_back().unwrap(), panel)
    };
    // A wider width chosen: the line starts as the old size and ends as the new.
    let wider = GifPanelState {
        width: 800,
        size: Size { w: 800, h: 450 },
        ..idle.clone()
    };
    let fading = |k: f32| GifPanelState {
        size_was: Some(idle.size),
        dims_fade: k,
        size_was_opacity: 1.0,
        ..wider.clone()
    };
    let old_line = GifPanelState {
        size: idle.size,
        ..wider.clone()
    };
    assert!(
        paint(&fading(0.0)).0 == paint(&old_line).0,
        "it starts as the old size"
    );
    assert!(
        paint(&fading(1.0)).0 == paint(&wider).0,
        "it ends as the new size"
    );
    let mid = paint(&fading(0.5)).0;
    assert!(mid != paint(&old_line).0 && mid != paint(&wider).0);

    // Work starting: the chosen card has not dimmed yet at the cross-fade's start.
    let (before, panel) = paint(&idle);
    let card = panel
        .controls
        .iter()
        .find(|c| c.id == ControlId::GifHigh)
        .unwrap()
        .rect;
    let region = |b: &Bitmap| -> Vec<u8> {
        (card.top..card.bottom)
            .flat_map(|y| {
                let row = (y as usize * b.size.w as usize + card.left as usize) * 4;
                b.bgra[row..row + (card.right - card.left) as usize * 4].to_vec()
            })
            .collect()
    };
    let starting = GifPanelState {
        progress: Some((false, 0)),
        work_fade: 0.0,
        ..idle.clone()
    };
    let working = GifPanelState {
        work_fade: 1.0,
        ..starting.clone()
    };
    assert!(region(&paint(&starting).0) == region(&before));
    assert!(region(&paint(&working).0) != region(&before));
}
