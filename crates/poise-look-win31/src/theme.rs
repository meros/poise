//! Colours and sizes of the look, in the spirit of the "Windows Default" scheme.

use poise_math::{LinearRgba, Srgba};

/// An sRGB colour, 8 bits a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    #[must_use]
    pub fn linear(self) -> LinearRgba {
        Srgba::from_u8(self.0, self.1, self.2, 255).to_linear()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub desktop: Rgb,
    /// Lines around frames, buttons and menus.
    pub line: Rgb,
    /// Resize borders, buttons and the system-menu box.
    pub face: Rgb,
    pub highlight: Rgb,
    pub shadow: Rgb,
    pub active_caption: Rgb,
    pub active_caption_text: Rgb,
    pub inactive_caption: Rgb,
    pub inactive_caption_text: Rgb,
    /// What shows where a client has not drawn yet.
    pub window: Rgb,
    pub menu: Rgb,
    pub menu_text: Rgb,
    pub menu_disabled_text: Rgb,
    pub menu_highlight: Rgb,
    pub menu_highlight_text: Rgb,
    /// Text under a minimised window that is not active, on the desktop.
    pub icon_text: Rgb,
    /// Logical pixels.
    pub font_size: f32,
    /// Titles, labels and menus. 3.1's System font is a bold bitmap face: here the sans-serif at
    /// bold weight, drawn on whole pixels with hard edges.
    pub font: poise_scene::TextFont,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            desktop: Rgb(0xc0, 0xc0, 0xc0),
            line: Rgb(0, 0, 0),
            face: Rgb(0xc0, 0xc0, 0xc0),
            highlight: Rgb(0xff, 0xff, 0xff),
            shadow: Rgb(0x80, 0x80, 0x80),
            active_caption: Rgb(0, 0, 0x80),
            active_caption_text: Rgb(0xff, 0xff, 0xff),
            inactive_caption: Rgb(0xff, 0xff, 0xff),
            inactive_caption_text: Rgb(0, 0, 0),
            window: Rgb(0xff, 0xff, 0xff),
            menu: Rgb(0xff, 0xff, 0xff),
            menu_text: Rgb(0, 0, 0),
            menu_disabled_text: Rgb(0x80, 0x80, 0x80),
            menu_highlight: Rgb(0, 0, 0x80),
            menu_highlight_text: Rgb(0xff, 0xff, 0xff),
            icon_text: Rgb(0, 0, 0),
            font_size: 12.0,
            font: poise_scene::TextFont {
                family: poise_scene::FontFamily::SansSerif,
                weight: Some(700),
                render: poise_scene::TextRender::Pixel,
            },
        }
    }
}

/// Sizes at scale 1, in logical pixels. [`crate::Win31Look::metrics`] rounds them to whole
/// physical pixels for each scale.
pub(crate) mod size {
    /// The resize border: a line, two pixels of face, a line.
    pub const BORDER: f32 = 4.0;
    /// Title bar and its buttons, without the line below it.
    pub const CAPTION: f32 = 18.0;
    /// Height of a tab or stack title.
    pub const SLOT: f32 = 19.0;
    /// A minimised window: its icon and its label.
    pub const ICON_W: f32 = 72.0;
    pub const ICON_H: f32 = 52.0;
    pub const ICON: f32 = 32.0;
    pub const MENU_ENTRY: f32 = 18.0;
    pub const MENU_SEPARATOR: f32 = 8.0;
    pub const MENU_MIN_W: f32 = 140.0;
}
