# Speed measurements

The comparison with Snipping Tool, and how it was measured, is in the [README](../README.md#speed). This page compares Facet's versions with each other and holds the numbers that Snipping Tool has no match for. All of them come from the same PC as the README's table.

To measure your own PC, see `cargo xtask bench` in [CONTRIBUTING.md](../CONTRIBUTING.md#build-and-test).

## Reading text

On clear English text, both the reader built into Windows (used by Facet 0.6.1) and PP-OCRv6, the open-source model by PaddlePaddle that Facet now uses, get nearly every letter right. The difference shows when the text is very small, damaged or code:

| Test pictures | Pictures | Windows, letters wrong | **PP-OCRv6 in Facet, letters wrong** |
|---|---:|---:|---:|
| Clear English text: menus, chats, articles, common fonts, long lines | 42 | 1.2% | **under 0.1%** |
| Tables and numbers | 9 | 7.5% | **0.4%** |
| Code | 6 | 14.7% | **0.4%** |
| Keys, links and file paths | 12 | 15.7% | **0.6%** |
| Very small text (8 to 11 px) | 8 | 64.6% | **2.4%** |
| Low-quality JPEG, shrunk or blurred | 12 | 27.6% | **0.4%** |
| Faint, tilted, coloured or on a photo | 11 | 13.9% | **under 0.1%** |
| Other European languages and accents* | 33 | 8.4% | **0.7%** |

*\*Windows had only its English (UK) text recognition installed. It reads other languages better with their language pack.*

These are our own pictures, made from known text, and many are hard on purpose, so an average over all of them says little about everyday use. We ignored spaces and line breaks and treated some punctuation alike, such as straight and curly quotes. We counted missing, extra and wrong characters, up to the length of the original text in each picture, then divided by the total number of original characters. The test excluded other scripts and full 4K screenshots.

## Dragging and drawing

How evenly the capture screen and the editor follow the pointer on a 240 Hz monitor, in 53 scripted drags and strokes:

| Metric (4K, 240 Hz, idle PC) | **Facet 0.5.0** |
|---|---:|
| **240 Hz drag & draw pacing** (`cargo xtask smooth`, 53 scenarios) | **53/53 pass** · **0 late frames after first 2** · **4.4 ms** gap p95 · **5.6 ms** input-to-screen |

## 0.8.0 compared with 0.5.0

Both versions measured on the same PC on the same day, in alternating rounds on a virtual 4K, 240 Hz screen, with release builds at normal priority on all cores:

| Metric | 0.5.0 | **0.8.0** | Change |
|---|---:|---:|---:|
| **Capture screen visible, warm** (median / p95, 60 runs each) | 7.9 ms / 12.3 ms | **8.1 ms** / **12.7 ms** | no clear difference |
| **Image on clipboard, warm** (median / p95, 60 runs each) | 1.19 ms / 1.78 ms | **1.33 ms** / **1.71 ms** | median 0.14 ms slower |

## 0.6.0 compared with 0.5.0

Both versions measured on the same PC on the same day, alternating, with release builds at normal priority on all cores:

| Metric | 0.5.0 | **0.6.0** | Change |
|---|---:|---:|---:|
| **Capture screen visible, warm** (median / p95, 320 runs each) | 14.41 ms / 16.93 ms | **14.09 ms** / **16.92 ms** | no clear difference |
| **Image on clipboard, warm** (median / p95, 320 runs each) | 1.10 ms / 2.06 ms | **1.12 ms** / **2.20 ms** | no clear difference |
| **Full screen on clipboard** (median)* | 22.8 ms | **21.9 ms** | **4%** faster |
| **Reading a full 4K screen** (median)* | 6.5 ms | **5.1 ms** | **21%** faster |
| **5 s recordings of a 60 fps video with lost pictures** | 6 of 8, up to 8.3% lost | **0 of 8** | |

*\*On a virtual 4K, 240 Hz screen. The other rows are from the 240 Hz monitor.*

The capture screen took longer in this session than in the one below, for both versions alike. Compare the versions within a table, not across tables.

A minute of 60 fps video recorded with 0.6.0 lost none of 3,601 pictures in a 1920×1080 area and 20 of 3,604 on the full 4K screen.

## 0.5.0 compared with 0.4.0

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

## 0.3.0 compared with 0.2.0

Both versions measured on the same PC in the same session, alternating, with the shipped builds at normal priority (4 rounds for the capture screen and the drags, 3 for the clipboard):

| Metric | 0.2.0 | **0.3.0** | Change |
|---|---:|---:|---:|
| **Capture screen visible, warm** (median / p95) | 7.4 ms / 12.9 ms | **6.8 ms** / **11.6 ms** | **8%** / **10%** faster |
| **Capture screen visible, after 15 s idle** (median / p95) | 9.2 ms / 17.3 ms | **6.5 ms** / **9.5 ms** | **30%** / **45%** faster |
| **Image on clipboard, warm** (median / p95) | 1.42 ms / 2.44 ms | **0.94 ms** / **1.32 ms** | **34%** / **46%** faster |
| **Image on clipboard, after 15 s idle** (median / p95) | 1.14 ms / 2.52 ms | **0.96 ms** / **1.27 ms** | **16%** / **50%** faster |
| **Late frames in 36 drag and sweep scenarios** (sum of 4 rounds) | 113 | **1** | |

## 0.1.3 compared with 0.1.2: export, peak memory and hot paths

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
