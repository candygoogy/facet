# Facet

[Website](https://facet.candygoogy.dev/) · [Demos](https://facet.candygoogy.dev/#features) · [How we tested](https://facet.candygoogy.dev/how-we-tested)

A free, open-source replacement for Windows 11's Snipping Tool, written in Rust. Take screenshots and screen recordings with the keys you already use. Draw on the selection, add a caption or copy the text you see. It stays loaded in the background with its capture windows already made, so a key press only has to show them.

<p align="center">
  <img src="docs/images/hero.gif" width="800" alt="Win+Shift+S over a desktop with a document window: the screen dims, a rectangle is dragged over the document, a red arrow is drawn on its chart with Quick markup, and Enter copies it, with a 'Screenshot copied to clipboard' notice.">
</p>

**Status:** version 0.6.0, by one person. Download the installer from [Releases](https://github.com/candygoogy/facet/releases) or [build it from source](#build-from-source). Windows 11 22H2 or later, x64 only. MIT or Apache-2.0.

## Why Facet

What I like about Snipping Tool is that it does what I ask and nothing else. What annoys me is that it is sometimes slow. So I made the same simple tool, with the same keys and the same quick editing, that doesn't make me wait. Where Snipping Tool falls short, I tried to do a little better.

- Facet runs in the background with its renderer loaded and a hidden capture window for each monitor already made, so a key press only has to paint the frozen screen into them and show them. While you hold Win+Shift, it gets the screen copy ready for the S that usually follows.
- On the PC below, Facet's capture screen is up 7.3 ms after Win+Shift+S (~41× faster than Snipping Tool's 302 ms, and less than half a frame at 60 Hz).
- The screen is frozen at the key press, so open menus, tooltips and notifications stay in the shot, and you can select inside the Start menu, Search and the notification centre. Facet's own notification leaves the screen once the capture screen is up, and a notification from another app no longer takes your click: you can start a selection right on it.
- Facet never goes online. It has no update check, telemetry or account, and the code is here to read ([Privacy](#privacy)).
- Every Windows setting Facet changes is recorded with its old value and put back when you switch the feature off or uninstall. Snipping Tool stays installed and untouched.

| Metric (4K, 240 Hz, idle PC) | **Facet 0.5.0** | Snipping Tool 11.2610.22.0 |
|---|---:|---:|
| **Win+Shift+S → capture screen visible** (warm, 60 presses) | **7.3 ms** *(p95 9.1 ms)* | 302 ms *(p95 321 ms)* |
| **Win+Shift+S → capture screen visible** (after 15 s idle, 30 presses) | **6.6 ms** *(p95 9.3 ms)* | 318 ms *(p95 326 ms)* |
| **Confirm selection → image on clipboard** (warm / after 15 s idle) | **1.15 ms** / **1.14 ms** *(p95 1.57 / 1.52 ms)* | 48.5 ms / 47.3 ms *(p95 49.7 / 48.8 ms)* |
| **240 Hz drag & draw pacing** (`cargo xtask smooth`, 53 scenarios) | **53/53 pass** · **0 late frames after first 2** · **4.4 ms** gap p95 · **5.6 ms** input-to-screen | - |

Both tools were measured with `cargo xtask bench`, which sends `Win+Shift+S` with `SendInput`, stops the open timer when Desktop Duplication delivers the first dimmed frame, then drags a rectangle and times until the capture lands on the clipboard. Both ran at normal priority on all cores on the same idle PC (AMD Ryzen 7 9800X3D, Radeon RX 9070 XT, one 4K monitor at 240 Hz, Windows 11 build 26300), completing a capture on every press (Facet 0.5.0: two rounds of 30 warm runs and 15 runs with 15 s idle gaps, pooled; Snipping Tool: 40 warm and 20 idle runs; 0 missed, measured earlier on the same PC in Rectangle mode with Quick markup off and auto-copy on; Facet with its default settings).

<details>
<summary>0.5.0 compared with 0.4.0</summary>

Both versions measured on the same PC in the same session, alternating, with release builds at normal priority on all cores (2 rounds of 30 warm runs; 2 rounds of 15 runs each for 15 s idle gap, colour picker and pin; 0 missed across all 300 runs):

| Metric | 0.4.0 | **0.5.0** | Change |
|---|---:|---:|---:|
| **Capture screen visible, warm** (median / p95) | 7.08 ms / 9.22 ms | **7.28 ms** / **9.09 ms** | +0.20 ms / −0.13 ms |
| **Capture screen visible, after 15 s idle** (median / p95) | 6.65 ms / 9.93 ms | **6.62 ms** / **9.34 ms** | −0.03 ms / −0.59 ms |
| **Image on clipboard, warm** (median / p95) | 1.12 ms / 1.58 ms | **1.15 ms** / **1.57 ms** | +0.03 ms / −0.01 ms |
| **Image on clipboard, after 15 s idle** (median / p95) | 1.22 ms / 1.68 ms | **1.14 ms** / **1.52 ms** | −0.08 ms / −0.16 ms |
| **Colour picker (`Win+Shift+C`)** (median / p95) | 14.26 ms / 19.10 ms | **14.40 ms** / **18.82 ms** | +0.14 ms / −0.28 ms |
| **Pin to screen (`Ctrl+T`)** (median / p95) | 10.37 ms / 11.25 ms | **10.38 ms** / **12.28 ms** | +0.01 ms / +1.03 ms |
| **240 Hz `smooth` (focused)** | 45/45 matched* | **53/53 pass** | 0 late after first 2 · 1 missed refresh |

*\*8 markup and editor scenarios used the 0.5.0 toolbar layout (shifted by the new Add text button) and were excluded from the 0.4.0 matched count.*

</details>

<details>
<summary>0.3.0 compared with 0.2.0</summary>

Both versions measured on the same PC in the same session, alternating, with the shipped builds at normal priority (4 rounds for the capture screen and the drags, 3 for the clipboard):

| Metric | 0.2.0 | **0.3.0** | Change |
|---|---:|---:|---:|
| **Capture screen visible, warm** (median / p95) | 7.4 ms / 12.9 ms | **6.8 ms** / **11.6 ms** | **8%** / **10%** faster |
| **Capture screen visible, after 15 s idle** (median / p95) | 9.2 ms / 17.3 ms | **6.5 ms** / **9.5 ms** | **30%** / **45%** faster |
| **Image on clipboard, warm** (median / p95) | 1.42 ms / 2.44 ms | **0.94 ms** / **1.32 ms** | **34%** / **46%** faster |
| **Image on clipboard, after 15 s idle** (median / p95) | 1.14 ms / 2.52 ms | **0.96 ms** / **1.27 ms** | **16%** / **50%** faster |
| **Late frames in 36 drag and sweep scenarios** (sum of 4 rounds) | 113 | **1** | |

</details>

<details>
<summary>More benchmarks: 4K export, peak memory and hot paths (0.1.2 → 0.1.3)</summary>

Medians of 3× interleaved `--release` runs on the same PC (peak memory is process private memory delta during export):

| Benchmark | 0.1.2 | **0.1.3** | Change |
|---|---:|---:|---:|
| **4K PNG save (transparent)** | 57.8 ms · 55.5 MiB | **45.6 ms** · **3.6 MiB** | **1.27×** faster · **−52.0 MiB** (15.5× less) |
| **4K PNG save (opaque)** | 38.9 ms · 24.4 MiB | **35.5 ms** · **3.3 MiB** | **1.10×** faster · **−21.1 MiB** (7.3× less) |
| **4K JPEG save (Q92)** | 23.5 ms · 26.7 MiB | **15.0 ms** · **3.6 MiB** | **1.57×** faster · **−23.1 MiB** (7.3× less) |
| **Magnetic border snap** *(1080p full-reach pixel scan)* | *(new in 0.1.3)* | **1.25–4.89 µs** | ≤ 0.12% of a 240 Hz frame |
| **Multi-tile OCR merge (4 tiles)** | 3.75 ms | **0.30 ms** | **12.5×** faster |
| **Sensitive-data scan (120 lines, plain / mixed)** | 559 / 539 µs | **15.5 / 35.1 µs** | **36.1× / 15.4×** faster |
| **Freeform selection close / mask** | 16.7 µs · 0.67 ms | **2.0 µs** · **0.41 ms** | **8.6× / 1.6×** faster |
| **IPC request decode / Settings diff** | 511 ns · 7.61 µs | **136 ns** · **0.18 µs** | **3.8× / 43.5×** faster |

</details>

Not in Facet yet: scrolling capture that follows your own scrolling, and languages other than English. Some of these may come, and ideas and pull requests are welcome under [Issues](https://github.com/candygoogy/facet/issues) (see [CONTRIBUTING.md](CONTRIBUTING.md)). A few things stay out for good, because Facet never goes online: no telemetry, no cloud upload or sharing, no AI services and no automatic updates.

## Install

Facet needs Windows 11 22H2 or later on an x64 PC.

1. Download `facet-setup-<version>.exe` from [Releases](https://github.com/candygoogy/facet/releases).
2. Run it. It installs for your user only, into `%LOCALAPPDATA%\Programs\Facet`, and asks for no administrator rights.
3. The installer is not code-signed, so Windows SmartScreen shows "Windows protected your PC". Click **More info**, then **Run anyway**. To be sure the file is the one that was published, [verify your download](#verify-your-download) first.

Facet starts when Setup finishes and shows a Welcome page, where you choose which keys it takes over and whether it starts at sign-in. Until you click Done or close the page, which applies the choices on it the same way, it takes no key and changes no Windows setting. If setup is ever cut short, Home and Settings say so and offer to finish it. Later, open Facet from the Start menu for its Home window (start a capture, with a delay if you like) and its Settings, behind the gear at the top right of Home. The editor's "…" menu opens Settings too.

To remove it, use Windows' Installed apps. The uninstaller puts back every Windows setting Facet changed and asks whether to delete your Facet settings too.

## Shortcuts

| Key | What it does |
|---|---|
| Win+Shift+S | Opens the capture screen: the frozen screen with a bar at the top, where you choose what to capture |
| PrtScn | The same. A setting makes it take the whole screen at once instead |
| Win+Shift+R | Opens the capture screen ready to record. Pressed during a recording, it stops it |
| Win+Shift+T | Text extractor: drag over some text, then pick the words to copy or copy them all (see [Text recognition](#text-recognition)) |
| Win+Shift+C | Colour picker: click a pixel to copy its colour as HEX or RGB and close; Shift+click copies and keeps picking |
| Alt+PrtScn | Windows copies the active window, as it always did; Facet adds a short message to confirm it |

On the capture screen, outside text editing, Enter or Ctrl+C copies the selection (or the lit part), Ctrl+S saves it under a name you choose, Ctrl+T pins it to the screen, and Esc closes. The arrow keys move the pointer one pixel at a time, and Alt shows a letter beside each button so you can work without the mouse.

Each key has its own switch in Settings, under Shortcuts, where you can also add a shortcut of your own for screenshots and one for recordings. "Pause shortcuts" turns Facet's keys off until you resume them, even across a restart.

Keys pressed over a window that runs as administrator never reach Facet, which does not run as administrator itself. To have Win+Shift+S open Facet there too, switch on "Always use this tool for Win+Shift+S" on the same page and pick Facet in Windows' Default apps.

Scripts and launchers can call `facet.exe` from its install folder. In PowerShell:

```
cd $env:LOCALAPPDATA\Programs\Facet
.\facet capture window --delay 3
.\facet record
.\facet pause
```

`capture` takes `rectangle`, `window`, `full-screen` or `freeform`, and `record` the first three. `resume`, `quit`, `home` and `settings` exist too.

## Features

The animations were filmed by `cargo xtask demo` over a made-up desktop it draws itself. The two stills of the capture screen were drawn off-screen by the renderer's tests (`crates/snip-render/tests/all`, the `readme_stills` ones), which is why they show test patterns.

### Screenshots

Capture a rectangle, a window, a whole screen or a freeform shape. In Rectangle mode, the window or the part of a window under the pointer (a panel, a sidebar, a button, a card on a web page) lights up before you press: click to take it, drag to draw your own rectangle, or scroll to pick a larger or smaller part (a small breadcrumb beside it names the part and its size). With a part lit, Ctrl+C, Ctrl+S and Ctrl+T copy, save or pin it straight away, and Space lights the part under the pointer when nothing is lit. A rectangle has resize handles and a size label, and holding Ctrl brings up a magnifier (×4, ×6 or ×10) on the exact pixel under the corner you are placing (Settings also offers opt-in border snapping and a combined capture mode that lets you select an area first, then copy, mark up, scan text or start recording it without switching modes). The capture goes to the clipboard and, unless you turn that off, to your Screenshots folder as PNG or JPEG. A Windows notification follows, or a card in the corner of the screen if you prefer. From the Home window you can delay a capture by 3, 5 or 10 seconds.

**Scrolling capture:** choose Scrolling in the mode menu and click a page. Facet scrolls down by itself and joins what it sees into one tall picture. Enter keeps the picture so far, Esc throws it away, and scrolling the page yourself stops there and keeps it. Facet stops early when it can't join the next part cleanly, and tells you when a page that changed while scrolling may have left a fault.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/selection-dark.png">
    <img src="docs/images/selection-light.png" width="600" alt="A rectangle selected over a test pattern. A label gives its size, 301 x 201; it has handles on every corner and side; the capture bar sits above it and the pin, copy, save and discard buttons below.">
  </picture>
</p>

### Quick markup

With Quick markup on, you can draw, highlight or erase on the selection before copying it. Add a rectangle, oval, line or arrow, then move, resize or rotate it. Hide sensitive details with blur, pixelation or a black box. Undo and redo cover every step. With Quick markup off, the capture is taken when you release the mouse.

#### Add text

In Quick markup or the editor, choose the **T** after Shapes, click the picture and type. In Quick markup you can also press **Alt**, **T**, **A** in sequence to choose the tool. **Shift+Enter** starts a new line. Hold **Ctrl** and press **+** or **-** to change the size. Press **Enter** to finish or **Esc** to cancel the edit.

Drag across a word to change its font, size, colour or highlight. Click the size field, type a number and press **Enter** for an exact size. **Ctrl+B**, **Ctrl+I** and **Ctrl+U** toggle bold, italic and underline. The automatic contrasting outline starts on.

Drag anywhere along an edge to resize the text box, or drag a corner to change width and height together. Hold **Shift** while dragging a corner to scale the text. Use the dotted handle above the box to move it and the circular arrow to rotate it. Hold **Shift** to rotate in 15-degree steps. To edit a caption again, double-click it with **Select** or click it with **Add text**.

Right-click inside the text to edit selected words or clear formatting. Right-click the frame to duplicate the box, change its layer, reset rotation or delete it. **Esc** closes the menu first. During editing, **Ctrl+Z** and **Ctrl+Y** undo and redo changes inside the text box. Once you finish, the whole edit is one undo step.

With text selected, **Ctrl+C** copies the selected words. Otherwise it copies the picture. Copies, saved images and pins include the caption without the caret or editing frame.

Clicking the notification opens the capture in an editor window, which adds crop, zoom and a colour picker that copies a pixel's colour as HEX or RGB.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/markup-toolbar-dark.png">
    <img src="docs/images/markup-toolbar-light.png" width="640" alt="Quick markup with the pen selected. Add text is between Shapes and Blur. Scan text is next, followed by Undo, Redo, Pin, Copy, Save and Discard.">
  </picture>
</p>

<p align="center">
  <img src="docs/images/editor.gif" width="720" alt="The editor window with a captured document: an arrow is chosen from the Shapes menu and drawn, a line of text is highlighted in yellow, then the picture is cropped.">
</p>

### Pin to screen

The Pin button on the Quick markup toolbar, or Ctrl+T, keeps a capture on top of your other windows, right where you selected it. Drag it anywhere, Ctrl+scroll to zoom (up to the size of its screen), Shift+scroll to make it see-through, and right-click for copy, save, open in the editor or close. Double-click or Esc closes it. Pins are captured like any other window, and they go when Facet quits. The editor's "…" menu and Ctrl+T pin from there too.

### Text recognition

Text recognition uses the recogniser built into Windows, in the languages installed there. On a capture you can select words and copy them, cover every email address or every phone number with a switch, and open or copy what a QR code holds. The Text extractor needs no capture (open it with Win+Shift+T or the Text extractor button on the capture bar): drag a rectangle over some text and the words in it stay highlighted, as in Snipping Tool. Drag over the ones you want and press Ctrl+C, or use "Copy all text", with or without the line breaks. Turn on "Automatically copy text" on its bar and the rectangle's text goes straight to the clipboard instead. Facet remembers the switch.

<p align="center">
  <img src="docs/images/extractor.gif" width="720" alt="Win+Shift+T: the screen dims, a rectangle is dragged over a paragraph, a light runs around it while Windows reads it, and with &quot;Automatically copy text&quot; on, a 'Text copied' notice appears.">
</p>

### Screen recording

Record a rectangle, a window or a whole screen as MP4 (H.264 video, AAC sound) at 60 or 30 frames per second, with system sound and, if you want it, the microphone. Both can be switched on or off while recording. A 3-2-1 countdown comes first unless you turn it off, and the record bar has pause, discard and stop. A window that moves during the recording is followed. Recordings are saved to your Screen Recordings folder; switch off "Automatically save screen recordings" and each one is only copied to the clipboard instead, from a temporary copy Facet deletes after a day.

Encoding uses the graphics card's H.264 encoder, or Windows' software encoder when there is none or for small recordings (under 146x50 pixels), with GPU NV12 cropping and IDR stream-copy trimming. The file is written in fragments while recording, so a recording cut short by a crash still plays. In full-screen games, Win+Shift+R can start a quiet recording immediately without pulling focus or showing a countdown, paired with a compact click-through Fluent Mini-Bar HUD and optional Start/Stop sound cues (Settings > Recording > Full-screen games).

<p align="center">
  <img src="docs/images/record.gif" width="520" alt="Win+Shift+R: a rectangle is dragged over a picture and a chart, the bar below it shows the size, the sound and microphone switches and Start; after Start it turns into the record bar with the time and Stop, and after Stop the clip window opens.">
</p>

After Stop, the recording opens in a clip window. There you can play it, trim it to an exact frame (the trimmed clip is a new file beside the original), copy the file, save it elsewhere, open its folder, delete it (it goes to the Recycle Bin; when the Recycle Bin is off, Facet asks first), or make a GIF at 12 or 24 frames per second, 480, 640 or 800 pixels wide and up to 30 seconds long.

<p align="center">
  <img src="docs/images/clip.gif" width="520" alt="The clip window trimming a recording: the start and end handles are dragged along a strip of frames, with the exact time and frame number above each, and the length kept shown beside Cancel and Apply.">
</p>

### Windows integration

Home, Settings and the editor use Windows 11's Mica and Mica Alt backdrops with native WinUI 3 navigation, controls and typography. Everything follows dark mode, light mode, High Contrast themes and your accent colour as they change, and respects Windows' "Animation effects" setting. Captures are sharp on monitors with different scaling, and captures of HDR screens are converted to standard (SDR) colours on the GPU. The capture screen's bars work from the keyboard and are announced by Narrator. A tray icon is available and off by default; Quit Facet is in its menu and in Home's "…" menu.

<p align="center">
  <img src="docs/images/settings.gif" width="720" alt="Facet's Home window with the capture modes and a delay menu; its More menu opens Settings, which slides in on the General page, and the back arrow returns to Home.">
</p>

## Privacy

Facet's own code never opens a network connection. It does not check for updates, send telemetry or upload crash reports, and it uses no online service. A QR code's link opens in your browser only when you click it.

The build shows the same. `facet.exe` and `facet-video.exe` contain no networking library. `facet-ui.exe` (Home and Settings) is built with [GPUI](https://www.gpui.rs), which brings an HTTP client interface with it; Facet leaves that on GPUI's default, which fails every request, and no HTTP or TLS implementation is compiled in. `cargo tree --target x86_64-pc-windows-msvc -e normal` lists everything that is.

What Facet keeps on your PC:

| Where | What |
|---|---|
| `%APPDATA%\Facet\settings.toml` | Your settings |
| `%LOCALAPPDATA%\Facet\journal.toml` | The old value of each Windows setting Facet changed, so it can be put back |
| `%LOCALAPPDATA%\Facet\logs` | Diagnostic logs for the last five app runs and five video helper runs, plus crash records. Review logs before sharing them |
| `%LOCALAPPDATA%\Facet\notifications` | The picture a Windows notification shows, deleted when Facet exits |
| `%LOCALAPPDATA%\Facet\Recordings (temporary)` | Recordings made with automatic save off, which the clipboard holds as files. Each is deleted after a day |
| `%LOCALAPPDATA%\Facet\gif` | The last three GIFs you copied from a clip window, because the clipboard holds them as files |
| Your Screenshots folder, and `Videos\Screen Recordings` | Screenshots (if auto-save is on) and recordings. Both folders can be changed in Settings |

Facet keeps no history of your captures. The Windows settings it can change are all per-user: the switch that gives PrtScn to Snipping Tool, a start-up entry, the handler for its own notifications and, while the "Always use this tool" switch above is on (the Welcome page offers it), the handler for Windows' `ms-screenclip:` links.

## Verify your download

Each release lists the SHA256 hash of its files in `SHA256SUMS.txt`, signed with [minisign](https://jedisct1.github.io/minisign/). Facet never goes online, so nothing checks this for you. To check it yourself, download `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig` from the release into the installer's folder, then in PowerShell:

```
Get-FileHash facet-setup-<version>.exe
Get-Content SHA256SUMS.txt
```

The hash must equal the one on the installer's line in `SHA256SUMS.txt` (upper or lower case does not matter). Then check that `SHA256SUMS.txt` is the one the author signed, with minisign and the public key `packaging/keys/release.pub` from this repository:

```
minisign -Vm SHA256SUMS.txt -p release.pub
```

It prints `Signature and comment signature verified` and `Trusted comment: facet v<version>`, with the version you downloaded. If the release notes say a release was signed with the backup key, use `packaging/keys/release-backup.pub` instead.

## Build from source

You need Windows 11, [rustup](https://rustup.rs) and the MSVC build tools (Visual Studio Build Tools with the "Desktop development with C++" workload). `rust-toolchain.toml` pins Rust 1.100.0; rustup installs it on the first build.

```
git clone https://github.com/candygoogy/facet
cd facet
cargo build --release
```

The programs land in `target\release`: `facet.exe` (the part that always runs: keys, capture screen, editor), `facet-ui.exe` (Home and Settings) and `facet-video.exe` (recording and the clip window). Everything that shows a capture (the capture screen, the editor, the clip window) is drawn by Facet's own Direct2D renderer; Home, Settings and the Welcome page are built with [GPUI](https://www.gpui.rs), the UI framework of the Zed editor. Run `facet.exe` to start. In the code, crates and environment variables keep the working name, `snip-*` and `SNIP_*`.

Before sending a change, run the formatter, lints, tests and licence check:

```
cargo xtask check
```

The installer is built with `installer\build.ps1` and [Inno Setup](https://jrsoftware.org/isinfo.php) 6. [CONTRIBUTING.md](CONTRIBUTING.md) has the code rules, a map of the crates, and the tests and benchmarks that take over the screen. Bug reports are welcome under [Issues](https://github.com/candygoogy/facet/issues).

## Website

The [website](https://facet.candygoogy.dev/) takes its charts from the comparison table above and its download link and file size from the latest stable GitHub release. The [Site workflow](.github/workflows/site.yml) tests the [source](site/) on pull requests. After a site or README change on `main`, or a stable release publication or edit, it publishes the tested files to Cloudflare.

To preview the site locally with Node.js 26, run `node site/build.cjs` from the repository root and open `site/dist/index.html`. To test both pages, run `npm ci`, `npx playwright install chromium firefox webkit` and `npm test` from `site/`.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Facet is not affiliated with Microsoft. Snipping Tool and Windows are trademarks of Microsoft Corporation.
