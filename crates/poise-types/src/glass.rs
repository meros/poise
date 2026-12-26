//! Blur and glass of a layer surface: the settings of `layer_effects`, and reading them.

use serde::{Deserialize, Serialize};

/// Height profile of a liquid-glass bevel (matches Posture `glass.rs` / `glass.nix`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlassSurfaceKind {
    #[default]
    ConvexSquircle,
    Droplet,
}

impl GlassSurfaceKind {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "convex_squircle" | "squircle" => Some(Self::ConvexSquircle),
            "droplet" => Some(Self::Droplet),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConvexSquircle => "convex_squircle",
            Self::Droplet => "droplet",
        }
    }
}

/// Colour a client paints only to mark where its card is, and which the compositor takes back out
/// of the client's buffer so the glass can be clearer than that paint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FillKey {
    /// Straight sRGB, as the config writes it.
    pub color: [f32; 3],
    pub alpha: f32,
    /// Chebyshev distance in premultiplied `0..1` that still counts as the key.
    pub tolerance: f32,
    /// Alpha below the key's over which an off-key pixel fades out instead of switching.
    pub ramp: f32,
}

/// Complete per-namespace liquid-glass material and layer-effect configuration
/// compatible with Posture's `layer_effects "<namespace>" "<directives>"` protocol.
///
/// Parameters and defaults mean what they mean in the SceneFX `liquid_glass` patch (`struct
/// liquid_glass_data`), so one config looks the same under SwayFX and Poise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerEffects {
    pub blur: bool,
    pub blur_ignore_transparent: bool,
    pub corner_radius: f32,
    pub liquid_glass: bool,
    pub surface: GlassSurfaceKind,
    pub refraction: f32,
    pub dispersion: f32,
    pub samples: f32,
    pub reflection: f32,
    pub lensing: f32,
    pub frost_radius: f32,
    pub absorb: f32,
    /// Tone curve on what shines through: above 0 it folds brights down towards `p / (1 + p)`,
    /// below 0 it lifts darks. 0 is off, and a *small* value is a strong effect.
    pub photochromic: f32,
    /// Strength of the highlight; 0 draws none, whatever `shine` is.
    pub specular: f32,
    pub frost: f32,
    /// Blinn-Phong exponent of the highlight (higher is smaller and sharper), not a strength.
    pub shine: f32,
    pub reflect_blur: f32,
    pub contact_angle: f32,
    pub tail: f32,
    pub tail_length: f32,
    pub bezel: f32,
    pub thickness: f32,
    pub mask_threshold: f32,
    /// `#rrggbb` hex override or `"none"` to inherit the surface's own fill key.
    pub fill_color: String,
    /// Authoritative fill alpha (`< 0.0` means inherit the surface's own alpha).
    pub fill_alpha: f32,
    /// Colour a glass card paints only as a marker (`#32302f` in Posture), or `"none"`.
    pub fill_key: String,
    /// Expected fill-key alpha painted by glass cards (`0.50` in Posture).
    pub fill_key_alpha: f32,
    /// Tolerance for fill-key matching (`~1/255`); 0 turns the key off.
    pub fill_key_tolerance: f32,
    pub fill_key_ramp: f32,
}

impl Default for LayerEffects {
    fn default() -> Self {
        Self {
            blur: false,
            blur_ignore_transparent: true,
            corner_radius: 0.0,
            liquid_glass: false,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.5,
            dispersion: 0.004,
            samples: 4.0,
            reflection: 1.0,
            lensing: 0.25,
            frost_radius: 9.0,
            absorb: 0.35,
            photochromic: 0.0,
            specular: 0.30,
            frost: 0.12,
            shine: 550.0,
            reflect_blur: 0.08,
            contact_angle: 89.5,
            tail: 0.5,
            tail_length: 0.1,
            bezel: 10.0,
            thickness: 30.0,
            mask_threshold: 0.60,
            fill_color: "none".to_string(),
            fill_alpha: -1.0,
            fill_key: "none".to_string(),
            fill_key_alpha: 1.0,
            fill_key_tolerance: 0.0,
            fill_key_ramp: 0.0,
        }
    }
}

/// Why a `layer_effects` list is not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerEffectsError {
    /// No effect has this name.
    Unknown(String),
    /// The effect is known and does not take the value.
    Value(String),
}

impl std::fmt::Display for LayerEffectsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "unknown layer_effects directive `{name}`"),
            Self::Value(why) => f.write_str(why),
        }
    }
}

impl From<String> for LayerEffectsError {
    fn from(why: String) -> Self {
        Self::Value(why)
    }
}

impl LayerEffects {
    /// Merge a semicolon-separated `layer_effects` directive list onto `self`,
    /// preserving any fields not mentioned (exact SwayFX/Posture `layer_criteria_add` semantics).
    pub fn apply_directives(&mut self, directives: &str) -> Result<(), LayerEffectsError> {
        let mut next = self.clone();
        for item in directives.split(';') {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(key) = parts.next() else {
                continue;
            };
            let val = parts.next();

            match key {
                "blur" => next.blur = parse_toggle(val)?,
                "blur_ignore_transparent" => next.blur_ignore_transparent = parse_toggle(val)?,
                "corner_radius" => next.corner_radius = parse_f32(key, val)?.max(0.0),
                "liquid_glass" => next.liquid_glass = parse_toggle(val)?,
                "liquid_glass_surface" => {
                    let s = val.ok_or_else(|| "missing liquid_glass_surface value".to_string())?;
                    next.surface = GlassSurfaceKind::parse(s)
                        .ok_or_else(|| format!("unknown liquid_glass_surface `{s}`"))?;
                }
                "liquid_glass_refraction" => next.refraction = parse_f32(key, val)?,
                "liquid_glass_dispersion" => next.dispersion = parse_f32(key, val)?,
                "liquid_glass_samples" => next.samples = parse_f32(key, val)?,
                "liquid_glass_reflection" => next.reflection = parse_f32(key, val)?,
                "liquid_glass_lensing" => next.lensing = parse_f32(key, val)?,
                "liquid_glass_frost_radius" => next.frost_radius = parse_f32(key, val)?.max(0.0),
                "liquid_glass_absorb" => next.absorb = parse_f32(key, val)?,
                "liquid_glass_photochromic" => next.photochromic = parse_f32(key, val)?,
                "liquid_glass_specular" => next.specular = parse_f32(key, val)?,
                "liquid_glass_frost" => next.frost = parse_f32(key, val)?.max(0.0),
                "liquid_glass_shine" => next.shine = parse_f32(key, val)?,
                "liquid_glass_reflect_blur" => next.reflect_blur = parse_f32(key, val)?,
                "liquid_glass_contact_angle" => next.contact_angle = parse_f32(key, val)?,
                "liquid_glass_tail" => next.tail = parse_f32(key, val)?,
                "liquid_glass_tail_length" => next.tail_length = parse_f32(key, val)?,
                "liquid_glass_bezel" => next.bezel = parse_f32(key, val)?.max(0.0),
                "liquid_glass_thickness" => next.thickness = parse_f32(key, val)?.max(0.0),
                "liquid_glass_mask_threshold" => next.mask_threshold = parse_f32(key, val)?,
                "liquid_glass_fill_alpha" => next.fill_alpha = parse_f32(key, val)?,
                "liquid_glass_fill_color" => {
                    let s =
                        val.ok_or_else(|| "missing liquid_glass_fill_color value".to_string())?;
                    if s == "none" || is_valid_hex_rgb(s) {
                        next.fill_color = s.to_string();
                    } else {
                        return Err(format!("invalid liquid_glass_fill_color `{s}`").into());
                    }
                }
                "liquid_glass_fill_key" => {
                    let s = val.ok_or_else(|| "missing liquid_glass_fill_key value".to_string())?;
                    if s == "none" {
                        let off = Self::default();
                        next.fill_key = off.fill_key;
                        next.fill_key_alpha = off.fill_key_alpha;
                        next.fill_key_tolerance = off.fill_key_tolerance;
                        next.fill_key_ramp = off.fill_key_ramp;
                    } else if is_valid_hex_rgb(s) {
                        next.fill_key = s.to_string();
                        // Naming a colour turns the key on, as in SwayFX; an explicit tolerance
                        // wins in either order.
                        if next.fill_key_tolerance <= 0.0 {
                            next.fill_key_tolerance = 2.0 / 255.0;
                        }
                    } else {
                        return Err(format!("invalid liquid_glass_fill_key `{s}`").into());
                    }
                }
                "liquid_glass_fill_key_alpha" => next.fill_key_alpha = parse_f32(key, val)?,
                "liquid_glass_fill_key_tolerance" => {
                    next.fill_key_tolerance = parse_f32(key, val)?.max(0.0);
                }
                "liquid_glass_fill_key_ramp" => {
                    next.fill_key_ramp = parse_f32(key, val)?.max(0.0);
                }
                // SwayFX's debug views, which Poise does not have.
                "liquid_glass_debug" => {
                    let _ = parse_f32(key, val)?;
                }
                // Accept shadow / blur_xray directives cleanly without breaking the block.
                "shadows" | "blur_xray" => {
                    let _ = parse_toggle(val)?;
                }
                other => {
                    return Err(LayerEffectsError::Unknown(other.to_string()));
                }
            }
        }
        *self = next;
        Ok(())
    }

    /// The key to take out of the client's buffer, when glass is there to show instead.
    #[must_use]
    pub fn active_fill_key(&self) -> Option<FillKey> {
        if !self.liquid_glass || self.fill_key_tolerance <= 0.0 {
            return None;
        }
        Some(FillKey {
            color: parse_hex_rgb(&self.fill_key)?.map(|c| f32::from(c) / 255.0),
            alpha: self.fill_key_alpha,
            tolerance: self.fill_key_tolerance,
            ramp: self.fill_key_ramp,
        })
    }

    /// Furthest the material reads from the pixel it shades, in logical pixels: refraction stays
    /// under the slab's height and the rim's reflection under 1.5 bevels, plus the blur's own
    /// footprint, with half as much again to spare.
    #[must_use]
    pub fn backdrop_reach(&self) -> f32 {
        if self.liquid_glass {
            1.5 * (self.thickness + 1.5 * self.bezel + 2.0 * self.frost_radius)
        } else {
            3.0 * self.effective_blur_radius()
        }
    }

    /// How far beyond its shape the material reads, in logical pixels: what lies further away does
    /// not show in it. A change inside the shape can show further away, see
    /// [`Self::backdrop_reach`]. The shader keeps refracted light inside the shape (`slab_exit`; at the rim it
    /// starts up to 7 physical pixels outside), so only the rim's reflection counts, and the blur's
    /// own footprint.
    #[must_use]
    pub fn backdrop_margin(&self) -> f32 {
        if self.liquid_glass {
            // At least the 7 pixels, and a small blur still reads some pixels around.
            1.5 * self.bezel.max(5.0) + (3.0 * self.frost_radius).max(12.0)
        } else {
            self.backdrop_reach()
        }
    }

    /// Effective blur/frost radius in logical pixels when this layer effect is active.
    #[must_use]
    pub fn effective_blur_radius(&self) -> f32 {
        if self.liquid_glass {
            self.frost_radius
        } else if self.blur {
            self.frost_radius.max(8.0)
        } else {
            0.0
        }
    }

    #[must_use]
    pub fn has_backdrop_effect(&self) -> bool {
        self.liquid_glass || self.blur
    }
}

fn parse_toggle(val: Option<&str>) -> Result<bool, String> {
    match val {
        Some("enable" | "on" | "true" | "1") | None => Ok(true),
        Some("disable" | "off" | "false" | "0") => Ok(false),
        Some(other) => Err(format!("expected enable|disable, got `{other}`")),
    }
}

fn parse_f32(key: &str, val: Option<&str>) -> Result<f32, String> {
    let raw = val.ok_or_else(|| format!("missing numeric value for `{key}`"))?;
    raw.parse::<f32>()
        .map_err(|_| format!("invalid float `{raw}` for `{key}`"))
}

fn is_valid_hex_rgb(s: &str) -> bool {
    parse_hex_rgb(s).is_some()
}

/// `#rrggbb` or `rrggbb`.
#[must_use]
pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// `#rrggbb` or `#rrggbbaa`; opaque without the last two.
#[must_use]
pub fn parse_hex_rgba(s: &str) -> Option<poise_math::Srgba> {
    let hex = s.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [r, g, b] = parse_hex_rgb(&hex[..6])?;
    let a = if hex.len() == 8 {
        u8::from_str_radix(&hex[6..], 16).ok()?
    } else {
        255
    };
    Some(poise_math::Srgba::from_u8(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_posture_liquid_glass_directives_preserving_existing_flags() {
        let mut fx = LayerEffects::default();
        fx.apply_directives(
            "liquid_glass enable; corner_radius 18; blur_ignore_transparent enable",
        )
        .expect("initial enable");
        assert!(fx.liquid_glass);
        assert_eq!(fx.corner_radius, 18.0);

        // Partial live-grading push from Posture must keep liquid_glass=true and corner_radius=18.
        fx.apply_directives(
            "liquid_glass_refraction 1.52; liquid_glass_frost 0.42; liquid_glass_surface droplet; liquid_glass_fill_color #32302f; liquid_glass_fill_alpha 0.50",
        )
        .expect("partial update");
        assert!(fx.liquid_glass);
        assert_eq!(fx.corner_radius, 18.0);
        assert_eq!(fx.surface, GlassSurfaceKind::Droplet);
        assert!((fx.refraction - 1.52).abs() < 1e-5);
        assert_eq!(fx.fill_color, "#32302f");
        assert!((fx.fill_alpha - 0.50).abs() < 1e-5);

        // Invalid surface rejects atomically without corrupting existing material.
        assert!(
            fx.apply_directives("liquid_glass_surface nonexistent")
                .is_err()
        );
        assert_eq!(fx.surface, GlassSurfaceKind::Droplet);
    }

    #[test]
    fn fill_key_follows_swayfx_rules() {
        let mut fx = LayerEffects::default();
        assert_eq!(fx.active_fill_key(), None);

        // A colour alone turns the key on with a small tolerance.
        fx.apply_directives("liquid_glass enable; liquid_glass_fill_key #ff0000")
            .unwrap();
        let key = fx.active_fill_key().expect("key is on");
        assert_eq!(key.color, [1.0, 0.0, 0.0]);
        assert!((key.tolerance - 2.0 / 255.0).abs() < 1e-6);

        fx.apply_directives(
            "liquid_glass_fill_key_tolerance 0.01; liquid_glass_fill_key_ramp 0.2; \
             liquid_glass_debug 0",
        )
        .unwrap();
        let key = fx.active_fill_key().unwrap();
        assert_eq!((key.tolerance, key.ramp), (0.01, 0.2));

        // Only with glass: under a plain blur it would leave a hole.
        fx.apply_directives("liquid_glass disable; blur enable")
            .unwrap();
        assert_eq!(fx.active_fill_key(), None);
        fx.apply_directives("liquid_glass enable; liquid_glass_fill_key none")
            .unwrap();
        assert_eq!(fx.active_fill_key(), None);
    }
}
