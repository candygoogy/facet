//! The clip window's controls: the timeline, the trim strip, the clip
//! bar, the volume flyout, the GIF panel and the too-long dialog. Pictures, off-screen on
//! the software backend, at 100 %.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{mica, paint_offscreen, rect, window_accent as accent};
use snip_geometry::{Bitmap, Size};
use snip_render::{
    Backdrop, Backend, CLIP_DELETE_FOR_GOOD, ClipBarState, ClipLook, Control, ControlId,
    ControlState, DialogContent, GifPanelState, Image, Motion, Painter, Renderer, TimelineView,
    assert_picture, clip_bar, content_dialog, gif_panel, gif_too_long_dialog, paint_clip_bar,
    paint_content_dialog, paint_gif_panel, paint_gif_too_long_dialog, paint_timeline_bar,
    paint_tooltip, paint_volume_flyout, timeline_bar, tooltip_above, volume_flyout,
};

/// Everything at rest.
static SETTLED: Motion = Motion::SETTLED;

const THEMES: [(bool, &str); 2] = [(true, "dark"), (false, "light")];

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

/// One synthetic clip frame. The white window moves over a blue to violet backdrop.
fn frame(r: &Renderer, i: u32) -> Image {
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
}

fn frames(r: &Renderer) -> Vec<Image> {
    (0..12).map(|i| frame(r, i)).collect()
}

fn timeline<'a>(dark: bool, scale_percent: u32) -> TimelineView<'a> {
    TimelineView {
        dark,
        accent: accent(dark),
        scale_percent,
        hovered: false,
        thumb: ControlState::Normal,
        focus: None,
        frames: &[],
        frames_opacity: 1.0,
        readouts: None,
    }
}

#[track_caller]
fn control(controls: &mut [Control], id: ControlId) -> &mut Control {
    controls.iter_mut().find(|c| c.id == id).unwrap()
}

fn pictures(r: &Renderer, name: &str, size: Size, paint: impl Fn(&mut Painter<'_>, bool)) {
    for (dark, theme) in THEMES {
        let picture = paint_offscreen(r, size, |p| {
            p.clear(mica(dark));
            paint(p, dark);
        });
        assert_picture(&format!("{name}-{theme}"), &picture);
    }
}

#[test]
fn timeline_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    // At rest, then under the pointer with the thumb hovered.
    let rest = timeline_bar(rect(24, 10, 656, 34), 600, 174, None);
    let hovered = timeline_bar(rect(24, 42, 656, 66), 600, 312, None);
    pictures(&r, "clip-timeline", Size { w: 680, h: 76 }, |p, dark| {
        let view = timeline(dark, 100);
        paint_timeline_bar(p, &rest, &view);
        let hover_view = TimelineView {
            hovered: true,
            thumb: ControlState::Hovered,
            ..view
        };
        paint_timeline_bar(p, &hovered, &hover_view);
    });
}

/// The timeline under the pointer with the time there in its tooltip, to the hundredth
/// ("0:18.40" over a 42 s clip paused at 0:12), and under it a timeline whose
/// thumb has the keyboard focus (the bars' focus ring, round).
#[test]
fn timeline_tooltip_and_focus_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 680, h: 112 };
    // 42 s at 60 fps, the playhead at 0:12, the pointer at 0:18.40.
    let row = rect(24, 44, 656, 68);
    let line = timeline_bar(row, 2520, 720, None);
    let pointer_x = line.track.left + (632.0 * 1104.0 / 2519.0_f32).round() as i32;
    let tip = tooltip_above(
        "0:18.40",
        pointer_x,
        (row.top, row.bottom),
        100,
        rect(0, 0, 680, 112),
    );
    let focused = timeline_bar(rect(24, 80, 656, 104), 2520, 720, None);
    pictures(&r, "clip-timeline-tip", size, |p, dark| {
        let hovered = TimelineView {
            hovered: true,
            ..timeline(dark, 100)
        };
        paint_timeline_bar(p, &line, &hovered);
        paint_tooltip(p, &tip, dark, 100, 1.0);
        let focus_view = TimelineView {
            hovered: false,
            focus: Some(ControlId::ClipTimeline),
            ..hovered
        };
        paint_timeline_bar(p, &focused, &focus_view);
    });
}

/// At position 0 the played part is empty: no accent shows outside the thumb (no sliver at
/// the track's left end), at 100 % and 150 %, dark and light.
#[test]
fn timeline_at_its_start_shows_no_accent_outside_the_thumb() {
    let r = Renderer::new(Backend::Software).unwrap();
    let line = timeline_bar(rect(40, 18, 180, 42), 600, 0, None);
    for (dark, _) in THEMES {
        let a = accent(dark);
        for scale in [100u32, 150] {
            let b = paint_offscreen(&r, Size { w: 200, h: 60 }, |p| {
                p.clear(mica(dark));
                paint_timeline_bar(p, &line, &timeline(dark, scale));
            });
            let radius = 10.0 * scale as f32 / 100.0 + 0.75;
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
    let strip = timeline_bar(rect(40, 48, 640, 108), 1800, 666, Some((324, 1160)));
    pictures(&r, "clip-trim", Size { w: 680, h: 124 }, |p, dark| {
        let view = TimelineView {
            focus: Some(ControlId::TrimStart),
            frames: &refs,
            readouts: Some([("0:05.400", "frame 324"), ("0:19.333", "frame 1160")]),
            ..timeline(dark, 100)
        };
        paint_timeline_bar(p, &strip, &view);
    });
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
    let strip = timeline_bar(rect(30, 44, 650, 104), 1800, 20, Some((0, 39)));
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
    let trim_bar = clip_bar(rect(16, 112, 664, 156), 100, &trim);
    let busy = ClipBarState {
        busy: Some("Trimming 40%".into()),
        ..trim
    };
    let busy_bar = clip_bar(rect(16, 160, 664, 204), 100, &busy);
    pictures(&r, "clip-trim-mode", Size { w: 680, h: 210 }, |p, dark| {
        let view = TimelineView {
            frames: &refs,
            readouts: Some([("0:00.000", "frame 0"), ("0:00.650", "frame 39")]),
            ..timeline(dark, 100)
        };
        paint_timeline_bar(p, &strip, &view);
        let look = look(dark, None, &backdrop);
        paint_clip_bar(p, &trim_bar, &trim, &look);
        paint_clip_bar(p, &busy_bar, &busy, &look);
    });
}

fn paused_clip() -> ClipBarState {
    ClipBarState {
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
    }
}

fn idle_gif() -> GifPanelState {
    GifPanelState {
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
    }
}

#[test]
fn clip_bar_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    // Paused with Trim hovered and Play focused.
    let paused = paused_clip();
    let mut pause_bar = clip_bar(rect(16, 10, 664, 54), 100, &paused);
    control(&mut pause_bar.controls, ControlId::ClipTrim).state = ControlState::Hovered;
    // Playing with the volume flyout open and Delete hovered.
    let playing = ClipBarState {
        playing: true,
        ..paused.clone()
    };
    let mut play_bar = clip_bar(rect(16, 118, 664, 162), 100, &playing);
    control(&mut play_bar.controls, ControlId::ClipDelete).state = ControlState::Hovered;
    let volume = control(&mut play_bar.controls, ControlId::ClipVolume);
    volume.state = ControlState::Pressed;
    let flyout = volume_flyout(volume.rect, 100, playing.volume, false);
    // Trimming with progress in place of the time and Apply disabled.
    let busy = ClipBarState {
        trimming: true,
        busy: Some("Trimming 40%".into()),
        ..paused
    };
    let busy_bar = clip_bar(rect(16, 176, 664, 220), 100, &busy);
    pictures(&r, "clip-bar", Size { w: 680, h: 230 }, |p, dark| {
        let focused = look(dark, Some(ControlId::ClipPlay), &backdrop);
        let normal = look(dark, None, &backdrop);
        paint_clip_bar(p, &pause_bar, &paused, &focused);
        paint_clip_bar(p, &play_bar, &playing, &normal);
        paint_volume_flyout(p, &flyout, &normal);
        paint_clip_bar(p, &busy_bar, &busy, &normal);
    });
}

/// A temporary clip's bar (auto-save off): no folder and no Delete, Save as at the right
/// edge, the divider between Create GIF and Copy kept.
#[test]
fn clip_bar_temporary_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let temporary = ClipBarState {
        temporary: true,
        ..paused_clip()
    };
    let mut bar = clip_bar(rect(16, 10, 664, 54), 100, &temporary);
    control(&mut bar.controls, ControlId::ClipSaveAs).state = ControlState::Hovered;
    pictures(
        &r,
        "clip-bar-temporary",
        Size { w: 680, h: 64 },
        |p, dark| {
            paint_clip_bar(p, &bar, &temporary, &look(dark, None, &backdrop));
        },
    );
}

#[test]
fn clip_bar_picture_at_150_percent() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let paused = paused_clip();
    let mut pause_bar = clip_bar(rect(24, 15, 976, 81), 150, &paused);
    control(&mut pause_bar.controls, ControlId::ClipGif).state = ControlState::Hovered;
    let playing = ClipBarState {
        playing: true,
        muted: true,
        ..paused.clone()
    };
    let play_bar = clip_bar(rect(24, 170, 976, 236), 150, &playing);
    let volume = play_bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::ClipVolume)
        .unwrap();
    let flyout = volume_flyout(volume.rect, 150, 0.0, true);
    let picture = paint_offscreen(&r, Size { w: 1000, h: 250 }, |p| {
        p.clear(mica(true));
        let focused = look(true, Some(ControlId::ClipCopy), &backdrop);
        let normal = look(true, None, &backdrop);
        paint_clip_bar(p, &pause_bar, &paused, &focused);
        paint_clip_bar(p, &play_bar, &playing, &normal);
        paint_volume_flyout(p, &flyout, &normal);
    });
    assert_picture("clip-bar-150-dark", &picture);
}

#[test]
fn gif_panel_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let idle = idle_gif();
    let mut idle_panel = gif_panel(rect(300, 432, 346, 440), 100, &idle);
    control(&mut idle_panel.controls, ControlId::GifLow).state = ControlState::Hovered;
    let exporting = GifPanelState {
        progress: Some((false, 42)),
        ..idle
    };
    let panel = gif_panel(rect(650, 432, 692, 440), 100, &exporting);
    pictures(&r, "gif-panel", Size { w: 708, h: 448 }, |p, dark| {
        paint_gif_panel(
            p,
            &idle_panel,
            &idle,
            &look(dark, Some(ControlId::GifExport), &backdrop),
        );
        paint_gif_panel(p, &panel, &exporting, &look(dark, None, &backdrop));
    });
}

/// The panel as the clip window drives it, settled: left, idle with 800 px
/// greyed out for a clip 700 px wide, its size estimated; right, copying.
#[test]
fn clip_gif_panel_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let idle = GifPanelState {
        quality: 12,
        seconds: 30,
        size: Size { w: 640, h: 366 },
        bytes: Some(812_000),
        ..idle_gif()
    };
    let mut idle_panel = gif_panel(rect(300, 432, 346, 440), 100, &idle);
    control(&mut idle_panel.controls, ControlId::GifWidth(800)).state = ControlState::Disabled;
    let copying = GifPanelState {
        progress: Some((true, 63)),
        ..idle
    };
    let panel = gif_panel(rect(650, 432, 692, 440), 100, &copying);
    pictures(&r, "clip-gif-panel", Size { w: 708, h: 448 }, |p, dark| {
        let look = look(dark, None, &backdrop);
        paint_gif_panel(p, &idle_panel, &idle, &look);
        paint_gif_panel(p, &panel, &copying, &look);
    });
}

fn paint_clip_background(p: &mut Painter<'_>, image: &Image) {
    // The video behind, so the smoke shows.
    p.bitmap(
        image,
        rect(0, 0, 12, 54),
        snip_geometry::RectF {
            left: 16.0,
            top: 16.0,
            right: 584.0,
            bottom: 336.0,
        },
    );
}

#[test]
fn gif_too_long_dialog_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let background = frame(&r, 3);
    let window = rect(0, 0, 600, 340);
    let dialog = gif_too_long_dialog(window, 100);
    pictures(&r, "gif-too-long", window.size(), |p, dark| {
        paint_clip_background(p, &background);
        paint_gif_too_long_dialog(
            p,
            &dialog,
            window,
            &look(dark, Some(ControlId::GifContinue), &backdrop),
        );
    });
}

/// Delete's question when the Recycle Bin cannot take the clip: the content dialog over the
/// clip, Delete the accent one, focused here.
#[test]
fn clip_delete_for_good_dialog_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let background = frame(&r, 3);
    let window = rect(0, 0, 600, 340);
    let dialog = content_dialog(window, 100, &CLIP_DELETE_FOR_GOOD);
    pictures(&r, "clip-delete-for-good", window.size(), |p, dark| {
        paint_clip_background(p, &background);
        paint_content_dialog(
            p,
            &dialog,
            window,
            &CLIP_DELETE_FOR_GOOD,
            &look(dark, Some(ControlId::DialogPrimary), &backdrop),
        );
    });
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
    let window = rect(0, 0, 600, 300);
    let dialog = content_dialog(window, 100, &UNSAVED);
    pictures(&r, "unsaved-question", window.size(), |p, dark| {
        paint_content_dialog(
            p,
            &dialog,
            window,
            &UNSAVED,
            &look(dark, Some(ControlId::DialogPrimary), &backdrop),
        );
    });
}

/// The panel whose size estimate failed: "Size unknown" where the size goes.
#[test]
fn gif_panel_size_unknown_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let state = GifPanelState {
        seconds: 30,
        bytes: None,
        size_unknown: true,
        ..idle_gif()
    };
    let panel = gif_panel(rect(470, 432, 516, 440), 100, &state);
    pictures(
        &r,
        "gif-panel-size-unknown",
        Size { w: 520, h: 448 },
        |p, dark| {
            paint_gif_panel(p, &panel, &state, &look(dark, None, &backdrop));
        },
    );
}

/// The size line's "W × H px" cross-fades from the old width's size to the new one's, and
/// the chosen quality dims with the work's cross-fade instead of at once.
#[test]
fn gif_panel_line_and_dim_follow_their_fades() {
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let idle = idle_gif();
    let paint = |s: &GifPanelState| {
        let panel = gif_panel(rect(300, 432, 346, 440), 100, s);
        let image = paint_offscreen(&r, Size { w: 360, h: 448 }, |p| {
            p.clear(mica(true));
            paint_gif_panel(p, &panel, s, &look(true, None, &backdrop));
        });
        (image, panel)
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
    let old = paint(&old_line).0;
    let new = paint(&wider).0;
    assert!(paint(&fading(0.0)).0 == old, "it starts as the old size");
    assert!(paint(&fading(1.0)).0 == new, "it ends as the new size");
    let mid = paint(&fading(0.5)).0;
    assert!(mid != old && mid != new);

    // Work starting: the chosen card has not dimmed yet at the cross-fade's start.
    let (before, panel) = paint(&idle);
    let card = panel
        .controls
        .iter()
        .find(|c| c.id == ControlId::GifHigh)
        .unwrap()
        .rect;
    let before = before.crop(card).unwrap();
    let card_in = |state: &GifPanelState| paint(state).0.crop(card).unwrap();
    let starting = GifPanelState {
        progress: Some((false, 0)),
        work_fade: 0.0,
        ..idle.clone()
    };
    let working = GifPanelState {
        work_fade: 1.0,
        ..starting.clone()
    };
    assert!(
        card_in(&starting) == before,
        "the card dimmed before work started"
    );
    assert!(card_in(&working) != before, "the working card did not dim");
}
