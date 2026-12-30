//! Han glyphs are shared by several languages. Only override the transient
//! layout, never the cached text format or an explicitly chosen font.
use super::{DWRITE_TEXT_RANGE, IDWriteTextLayout, WinError, units, win};
use std::sync::OnceLock;
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::core::{PWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    Original,
    Simplified,
    Traditional,
}

fn preferred(names: &[u16]) -> Fallback {
    for name in names.split(|&u| u == 0).take_while(|n| !n.is_empty()) {
        let name = String::from_utf16_lossy(name).to_ascii_lowercase();
        let mut parts = name.split('-');
        match parts.next() {
            Some("ja" | "ko") => break,
            Some("zh") => {
                return match parts.next() {
                    Some("hant" | "tw" | "mo" | "hk") => Fallback::Traditional,
                    _ => Fallback::Simplified,
                };
            }
            _ => {}
        }
    }
    Fallback::Original
}

fn windows_language() -> Fallback {
    static LANGUAGE: OnceLock<Fallback> = OnceLock::new();
    *LANGUAGE.get_or_init(|| {
        let (mut count, mut size) = (0, 0);
        // SAFETY: size query followed by a writable buffer of that many UTF-16
        // units. If preferences changed between calls, keep the old fallback.
        unsafe {
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut size).is_ok()
                && size > 0
            {
                let mut names = vec![0; size as usize];
                if GetUserPreferredUILanguages(
                    MUI_LANGUAGE_NAME,
                    &mut count,
                    Some(PWSTR(names.as_mut_ptr())),
                    &mut size,
                )
                .is_ok()
                {
                    return preferred(&names);
                }
            }
        }
        Fallback::Original
    })
}

fn language(line: &str, preference: impl FnOnce() -> Fallback) -> Fallback {
    use Fallback::*;
    let mut han = false;
    let mut hint = None;
    for ch in line.chars() {
        match ch {
            // Kana and Hangul take priority over a Han spelling in the same line.
            '\u{3040}'..='\u{30ff}'
            | '\u{31f0}'..='\u{31ff}'
            | '\u{ff66}'..='\u{ff9f}'
            | '\u{1100}'..='\u{11ff}'
            | '\u{3130}'..='\u{318f}'
            | '\u{ac00}'..='\u{d7ff}' => return Original,
            '\u{3100}'..='\u{312f}' | '\u{31a0}'..='\u{31bf}' => hint = Some(Traditional),
            // Common unambiguous Chinese spellings. Leave shared characters
            // (including Japanese simplified forms) to the Windows list.
            '简' | '汉' | '语' | '这' | '们' | '吗' | '说' | '请' | '图' | '选' | '录' | '测'
            | '试' | '龙' | '门' | '车' | '风' => hint = Some(Simplified),
            '這' | '們' | '嗎' | '說' | '圖' | '體' => hint = Some(Traditional),
            '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{323af}' => han = true,
            _ => {}
        }
    }
    hint.unwrap_or_else(|| if han { preference() } else { Original })
}

pub(super) fn apply(layout: &IDWriteTextLayout, text: &str) -> Result<(), WinError> {
    if text.is_ascii() {
        return Ok(());
    }
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let length = units(line);
        let locale = match language(line, windows_language) {
            Fallback::Original => None,
            Fallback::Simplified => Some(w!("zh-CN")),
            Fallback::Traditional => Some(w!("zh-TW")),
        };
        if let Some(locale) = locale {
            // SAFETY: literal locale and UTF-16 range of this layout's line.
            unsafe {
                layout.SetLocaleName(
                    locale,
                    DWRITE_TEXT_RANGE {
                        startPosition: start,
                        length,
                    },
                )
            }
            .map_err(win("caption locale"))?;
        }
        start += length;
    }
    Ok(())
}

#[test]
fn ime_ambiguous_han_uses_the_first_relevant_windows_language() {
    use Fallback::*;
    for (list, expected) in [
        ("en-US\0zh-Hant-HK\0ja\0", Traditional),
        ("zh-SG\0ko-KR\0", Simplified),
        ("ja-JP\0zh-CN\0", Original),
        ("ko\0zh-TW\0", Original),
        ("de-DE\0", Original),
    ] {
        assert_eq!(
            language("骨直", || preferred(
                &list.encode_utf16().collect::<Vec<_>>()
            )),
            expected
        );
    }
    for text in ["ひらがな骨", "ｶﾅ海", "한글骨", "no Han"] {
        assert_eq!(language(text, || Simplified), Original);
    }
}
