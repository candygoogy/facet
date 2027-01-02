# Contributing to Facet

Bug reports and pull requests are welcome. For anything larger than a fix, open an issue first so we can agree on the approach before you write it.

Facet aims to behave like Windows 11's Snipping Tool, only faster. A change that adds a feature Snipping Tool lacks needs a good reason; one that makes Facet slower needs a very good one.

## Build and test

You need Windows 11, [rustup](https://rustup.rs) and the MSVC build tools. `rust-toolchain.toml` pins the Rust version. For a build you run yourself, [copy the two text recognition files](README.md#build-from-source) beside `facet.exe`. Without them Facet uses Windows to read text.

| Command | Does |
|---|---|
| `cargo build --release` | Builds `facet.exe`, `facet-ui.exe`, `facet-video.exe` and `facet-update.exe` into `target\release` |
| `cargo xtask quick` | Runs formatting, both Clippy checks, tests, licences, boundaries, local-path and size checks during development. Leaves the global shortcut tests and both release builds for `cargo xtask check` |
| `cargo xtask check` | Formatter check, clippy (also on the shipped build), the tests, the licence check, the boundary check, the local-path check, the size check, and two build checks: the tools' build carries the `test-hooks` marker, and the shipped build carries neither the marker nor any `SNIP_` name. Must pass before every commit or push |
| `cargo xtask boundaries` | Verifies pure crates (`snip-geometry`, `snip-draw`, `snip-text`) have no Windows dependencies and no crate pulls network client crates |
| `cargo xtask paths` | Scans git-tracked text files for local developer workspace paths |
| `cargo xtask sizes` | Keeps Rust files within 1,500 lines and functions within 100, finds blocks of 12 or more lines that exist twice, counts the ignored tests, finds public functions and constants that nothing outside their crate uses, keeps test code from becoming a bigger share of the code, and limits the app's code as a whole ([Keeping the code small](#keeping-the-code-small)). What was over the limits already is listed in `xtask/sizes.txt` with its size. It may shrink but not grow, except for a few lines: 25 in a file, 5 in a function or in all copied blocks of a file together. Ignored tests get no such room, test code gets 2 lines in every 1,000, and the app's code as a whole gets 3,000. After making it smaller or moving it, run `cargo xtask sizes --update`. That gives the room that came free to big code of the same kind in its new place, but never raises the total, so put new code in its own small file or function. Editing the list by hand would hide growth, so reviewers should question it |
| `cargo xtask e2e [--dir <folder>]` | Builds `facet.exe`, the test pattern and the harness, then presses the keys and checks the captures |
| `cargo xtask bench [--runs N] [--idle-minutes M] [--gap-seconds N] [--tool snip\|snipping-tool] [--out <file>]` | Key press to overlay, frozen screen, clipboard and save times, idle memory and processor use |
| `cargo xtask bench --scenario picker --runs 30` | Win+Shift+C to the first changed frame at the centre of the colour picker bar |
| `cargo xtask bench --scenario pin --runs 30` | Ctrl+T on a 400 by 300 selection to a pin at the same bounds, including two Windows composition passes |
| `cargo xtask bench-diff <base> <new> [--fail-pct <N>]` | Prints median/p95 latency and idle memory/CPU deltas between two `bench` reports; exits non-zero only if `--fail-pct` is exceeded |
| `cargo xtask demo [--only <take,...>] [--out <folder>]` | Films the README's GIFs and stills over a demo backdrop of its own (about ten minutes; any real input stops it). `--help` lists the takes |
| `installer\build.ps1` | Builds the setup program into `target\installer` (needs Inno Setup 6) |

Dev and test builds keep file and line numbers for workspace crates. Set `CARGO_PROFILE_DEV_DEBUG=true` when you need full workspace debug information.

Add integration tests as modules under the crate's `tests/all/` where possible so they share a single link. Keep feature-gated and process-sensitive suites separate. When moving a test, check the exact names in `.config/nextest.toml`, including the isolation rule.

GitHub Actions always scans for local paths. Changes limited to `site/`, `docs/`, `README.md`, `RELEASING.md`, `CONTRIBUTING.md`, `SECURITY.md` and the Site workflow skip desktop jobs, unless the installer fault tests did not pass when they were last needed on `main`: then every push runs them until they do. All other changes and manual CI runs check formatting, lint both feature sets, check licences, boundaries and code sizes, run nextest and smoke-test the installer. On `main`, CI attests the tested installer and keeps it for 14 days for [releases](RELEASING.md). GPU-dependent cases excluded by the CI profile run locally. Dependencies are checked against the RustSec advisory database weekly and on changes to `Cargo.lock` or `deny.toml`.

The picker and pin scenarios use a focused test copy of Facet. Quit the installed copy first. Both scenarios skip the idle hour unless you pass `--idle-minutes`. Neither requests a clipboard copy or saves a screenshot. The pin can look identical to the pattern underneath, so its timing is an upper bound. The harness checks which window is on top at the centre of the selection before and after two composition passes. The picker needs an unrotated primary display and aborts if the duplication session changes. Use `--out` to keep separate reports, then compare two runs of the same scenario with `bench-diff`.

`e2e`, `bench` and the desktop tests take over the screen, keyboard and clipboard, so run them only when you are not using the PC. They capture only while a full-screen test pattern covers every monitor, and they delete their captures. The reason on each `#[ignore]` names the command that runs the test, or the test that starts it. List them all with `cargo nextest list --locked --workspace --all-features --run-ignored only`, and read a test's setup before you run it.

Timing numbers count only from a run you start yourself, from your own terminal, on a quiet PC.

## Code rules

- `cargo fmt` and clippy with the workspace lints, no warnings.
- No `unwrap`, `expect` or `panic!` in product code (tests may use them). Every error is handled or reported.
- `unsafe` only in the crates that call Windows, wrapped in safe functions, with a comment on each block saying why it is sound.
- Logic lives in the pure crates (`snip-geometry`, `snip-draw`, `snip-text`) wherever it can, where it is easy to test.
- Tests come with the change: a test that fails before the fix, as a new row in an existing one where that fits. Deterministic rather than timing-based, with a name that says which fault it catches. Picture tests compare against the reference pictures in `crates/snip-render/tests/pictures/`.
- Every element that appears or disappears animates, and all animation stops when Windows' "Animation effects" setting is off.
- Text a person reads uses the typographic apostrophe (’), which a test checks.
- **Offline by default.** Only `facet-update.exe` may connect, only with permission and only to GitHub and its download servers for updates. Never send captures, recognised text, telemetry or crash reports. Keep networking libraries out of the other three programs. `cargo xtask shipped` checks their imports.
- **Permissive dependencies only.** The licence check accepts MIT, MIT-0, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, Unicode-3.0, BSL-1.0, CC0-1.0, Unlicense and 0BSD, and MPL-2.0 for libraries used unmodified. No GPL or LGPL code.
- Never: code injection into other programs, drivers, DRM bypass, bypassing an app's "exclude from capture" flag, or anything that needs Facet to run as administrator.

## Keeping the code small

More than half of what our last clean-up removed was the same logic or test setup written again. These checks run with `cargo xtask quick`, `cargo xtask check` and on GitHub:

- **Copied code.** When the size check finds 12 equal lines, share them. Look for existing code and the shared test setup before you write your own.
- **Private unless used elsewhere.** A function or constant that only its own crate uses is `pub(crate)` or private, so the compiler reports it once nothing uses it. A crate's `tests/` folder counts as outside.
- **Silenced warnings need a reason.** Write `#[expect(lint, reason = "why it doesn't apply here")]`, which reports itself once it is no longer needed. Use `#[allow]` only where the warning appears in some builds and not in others. A test program silences `unwrap` and the like once, in its `main.rs`.
- **Ignored tests only get fewer.** A new one needs another to go, and its reason starts with `desktop:`, `media:` or `measure:` and names the command that runs this test and no other, or the test that starts it. It belongs in the library or in `tests/`, not in a program. For example ``#[ignore = "media: encodes video. Run `cargo test -p snip-media --test all trim::cancel_leaves_no_file -- --ignored --exact`"]``. Add the variables, `--release` or `--features` the test needs. The check can't tell whether one is missing.
- **Test code keeps its share.** `tests` in `xtask/sizes.txt` is how many of every 1,000 lines of code are there only for tests: the `tests` folders, what is compiled only for tests, and `snip-e2e`. Comments and blank lines don't count. The check allows two more than the number. `--update` lowers the number and never raises it. When the check fails, first look for tests that catch the same fault as another one or that nobody would miss. Only a maintainer may raise the number.
- **The app's code has one number.** `app` in `xtask/sizes.txt` is all code in `crates` without tests, comments and blank lines. The check allows 3,000 lines more, enough for a small release. `--update` lowers the number and never raises it. When the check fails, first look for code that can go. Only a maintainer may raise the number.
- **Comments say why**, not what the name already says. Nothing requires one on a public item. Every `unsafe` block still needs one.

What no check can see:

- **Near copies** that differ in names, and parts bigger than they need to be. Look for them in every review, and ask what could be deleted.
- **Public code whose name is also used elsewhere.** The check compares names, so it stays silent when a crate that uses the library has the same name for something else.
- **After each release,** the code that is new since the last one gets a small audit. Clean-ups that save fewer than 15 lines wait for the next change to that file, except code nothing uses. Every bug counts, whatever its size.
- **Trials stay out of the repository.** Only the version that won goes in, without a switch for the other. A timing worth repeating belongs in `cargo xtask bench`, not in an ignored test.

## Crates

The programs are called Facet; the code keeps its working name, so crates are `snip-*` and environment variables `SNIP_*`.

| Crate | Holds |
|---|---|
| `snip-core` | The `facet` program: the overlay, editor and preview windows, settings watch, logging |
| `snip-ui` | The `facet-ui` program: Home, Settings and the first-run page, built with GPUI |
| `snip-video` | The `facet-video` program: recording and the clip window |
| `snip-update` | The `facet-update` program and the types it shares with the UI. Checks for new versions, verifies downloads and starts Setup |
| `snip-media` | What the video side shares: timeline maths, the graphics device, sound capture and mixing |
| `snip-render` | The Direct2D renderer, the control set, the capture bar and the overlay |
| `snip-capture` | Freezing the screen, window snapshots and reading regions back |
| `snip-draw` | Drawings on a capture, their undo history and the drawing tools. No Windows calls |
| `snip-geometry` | Rectangles, bitmaps, monitor layout and the selection state machines. No Windows calls |
| `snip-text` | Recognised text: selection, email and phone detection for redaction, QR code kinds. No Windows calls |
| `snip-ocr` | Offline text recognition in a second copy of `facet.exe`, Windows fallback and QR codes. [Recognition files and sources](crates/snip-ocr/models/SOURCE.md) |
| `snip-output` | Clipboard, opening pictures, PNG and JPEG encoding, file names and saving |
| `snip-settings` | The settings file: schema, defaults, parsing and shortcut text |
| `snip-ipc` | The messages the programs send each other over a named pipe |
| `snip-names` | Facet's private object names and the check of another process's identity |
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

The variables below affect `facet.exe`, `facet-ui.exe`, `facet-video.exe` and
`facet-update.exe` only in builds with the crates' `test-hooks` feature.
`cargo test`, nextest and every `cargo xtask` command that builds the programs turn it on;
the installer's build leaves it off, and `cargo xtask check` (or `cargo xtask shipped` alone)
fails if a variable's name is found in the programs built that way. Read a new one with
`snip_win::test_var_os!`.

| Variable | Effect |
|---|---|
| `SNIP_DATA_DIR` | Settings, journal and logs go in this folder instead of `%APPDATA%\Facet` and `%LOCALAPPDATA%\Facet` |
| `SNIP_NO_SYSTEM_CHANGES=1` | `facet` logs the Windows-setting changes it would make instead of making them |
| `SNIP_TEST_REGISTRY` | `<tag>`: redirects `HKCU` journal reads and writes under `HKCU\Software\snip-test\<tag>` in test runs so the user's real registry stays untouched |
| `SNIP_BLESS=1` | Picture tests write their reference picture instead of comparing; a failed picture test writes the actual picture to `target/picture-failures/` |
| `SNIP_RESULTS_DIR` | Where `cargo xtask bench`, `smooth` and `rec-test` write their reports without `--out` (default `target\results`) |
| `SNIP_DEMO_SHOW_CHROME=1` | For demos only: Facet leaves its own windows (overlay, recording bar and border, corner card, toast) capturable instead of hiding them from screen captures. Never touches other programs' windows. `cargo xtask demo` sets it |
| `SNIP_DEMO_DIR` | Where `cargo xtask demo` puts its `demo-<date>` folder without `--out` (default `target\demo`) |
| `SNIP_ISCC` | Inno Setup's `ISCC.exe` for `installer\build.ps1` (default: Inno Setup 6 under Program Files (x86)) |
| `SNIP_CARGO_LOCK` | Optional script that `installer\build.ps1` runs heavy cargo commands through, for a machine-wide build lock |
| `SNIP_FRAME_TRACE` | Path to a CSV file where `facet.exe` appends per-frame presentation timing while a pointer button is held on the overlay (selection drags, markup strokes, controls) |
| `SNIP_FRAME_TRACE_COMPOSITOR` | Set to `1` alongside `SNIP_FRAME_TRACE` to also query `IDCompositionDevice::GetFrameStatistics` (`comp_next_frame_qpc`) after each traced frame |
| `SNIP_EDITOR_FRAME_TRACE` | Path to a CSV file where `facet.exe` appends per-frame presentation timing in the editor window |
| `SNIP_PIN_FRAME_TRACE` | Path to a CSV file where `facet.exe` appends per-frame presentation timing on pinned windows |
| `SNIP_UI_MEASURE` | `<ms>`: `facet-ui.exe` prints cold/warm open phase timings (`first_frame_unix_us`, `presented_unix_us`) to stdout and closes each window `<ms>` after its first frame |
| `SNIP_UI_LINGER_MS` | Overrides how long `facet-ui.exe` stays running after its last window closes (default `180000` ms / 3 min; set to `0` to exit immediately with the window) |

## Licence

By contributing, you agree that your contributions are dual licensed under MIT or Apache-2.0, as described in the README.
