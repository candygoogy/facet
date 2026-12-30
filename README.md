<h1 align="center" id="facet">
  <img src="site/public/media/facet.png" width="72" alt="">
  <img src="docs/images/facet-wordmark.svg" width="156" alt="Facet">
</h1>

<p align="center">
  <strong>Fast screenshots and screen recording for Windows 11.</strong><br>
  A free, open source alternative to Snipping Tool, with the keys you already use.
</p>

<p align="center">
  <a href="https://github.com/candygoogy/facet/releases/latest"><img src="docs/images/download.svg" alt="Download for Windows 11"></a>
  <a href="https://facet.candygoogy.dev/"><img src="docs/images/website.svg" alt="Website"></a>&nbsp;<a href="docs/guide.md"><img src="docs/images/guide.svg" alt="User guide"></a>
</p>

<p align="center">
  <a href="https://github.com/candygoogy/facet/releases/latest"><img src="https://img.shields.io/github/v/release/candygoogy/facet?label=release&amp;labelColor=141C26&amp;color=075BC9" alt="Latest release"></a>
  <a href="#install"><img src="https://img.shields.io/badge/Windows-11%2022H2%2B%20%C2%B7%20x64-075BC9?labelColor=141C26" alt="Windows 11 22H2 or later, x64"></a>
  <a href="#licence"><img src="https://img.shields.io/badge/licence-MIT%20or%20Apache--2.0-075BC9?labelColor=141C26" alt="MIT or Apache-2.0 licence"></a>
  <a href="https://rustyard.store/apps/facet/"><img src="https://rustyard.store/badge.svg" alt="Listed on Rustyard"></a>
</p>

<p align="center">
  <img src="docs/images/hero.gif" width="800" alt="Win+Shift+S over a desktop with a document window: the screen dims, a rectangle is dragged over the document, a red arrow is drawn on its chart, and Enter copies it, with a 'Screenshot copied to clipboard' notice.">
</p>

<div align="center">

**Status:** version 0.9.1, made by one person.

</div>

## Why Facet

What I like about Snipping Tool is that it does what I ask and nothing else. What annoys me is that it is sometimes slow. So I made the same simple tool without the wait, and kept going from there.

- **It's fast.** On the test PC, the [median time](#speed) from Win+Shift+S to the capture screen was 8.1 ms with Facet 0.8.0 and 302 ms with Snipping Tool.
- **You already know it.** Drag a box, draw an arrow and press Enter to copy. You choose which [shortcuts](#shortcuts) Facet takes over, and Snipping Tool stays installed.
- **It catches what's on screen.** The picture freezes at the key press, so open menus, tooltips and notifications stay in the shot.
- **It finds the edges for you.** Point at a window, a panel or a card on a web page and click to capture just that part.
- **It helps you show what you mean.** Spotlight one detail or put a frame around the picture. You can also pin it on top of your windows or copy the text in it.
- **It starts offline.** Facet asks once if it can check for updates. No account, no telemetry ([Privacy](#privacy)).

<p align="center">
  <img src="docs/images/spotlight-frame.png" width="800" alt="Facet's editor with a screenshot of a walking website. Spotlight keeps one walk in the list bright and dims the rest. Frame adds a blue-green background around the picture.">
</p>

The interface is in English only. Facet doesn't yet take scrolling screenshots. I left out cloud uploads, online AI services and updates that install themselves.

## Install

For Windows 11 22H2 or later on x64 PCs. Facet installs for your user only, into `%LOCALAPPDATA%\Programs\Facet`, and asks for no administrator rights.

### From GitHub

1. Download `facet-setup-<version>.exe` from the [latest release](https://github.com/candygoogy/facet/releases/latest).
2. To make sure the file is the one that was published, [verify your download](#verify-your-download).
3. Run the installer. It isn't code-signed, so Windows SmartScreen may show "Windows protected your PC". Click **More info**, then **Run anyway**.

### From Rustyard

Search for **Facet** on [Rustyard](https://rustyard.store/apps/facet/) and click **Install**, or run `rustyard install facet`.

### First run and settings

On the Welcome page, choose which keys Facet takes over and whether it starts at sign-in. Facet saves and applies those choices only when you click **Done** or close the page. Try Win+Shift+S if you chose it.

For **Settings**, open Facet from the Start menu and click the gear at the top right.

### Updates and removal

When Facet offers an [update](docs/guide.md#updating-facet), choose **Download**. Save pictures you can still open only from a notification. They go away when Facet quits. Choose **Install** when you're ready.

To update offline, run the [installer](https://github.com/candygoogy/facet/releases). If an installation stops halfway, run the installer again before opening Facet. Your settings stay.

To remove Facet, use **Installed apps** in Windows. Facet restores the Windows settings it changed when you switch the feature off or uninstall. Uninstalling also removes Facet's taskbar tasks and its entry in **Open with**. The uninstaller asks whether to delete your Facet settings too.

## Shortcuts

| Key | What it does |
|---|---|
| Win+Shift+S | Opens the capture screen: the frozen screen, with a bar at the top to choose what to capture |
| PrtScn | The same. A setting makes it take the whole screen at once instead |
| Win+Shift+R | Opens the capture screen ready to record. During a recording, it stops it |
| Win+Shift+T | Opens Text extractor. Drag over text, select the words you want and press Ctrl+C, or turn on automatic copying |
| Win+Shift+C | Colour picker: click a pixel to copy its colour as HEX or RGB |
| Alt+PrtScn | Captures the active window at once, with no capture screen |

On the capture screen, **Enter** or **Ctrl+C** copies the selection, **Ctrl+Shift+C** copies it as a PNG file (paste it into a folder with Ctrl+V), **Ctrl+S** saves it and **Esc** closes the screen. [More capture keys](docs/guide.md#keys-on-the-capture-screen).

You can [change or pause shortcuts](docs/guide.md#shortcuts). Facet also has [commands for scripts and launchers](docs/guide.md#command-line).

When the active window runs as administrator, **Alt+PrtScn** works if you have it enabled. For **Win+Shift+S**, **Win+Shift+R** and **Win+Shift+T** to work there too, turn on **Always use this tool for Win + Shift + S** and [choose Facet in Windows' Default apps](docs/guide.md#keys-over-administrator-windows).

## Features

- <a id="screenshots" href="docs/guide.md#the-capture-screen"><strong>Screenshots</strong></a>. Capture a rectangle, a window, the full screen or a freeform shape, with the mouse pointer if you want it. In Rectangle mode, scroll to select a larger or smaller part of the page, then click when the part you want lights up.
- <a id="quick-mark-up" href="docs/guide.md#quick-mark-up"><strong>Quick mark-up</strong></a>. Draw on the selection before you copy it. For passwords and other secrets, use a black box. Even a strong blur can leave a trace of large characters.
- <a id="open-a-picture" href="docs/guide.md#open-a-picture"><strong>Open a picture</strong></a>. Open a file or paste a picture to crop it, hide private details or add a caption. Save under a new name to keep the original.
- [**Spotlight and Frame**](docs/guide.md#spotlight-and-frame). In the editor, Spotlight dims everything outside the area you choose. Dimmed text can still be read. Frame adds a background around the picture, with adjustable spacing and shadow. If you choose your wallpaper, it becomes part of the picture you share.
- <a id="pin-to-screen" href="docs/guide.md#pin-to-screen"><strong>Pin to screen</strong></a>. Press Ctrl+T to pin the selection right where you took it. You can move it, zoom in or make it see-through.
- <a id="text-recognition" href="docs/guide.md#text-recognition"><strong>Text recognition</strong></a>. Copy words, cover email addresses or phone numbers, or read a QR code. Facet reads Latin script, Chinese and Japanese on your PC with [PP-OCRv6](crates/snip-ocr/models/SOURCE.md) by PaddlePaddle. It falls back to Windows for other scripts, very large pictures and text it's unsure about. [How we tested](docs/speed.md#reading-text).
- <a id="screen-recording" href="docs/guide.md#screen-recording"><strong>Screen recording</strong></a>. Record a rectangle, a window or the full screen with system sound and an optional microphone. Trim the clip to an exact frame or turn up to 30 seconds into a GIF.
- <a id="made-for-windows-11" href="docs/guide.md#made-for-windows-11"><strong>Made for Windows 11</strong></a>. Facet follows your theme and accent colour. You can use the capture screen with the keyboard and Narrator.

Right-click Facet on the taskbar to take a screenshot, start a recording, pick a colour or open Settings. To open pictures and MP4 clips from File Explorer, turn on **Show Facet in Open with** in Settings > General. It's off by default.

**Share** opens the Windows share window with a copy of your picture or clip. You choose the app that gets it.

Watch the [demos](https://facet.candygoogy.dev/#features) or read the [user guide](docs/guide.md).

If the part of Facet that handles screenshots stops responding, it can [restart itself](docs/guide.md#if-facet-stops-responding). Saved files stay. Pins and unsaved edits are lost.

## Speed

Facet stays loaded in the background with its capture windows already made, so a key press only has to show them.

<!-- site/build.cjs reads this table, the Status line and the setup and run counts below it. Keep their wording when you replace the numbers, then run `node site/build.cjs`. -->

| Metric (4K, 240 Hz, idle PC) | **Facet 0.8.0** | Snipping Tool 11.2610.22.0 |
|---|---:|---:|
| **Win+Shift+S → capture screen visible** (warm, 60 presses) | **8.1 ms** *(p95 12.7 ms)* | 302 ms *(p95 321 ms)* |
| **Win+Shift+S → capture screen visible** (after 15 s idle, 30 presses) | **8.0 ms** *(p95 10.8 ms)* | 318 ms *(p95 326 ms)* |
| **Confirm selection → image on clipboard** (warm / after 15 s idle) | **1.33 ms** / **1.24 ms** *(p95 1.71 / 1.65 ms)* | 48.5 ms / 47.3 ms *(p95 49.7 / 48.8 ms)* |

These are medians; 95% of the runs were at or below the p95 value. "Warm" means one capture right after another. Another PC will give other numbers. Facet was measured on a virtual screen and Snipping Tool on a monitor. Measured the same way on the same day, the capture screen of 0.5.0 took 7.9 ms, [no clear difference](docs/speed.md#080-compared-with-050).

<details>
<summary>How this was measured</summary>

Both tools were measured with `cargo xtask bench`. It sends Win+Shift+S with `SendInput` and stops the first timer when Desktop Duplication delivers the first dimmed frame. Then it drags a rectangle and times how long the confirmed capture takes to land on the clipboard.

Both ran at normal priority on all cores on the same idle PC (AMD Ryzen 7 9800X3D, Radeon RX 9070 XT, 4K at 240 Hz, Windows 11 build 26300), and completed a capture on every press:

- Facet 0.8.0, with its default settings, on a virtual screen (a display driver, no monitor): two rounds of 30 warm runs and 15 runs with 15 s idle gaps, pooled.
- Snipping Tool: 40 warm and 20 idle runs; 0 missed. Measured earlier on the same PC, on its monitor, in Rectangle mode with Quick markup off and auto-copy on.

</details>

[More measurements](docs/speed.md) compare Facet's versions with each other and cover dragging, saving and memory.

## Privacy

Facet starts offline. Its main window asks once whether to look for new versions. Choose **Allow** or **No thanks**. You can change **Allow Facet to go online** in Settings > About. When it's on, Facet checks GitHub automatically at most once a day, while the main window or Settings is in front and you're not recording. You can also choose **Check for updates**. When the switch is off, that button opens the latest release in your browser.

Facet never uploads your captures or recognised text. It sends no telemetry or crash reports and keeps no capture history. If you use **Share**, the app you choose can send the copy. If you save to a synced folder, your sync service can upload the file. A QR code's link opens in your browser only when you click it.

<details>
<summary>What Facet keeps on your PC</summary>

| Where | What |
|---|---|
| `%APPDATA%\Facet\settings.toml` | Your settings |
| `%LOCALAPPDATA%\Facet\journal.toml` | The old value of each Windows setting Facet changed, so it can be put back |
| `%LOCALAPPDATA%\Facet\logs` | Diagnostic logs for the last five app runs and five video helper runs, plus crash records. Review logs before sharing them |
| `%LOCALAPPDATA%\Facet\notifications` | The picture a Windows notification shows, deleted when Facet exits |
| `%LOCALAPPDATA%\Facet\Recordings (temporary)` | Unsaved recordings (when automatic save is off), PNG files from Copy as PNG file or Ctrl+drag on a pin, and copies made for Share. Facet normally removes files over a day old once they're no longer in use or on the clipboard |
| `%LOCALAPPDATA%\Facet\gif` | The last three GIFs you copied from a clip window, because the clipboard holds them as files |
| `%LOCALAPPDATA%\Facet\updates` | The last check time, update result and signed checksums. A completed download can stay here when you switch updates off. Uninstall removes these files. |
| Your Screenshots folder, and `Videos\Screen Recordings` | Screenshots (if auto-save is on) and recordings. Both folders can be changed in Settings |

</details>

<details>
<summary>The Windows settings Facet can change</summary>

All of them are for your user only:

- The switch that gives PrtScn to Snipping Tool.
- A start-up entry.
- The handler for Facet's own notifications.
- The handler for Windows' `ms-screenclip:` links, while "Always use this tool for Win + Shift + S" is on.
- Tasks on Facet's taskbar menu and an optional entry in **Open with**. Facet doesn't make itself the default for any file type.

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

From 0.6.0 on, the [GitHub CLI](https://cli.github.com/) can also check that Facet's CI built your installer on `main` from the tagged commit. Replace `0.9.1` with your version.

```powershell
$version = '0.9.1'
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

<details>
<summary>What the four programs do</summary>

| Program | What it is |
|---|---|
| `facet.exe` | Keys, capture screen and editor. A second copy runs briefly to read text |
| `facet-ui.exe` | The main window, Settings and the Welcome page, built with [GPUI](https://www.gpui.rs), the UI framework of the Zed editor |
| `facet-video.exe` | Recording and the clip window |
| `facet-update.exe` | Optional update checks and downloads, verification and local setup tasks |

Everything that shows a capture is drawn by Facet's own Direct2D renderer. In the code, crates and environment variables keep the working name, `snip-*` and `SNIP_*`.

The installer is built with `installer\build.ps1` and [Inno Setup](https://jrsoftware.org/isinfo.php) 6.

</details>

## Website

The source of the [website](https://facet.candygoogy.dev/) is in [`site/`](site/). It takes its charts from the [speed table](#speed) above, and its download link and file size from the latest stable release. The [Site workflow](.github/workflows/site.yml) tests it on pull requests and publishes it from `main`, after a change to the site or this README and after a release.

To preview it with Node.js 26, run `node site/build.cjs` from the repository root and open `site/dist/index.html`. To test it, run `npm ci`, `npx playwright install chromium firefox webkit` and `npm test` from `site/`.

## Contributing

Bug reports, ideas and pull requests are welcome under [Issues](https://github.com/candygoogy/facet/issues). [CONTRIBUTING.md](CONTRIBUTING.md) has the code rules, a map of the crates and the tests. Run `cargo xtask check` before you send a change. Please report security problems privately, as [SECURITY.md](SECURITY.md) explains.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Facet reads text with the PP-OCRv6 models by PaddlePaddle (Apache-2.0), modified for Facet. [Where they come from and what was changed](crates/snip-ocr/models/SOURCE.md).

Facet is not affiliated with Microsoft. Snipping Tool and Windows are trademarks of Microsoft Corporation. Other product names, here and on Facet's website, belong to their owners, and Facet is not affiliated with them.
