//! What is behind all windows: a picture or a colour.

use std::path::PathBuf;

use crate::glass::parse_hex_rgb;

/// What fills an output behind every window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wallpaper {
    Image(PathBuf),
    /// sRGB.
    Color([u8; 3]),
}

impl Wallpaper {
    /// Reads the arguments of Sway's `output <name> bg <file|colour> <mode>`. With the mode
    /// `solid_color` the first is `#rrggbb` (or `#rrggbbaa`; a background is opaque, so the alpha
    /// is dropped). `None` if that colour is malformed.
    #[must_use]
    pub fn from_background(source: &str, mode: &str) -> Option<Self> {
        if mode != "solid_color" {
            return Some(Self::Image(PathBuf::from(source)));
        }
        let hex = source.strip_prefix('#').unwrap_or(source);
        let rgb = match hex.len() {
            8 if hex.bytes().all(|b| b.is_ascii_hexdigit()) => &hex[..6],
            _ => hex,
        };
        parse_hex_rgb(rgb).map(Self::Color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solid_color_is_a_colour_and_every_other_mode_a_file() {
        let parse = Wallpaper::from_background;
        assert_eq!(
            parse("#1a2B3c", "solid_color"),
            Some(Wallpaper::Color([0x1a, 0x2b, 0x3c]))
        );
        assert_eq!(
            parse("#000000ff", "solid_color"),
            Some(Wallpaper::Color([0, 0, 0]))
        );
        assert_eq!(parse("beach.jpg", "solid_color"), None);
        assert_eq!(
            parse("beach.jpg", "fill"),
            Some(Wallpaper::Image("beach.jpg".into()))
        );
    }
}
