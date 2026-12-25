//! Blur and shadows of windows, with the meaning and the defaults of the SwayFX directives
//! `blur*` and `shadow*`.

use poise_math::Srgba;
use serde::{Deserialize, Serialize};

/// Deepest level of the renderer's blur pyramid. More passes than this look the same.
pub const MAX_BLUR_PASSES: u32 = 5;

/// Blur behind translucent windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowBlur {
    pub enabled: bool,
    /// Halvings of the dual-kawase pyramid; each one doubles the width of the blur.
    pub passes: u32,
    /// Tap offset in physical pixels, as in SwayFX: it does not grow with the output scale.
    pub radius: f32,
    /// Amplitude of the grain that hides banding.
    pub noise: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// Floating windows show only the blurred wallpaper too, as tiled windows always do.
    pub xray: bool,
}

impl Default for WindowBlur {
    fn default() -> Self {
        Self {
            enabled: false,
            passes: 3,
            radius: 5.0,
            noise: 0.02,
            brightness: 0.9,
            contrast: 0.9,
            saturation: 1.1,
            xray: false,
        }
    }
}

impl WindowBlur {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.passes > 0 && self.radius > 0.0
    }

    /// How far, in physical pixels, a changed pixel shows through the blur.
    #[must_use]
    pub fn reach(&self) -> f32 {
        (1u32 << (self.passes.min(MAX_BLUR_PASSES) + 1)) as f32 * self.radius
    }
}

/// What lies over windows without focus: SwayFX `default_dim_inactive` and `dim_inactive_colors`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowDim {
    /// How much of the colour covers the window; 0 is nothing.
    pub amount: f32,
    pub unfocused: Srgba,
    /// Over windows that ask for attention.
    pub urgent: Srgba,
}

impl Default for WindowDim {
    fn default() -> Self {
        Self {
            amount: 0.0,
            unfocused: Srgba::new(0.0, 0.0, 0.0, 1.0),
            urgent: Srgba::new(144.0 / 255.0, 0.0, 0.0, 1.0),
        }
    }
}

/// Drop shadow around windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowShadow {
    pub enabled: bool,
    /// How far the shadow reaches beyond the window, in logical pixels.
    pub blur_radius: f32,
    pub offset: [f32; 2],
    /// Shadow of the focused window.
    pub color: Srgba,
    /// Shadow of the others; `None` is `color`.
    pub inactive_color: Option<Srgba>,
}

impl Default for WindowShadow {
    fn default() -> Self {
        Self {
            enabled: false,
            blur_radius: 20.0,
            offset: [0.0, 0.0],
            color: Srgba::new(0.0, 0.0, 0.0, 127.0 / 255.0),
            inactive_color: None,
        }
    }
}

impl WindowShadow {
    #[must_use]
    pub fn color_for(&self, focused: bool) -> Srgba {
        if focused {
            self.color
        } else {
            self.inactive_color.unwrap_or(self.color)
        }
    }
}
