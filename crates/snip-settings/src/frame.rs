//! Frame is an editor choice, like the last drawing tool. Store the complete style
//! in one inline table so concurrent editors cannot mix two sets of sliders.

use crate::Edit;
use serde::{Deserialize, Serialize};
use toml::Value;

/// The five backgrounds, in toolbar order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    /// Derive the colours from this picture.
    Match,
    /// A fixed gradient.
    Gradient,
    /// A solid swatch or a custom RGB colour.
    Colour,
    /// Resolve a new image only when explicitly enabled.
    Wallpaper,
    /// Transparent.
    None,
}

/// The outside proportions, in toolbar order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ratio {
    /// Keep the chosen space on all sides.
    #[serde(rename = "auto")]
    Auto,
    /// 16:9.
    #[serde(rename = "16:9")]
    Wide,
    /// 4:3.
    #[serde(rename = "4:3")]
    Standard,
    /// 1:1.
    #[serde(rename = "1:1")]
    Square,
}

/// Choices only. Enabled state, derived colours and wallpaper belong to one picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    /// Selected background.
    pub look: Look,
    /// Match variant, from zero.
    pub matched: u8,
    /// Gradient swatch, from zero.
    pub gradient: u8,
    /// Colour swatch, from zero, or 5 for custom.
    pub colour: u8,
    /// Last custom colour, in RGB order.
    pub custom: [u8; 3],
    /// Inset per side in pixels.
    pub space: u8,
    /// Radius in pixels.
    pub corners: u8,
    /// Strength in percent.
    pub shadow: u8,
    /// Outside proportions.
    pub ratio: Ratio,
    /// Wallpaper blur, zero for sharp.
    pub blur: u8,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            look: Look::Match,
            matched: 0,
            gradient: 0,
            colour: 0,
            custom: [0x4a, 0x7f, 0xb5],
            space: 52,
            corners: 12,
            shadow: 55,
            ratio: Ratio::Auto,
            blur: 35,
        }
    }
}

impl Style {
    fn valid(&self) -> bool {
        self.matched < 3
            && self.gradient < 6
            && self.colour <= 5
            && self.space <= 100
            && self.corners <= 32
            && self.shadow <= 100
            && self.blur <= 100
    }

    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let style: Self = value.clone().try_into().ok()?;
        style.valid().then_some(style)
    }

    /// One edit for the settings writer after a settled change.
    pub fn edit(self) -> Option<Edit> {
        if !self.valid() {
            return None;
        }
        Some(Edit::Set {
            section: "screenshots",
            key: "frame",
            value: Value::try_from(self).ok()?.to_string(),
        })
    }
}

#[cfg(test)]
mod tests;
