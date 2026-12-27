# Facet

Facet is a free, open source replacement for Windows 11's Snipping Tool. It takes screenshots and screen recordings with the keys you already use, and it doesn't make you wait.

**[Download for Windows 11](https://github.com/candygoogy/facet/releases/latest)** · [Website](https://facet.candygoogy.dev/) · [Demos](https://facet.candygoogy.dev/#features) · [User guide](docs/guide.md)

[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/facet/)

<p align="center">
  <img src="docs/images/hero.gif" width="800" alt="Win+Shift+S over a desktop with a document window: the screen dims, a rectangle is dragged over the document, a red arrow is drawn on its chart, and Enter copies it, with a 'Screenshot copied to clipboard' notice.">
</p>

**Status:** version 0.7.0, made by one person. For Windows 11 22H2 or later on x64 PCs. Licensed under MIT or Apache-2.0.

## Why Facet

What I like about Snipping Tool is that it does what I ask and nothing else. What annoys me is that it is sometimes slow. So I made the same simple tool without the wait, and tried to do a little better where Snipping Tool falls short.

- **It's fast.** On the test PC, Facet's capture screen was up 7.3 ms after Win+Shift+S. Snipping Tool's took 302 ms ([measurements](#speed)).
- **You already know it.** The keys and the quick editing are the ones you're used to. You choose which keys Facet takes over, and Snipping Tool stays installed.
- **It catches what's on screen.** The picture freezes at the key press, so open menus, tooltips and notifications stay in the shot.
- **It finds the edges for you.** Point at a window, a panel or a card on a web page and click to capture just that part.
- **You can edit pictures you already have.** Open a file or paste a picture to draw on it, hide private details or copy the text in it.
- **The rest is built in.** Pick a colour, pin a capture on top of your windows, record a clip, trim it or turn it into a GIF.
- **It starts offline.** Facet asks once if it can check for updates. It never sends your captures. No account, no telemetry ([Privacy](#privacy)).
- **It cleans up after itself.** Every Windows setting Facet changes goes back to its old value when you switch the feature off or uninstall.

The interface is in English only. I left out cloud upload, sharing, online AI services and updates that install themselves.

## Install

1. Download `facet-setup-<version>.exe` from the [latest release](https://github.com/candygoogy/facet/releases/latest).
2. Run it. The installer isn't code-signed, so Windows SmartScreen may show "Windows protected your PC". Click **More info**, then **Run anyway**. To make sure the file is the one that was published, [verify your download](#verify-your-download) first.
3. On the Welcome page, choose which keys Facet takes over and whether it starts at sign-in. Click **Done**, then press Win+Shift+S.

You can also install it from [Rustyard](https://rustyard.store/apps/facet/): search for **Facet** and click **Install**, or run `rustyard install facet`.

Facet installs for your user only, into `%LOCALAPPDATA%\Programs\Facet`, and asks for no administrator rights. It takes no key and changes no Windows setting until you click **Done** or close the Welcome page, which saves the choices on it too.

**Settings:** open Facet from the Start menu and click the gear at the top right.

**Updating Facet**

If you let Facet check for updates, it tells you about new versions in its window. Choose **Download**, then **Install** when you're ready. Save or close open pictures, close pins, stop recording and close the clip window. The [update](docs/guide.md#updating-facet) waits for you, then runs the usual installer silently and starts the new version. Pictures you can still open only from a notification go away when Facet quits, as usual.

To update offline or finish an interrupted installation, run the installer again. You can get it from the [releases](https://github.com/candygoogy/facet/releases). Your settings stay.

**Remove:** use Windows' Installed apps. The uninstaller puts back the Windows settings Facet changed and asks whether to delete your Facet settings too.

## Shortcuts

| Key | What it does |
|---|---|
| Win+Shift+S | Opens the capture screen: the frozen screen, with a bar at the top to choose what to capture |
| PrtScn | The same. A setting makes it take the whole screen at once instead |
| Win+Shift+R | Opens the capture screen ready to record. During a recording, it stops it |
| Win+Shift+T | Text extractor: drag over some text to copy it |
| Win+Shift+C | Colour picker: click a pixel to copy its colour as HEX or RGB |
| Alt+PrtScn | Windows copies the active window, as it always did. Facet adds a short message to confirm it |

In Facet's main window, **Ctrl+O** opens a picture file and **Ctrl+V** opens a picture from the clipboard.

On the capture screen:

| Key | What it does |
|---|---|
| Enter or Ctrl+C | Copies the selection |
| Ctrl+S | Saves it under a name you choose |
| Ctrl+T | Pins it to the screen |
| Arrow keys | Move the pointer, or the selection once there is one, a pixel at a time |
| Hold Ctrl | Shows a magnifier while you select |
| Alt | Shows a letter for each button, so you can work without the mouse |
| Esc | Closes |

Under Settings > Shortcuts you can change the Win+Shift keys and switch each of Facet's keys off. To give them all back to Windows for a while, open Facet and turn off **Shortcuts** in the "…" menu.

Keys pressed over a window that runs as administrator don't reach Facet. The guide shows [how to make Win+Shift+S work there too](docs/guide.md#keys-over-administrator-windows). Facet also has [commands for scripts and launchers](docs/guide.md#command-line).

## Features

The [user guide](docs/guide.md) covers all of this in detail.

### Screenshots

Capture a rectangle, a window, the full screen or a freeform shape. In Rectangle mode, point at a picture in an article or a row in a table. Click to take the part that lights up, scroll to pick a larger or smaller one, or drag to draw your own.

The picture goes to the clipboard and, unless you turn that off, to your Screenshots folder as PNG or JPG. From Facet's window you can delay a capture by 3, 5 or 10 seconds.

### Quick mark-up

Draw on the selection before you copy it: pen, highlighter, eraser, rectangles, ovals, lines, arrows and text. With **Quick mark-up** off, the capture is taken as soon as you release the mouse.

Hide private details with blur, pixelation or a black box. For passwords, numbers and anything that must stay secret, use the black box: even a strong blur can leave a trace of large characters.

Click the notification to open the capture in an editor window, which adds crop, zoom and a colour picker.

### Open a picture

Click **Open a picture** next to the gear in Facet's main window, drag a file onto the window or paste a picture. It opens in the same editor. Save your changes under a new name to keep the original. Facet reads PNG, JPG, BMP and, with Windows' WebP Image Extension, WebP.

<p align="center">
  <img src="docs/images/editor.gif" width="720" alt="The editor window with a captured document: an arrow is chosen from the Shapes menu and drawn, a line of text is highlighted in yellow, then the picture is cropped.">
</p>

### Pin to screen

Keep a capture on top of your other windows, right where you took it. Drag it anywhere, Ctrl+scroll to zoom, Shift+scroll to make it see-through, and double-click to close it.

### Text recognition

Press Win+Shift+T and drag over some text, then pick the words you want or copy them all. In a picture, **Scan text** can also cover email addresses or phone numbers and let you open or copy what a QR code holds.

Facet reads Latin script, Chinese and Japanese on your PC with [PP-OCRv6](crates/snip-ocr/models/SOURCE.md), an open-source model by PaddlePaddle. It falls back to Windows for other scripts, very large pictures and text it's unsure about. On clear English text, both Windows and PP-OCRv6 get nearly every letter right. The difference shows in very small text and code: [how we tested](docs/speed.md#reading-text).

<p align="center">
  <img src="docs/images/extractor.gif" width="720" alt="Win+Shift+T: the screen dims, a rectangle is dragged over a paragraph, a light runs around it while Facet reads it, and with &quot;Automatically copy text&quot; on, a 'Text copied' notice appears.">
</p>

### Screen recording

Record a rectangle, a window or the full screen as MP4 at 60 or 30 frames per second, with system sound and, if you want it, your microphone. A recording cut short by a crash still plays.

<p align="center">
  <img src="docs/images/record.gif" width="520" alt="Win+Shift+R: a rectangle is dragged over a picture and a chart, the bar below it shows the size, the sound and microphone switches and Start; after Start it turns into the record bar with the time and Stop, and after Stop the clip window opens.">
</p>

When you stop, the clip opens so you can play it, trim it to an exact frame, or make a GIF of up to 30 seconds.

<p align="center">
  <img src="docs/images/clip.gif" width="520" alt="The clip window trimming a recording: the start and end handles are dragged along a strip of frames, with the exact time and frame number above each, and the length kept shown beside Cancel and Apply.">
</p>

### Made for Windows 11

Facet follows dark mode, light mode, contrast themes, your accent colour and Windows' "Animation effects" setting. Captures are sharp on monitors with different scaling, and HDR screens are converted to normal colours. The capture screen works from the keyboard and with Narrator.

If the part of Facet that handles screenshots stops responding, it can [restart itself](docs/guide.md#if-facet-stops-responding). Saved files stay. Pins and unsaved edits are lost.

## Speed

Facet stays loaded in the background with its capture windows already made, so a key press only has to show them.

<!-- site/build.cjs reads this table, the Status line and the setup and run counts below it. Keep their wording when you replace the numbers, then run `node site/build.cjs`. -->

| Metric (4K, 240 Hz, idle PC) | **Facet 0.5.0** | Snipping Tool 11.2610.22.0 |
|---|---:|---:|
| **Win+Shift+S → capture screen visible** (warm, 60 presses) | **7.3 ms** *(p95 9.1 ms)* | 302 ms *(p95 321 ms)* |
| **Win+Shift+S → capture screen visible** (after 15 s idle, 30 presses) | **6.6 ms** *(p95 9.3 ms)* | 318 ms *(p95 326 ms)* |
| **Confirm selection → image on clipboard** (warm / after 15 s idle) | **1.15 ms** / **1.14 ms** *(p95 1.57 / 1.52 ms)* | 48.5 ms / 47.3 ms *(p95 49.7 / 48.8 ms)* |

These are medians; 95% of the runs were at or below the p95 value. "Warm" means one capture right after another. Another PC will give other numbers. The table was measured with Facet 0.5.0. Measured side by side later, 0.6.0 showed [no clear difference](docs/speed.md#060-compared-with-050) in the warm times.

<details>
<summary>How this was measured</summary>

Both tools were measured with `cargo xtask bench`. It sends Win+Shift+S with `SendInput` and stops the first timer when Desktop Duplication delivers the first dimmed frame. Then it drags a rectangle and times how long the confirmed capture takes to land on the clipboard.

Both ran at normal priority on all cores on the same idle PC (AMD Ryzen 7 9800X3D, Radeon RX 9070 XT, one 4K monitor at 240 Hz, Windows 11 build 26300), and completed a capture on every press:

- Facet 0.5.0, with its default settings: two rounds of 30 warm runs and 15 runs with 15 s idle gaps, pooled.
- Snipping Tool: 40 warm and 20 idle runs; 0 missed. Measured earlier on the same PC, in Rectangle mode with Quick markup off and auto-copy on.

</details>

[More measurements](docs/speed.md) compare Facet's versions with each other and cover dragging, saving and memory.

## Privacy

Facet starts offline. Its main window asks once whether to look for new versions. Choose **Allow** or **No thanks**. You can change **Allow Facet to go online** in Settings > About. When it's on, Facet checks GitHub automatically at most once a day, while the main window or Settings is in front and you're not recording. You can also choose **Check for updates**. When the switch is off, that button opens the latest release in your browser.

Facet never sends your captures, recognised text, telemetry or crash reports. It keeps no capture history. A QR code's link opens in your browser only when you click it.

<details>
<summary>What Facet keeps on your PC</summary>

| Where | What |
|---|---|
| `%APPDATA%\Facet\settings.toml` | Your settings |
| `%LOCALAPPDATA%\Facet\journal.toml` | The old value of each Windows setting Facet changed, so it can be put back |
| `%LOCALAPPDATA%\Facet\logs` | Diagnostic logs for the last five app runs and five video helper runs, plus crash records. Review logs before sharing them |
| `%LOCALAPPDATA%\Facet\notifications` | The picture a Windows notification shows, deleted when Facet exits |
| `%LOCALAPPDATA%\Facet\Recordings (temporary)` | Recordings made with automatic save off, which the clipboard holds as files. Each is deleted after a day |
| `%LOCALAPPDATA%\Facet\gif` | The last three GIFs you copied from a clip window, because the clipboard holds them as files |
| `%LOCALAPPDATA%\Facet\updates` | The last check time, update result and signed checksums. A completed download can stay here when you switch updates off. Uninstall removes these files. |
| Your Screenshots folder, and `Videos\Screen Recordings` | Screenshots (if auto-save is on) and recordings. Both folders can be changed in Settings |

</details>

<details>
<summary>The Windows settings Facet can change</summary>

All of them are for your user only:

- the switch that gives PrtScn to Snipping Tool;
- a start-up entry;
- the handler for Facet's own notifications;
- the handler for Windows' `ms-screenclip:` links, while "Always use this tool for Win + Shift + S" is on.

</details>

<details>
<summary>How to check what can go online</summary>

Only `facet-update.exe` links a networking library (Windows' WinHTTP). It reads `settings.toml` before each request and about once a second during a download. Unless it finds `online = "on"` under `[general]`, it stops and discards any unfinished download. Setup can also run it locally to stop a download or ask Facet to quit safely.

The updater contacts only GitHub and its download servers. It checks the minisign signature on the checksum list and the SHA256 hash of the installer. It repeats these checks for **Install**, accepts only a newer version and keeps the verified file open while starting it. It never reads your captures.

The three other programs still contain no networking code. `facet.exe` and `facet-video.exe` contain no networking library. `facet-ui.exe` (the main window and Settings) is built with [GPUI](https://www.gpui.rs), which brings an HTTP client interface with it; Facet leaves that on GPUI's default, which fails every request, and no HTTP or TLS implementation is compiled in.

`cargo tree -p snip-core -p snip-ui -p snip-video --target x86_64-pc-windows-msvc -e normal` lists everything compiled into those three programs, and `cargo xtask shipped` checks their Windows import tables (direct and delay-loaded) for networking DLLs.

</details>

## Verify your download

Each release lists the SHA256 hash of its installer in `SHA256SUMS.txt`, signed with [minisign](https://jedisct1.github.io/minisign/).

1. Download `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig` from the release into the installer's folder.

2. In PowerShell, in that folder, compare the installer's hash with its line in `SHA256SUMS.txt`. Upper or lower case doesn't matter.

   ```powershell
   Get-FileHash facet-setup-<version>.exe
   Get-Content SHA256SUMS.txt
   ```

3. Check that `SHA256SUMS.txt` is the one the author signed. You need minisign and the public key [`packaging/keys/release.pub`](packaging/keys/release.pub) from this repository, saved in the same folder.

   ```powershell
   minisign -Vm SHA256SUMS.txt -p release.pub
   ```

   It prints `Signature and comment signature verified` and `Trusted comment: facet v<version>`, with the version you downloaded.

If the release notes say a release was signed with the backup key, use [`packaging/keys/release-backup.pub`](packaging/keys/release-backup.pub) instead.

From 0.6.0 on, the [GitHub CLI](https://cli.github.com/) can also check that Facet's CI built your installer on `main` from the tagged commit. Replace `0.7.0` with your version.

```powershell
$version = '0.7.0'
$commit = gh api "repos/candygoogy/facet/commits/tags/v$version" --jq .sha
if ($LASTEXITCODE -ne 0) { throw 'Could not find the release tag' }
gh attestation verify "facet-setup-$version.exe" --repo candygoogy/facet --signer-workflow candygoogy/facet/.github/workflows/ci.yml --source-ref refs/heads/main --source-digest $commit
```

## Build from source

You need Windows 11, [rustup](https://rustup.rs) and the MSVC build tools (Visual Studio Build Tools with the "Desktop development with C++" workload). `rust-toolchain.toml` pins Rust 1.100.0, which rustup installs on the first build.

```powershell
git clone https://github.com/candygoogy/facet
cd facet
cargo build --release
Copy-Item .\crates\snip-ocr\models\*.onnx .\target\release\
.\target\release\facet.exe
```

| Program | What it is |
|---|---|
| `facet.exe` | Keys, capture screen and editor. A second copy runs briefly to read text |
| `facet-ui.exe` | The main window, Settings and the Welcome page, built with [GPUI](https://www.gpui.rs), the UI framework of the Zed editor |
| `facet-video.exe` | Recording and the clip window |
| `facet-update.exe` | Optional update checks and downloads, verification and local setup tasks |

Everything that shows a capture is drawn by Facet's own Direct2D renderer. In the code, crates and environment variables keep the working name, `snip-*` and `SNIP_*`.

The installer is built with `installer\build.ps1` and [Inno Setup](https://jrsoftware.org/isinfo.php) 6.

## Contributing

Bug reports, ideas and pull requests are welcome under [Issues](https://github.com/candygoogy/facet/issues). [CONTRIBUTING.md](CONTRIBUTING.md) has the code rules, a map of the crates and the tests. Run `cargo xtask check` before you send a change. Please report security problems privately, as [SECURITY.md](SECURITY.md) explains.

## Website

The source of the [website](https://facet.candygoogy.dev/) is in [`site/`](site/). It takes its charts from the [speed table](#speed) above, and its download link and file size from the latest stable release. The [Site workflow](.github/workflows/site.yml) tests it on pull requests and publishes it from `main`, after a change to the site or this README and after a release.

To preview it with Node.js 26, run `node site/build.cjs` from the repository root and open `site/dist/index.html`. To test it, run `npm ci`, `npx playwright install chromium firefox webkit` and `npm test` from `site/`.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Facet reads text with the PP-OCRv6 models by PaddlePaddle (Apache-2.0), modified for Facet. [Where they come from and what was changed](crates/snip-ocr/models/SOURCE.md).

Facet is not affiliated with Microsoft. Snipping Tool and Windows are trademarks of Microsoft Corporation. Other product names, here and on Facet's website, belong to their owners, and Facet is not affiliated with them.
