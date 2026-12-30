# Facet user guide

The details behind the [README](../README.md), for Facet 0.9.1.

## The capture screen

Win+Shift+S freezes the screen and dims it, with a bar at the top. While you hold Win+Shift, Facet already gets the screen copy ready for the S that usually follows.

Because the picture is frozen at the key press, you can also select inside the Start menu, Search and the notification centre. Facet's own notification leaves the screen once the capture screen is up. A notification from another app doesn't take your click, so you can start a selection right on it.

### Rectangle

- **Click what is lit.** Point at a window, a button, a picture in an article or a row in a table. Click to take the part that lights up. Scroll to pick a larger or smaller part. For example, you can step from a picture to the column around it. A small label names the part and gives its size.
- **Use it without clicking.** With a part lit, Ctrl+C copies it, Ctrl+Shift+C copies it as a PNG file, Ctrl+S saves it and Ctrl+T pins it. Space lights the part under the pointer when nothing is lit, and turns the lighting off or on again after that.
- **Or drag your own.** The rectangle has handles on its edges and corners, and a label with its size.
- **Place it to the pixel.** Hold Ctrl while you select for a magnifier on the pixel under the corner you are placing; by default it also slows the pointer (**Slow the pointer while magnifying** in Settings > Screenshots). Ctrl+scroll switches between ×4, ×6 and ×10. The arrow keys move the pointer one pixel at a time, or ten with Shift.
- **Adjust it afterwards.** On a finished rectangle, the arrow keys move it and Shift+arrow keys resize it, one pixel at a time, or ten with Ctrl.

### Window, full screen and freeform

The first button on the bar switches between **Rectangle**, **Window**, **Full screen** and **Freeform**. Facet opens in the one you used last.

### Keys on the capture screen

| Key | What it does |
|---|---|
| Enter or Ctrl+C | Copies the selection (with nothing selected, Enter starts a keyboard selection) |
| Ctrl+Shift+C | Copies the selection as a PNG file, with drawings and redactions flattened (paste it into a folder with Ctrl+V). You can also hold Shift while clicking **Copy** |
| Ctrl+S | Saves it under a name you choose |
| Ctrl+T | Pins it to the screen |
| Arrow keys | Move the pointer, or the selection once there is one, a pixel at a time |
| Hold Ctrl | Shows a magnifier while you select |
| Alt | Shows a letter for each button, so you can work without the mouse |
| Esc | Closes |

### Where the picture goes

The capture goes to the clipboard and, unless you turn off **Automatically save original screenshots**, to your Screenshots folder as PNG or JPG. A Windows notification follows. Under Settings > General > **Notifications**, you can turn off **Show a preview after a capture or recording** while keeping **Show a preview for errors** on, or switch **Preview style** between **Windows notification** and **Card in the corner**. With **Windows notification**, **Show during Do Not Disturb** opens Windows' notification settings; with **Card in the corner**, **Preview time** sets how long the card stays (1 to 30 seconds), and the card includes a **Share** button for Windows Share.

### Options under Settings > Screenshots

| Setting | What it does |
|---|---|
| **Combined capture mode** | Select an area first, then copy, mark up, scan text or start recording it without switching modes. Off by default |
| **Mouse pointer** | Adds the mouse pointer to screenshots, as it was when the screen froze. Off by default |
| **Snap to borders** | Edges snap to nearby borders while you drag. Hold Ctrl to move an edge without snapping. Off by default |
| **Pick windows and parts with a click** | What lights up in Rectangle mode: **Windows and parts**, **Windows only**, or **Off** |
| **Magnifier while selecting** | **While Ctrl is held**, **When dragging slowly**, or **Off** |

With a delay, the pointer is taken when the delay ends. In Window mode it shows only on the window it was over. Over a full-screen game it can be missing. Text recognition and the colour picker on the capture screen ignore it whenever Windows lets Facet take a picture without it.

## Quick mark-up

With **Quick mark-up** on (Ctrl+E on the capture screen), a toolbar appears beside the selection. You can draw, highlight and erase, add a rectangle, oval, straight line or arrow, then move or resize it (and rotate rectangles and ovals). **Select** (Ctrl+W) picks existing shapes without drawing, **Delete** removes the selected shape, **Blur** (Ctrl+U) hides areas, and undo and redo cover every step. With it off, the capture is taken when you release the mouse.

Hold Shift while drawing to make a straight pen or highlighter line, a square, a circle, or a 45-degree line or arrow (and while rotating a shape for 15-degree steps). With a shape selected, arrow keys move it, Shift+arrow keys resize it (1 pixel, or 10 with Ctrl) and Alt+arrow keys rotate it (1 degree, or 15 with Ctrl; on the capture screen, Alt+Down opens the mode menu instead).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="images/markup-toolbar-dark.png">
    <img src="images/markup-toolbar-light.png" width="640" alt="The Quick mark-up toolbar with the pen selected. Add text is between Shapes and Blur. Scan text is next, followed by Undo, Redo, Pin, Copy, Save and Discard.">
  </picture>
</p>

### Hide private details

The Blur button offers **Blur**, **Pixelate** and **Black box**. For passwords, numbers and anything that must stay secret, use the black box. Even a strong blur can leave a trace of large characters.

**Scan text** replaces covered words with `[REDACTED]` when you copy text and hides the buttons for covered QR codes. By default, a solid pen line hides each word it crosses too, if it is at least about a third as thick as the text is tall, and any solid line on a QR code hides that code's buttons. To keep reading under pen lines, turn off **Hide words under pen lines** in Settings > Text recognition. Black boxes, blur and pixelation still hide words and QR codes. When you cover part of a link or an email address, Facet tries to hide the rest of it too, and sometimes hides a nearby word with it. It can miss a piece, for example when the address wraps to the next line. Cover every line of an address and check the copied text before you share it.

### Add text

In Quick mark-up or the editor, choose the **T** after Shapes, click the picture and type. In Quick mark-up you can also press **Alt**, **T**, **A** one after the other to choose the tool.

| To do this | Do that |
|---|---|
| Start a new line | Shift+Enter |
| Finish, or cancel the edit | Enter, or Esc |
| Change the size | Ctrl and + or -, or click the size field, type a number and press Enter |
| Bold, italic, underline | Ctrl+B, Ctrl+I, Ctrl+U |
| Style some of the words | Drag across them, then change the font, size, colour or highlight |
| Edit a finished caption | Double-click it with **Select**, or click it with **Add text** |
| Undo or redo while typing | Ctrl+Z, Ctrl+Y. Once you finish, the whole edit is one undo step |

**The box.** Drag an edge to resize it, or a corner to change width and height together. Hold Shift while you drag a corner to scale the text too. The dotted handle above the box moves it, and the circular arrow rotates it. Hold Shift to rotate in 15-degree steps.

**The menus.** Right-click inside the text to edit the selected words or clear the formatting. Right-click the frame to duplicate the box, bring it forward or send it backward, reset its rotation or delete it.

With words selected, Ctrl+C copies those words. Otherwise it copies the picture, with the caption but without the caret or the frame. Letters have a contrasting outline by default, so they stay readable on any background.

## The editor

Click the notification to open the capture in an editor window. It has the same tools, plus crop, zoom and a colour picker that copies a pixel's colour as HEX or RGB. While **Automatically copy changes** is on, each finished edit goes to the clipboard. To copy the cropped and marked-up picture as a PNG file, hold Shift while clicking **Copy**, press Ctrl+Shift+C or right-click the picture and choose **Copy as PNG file**. Later edits don't change that file. The "…" menu can save over the current file (when editing one), pin the picture, open your Screenshots folder and open Settings.

### Spotlight and Frame

Click **Spotlight**, then click a part of the picture to keep it bright. Scroll up for a larger part or down for a smaller one, or use the **Smaller part** and **Larger part** buttons in the panel. You can also drag an area, even on a picture you open or paste.

Hold Shift to add a light (up to three). A fourth replaces the oldest. Click the same part again to remove its light, or click **Clear** to remove them all. **Dim** and **Blur** change the rest of the picture. Spotlight is for drawing attention, not for hiding private details: **Scan text** can still read dimmed words, so use **Black box** under **Blur** for anything private.

Click **Frame** to add or remove a frame. Open **Frame options** with the arrow beside it. Choose **Match**, **Gradient**, **Colour** (including **Custom colour** with **Red**, **Green** and **Blue** sliders), **Wallpaper** (with its own **Blur** slider; 0 keeps it sharp) or **None** for a transparent border in a PNG. Adjust **Space**, **Corners**, **Shadow** and the aspect (**Auto**, **16:9**, **4:3** or **1:1**), or click **Reset** for the default look.

Facet remembers your last frame look, while new pictures start with Frame off. The first save of a framed picture offers **Save as** so the original file stays untouched. If you choose **Wallpaper**, your desktop wallpaper becomes part of the picture and shows to whoever gets the copy or file.

### Open a picture

Open Facet from the Start menu. In its main window you can:

- Click **Open a picture** next to the gear, press Ctrl+O or choose **Open a picture** from the menu beside **New**.
- Drop one picture file onto the window.
- Press Ctrl+V to paste a picture or a single picture file copied in File Explorer.

You can also turn on **Show Facet in Open with** under Settings > General > **Windows integration** (off by default) to open PNG, JPG, BMP, WebP pictures or MP4 clips in Facet from File Explorer's Open with menu.

Facet opens PNG, JPG, BMP and WebP files. WebP needs Windows' WebP Image Extension. The picture opens in a new editor window. Press Ctrl+S and choose a new name to save a copy.

<p align="center">
  <img src="images/editor.gif" width="720" alt="The editor window with a captured document: an arrow is chosen from the Shapes menu and drawn, a line of text is highlighted in yellow, then the picture is cropped.">
</p>

## Colour picker

Win+Shift+C opens the colour picker. Click a pixel to copy its colour as HEX or RGB and close. Shift+click copies and keeps picking. Turn off **Copy on click** on its bar (or **Colour picker: copy on click** in Settings > Screenshots) to hold a colour on the bar before copying it. While **Colour picker: copy on click** is on, **Default colour format** under it lets you choose **Last used**, **HEX** or **RGB** (this also applies in the editor). The colour picker is also under **More tools** on the capture bar.

## Pin to screen

The Pin button on the Quick mark-up toolbar, or Ctrl+T, keeps a capture on top of your other windows, right where you selected it. Ctrl+T works in the editor too.

| To do this | Do that |
|---|---|
| Move it | Drag it, or use the arrow keys (Shift+arrow moves 10 pixels) |
| Zoom | Ctrl+scroll, Ctrl++ / Ctrl+-, or pinch on a touchpad, up to the size of its screen (at most 800%) |
| Make it see-through | Shift+scroll, the mouse thumb wheel, or right-click > **Opacity** (20% to 100%) |
| Go back to full size and opacity | Middle-click (Ctrl+0 resets zoom to 100%) |
| Drag it into another app as a PNG file | Ctrl+drag |
| Copy, save, open in the editor, hide or close all pins, or restore closed pins | Right-click (Ctrl+Shift+T on a focused pin restores the last closed pin) |
| Let clicks through to the window below | Right-click > **Click-through**. Click the pin's badge to turn it off |
| Close it | Double-click, or Esc |

Right-click a pin and choose **Hide all pins** to tuck every pin out of sight without closing them. To show them again, pin a new picture, or turn on **Show tray icon** and use the tray menu (**Show pins**, **Hide pins**, **Turn off click-through**, **Close all pins** and **Restore closed pin**).

**Pin from clipboard**, in the menu beside **New** in Facet's window, pins a picture you copied elsewhere. You can give it a key under Settings > Shortcuts.

Pins are captured like any other window, and they go when Facet quits.

## Text recognition

Facet uses PP-OCRv6 by PaddlePaddle to read Latin script, Chinese and Japanese on your PC. For other scripts, including Greek and Cyrillic, it can use the text recognition languages installed in Windows. Windows also takes over for very large pictures, dense pages and some hard-to-read text. If a whole page gives poor results, try selecting just the lines you need.

The languages listed under Settings > Text recognition are the ones Windows has installed. **Open Windows settings** takes you to the language settings. Neither reader needs an internet connection.

**Text extractor.** Press Win+Shift+T, or click **Text extractor** on the capture bar, and drag a rectangle over some text. The words in it stay highlighted. Drag over the ones you want and press Ctrl+C, or right-click them and choose **Copy text**. **Copy all text in the selected area** takes everything. Two switches on its bar, which Facet remembers:

- **Automatically copy text** sends the text straight to the clipboard when you release the mouse.
- **Remove line breaks** joins the lines into one.

**Scan text.** On a capture or a picture you opened, this button lets you select words and copy them, and open or copy what a QR code holds. **Quick redact** covers the email addresses or phone numbers it finds. To cover words by hand, select them (or right-click a word) and choose **Redact text**. Right-click a covered word and choose **Remove redaction** to uncover it, or open **Quick redact options** and choose **Remove all redactions** to clear all text redactions at once. Check the picture before sharing it. A misread letter or digit can leave an address or number visible.

<p align="center">
  <img src="images/extractor.gif" width="720" alt="Win+Shift+T: the screen dims, a rectangle is dragged over a paragraph, a light runs around it while Facet reads it, and with &quot;Automatically copy text&quot; on, a 'Text copied' notice appears.">
</p>

## Screen recording

Win+Shift+R opens the capture screen ready to record a rectangle, a window or the full screen. The file is an MP4 with H.264 video and AAC sound, at 60 or 30 frames per second.

- **Sound.** System sound is on by default and the microphone off. You can switch both while recording.
- **Countdown.** A 3-2-1 countdown comes first, unless you turn it off.
- **While recording.** The bar has pause, discard and stop. Win+Shift+R stops too. If you record a window and move it, the recording follows.
- **If something interrupts.** Locking the PC, sleep or the screen turning off ends the recording and keeps the video. The file is written in fragments, so a recording cut short by a crash still plays.
- **Where it goes.** Recordings are saved to your Screen Recordings folder. With **Automatically save screen recordings** off, each one is only copied to the clipboard, from a temporary copy that Facet deletes after a day.

Encoding uses the graphics card's H.264 encoder. Windows' software encoder takes over when there is none, and for recordings under 146 by 50 pixels.

<p align="center">
  <img src="images/record.gif" width="520" alt="Win+Shift+R: a rectangle is dragged over a picture and a chart, the bar below it shows the size, the sound and microphone switches and Start; after Start it turns into the record bar with the time and Stop, and after Stop the clip window opens.">
</p>

### The clip window

When you stop, the recording opens in a clip window, where you can:

- play it, and trim it to an exact frame. The trimmed clip is a new file beside the original;
- make a GIF at 12 or 24 frames per second, 480, 640 or 800 pixels wide and up to 30 seconds long;
- copy the file, click **Share** for Windows Share, save it elsewhere or open its folder;
- delete it. It goes to the Recycle Bin; if the Recycle Bin is off or can't take the file, Facet asks first.

Space plays or pauses, Left and Right step one frame, M mutes, Ctrl+E trims, Ctrl+G opens the GIF panel, Ctrl+C copies, Ctrl+S saves a copy and Delete deletes the clip.

<p align="center">
  <img src="images/clip.gif" width="520" alt="The clip window trimming a recording: the start and end handles are dragged along a strip of frames, with the exact time and frame number above each, and the length kept shown beside Cancel and Apply.">
</p>

### Full-screen games

In a full-screen game, Win+Shift+R starts recording at once, without a countdown and without taking you out of the game. A small badge in the corner and a soft tone tell you that it's running. Under Settings > Recording > **Full-screen games**, you can turn off **Instant recording in full-screen games**, **On-screen indicator** or **Audio cue**. Even when **Automatically save screen recordings** is off, full-screen game clips still save by default unless you turn off **Save full-screen game clips** under Settings > Recording.

## Made for Windows 11

Facet follows dark mode, light mode, contrast themes, your accent colour and Windows' "Animation effects" setting. Captures are sharp on monitors with different scaling, and HDR screens are converted to normal colours. The capture screen works from the keyboard and with Narrator.

## Facet's window and Settings

Open Facet from the Start menu. **New** starts a capture, with a delay of 3, 5 or 10 seconds if you like. The gear at the top right opens Settings. The "…" menu has the **Shortcuts** switch and **Quit Facet**.

If setup was cut short, Facet's window and Settings say so and offer **Finish setup**.

Under Settings > General > **Windows integration**, **Show tray icon** (off by default) adds an icon to the taskbar's notification area with a menu of the same actions, and **Show Facet in Open with** (off by default) adds Facet to File Explorer's Open with menu. Right-clicking Facet on the taskbar offers **New screenshot**, **New recording**, **Pick a colour** and **Settings**.

### Shortcuts

Each of Facet's keys has its own switch under Settings > Shortcuts, and you can change the Win+Shift ones. You can also add an extra shortcut for screenshots and one for recordings. **PrtScn takes the whole screen at once** makes plain PrtScn skip the capture screen. **Alt + PrtScn takes the active window**, on by default, captures the visible part of the front window straight to the clipboard (and your Screenshots folder when automatic save is on), with anything covering it visible and using your pointer, sound and notification settings, with HDR conversion. Turn it off to leave Alt+PrtScn to Windows.

Turning off **Shortcuts** in the "…" menu pauses Facet's global shortcuts until you turn it on again, even across a restart. Ctrl+N, Ctrl+O and Ctrl+V still work in Facet's main window.

### Keys over administrator windows

To use **Win+Shift+S** for screenshots, **Win+Shift+R** for recording and **Win+Shift+T** for text over an administrator window, turn on **Always use this tool for Win + Shift + S** under Settings > Shortcuts. In Windows' Default apps, choose **Facet** for **MS-SCREENCLIP**. Without that choice Windows sends all three to its current app, usually Snipping Tool.

**PrtScn** over an administrator window copies the whole screen through Windows. With Facet's PrtScn switch and copy notices on, Facet can show “Screenshot copied to clipboard”. Windows gives Facet the same information for Shift+PrtScn and Ctrl+PrtScn, so Facet doesn't open the capture screen or save a file from that copy. Use Win+Shift+S to select part of the screen.

**Alt+PrtScn** takes the active window while **Alt + PrtScn takes the active window** is on. Facet also asks Windows for **Win+Shift+C**, your pin shortcut and other shortcuts you set. If Windows or another app holds a key, try a different combination under Settings > Shortcuts. Windows reserves F12 for the debugger and keeps Win+PrtScn by default.

For **Pin from clipboard**, choose a key other than Win+Shift+S, R or T. Facet won't read your clipboard in response to a link.

## Updating Facet

Facet starts offline. The main window asks **Let Facet look for new versions?** Choose **Allow** or **No thanks**. Facet remembers your answer. You can change **Allow Facet to go online** in Settings > About. Facet never sends your pictures, recordings or recognised text.

With permission, Facet checks GitHub at most once a day when you bring the main window or Settings to the front for two seconds and you're not recording. **Check for updates** starts a check right away. With permission off, that button opens the latest release in your browser instead.

1. Choose **Download** when Facet offers a new version. **Not now** hides the offer in the main window. You can still find it in Settings > About.
2. Save any picture you can still open only from a notification. Those pictures go away when Facet quits.
3. Choose **Install** when you're ready. Finish any capture, save or close unsaved pictures and close all pins. Stop recording and close the clip window. The update waits for you and for any saves to finish. You can choose **Cancel** while it waits.
4. Facet closes, runs Setup silently and starts again with your settings. If you leave Facet's window open while it updates, Home opens again without taking focus and shows the new version; if you close it while the update waits, it stays closed. Updates you start from 0.8.0 or earlier don't open it again yet.

You can also run Setup yourself from the [latest release](https://github.com/candygoogy/facet/releases/latest), including after an interrupted update. If the installed version is 0.7.0 or later and Facet is still in use, Setup asks you to save or close pictures and pins, stop recording and try again. An open clip also counts. Earlier versions don't have this check.

## If Facet stops responding

If the part of Facet that handles screenshots stops answering, it tries to restart itself. It gives slow saves and graphics resets more time. After three restarts in five minutes, or three in a row that fail, it stays closed. Then open Facet from the Start menu.

Files already saved stay on disk. A restart loses the selection, pins and unsaved edits. A save in progress may not finish.

## Command line

Scripts and launchers can call `facet.exe` from its install folder. In PowerShell:

```powershell
cd $env:LOCALAPPDATA\Programs\Facet
.\facet capture window --delay 3
.\facet record
.\facet pause
```

| Command | What it does |
|---|---|
| `capture [rectangle\|window\|full-screen\|freeform] [--delay 3\|5\|10]` | Takes a screenshot |
| `record [rectangle\|window\|full-screen]` | Opens the capture screen ready to record |
| `open <file>` | Opens a picture in the editor. Put quotes around paths with spaces |
| `pause`, `resume` | Gives Facet's keys back to Windows, or takes them again |
| `home`, `settings` | Opens Facet's window or Settings |
| `quit` | Ends Facet |

## About the pictures

The animations here and in the README were filmed by `cargo xtask demo` over a made-up desktop that it draws itself. The toolbar above was drawn off-screen by the renderer's tests (the `readme_stills` ones in `crates/snip-render/tests/all`).
