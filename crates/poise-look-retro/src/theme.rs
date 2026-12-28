//! Colours, fonts and sizes of the look: greys, a dark blue, and amber for what wants attention.

use poise_math::{LinearRgba, Srgba};
use poise_scene::{FontFamily, TextFont};

/// An sRGB colour, 8 bits a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    #[must_use]
    pub fn linear(self) -> LinearRgba {
        Srgba::from_u8(self.0, self.1, self.2, 255).to_linear()
    }
}

/// Where a title stands in its bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    Left,
    #[default]
    Centre,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Without a wallpaper.
    pub desktop: Rgb,
    /// Lines around frames, buttons and menus.
    pub line: Rgb,
    /// Frames, buttons, and titles without the focus.
    pub face: Rgb,
    pub highlight: Rgb,
    pub shadow: Rgb,
    /// Text on `face` and in a menu.
    pub ink: Rgb,
    /// What has the focus, and the text on it.
    pub active: Rgb,
    pub active_text: Rgb,
    /// What wants attention. Its text is `ink`.
    pub urgent: Rgb,
    /// Menus and fields to type in.
    pub paper: Rgb,
    /// How much a window without the focus is darkened, 0 to 1, unless its own style says so.
    pub dim_inactive: f32,
    pub title_align: Align,
    /// The width of a frame in logical pixels.
    pub border: f32,
    /// Logical pixels. One weight for every title, so that none moves when the focus does.
    pub font_size: f32,
    pub font: TextFont,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            desktop: Rgb(0x2f, 0x4f, 0x4f),
            line: Rgb(0, 0, 0),
            face: Rgb(0xc4, 0xc2, 0xbc),
            highlight: Rgb(0xff, 0xff, 0xff),
            shadow: Rgb(0x82, 0x80, 0x7a),
            ink: Rgb(0, 0, 0),
            active: Rgb(0x1c, 0x30, 0x7e),
            active_text: Rgb(0xff, 0xff, 0xff),
            urgent: Rgb(0xff, 0xb0, 0x00),
            paper: Rgb(0xff, 0xff, 0xff),
            dim_inactive: 0.0,
            title_align: Align::Centre,
            border: 5.0,
            font_size: 13.0,
            font: TextFont {
                family: FontFamily::SansSerif,
                weight: Some(700),
                ..TextFont::default()
            },
        }
    }
}

/// The sizes of the look in whole pixels of a screen. Layout and drawing both take them from
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sizes {
    /// One line.
    pub line: i32,
    /// The frame: a line, light, face, dark, a line, or less when it is thinner.
    pub border: i32,
    /// A title bar, without the line below it. Its boxes are as wide as it is high.
    pub caption: i32,
    /// A tab or the title of a window in a stack.
    pub slot: i32,
    /// A row of a menu, a label and a tag.
    pub row: i32,
    pub separator: i32,
    /// A minimised window, with its label, and the picture in it.
    pub icon: (i32, i32),
    pub picture: i32,
}

impl Sizes {
    /// At `scale` pixels to a logical one.
    pub fn new(theme: &Theme, scale: f32) -> Self {
        let font_size = theme.font_size;
        let scale = scale.max(0.01);
        let px = |n: f32| (n * scale).round() as i32;
        let line = px(1.0).max(1);
        // Room for the line of text, and a little around it.
        let caption = px(20.0_f32.max((font_size * 1.25).ceil() + 3.0));
        Self {
            line,
            // A line stays one when the scale is below 1.
            border: px(theme.border.max(0.0)).max(theme.border.min(5.0) as i32 * line),
            caption,
            slot: caption + line,
            row: caption,
            separator: px(8.0),
            icon: (px(80.0), px(36.0) + caption),
            picture: px(32.0),
        }
    }
}
