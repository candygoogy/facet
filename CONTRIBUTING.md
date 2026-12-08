# Contributing to Facet

Bug reports and pull requests are welcome. For anything larger than a fix, open an issue first so we can agree on the approach before you write it.

Facet aims to behave like Windows 11's Snipping Tool, only faster. A change that adds a feature Snipping Tool lacks needs a good reason; one that makes Facet slower needs a very good one.

## Build and test

You need Windows 11, [rustup](https://rustup.rs) and the MSVC build tools. `rust-toolchain.toml` pins the Rust version.

| Command | Does |
|---|---|
| `cargo build --release` | Builds `facet.exe`, `facet-ui.exe` and `facet-video.exe` into `target\release` |
| `cargo xtask check` | Formatter check, clippy, the tests, the licence check, the boundary check and the local-path check. Must pass before every commit |
| `cargo xtask boundaries` | Verifies pure crates (`snip-geometry`, `snip-draw`, `snip-text`) have no Windows dependencies and no crate pulls network client crates |
| `cargo xtask paths` | Scans git-tracked text files for local developer workspace paths |
| `cargo xtask e2e [--dir <folder>]` | Builds `facet.exe`, the test pattern and the harness, then presses the keys and checks the captures |
| `cargo xtask bench [--runs N] [--idle-minutes M] [--gap-seconds N] [--tool snip\|snipping-tool] [--out <file>]` | Key press to overlay, frozen screen, clipboard and save times, idle memory and processor use |
| `cargo xtask bench-diff <base> <new> [--fail-pct <N>]` | Prints median/p95 latency and idle memory/CPU deltas between two `bench` reports; exits non-zero only if `--fail-pct` is exceeded |
| `cargo xtask demo [--only <take,...>] [--out <folder>]` | Films the README's GIFs and stills over a demo backdrop of its own (about ten minutes; any real input stops it). `--help` lists the takes |
| `installer\build.ps1` | Builds the setup program into `target\installer` (needs Inno Setup 6) |

Every pull request runs the same checks on GitHub Actions (`.github/workflows/ci.yml`), each as its own job, and builds the installer. GitHub's runners have no GPU, so the few tests that need a video engine or real-hardware timing are left out there (`.config/nextest.toml`); `cargo xtask check` on your PC runs them. Dependencies are checked against the RustSec advisory database weekly (`deny.toml`).

`e2e`, `bench` and the desktop tests take over the screen, keyboard and clipboard, so run them only when you are not using the PC. They capture only while a full-screen test pattern covers every monitor, and they delete their captures. The desktop tests are marked `#[ignore = "desktop: ..."]`:

```
cargo test --workspace -- --ignored --test-threads=1
```

Timing numbers count only from a run you start yourself, from your own terminal, on a quiet PC.

## Code rules

- `cargo fmt` and clippy with the workspace lints, no warnings.
- No `unwrap`, `expect` or `panic!` in product code (tests may use them). Every error is handled or reported.
- `unsafe` only in the crates that call Windows, wrapped in safe functions, with a comment on each block saying why it is sound.
- Logic lives in the pure crates (`snip-geometry`, `snip-draw`, `snip-text`, `snip-settings`) wherever it can, where it is easy to test.
- Tests come with the change: one focused test for each fix, deterministic rather than timing-based. Picture tests compare against the reference pictures in `crates/snip-render/tests/pictures/`.
- Every element that appears or disappears animates, and all animation stops when Windows' "Animation effects" setting is off.
- Text a person reads uses the typographic apostrophe (’), which a test checks.
- **No network.** Facet never opens a connection; no telemetry, update check or online service.
- **Permissive dependencies only.** The licence check accepts MIT, MIT-0, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, Unicode-3.0, BSL-1.0, CC0-1.0, Unlicense and 0BSD, and MPL-2.0 for libraries used unmodified. No GPL or LGPL code.
- Never: code injection into other programs, drivers, DRM bypass, bypassing an app's "exclude from capture" flag, or anything that needs Facet to run as administrator.

## Crates

The programs are called Facet; the code keeps its working name, so crates are `snip-*` and environment variables `SNIP_*`.

| Crate | Holds |
|---|---|
| `snip-core` | The `facet` program: the overlay, editor and preview windows, settings watch, logging |
| `snip-ui` | The `facet-ui` program: Home, Settings and the first-run page, built with GPUI |
| `snip-video` | The `facet-video` program: recording and the clip window |
| `snip-media` | What the video side shares: timeline maths, the graphics device, sound capture and mixing |
| `snip-render` | The Direct2D renderer, the control set, the capture bar and the overlay |
| `snip-capture` | Freezing the screen, window snapshots and reading regions back |
| `snip-draw` | Drawings on a capture, their undo history and the drawing tools. No Windows calls |
| `snip-geometry` | Rectangles, bitmaps, monitor layout and the selection state machines. No Windows calls |
| `snip-text` | Recognised text: selection, email and phone detection for redaction, QR code kinds. No Windows calls |
| `snip-ocr` | Text recognition with Windows' built-in recogniser |
| `snip-output` | Clipboard, PNG and JPEG encoding, file names and saving |
| `snip-settings` | The settings file: schema, defaults, parsing and shortcut text |
| `snip-ipc` | The messages the programs send each other over a named pipe |
| `snip-win` | Single instance, system queries, the journal of Windows-setting changes, keys, restart after a crash |
| `snip-e2e` | The full-screen test pattern and the end-to-end, benchmark and recording harness |
| `xtask` | The `cargo xtask` commands |

## `snip-ui` visual review

Before merging UI changes in `snip-ui`, verify the Home, Settings and first-run windows by eye across:

- **Light and dark mode**: toggle Windows' app theme while the window is open and check surface contrast, borders, icons and text legibility.
- **High contrast**: enable a Windows Contrast theme and verify controls, selection states and separators remain distinct.
- **Focus rings**: tab through every interactive control (navigation rail, toggles, pickers, buttons) and confirm a clear, unclipped focus ring appears on each.
- **Folding transitions**: expand and collapse collapsible sections/cards and confirm smooth animation (and instant snap when Windows' "Animation effects" setting is off).
- **Resize**: drag the window down to its minimum width/height and up to a wide 4K viewport; confirm no clipping, overlap or broken wrapping.

## Environment variables

| Variable | Effect |
|---|---|
| `SNIP_DATA_DIR` | Settings, journal and logs go in this folder instead of `%APPDATA%\Facet` and `%LOCALAPPDATA%\Facet` |
| `SNIP_NO_SYSTEM_CHANGES=1` | `facet` logs the Windows-setting changes it would make instead of making them |
| `SNIP_BLESS=1` | Picture tests write their reference picture instead of comparing; a failed picture test writes the actual picture to `target/picture-failures/` |
| `SNIP_RESULTS_DIR` | Where `cargo xtask bench`, `smooth`, `rec-test` and `soak` write their reports without `--out` (default `target\results`) |
| `SNIP_DEMO_SHOW_CHROME=1` | For demos only: Facet leaves its own windows (overlay, recording bar and border, corner card, toast) capturable instead of hiding them from screen captures. Never touches other programs' windows. `cargo xtask demo` sets it |
| `SNIP_DEMO_DIR` | Where `cargo xtask demo` puts its `demo-<date>` folder without `--out` (default `target\demo`) |
| `SNIP_ISCC` | Inno Setup's `ISCC.exe` for `installer\build.ps1` (default: Inno Setup 6 under Program Files (x86)) |
| `SNIP_CARGO_LOCK` | Optional script that `installer\build.ps1` runs heavy cargo commands through, for a machine-wide build lock |
| `SNIP_IDLE_TRIM` | Set to `0` to keep cached Direct2D and GPU driver buffers in memory while idle (by default Facet releases them 10 s after the last draw) |
| `SNIP_FRAME_TRACE` | Path to a CSV file where `facet.exe` appends per-frame presentation timing while a pointer button is held on the overlay (selection drags, markup strokes, controls) |
| `SNIP_FRAME_TRACE_COMPOSITOR` | Set to `1` alongside `SNIP_FRAME_TRACE` to also query `IDCompositionDevice::GetFrameStatistics` (`comp_next_frame_qpc`) after each traced frame |
| `SNIP_UI_MEASURE` | `<ms>`: `facet-ui.exe` prints cold/warm open phase timings (`first_frame_unix_us`, `presented_unix_us`) to stdout and closes each window `<ms>` after its first frame |
| `SNIP_UI_LINGER_MS` | Overrides how long `facet-ui.exe` stays running after its last window closes (default `180000` ms / 3 min; set to `0` to exit immediately with the window) |
| `SNIP_LATE_LATCH` | Set to `1`, `on` or `true` to enable experimental late latching on selection drags (paints just before the compositor's next frame instead of immediately on the swap-chain signal; off by default) |
| `SNIP_WARM_DUPLICATION` | Set to `0`, `off` or `false` to disable pre-creating Desktop Duplication sessions when Win+Shift is held ahead of S (on by default) |
| `SNIP_WARM_OVERLAY` | Controls one-time unseen overlay warm-up show: `cloaked` (`DWMWA_CLOAK`), `clear` (uncloaked empty frame), or `off` (default; only warms queries) |
| `SNIP_START_DISMISS` | How the overlay dismisses a live shell surface (Start, Search, Quick Settings) above it: `esc` (default), `focus` (foreground request only), or `off` |

## Licence

By contributing, you agree that your contributions are dual licensed under MIT or Apache-2.0, as described in the README.
