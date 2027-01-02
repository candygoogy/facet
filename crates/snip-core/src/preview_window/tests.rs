use super::*;
use snip_render::Backend;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

/// Narrator hears a card's lines once, when it appears: not again for its picture, a
/// repaint or the pointer; a newer card is a new voice and says its own. The pointer's
/// button is news only when it changes.
#[test]
fn a_card_is_announced_once_and_each_button_when_reached() {
    let mut voice = CardVoice::default();
    assert!(voice.appear());
    assert!(!voice.appear());
    assert!(!voice.appear());
    assert!(CardVoice::default().appear());

    assert!(!voice.hover(None));
    assert!(voice.hover(Some("Close")));
    assert!(!voice.hover(Some("Close")));
    assert!(voice.hover(Some("Mark up")));
    assert!(voice.hover(None));
    assert!(!voice.hover(None));
    assert!(!voice.appear());
}

#[test]
fn card_timeout_waits_for_the_first_post_show_paint() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let card = Card {
        hidden: true,
        note: PreviewNote::None,
        auto_save: true,
        name: NAME,
    };
    let p = Preview::show_card(
        &renderer,
        &HostSlot::default(),
        Picture::None,
        card,
        4,
        Box::new(|_| {}),
        None,
    )
    .unwrap();
    let timer = &p.shared.stay_timer;
    let hwnd = p.shared.hwnd.get().unwrap();
    let mut inner = p.shared.inner.borrow_mut();
    assert!(inner.stale && !inner.animate);
    assert_eq!(timer.id.get(), 0);
    for _ in 0..=MAX_FRAME_DEFERS {
        assert_eq!(tick(&mut inner, hwnd, Some(&renderer), timer), None);
        if !inner.stale {
            break;
        }
        assert_eq!(timer.id.get(), 0);
    }
    assert!(!inner.stale && timer.id.get() != 0);
}

/// Shows a card of a grey picture for 1 second and pumps messages and frames until it
/// reports. Keep the pointer away from the bottom right corner, or it stays.
#[test]
#[ignore = "desktop: shows a preview on a hidden desktop. Run `cargo xtask hidden`"]
fn times_out_with_exactly_one_dismissed() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut thumb = Bitmap::new(Size { w: 640, h: 360 });
    thumb.bgra.fill(0x80);
    let thumb = std::sync::Arc::new(thumb);
    let got = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&got);
    let slot = HostSlot::default();
    let preview = Preview::show(
        &renderer,
        &slot,
        crate::notify::Picture::Whole(thumb),
        PreviewNote::None,
        true,
        1,
        move |a| {
            sink.borrow_mut().push(a);
        },
        None,
    )
    .unwrap();
    assert!(preview.is_open());
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        // SAFETY: `msg` is a live local; this thread's own messages.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if preview.frame_waits().is_some() {
            preview.on_frame(None, Some(&renderer));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
    assert!(!preview.is_open());
    // The window waits, hidden, for the next card.
    assert!(slot.borrow().is_some());
}

/// A card on a hidden window of its class, never shown, its actions collected; at rest,
/// or with `animate` false as with Windows' "Animation effects" off. With `renderer` the
/// window is a host's (made by it, going back to the card's slot when it ends); without,
/// it has no swap chain (it paints nothing): destroy the window after.
fn hidden_card(
    animate: bool,
    renderer: Option<&Renderer>,
) -> (Rc<Shared>, Rc<RefCell<Vec<PreviewAction>>>) {
    use windows::Win32::UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_CAPTION, WS_POPUP};
    let rect = Rect {
        left: 0,
        top: 0,
        right: 360,
        bottom: 300,
    };
    let host = renderer.map(|r| Host::new(r, CLASS, NAME, Some(wndproc), rect, false).unwrap());
    let hwnd = match &host {
        Some(h) => h.hwnd(),
        None => transient::create_window(
            CLASS,
            NAME,
            Some(wndproc),
            rect,
            WS_POPUP | WS_CAPTION,
            WINDOW_EX_STYLE::default(),
        )
        .unwrap(),
    };
    card_state(animate, rect, hwnd, host)
}

fn card_state(
    animate: bool,
    rect: Rect,
    hwnd: HWND,
    host: Option<Host>,
) -> (Rc<Shared>, Rc<RefCell<Vec<PreviewAction>>>) {
    let note = PreviewNote::None;
    let got = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&got);
    let shared = Rc::new(Shared {
        share: RefCell::default(),
        stay_timer: CardTimer::default(),
        tip_timer: CardTimer::default(),
        inner: RefCell::new(Inner {
            host,
            broken: false,
            thumb: None,
            coming: None,
            arrived: None,
            picture_since: None,
            stale: false,
            deferred: 0,
            layout: preview_layout(rect, 100, &note),
            note,
            auto_save: false,
            dark: false,
            accent: [0; 4],
            surface: snip_render::Surface::Solid,
            contrast_seen: snip_render::contrast::generation(),
            origin: Point { x: 0, y: 0 },
            scale: 100,
            offset: 0.0,
            opacity: 1.0,
            placed: Placement { alpha: 255, y: 0 },
            phase: Phase::Shown,
            animate,
            stay: Duration::from_secs(4),
            hovered: true,
            hover: None,
            pressed: None,
            looks: PreviewLooks::default(),
            looks_moving: false,
            replacing: None,
            pacing: None,
            voice: CardVoice::default(),
            tip: CardTip::new(animate),
            through: false,
        }),
        on_action: Box::new(move |a| sink.borrow_mut().push(a)),
        slot: HostSlot::default(),
        hwnd: Cell::new(Some(hwnd)),
        done: Cell::new(false),
    });
    (shared, got)
}

const SHARE_RECT: Rect = Rect {
    left: 0,
    top: 0,
    right: 360,
    bottom: 340,
};

#[test]
fn windows_review_share_waits_for_the_replacement_to_paint() {
    let rect = SHARE_RECT;
    let hwnd = HWND::default();
    let (shared, got) = card_state(true, rect, hwnd, None);
    shared.inner.borrow_mut().hover = Some(PreviewAction::Share);
    for since in [None, Some(Instant::now())] {
        shared.inner.borrow_mut().replacing = Some(Replaced {
            layout: preview_layout(rect, 100, &PreviewNote::None),
            note: PreviewNote::None,
            auto_save: false,
            thumb: None,
            dark: false,
            accent: [0; 4],
            dy: 0.,
            since,
        });
        clicked(&shared, PreviewAction::Share);
        assert!(share_key(&shared));
        assert!(got.borrow().is_empty());
        assert!(!shared.stay_timer.suspended.get());
    }
    let button = sharing::anchor(&shared.inner.borrow().layout).unwrap();
    let point = LPARAM(((button.y - 1) << 16 | (button.x + 1)) as isize);
    handle(&shared, hwnd, WM_LBUTTONDOWN, WPARAM(0), point);
    {
        let mut inner = shared.inner.borrow_mut();
        advance_blend(&mut inner, Instant::now() + PREVIEW_BLEND);
        assert!(!should_paint_frame(false, &mut inner.deferred));
        assert!(inner.replacing.is_some());
        inner.replacing = None;
    }
    assert_eq!(
        handle(&shared, hwnd, WM_LBUTTONUP, WPARAM(0), point).1,
        None
    );
    clicked(&shared, PreviewAction::Share);
    clicked(&shared, PreviewAction::Share);
    assert_eq!(*got.borrow(), [PreviewAction::Share]);
    shared.hwnd.take();
}

fn share_key(shared: &Shared) -> bool {
    use windows::Win32::UI::{Input::KeyboardAndMouse::VK_SPACE, WindowsAndMessaging::WM_KEYDOWN};
    sharing::handle(
        shared,
        HWND::default(),
        WM_KEYDOWN,
        WPARAM(VK_SPACE.0.into()),
        LPARAM(0),
    )
}

#[test]
fn share_keeps_the_card_and_resumes_after_failure_without_a_window() {
    for animate in [false, true] {
        let (shared, got) = card_state(animate, SHARE_RECT, HWND::default(), None);
        shared.inner.borrow_mut().hover = Some(PreviewAction::Share);
        clicked(&shared, PreviewAction::Share);
        assert!(shared.stay_timer.suspended.get());
        assert!(!shared.done.get());
        assert_eq!(shared.inner.borrow().phase, Phase::Shown);
        let card = Preview::of(Rc::clone(&shared));
        // Hover suppresses the timer. Neither branch uses a real HWND.
        let failed = || WinError::new("share stand-in", windows::Win32::Foundation::E_FAIL.0);
        let (done, ready) = mpsc::channel();
        let wake = std::sync::Arc::new(move || {
            let _ = done.send(());
        });
        card.set_share(Some(
            snip_win::share::Job::start(wake, move |_| Err(failed())).unwrap(),
        ));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(card.poll_share().is_err());
        assert!(shared.share.borrow().is_none());
        assert!(!shared.stay_timer.suspended.get());
        assert!(share_key(&shared));
        assert_eq!(*got.borrow(), [PreviewAction::Share; 2]);
        assert!(!shared.done.get());
        shared.hwnd.take();
    }
}

fn replace_hidden(first: Preview, animate: bool, top: i32) -> Preview {
    let carry = first.give_up(100).unwrap();
    let layout = preview_layout(carry.old.layout.card, 100, &PreviewNote::None);
    let card = layout.card.translate(0, top);
    let fresh = Fresh {
        gone: None,
        thumb: None,
        coming: None,
        layout,
        note: PreviewNote::None,
        auto_save: false,
        dark: false,
        stay: Duration::from_secs(4),
        card,
        scale: 100,
        name: NAME,
        animate,
        slot: &HostSlot::default(),
        on_action: Box::new(|_| {}),
    };
    Preview::take_place(carry, fresh).unwrap()
}

#[test]
fn a_replacement_with_effects_off_lands_at_full_opacity() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let (shared, _) = hidden_card(true, Some(&renderer));
    {
        let mut first = shared.inner.borrow_mut();
        first.phase = Phase::enter(&CARD_MOTION, Instant::now());
        first.opacity = 0.25;
        first.offset = 5.0;
    }
    let next = replace_hidden(Preview::of(shared), false, 40);
    let inner = next.shared.inner.borrow();
    assert_eq!(inner.placed, Placement { alpha: 255, y: 40 });
    assert_eq!(inner.phase, Phase::Shown);
    assert!(!needs_frame(&inner));
}

/// Whether the pointer goes through `hwnd`.
fn goes_through(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, WS_EX_TRANSPARENT};
    // SAFETY: a plain query of our window.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    style & WS_EX_TRANSPARENT.0 as isize != 0
}

/// The card's phase as if it had begun `ago`.
fn began(shared: &Shared, ago: Duration) {
    let mut inner = shared.inner.borrow_mut();
    let start = Instant::now().checked_sub(ago).unwrap();
    inner.phase = match inner.phase {
        Phase::Entering {
            from_opacity,
            from_offset,
            ..
        } => Phase::Entering {
            start,
            from_opacity,
            from_offset,
        },
        Phase::Leaving {
            from_opacity,
            from_offset,
            ..
        } => Phase::Leaving {
            start,
            from_opacity,
            from_offset,
        },
        Phase::Shown => Phase::Shown,
    };
}

/// A click on the card reports its action at once and the card then plays its own
/// leave, the pointer going through it; the leave's end lets the window go and reports
/// no second `Dismissed`. Without "Animation effects" it goes at once.
#[test]
fn a_click_reports_at_once_then_the_card_plays_its_leave() {
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let (shared, got) = hidden_card(true, None);
    let hwnd = shared.hwnd.get().unwrap();
    let preview = Preview::of(Rc::clone(&shared));
    clicked(&shared, PreviewAction::Open);
    assert_eq!(*got.borrow(), vec![PreviewAction::Open]);
    assert!(matches!(
        shared.inner.borrow().phase,
        Phase::Leaving { from_opacity, .. } if from_opacity == 1.0
    ));
    assert!(goes_through(hwnd));
    assert!(preview.is_open());
    assert!(preview.frame_waits().is_some(), "its leave needs frames");
    preview.on_frame(None, None);
    assert!(preview.is_open(), "still leaving");
    began(&shared, CARD_MOTION.leave);
    preview.on_frame(None, None);
    assert!(!preview.is_open());
    assert!(
        !goes_through(hwnd),
        "takes the pointer again for the next card"
    );
    assert_eq!(
        *got.borrow(),
        vec![PreviewAction::Open],
        "no second Dismissed"
    );
    drop(preview);
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(hwnd) }.unwrap();

    let (shared, got) = hidden_card(false, None);
    let hwnd = shared.hwnd.get().unwrap();
    clicked(&shared, PreviewAction::Dismissed);
    assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
    assert!(shared.hwnd.get().is_none(), "gone at once");
    assert!(!goes_through(hwnd));
    // SAFETY: as above.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

/// A capture's overlay about to show over the card holds its window above its own (its
/// frozen picture leaves the card out) while the card leaves for good: `Dismissed` at
/// once, the pointer going through it, nothing more at the leave's end, and the window
/// given back as it hides.
#[test]
fn a_capture_s_overlay_holds_the_card_while_it_leaves_for_good() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_OWNER, GetWindow, WINDOW_EX_STYLE, WS_POPUP,
    };
    let renderer = Renderer::new(Backend::Software).unwrap();
    let (shared, got) = hidden_card(true, Some(&renderer));
    let hwnd = shared.hwnd.get().unwrap();
    // SAFETY: a hidden window of a system class, on this thread.
    let overlay = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    // SAFETY: a plain query of our window; an unowned one gives an error.
    let owner = |h: HWND| unsafe { GetWindow(h, GW_OWNER) }.ok();
    let preview = Preview::of(Rc::clone(&shared));
    let bounds = Rect {
        left: -10,
        top: -10,
        right: 1000,
        bottom: 1000,
    };
    preview.cover(&[(overlay.0 as isize, bounds)]);
    assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
    assert_eq!(owner(hwnd), Some(overlay));
    assert!(transient::is_lent(hwnd));
    assert!(goes_through(hwnd));
    assert!(matches!(shared.inner.borrow().phase, Phase::Leaving { .. }));
    preview.cover(&[(overlay.0 as isize, bounds)]);
    assert_eq!(got.borrow().len(), 1, "covered once");

    began(&shared, CARD_MOTION.leave);
    preview.on_frame(None, Some(&renderer));
    assert!(!preview.is_open());
    assert_eq!(
        *got.borrow(),
        vec![PreviewAction::Dismissed],
        "nothing more"
    );
    assert_eq!(owner(hwnd), None, "given back as it hides");
    assert!(!transient::is_lent(hwnd));
    assert!(!goes_through(hwnd));
    assert!(shared.slot.borrow().is_some(), "waits for the next card");
    drop(preview);
    shared.slot.borrow_mut().take();
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(overlay) }.unwrap();
}

/// The picture made on the worker thread, coming in once the card shows, fades in over
/// [`PREVIEW_BLEND`] rather than appearing in one frame.
#[test]
fn a_late_picture_fades_in() {
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let renderer = Renderer::new(Backend::Software).unwrap();
    let (shared, _) = hidden_card(true, None);
    let hwnd = shared.hwnd.get().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let mut small = Bitmap::new(Size { w: 32, h: 18 });
    small.bgra.fill(0x80);
    tx.send(small).unwrap();
    let mut inner = shared.inner.borrow_mut();
    inner.coming = Some(rx);
    assert_eq!(
        tick(&mut inner, hwnd, Some(&renderer), &shared.stay_timer),
        None
    );
    assert!(inner.thumb.is_some());
    let since = inner.picture_since.expect("it fades in");
    assert!(needs_frame(&inner));
    inner.picture_since = since.checked_sub(PREVIEW_BLEND);
    assert_eq!(
        tick(&mut inner, hwnd, Some(&renderer), &shared.stay_timer),
        None
    );
    assert_eq!(inner.picture_since, None, "in once the blend is over");
    assert!(!needs_frame(&inner));
    drop(inner);
    drop(shared);
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn open_card_refreshes_theme_accent_and_contrast_at_rest() {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_DWMCOLORIZATIONCOLORCHANGED, WM_SYSCOLORCHANGE,
    };
    let _contrast = crate::fixtures::contrast_guard();
    let real_dark = is_dark_mode();
    let real_accent = accent_color_for_theme(real_dark);
    let fake_accent = [real_accent[0] ^ 0x55, real_accent[1], real_accent[2], 0xff];
    let renderer = Renderer::new(Backend::Software).unwrap();
    let (shared, _) = hidden_card(false, Some(&renderer));
    let hwnd = shared.hwnd.get().unwrap();
    let send = |m, l| handle(&shared, hwnd, m, WPARAM(0), LPARAM(l));
    {
        let mut inner = shared.inner.borrow_mut();
        inner.note = PreviewNote::SaveFailed {
            reason: "disk full".into(),
            kind: snip_win::SaveFailure::DiskFull,
        };
        (inner.dark, inner.accent, inner.stale) = (!real_dark, fake_accent, false);
        let card = inner.layout.card;
        inner.host.as_mut().unwrap().fit(card, !real_dark).unwrap();
        inner.replacing = Some(Replaced {
            layout: inner.layout.clone(),
            note: PreviewNote::None,
            auto_save: false,
            thumb: None,
            dark: !real_dark,
            accent: fake_accent,
            dy: 0.0,
            since: None,
        });
    }
    let area: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
    send(WM_SETTINGCHANGE, area.as_ptr() as isize);
    assert!(crate::fixtures::take_look_wake(hwnd), "wake the idle card");
    {
        let mut inner = shared.inner.borrow_mut();
        assert_eq!(
            (inner.dark, inner.accent, inner.stale),
            (real_dark, real_accent, true)
        );
        assert_eq!(inner.host.as_ref().unwrap().dark(), real_dark);
        let old = inner.replacing.as_ref().unwrap();
        assert_eq!((old.dark, old.accent), (real_dark, real_accent));
        assert_eq!(
            (shared.stay_timer.id.get(), inner.phase, inner.animate),
            (0, Phase::Shown, animations_enabled())
        );
        (inner.accent, inner.stale) = (fake_accent, false);
    }
    send(WM_DWMCOLORIZATIONCOLORCHANGED, 0);
    {
        let mut inner = shared.inner.borrow_mut();
        assert_eq!((inner.accent, inner.stale), (real_accent, true));
        assert_eq!((shared.stay_timer.id.get(), inner.phase), (0, Phase::Shown));
        inner.stale = false;
    }
    snip_render::contrast::set(Some(snip_render::contrast::NIGHT_SKY));
    send(WM_SYSCOLORCHANGE, 0);
    let inner = shared.inner.borrow();
    assert!(inner.stale && shared.stay_timer.id.get() == 0 && inner.phase == Phase::Shown);
    drop(inner);
    detach(&shared);
    shared.slot.borrow_mut().take();
}
