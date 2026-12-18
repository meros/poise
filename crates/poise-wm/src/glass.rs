use serde::{Deserialize, Serialize};

/// Height profile of a liquid-glass bevel (matches swaypplet `glass.rs` / `glass.nix`).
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
            "convex_squircle" => Some(Self::ConvexSquircle),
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

/// Complete per-namespace liquid-glass material and layer-effect configuration
/// compatible with swaypplet's `layer_effects "<namespace>" "<directives>"` protocol.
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
    pub photochromic: f32,
    pub specular: f32,
    pub frost: f32,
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
    /// Chroma fill-key colour painted by glass cards (`#32302f` in swaypplet).
    pub fill_key: String,
    /// Expected fill-key alpha painted by glass cards (`0.50` in swaypplet).
    pub fill_key_alpha: f32,
    /// Tolerance for fill-key matching (`~1/255`).
    pub fill_key_tolerance: f32,
}

impl Default for LayerEffects {
    fn default() -> Self {
        Self {
            blur: false,
            blur_ignore_transparent: true,
            corner_radius: 0.0,
            liquid_glass: false,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.45,
            dispersion: 0.012,
            samples: 16.0,
            reflection: 0.25,
            lensing: 1.0,
            frost_radius: 14.0,
            absorb: 0.15,
            photochromic: 0.0,
            specular: 0.35,
            frost: 0.35,
            shine: 0.4,
            reflect_blur: 0.2,
            contact_angle: 85.0,
            tail: 0.25,
            tail_length: 0.15,
            bezel: 18.0,
            thickness: 14.0,
            mask_threshold: 0.25,
            fill_color: "none".to_string(),
            fill_alpha: -1.0,
            fill_key: "#32302f".to_string(),
            fill_key_alpha: 0.5,
            fill_key_tolerance: 0.004,
        }
    }
}

impl LayerEffects {
    /// Merge a semicolon-separated `layer_effects` directive list onto `self`,
    /// preserving any fields not mentioned (exact SwayFX/swaypplet `layer_criteria_add` semantics).
    pub fn apply_directives(&mut self, directives: &str) -> Result<(), String> {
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
                        return Err(format!("invalid liquid_glass_fill_color `{s}`"));
                    }
                }
                "liquid_glass_fill_key" => {
                    let s = val.ok_or_else(|| "missing liquid_glass_fill_key value".to_string())?;
                    if s == "none" || is_valid_hex_rgb(s) {
                        next.fill_key = s.to_string();
                    } else {
                        return Err(format!("invalid liquid_glass_fill_key `{s}`"));
                    }
                }
                "liquid_glass_fill_key_alpha" => next.fill_key_alpha = parse_f32(key, val)?,
                "liquid_glass_fill_key_tolerance" => {
                    next.fill_key_tolerance = parse_f32(key, val)?.max(0.0);
                }
                // Accept shadow / blur_xray directives cleanly without breaking the block.
                "shadows" | "blur_xray" => {
                    let _ = parse_toggle(val)?;
                }
                other => {
                    return Err(format!("unknown layer_effects directive `{other}`"));
                }
            }
        }
        *self = next;
        Ok(())
    }

    /// Effective blur/frost radius in logical pixels when this layer effect is active.
    #[must_use]
    pub fn effective_blur_radius(&self) -> f32 {
        if self.liquid_glass {
            self.frost_radius.max(self.bezel * 0.5)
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
    let hex = s.strip_prefix('#').unwrap_or(s);
    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_swaypplet_liquid_glass_directives_preserving_existing_flags() {
        let mut fx = LayerEffects::default();
        fx.apply_directives(
            "liquid_glass enable; corner_radius 18; blur_ignore_transparent enable",
        )
        .expect("initial enable");
        assert!(fx.liquid_glass);
        assert_eq!(fx.corner_radius, 18.0);

        // Partial live-grading push from swaypplet must keep liquid_glass=true and corner_radius=18.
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
}
