//! An unresolved automatic save, a newer card and the real Quit question.
//! Run alone. The same case is available in the portable build as `harness recovery`.

use std::fs;
use std::time::{Duration, Instant};

use snip_e2e::sys;
use snip_geometry::Rect;
use snip_render::{PreviewNote, preview_rect, window::transient};
use snip_win::SaveFailure;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationLegacyIAccessiblePattern, TreeScope_Descendants,
    UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId,
};
use windows::Win32::UI::Controls::TDM_CLICK_BUTTON;
use windows::Win32::UI::WindowsAndMessaging::{DC_HASDEFID, DM_GETDEFID, STATE_SYSTEM_DEFAULT};

use super::{
    Args, Ctx, Proc, centre_of, list_files, reading, rect_of, startup,
    trigger_and_wait_for_overlay, wait,
};

const STAY: Duration = Duration::from_secs(1);
const DIALOG: &str = "#32770";

#[test]
#[ignore = "desktop: two captures over the pattern and the Quit question; run alone when the user is away"]
fn failed_save_card_and_quit() -> Result<(), String> {
    snip_win::set_dpi_awareness().map_err(|e| e.to_string())?;
    let facet =
        std::env::var("FACET_EXE").map_err(|_| "set FACET_EXE to the e2e copy of facet.exe")?;
    let dir = std::path::Path::new(&facet)
        .parent()
        .ok_or("missing e2e folder")?;
    let args = super::parse_args_from(
        [
            "recovery".into(),
            "--pattern".into(),
            dir.join("pattern.exe").display().to_string(),
            "--dir".into(),
            dir.display().to_string(),
            "--snip".into(),
            facet,
        ]
        .into_iter(),
    )?;
    run(args).map(|_| ())
}

pub(super) fn run(mut args: Args) -> Result<bool, String> {
    let end = Instant::now() + Duration::from_secs(50);
    fs::create_dir_all(&args.dir).map_err(|e| format!("prepare test parent: {e}"))?;
    args.dir.push(format!("recovery-{}", std::process::id()));
    // Ctx clears its scratch folder. Refuse an existing one, even after PID reuse.
    fs::create_dir(&args.dir).map_err(|e| format!("create private recovery folder: {e}"))?;
    let ctx = Ctx::new(&args)?;
    let core = ctx.start_snip(&args)?;
    let mut cleanup = Ok(());
    let result = snip_e2e::rec_guard::run_then_clean(
        &mut Vec::new(),
        |_| {
            let _pattern = ctx.start_pattern(&[])?;
            let mut core = core;
            exercise(&ctx, &mut core, end)
        },
        || {
            sys::empty_clipboard();
            cleanup = fs::remove_dir_all(&args.dir);
        },
    );
    cleanup.map_err(|e| format!("remove the test pictures and settings: {e}"))?;
    result.map(|()| true)
}

fn remaining(end: Instant) -> Duration {
    wait::LIMIT.min(end.saturating_duration_since(Instant::now()))
}

fn exercise(ctx: &Ctx, core: &mut Proc, end: Instant) -> Result<(), String> {
    let pid = core.pid();
    let blocker = ctx.data.join("blocked");
    let folder = blocker.join("shots");
    fs::write(&blocker, []).map_err(|e| format!("block the test folder: {e}"))?;
    ctx.apply_settings(format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
         take_window_key = false\ntake_record_key = false\n\
         [screenshots]\nmode = \"full-screen\"\nquick_markup = false\nauto_save = true\n\
         folder = '{}'\npreview = true\npreview_errors = true\nnotification = \"card\"\n\
         preview_seconds = {}\ncopied_toast = false\nsound = false\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        folder.display(),
        STAY.as_secs()
    ))?;

    let before = ctx.log.mark();
    trigger_and_wait_for_overlay(ctx, pid, false)?;
    let failure = ctx.log.wait_for_more(
        &[
            "save worker finished",
            "mode=\"auto\"",
            "ok=false",
            "stage=Folder",
        ],
        &before,
        remaining(end),
    )?;
    // The host can be reused. Match the size and position of the card for the
    // specific folder error Windows reported, then the shorter success card.
    let kind = [
        SaveFailure::FolderMissing,
        SaveFailure::NoPermission,
        SaveFailure::Other,
    ]
    .into_iter()
    .find(|kind| failure.contains(&format!("kind={kind:?}")))
    .ok_or("unexpected failure creating the blocked folder")?;
    let (work, scale) = transient::primary_work_area().map_err(|e| e.to_string())?;
    let error = preview_rect(
        work,
        scale,
        &PreviewNote::SaveFailed {
            reason: String::new(),
            kind,
        },
    );
    let success = preview_rect(work, scale, &PreviewNote::None);
    if error == success {
        return Err("cannot distinguish the error and ordinary cards by their size".into());
    }
    wait::until(remaining(end), "the failed-save card", || {
        showing(pid, error)
    })?;
    check_idle(pid, error)?;

    // Same settings, same destination. Only the file standing in its way changes.
    fs::remove_file(&blocker)
        .and_then(|()| fs::create_dir_all(&folder))
        .map_err(|e| format!("unblock the test folder: {e}"))?;
    let before = ctx.log.mark();
    trigger_and_wait_for_overlay(ctx, pid, false)?;
    wait::until(remaining(end), "the second capture's ordinary card", || {
        showing(pid, success)
    })?;
    let shown = Instant::now();
    wait::until(remaining(end), "the ordinary card to leave", || {
        !showing(pid, success)
    })?;
    let stay_ms = shown.elapsed().as_secs_f64() * 1000.0;
    reading::check_dismiss_duration(stay_ms, STAY.as_secs_f64() * 1000.0)?;
    ctx.log.wait_for_more(
        &["save worker finished", "mode=\"auto\"", "ok=true"],
        &before,
        remaining(end),
    )?;
    if !list_files(&folder)
        .iter()
        .any(|p| p.extension().is_some_and(|s| s == "png") && p.is_file())
    {
        return Err("the second capture left no PNG in the unblocked folder".into());
    }
    wait::until(
        remaining(end),
        "the failed-save card after the ordinary card",
        || showing(pid, error),
    )?;

    let pipe =
        snip_ipc::session_pipe_name(Some(&ctx.data)).map_err(|e| format!("test pipe: {e:?}"))?;
    let uia =
        automation().map_err(|e| format!("start UI Automation for the Quit question: {e}"))?;
    answer_quit(core, &pipe, &uia, CANCEL, end)?;
    wait::until(remaining(end), "the failed-save card after Cancel", || {
        showing(pid, error)
    })?;
    if !matches!(core.0.try_wait(), Ok(None)) {
        return Err("Facet stopped after Cancel".into());
    }
    answer_quit(core, &pipe, &uia, QUIT_ANYWAY, end)?;
    wait::until(remaining(end), "Facet to exit after Quit anyway", || {
        matches!(core.0.try_wait(), Ok(Some(_)))
    })?;
    if !matches!(core.0.try_wait(), Ok(Some(status)) if status.success()) {
        return Err("Facet did not exit cleanly after Quit anyway".into());
    }
    println!(
        "recovery passed, ordinary card {stay_ms:.0} ms, Cancel kept the failed save, Quit anyway exited"
    );
    Ok(())
}

// Require the actual visible window at its final position, above the test pattern.
fn showing(pid: u32, rect: Rect) -> bool {
    let (x, y) = centre_of(rect);
    sys::windows_of(pid, "snip.preview").into_iter().any(|h| {
        sys::is_visible(h)
            && sys::window_rect(h).map(rect_of) == Some(rect)
            && sys::window_at(x, y) == h
    })
}

fn check_idle(pid: u32, error: Rect) -> Result<(), String> {
    let cpu = || {
        sys::process_figures(pid)
            .map(|(_, ticks)| ticks)
            .ok_or("cannot read Facet CPU time")
    };
    // Let the last animation frame and thumbnail work settle before sampling the idle card.
    std::thread::sleep(Duration::from_millis(400));
    let before = cpu()?;
    let started = Instant::now();
    loop {
        if !showing(pid, error) {
            return Err("failed-save card disappeared during the idle check".into());
        }
        let (x, y) = sys::cursor_pos().ok_or("cannot check pointer position")?;
        if error.contains(snip_geometry::Point { x, y }) {
            return Err("hover could be keeping the failed-save card open".into());
        }
        if started.elapsed() >= STAY + Duration::from_secs(3) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ms = cpu()?.saturating_sub(before) as f64 / 10_000.0;
    println!(
        "failed-save card visible for {:.1} s, Facet CPU {ms:.1} ms",
        started.elapsed().as_secs_f64()
    );
    // Allow three Windows accounting ticks (15.625 ms each) in four seconds.
    if ms > 50.0 {
        return Err("Facet used more than 50 ms of CPU with the error card standing".into());
    }
    Ok(())
}

// Custom TaskDialogIndirect button IDs in snip_win::dialog.
const CANCEL: usize = 102;
const QUIT_ANYWAY: usize = 101;

fn automation() -> windows::core::Result<IUIAutomation2> {
    // SAFETY: this test thread stays in COM until it exits. Bound calls to the provider.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        uia.SetConnectionTimeout(1000)?;
        uia.SetTransactionTimeout(1000)?;
        Ok(uia)
    }
}

fn answer_quit(
    core: &mut Proc,
    pipe: &str,
    uia: &IUIAutomation2,
    answer: usize,
    end: Instant,
) -> Result<(), String> {
    if !startup::request_quit(core, pipe) {
        return Err("could not verify the test copy on the Quit pipe".into());
    }
    let pid = core.pid();
    let mut dialog = None;
    wait::until(remaining(end), "Facet's Quit question", || {
        dialog = sys::windows_of(pid, DIALOG)
            .into_iter()
            .find(|&h| sys::is_visible(h));
        dialog.is_some()
    })?;
    let dialog = dialog.ok_or("Quit question vanished")?;
    // The full-screen pattern is topmost. Raise only the test child's dialog above it.
    if !sys::make_topmost(dialog) {
        return Err("could not show the Quit question above the pattern".into());
    }
    // SAFETY: scope every query to this dialog. A stale HWND fails the lookup.
    let window = unsafe { uia.ElementFromHandle(HWND(dialog as *mut _)) }
        .map_err(|_| "could not inspect the Quit question")?;
    for text in [
        "A screenshot couldn’t be saved.",
        "If you quit now, it’s lost.",
        "Cancel",
        "Quit anyway",
    ] {
        // SAFETY: the name and condition live through the synchronous UIA calls.
        let named = unsafe { uia.CreatePropertyCondition(UIA_NamePropertyId, &text.into()) }
            .map_err(|_| "could not query the Quit question text")?;
        let mut control = None;
        wait::until(
            remaining(end),
            &format!("Quit question to contain {text:?}"),
            || {
                // SAFETY: a live UIA element and condition, still on the COM thread.
                control = unsafe { window.FindFirst(TreeScope_Descendants, &named) }.ok();
                control.is_some()
            },
        )?;
        if text == "Cancel" {
            let default = sys::send_window_cmd(dialog, DM_GETDEFID, 0, 0);
            // Some task dialogs expose the default only on the accessible button.
            // SAFETY: the button's provider is queried on the same COM thread.
            let state = control
                .and_then(|button| unsafe {
                    button
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                        .and_then(|p| p.CurrentState())
                        .ok()
                })
                .unwrap_or(0);
            if default != ((DC_HASDEFID as usize) << 16 | CANCEL)
                && state & STATE_SYSTEM_DEFAULT == 0
            {
                return Err("Cancel is not the default button on the Quit question".into());
            }
        }
    }
    if !sys::windows_of(pid, DIALOG).contains(&dialog) {
        return Err("the test copy's Quit question disappeared before the answer".into());
    }
    sys::send_window_cmd(dialog, TDM_CLICK_BUTTON.0 as u32, answer, 0);
    wait::window(pid, DIALOG, false, remaining(end))
        .map_err(|e| format!("Quit question to close: {e}"))
}
