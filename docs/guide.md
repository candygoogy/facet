# Facet user guide

The details behind the [README](../README.md), for Facet 0.9.1.

## The capture screen

Win+Shift+S freezes the screen and dims it, with a bar at the top. While you hold Win+Shift, Facet already gets the screen copy ready for the S that usually follows.

Because the picture is frozen at the key press, you can also select inside the Start menu, Search and the notification centre. Facet's own notification leaves the screen once the capture screen is up. A notification from another app doesn't take your click, so you can start a selection right on it.

### Rectangle

- **Click what lights up.** Point at a window, a button, a picture in an article or a row in a table. A label shows the name and size of the part you'll capture.
- **Pick a different part.** Before you click, scroll up for a larger part or down for a smaller one. Without moving the pointer, you can step from a picture to the column around it or choose between overlapping parts of a page.
- **Use it without clicking.** With a part lit, Ctrl+C copies it, Ctrl+Shift+C copies it as a PNG file, Ctrl+S saves it and Ctrl+T pins it. Space lights the part under the pointer when nothing is lit, and turns the lighting off or on again after that.
- **Or drag your own.** The rectangle has handles on its edges and corners, and a label with its size.
- **Place it to the pixel.** Hold Ctrl while you select for a magnifier on the pixel under the corner you are placing; by default it also slows the pointer (**Slow the pointer while magnifying** in Settings > Screenshots). Ctrl+scroll switches between ×4, ×6 and ×10. The arrow keys move the pointer one pixel at a time, or ten with Shift.
- **Adjust it afterwards.** On a finished rectangle, the arrow keys move it and Shift+arrow keys resize it, one pixel at a time, or ten with Ctrl.

<p align="center">
  <img src="images/wheel-picture.png" width="400" alt="A dimmed web page with only its lake picture lit. The label above it reads Window, Section, Image, with Image in bold, and 472 × 240.">
  <img src="images/wheel-column.png" width="400" alt="The same page after scrolling up one step. The whole column around the picture is lit, with its heading, text and button. The label now has Section in bold and reads 512 × 552.">
</p>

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

Facet copies the picture to the clipboard. It also saves a PNG or JPG in your Screenshots folder unless you turn off **Automatically save original screenshots**.

Under Settings > General > **Notifications**, choose a **Preview style**.

- **Windows notification** is the default. Under **Show during Do Not Disturb**, click **Open Windows settings** to add Facet to your priority notifications. Windows hides them over full-screen apps, so after a recording over a full-screen browser or video, a short message at the top says how it went. To see the notifications there too, go to **System** > **Notifications** > **Turn on do not disturb automatically** in Windows Settings and turn off **When using an app in full-screen mode**. Notifications from other apps can then show there as well.
- **Card in the corner** lets you share straight from the preview. Set **Preview time** to choose how long the card stays (1 to 30 seconds).

To see only errors, turn off **Show a preview after a capture or recording** and leave **Show a preview for errors** on.

Click **Share** on the card and choose an app in the Windows share window. The app gets a copy of the screenshot as a PNG or the recording as an MP4. Facet's usual file names include the date and time. If you share a file you opened, the copy can keep its name.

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

With **Quick mark-up** on (Ctrl+E on the capture screen), a toolbar appears beside the selection. You can draw, highlight and erase, add a rectangle, oval, straight line or arrow, then move, resize or rotate it. **Select** (Ctrl+W) picks existing shapes without drawing, **Delete** removes the selected shape, **Blur** (Ctrl+U) hides areas, and undo and redo cover every step. With it off, the capture is taken when you release the mouse.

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

Click the notification to open the capture in an editor window. It has the same tools, plus crop, zoom and a colour picker that copies a pixel's colour as HEX or RGB.

While **Automatically copy changes** is on, each finished edit goes to the clipboard. To copy the cropped and marked-up picture as a PNG file, hold Shift while clicking **Copy**, press Ctrl+Shift+C or right-click the picture and choose **Copy as PNG file**. Later edits don't change that file.

Click **Share** beside **Copy** and choose an app. It gets a PNG of the edited picture, including the crop, drawings, redactions, Spotlight and Frame.

The "…" menu can save over the current file (when editing one), pin the picture, open your Screenshots folder and open Settings.

### Spotlight and Frame

Click **Spotlight** and point at a part of the screenshot. Scroll up for a larger part or down for a smaller one, then click to keep it bright. To adjust the last part you picked, use **Smaller part** (−) or **Larger part** (+).

You can also drag to draw your own area. This works even on pictures you open or paste. The lit areas have slightly rounded corners.

- Hold Shift as you click or drag to add another light. You can have three at a time. A fourth replaces the oldest.
- Use **Dim** to darken the rest of the picture and **Blur** to soften it.
- Click the same part again to remove its light, or click **Clear** to remove them all.

**Scan text** can still read dimmed words. To [hide private details](#hide-private-details), choose **Black box** under **Blur** on the toolbar.

<p align="center">
  <img src="images/spotlight.png" width="800" alt="The editor with Spotlight on. A button and one item in a list are bright, and the rest of the page is dimmed and slightly blurred. The panel shows 2 of 3 lights, the size of the last one with − and + buttons, the Dim and Blur sliders and Clear.">
</p>

Click **Frame** to add a background around the picture. Click **Frame** again to open or close its options.

| Background | What it does |
|---|---|
| **Match** | Uses colours from the picture |
| **Gradient** | Lets you choose from six colour blends |
| **Colour** | Fills the background with one colour. Choose **Custom colour** to mix **Red**, **Green** and **Blue** |
| **Wallpaper** | Uses your desktop wallpaper. Set **Blur** to 0 to keep it sharp. The wallpaper goes with the picture when you copy, save or share it |
| **None** | Leaves the background transparent in a PNG |

Use **Space** to set the margin, **Corners** to round the picture and **Shadow** to change the strength of the shadow. Leave the shape on **Auto** for equal margins, or choose **16:9**, **4:3** or **1:1** for the finished picture.

Click **Reset** to restore the default settings. Your chosen background type stays. To remove the frame, turn off the **Frame** switch in the options, or press Ctrl+Z if you just added it. Facet remembers your choices, but each new picture starts with **Frame** off.

The first time you save a framed picture, Facet opens **Save as**. Choose a new name to keep the original.

<p align="center">
  <img src="images/frame.png" width="800" alt="The editor with Frame on. A blurred wallpaper of hills fills a square around the picture. The panel has Wallpaper and 1:1 selected, sliders for Blur, Space, Corners and Shadow, and Reset at the bottom.">
</p>

### Open a picture

Open Facet from the Start menu. In its main window you can:

- Click **Open a picture** next to the gear, press Ctrl+O or choose **Open a picture** from the menu beside **New**.
- Drop one picture file onto the window.
- Press Ctrl+V to paste a picture or a single picture file copied in File Explorer.

Facet opens PNG, JPG, BMP and WebP files. WebP needs Windows' WebP Image Extension. The picture opens in a new editor window. Press Ctrl+S and choose a new name to save a copy.

To open these pictures or MP4 clips from File Explorer, turn on **Show Facet in Open with** under Settings > General > **Windows integration**. It's off by default. Right-click a file and choose **Open with** > **Facet**. Turning on the switch leaves your default apps alone.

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
- **Where it goes.** Facet saves recordings in your Screen Recordings folder. If you turn off **Automatically save screen recordings**, use **Save as** to keep a temporary clip. Facet normally removes temporary files over a day old once they're no longer in use or on the clipboard. This daily clean-up only removes files Facet made itself, and leaves the folder alone if it is a link to another place. Uninstalling Facet removes the whole temporary folder.

Encoding uses the graphics card's H.264 encoder. Windows' software encoder takes over when there is none, and for recordings under 146 by 50 pixels.

<p align="center">
  <img src="images/record.gif" width="520" alt="Win+Shift+R: a rectangle is dragged over a picture and a chart, the bar below it shows the size, the sound and microphone switches and Start; after Start it turns into the record bar with the time and Stop, and after Stop the clip window opens.">
</p>

### The clip window

Under Settings > Recording > **After a recording**, choose **Open it for review** (the default) to open the clip window when you stop. You choose when to copy the clip. If you select **Show a notification** instead, Facet copies temporary clips to the clipboard automatically.

In the clip window you can trim the recording to an exact frame. The trimmed clip is a new file beside the original. You can also make a GIF at 12 or 24 frames per second, 480, 640 or 800 pixels wide and up to 30 seconds long.

| To do this | Do that |
|---|---|
| Play or pause | Space |
| Step one frame | Left or Right |
| Mute | M |
| Trim the clip | **Trim** or Ctrl+E |
| Open the GIF panel | **Create GIF** or Ctrl+G |
| Copy the file | **Copy** or Ctrl+C |
| Save a copy elsewhere | **Save as** or Ctrl+S |
| Send a copy of the current MP4 to another app | Click **Share** and choose the app in Windows |
| Open a saved clip's folder | **Open screen recordings folder**, or **Open folder** for a clip from File Explorer |
| Move a saved recording to the Recycle Bin | Delete. If the Recycle Bin is off or can't take the file, Facet asks first |

The clip window has no **Delete** button for clips opened through **Open with**.

<p align="center">
  <img src="images/clip.gif" width="520" alt="The clip window trimming a recording: the start and end handles are dragged along a strip of frames, with the exact time and frame number above each, and the length kept shown beside Cancel and Apply.">
</p>

### Full-screen games

In a full-screen game, Win+Shift+R starts recording at once, without a countdown and without taking you out of the game. A small badge in the corner and a soft tone tell you that it's running. Under Settings > Recording > **Full-screen games**, you can turn off **Instant recording in full-screen games**, **On-screen indicator** or **Audio cue**. Even when **Automatically save screen recordings** is off, full-screen game clips still save by default unless you turn off **Save full-screen game clips** under Settings > Recording.

## Made for Windows 11

Facet follows dark mode, light mode, contrast themes, your accent colour and Windows' "Animation effects" setting. Captures are sharp on monitors with different scaling, and HDR screens are converted to normal colours. The capture screen works from the keyboard and with Narrator.

## Facet's window and Settings

Open Facet from the Start menu. **New** starts a capture, with a delay of 3, 5 or 10 seconds if you like. The gear at the top right opens Settings. The "…" menu has the **Shortcuts** switch and **Quit Facet**.

If you haven't finished the Welcome page, click **Finish setup** in Facet's window or Settings to return to it.

Right-click Facet on the taskbar and choose **New screenshot**, **New recording**, **Pick a colour** or **Settings**.

For a menu in the taskbar's notification area, turn on **Show tray icon** under Settings > General > **Windows integration**. It's off by default.

### Before you quit or sign out

Save any picture you can still open only from a notification. Those pictures go away when Facet quits.

When you choose **Quit Facet**, Facet waits for saves to finish. For each editor with unsaved changes, choose **Save**, **Don't save** or **Cancel**.

If a screenshot couldn't be saved, choose **Cancel** at the warning, then **Save elsewhere** on the card. If you choose **Quit anyway**, you lose those screenshots, even if you never opened them in the editor.

When you sign out of Windows, Facet warns you if a screenshot couldn't be saved or a save is taking too long. **Sign out anyway** risks losing pictures and edits. If Windows cancels the sign-out, Facet keeps the pictures it couldn't save.

### Shortcuts

Each of Facet's keys has its own switch under Settings > Shortcuts, and you can change the Win+Shift ones. You can also add an extra shortcut for screenshots and one for recordings. **PrtScn takes the whole screen at once** makes plain PrtScn skip the capture screen. **Alt + PrtScn takes the active window**, on by default, captures the visible part of the front window straight to the clipboard (and your Screenshots folder when automatic save is on), with anything covering it visible and using your pointer, sound and notification settings, with HDR conversion. Turn it off to leave Alt+PrtScn to Windows.

Turning off **Shortcuts** in the "…" menu pauses Facet's global shortcuts until you turn it on again, even across a restart. Ctrl+N, Ctrl+O and Ctrl+V still work in Facet's main window.

### Keys over administrator windows

**Alt+PrtScn** captures the active window even when it runs as administrator, as long as **Alt + PrtScn takes the active window** is on.

Windows sends **Win+Shift+S** (screenshots), **Win+Shift+R** (recording) and **Win+Shift+T** (text) to the same app, usually Snipping Tool. You can choose Facet for all three.

1. In Settings > Shortcuts, turn on **Always use this tool for Win + Shift + S**.
2. If **Open Default apps** appears, click it. In Windows' Default apps, choose **Facet** for **MS-SCREENCLIP**.

Press **PrtScn** and Windows copies the whole screen. Facet doesn't open the capture screen or save a file. With **Use the Print screen key to open Facet** and **Show “copied” messages** on, you may still see “Screenshot copied to clipboard”. Shift+PrtScn and Ctrl+PrtScn can show the same message if you haven't assigned them to anything.

**Win+Shift+C**, your pin shortcut and other shortcuts you set work if Windows makes them available. If another app holds a key, try a different combination under Settings > Shortcuts. Windows reserves F12 for the debugger and keeps Win+PrtScn by default.

For **Pin from clipboard**, choose a key other than Win+Shift+S, R or T. Facet won't read your clipboard in response to a link.

## Updating Facet

Facet starts offline. The main window asks **Let Facet look for new versions?** Choose **Allow** or **No thanks**. Facet remembers your answer. You can change **Allow Facet to go online** in Settings > About. Facet never uploads your pictures, recordings or recognised text.

With permission, Facet checks GitHub at most once a day when you bring the main window or Settings to the front for two seconds and you're not recording. **Check for updates** starts a check right away. With permission off, that button opens the latest release in your browser instead.

1. Choose **Download** when Facet offers a new version. **Not now** hides the offer in the main window. You can still find it in Settings > About.
2. [Save any pictures you still need](#before-you-quit-or-sign-out) before Facet quits.
3. Choose **Install** when you're ready. Finish any capture, save or close unsaved pictures and close all pins. Stop recording and close the clip window. The update waits for you and for any saves to finish. You can choose **Cancel** while it waits.
4. Facet closes, runs Setup silently and starts again with your settings. If you leave Facet's window open while it updates, Home opens again without taking focus and shows the new version; if you close it while the update waits, it stays closed. Updates you start from 0.8.0 or earlier don't open it again yet.

You can also run Setup yourself from the [latest release](https://github.com/candygoogy/facet/releases/latest). If the installed version is 0.7.0 or later and Facet is still in use, Setup asks you to save or close pictures and pins, stop recording and try again. An open clip also counts. Earlier versions don't have this check.

If an update stops halfway, run Setup again before opening Facet. Your settings stay.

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

The animations here and in the README were filmed by `cargo xtask demo` over a made-up desktop that it draws itself. The still pictures were drawn off-screen by Facet's own code, over a made-up page and wallpaper, by the tests with `readme_stills` in their name (in `crates/snip-render/tests/all` and `crates/snip-core/src`).
