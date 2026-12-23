//! Pure DRM connector scanning helpers: mode selection, HiDPI fractional scale
//! calculation (quantized to `wp-fractional-scale-v1` 1/120 steps), and multi-output layout.

use poise_shell::config::OutputConfig;
use smithay::reexports::drm::control::{Mode, ModeTypeFlags, connector};

/// Hardware-independent descriptor of a DRM display mode for deterministic selection & testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeCandidate {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub preferred: bool,
}

impl ModeCandidate {
    #[must_use]
    pub fn from_drm_mode(mode: &Mode) -> Self {
        let (w, h) = mode.size();
        Self {
            width: u32::from(w),
            height: u32::from(h),
            refresh_mhz: mode_refresh_mhz(mode),
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
        }
    }
}

/// How long the vertical blank of `mode` lasts: from the moment a flip is latched (the event)
/// to the start of scanout (the kernel's flip timestamp). eDP-1 here runs 60 Hz as its 120 Hz
/// timing with the blank stretched to 8.85 ms.
#[must_use]
pub fn mode_vblank(mode: &Mode) -> std::time::Duration {
    let clock_khz = u64::from(mode.clock());
    let htotal = u64::from(mode.hsync().2);
    let (_, vdisplay) = mode.size();
    let vtotal = u64::from(mode.vsync().2);
    let lines = vtotal.saturating_sub(u64::from(vdisplay));
    if clock_khz == 0 {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_nanos(lines * htotal * 1_000_000 / clock_khz)
}

/// Compute accurate refresh rate in millihertz from a DRM mode timing struct.
#[must_use]
pub fn mode_refresh_mhz(mode: &Mode) -> u32 {
    let clock_hz = u64::from(mode.clock()) * 1_000;
    let htotal = u64::from(mode.hsync().2);
    let vtotal = u64::from(mode.vsync().2);
    if clock_hz > 0 && htotal > 0 && vtotal > 0 {
        let mhz = (clock_hz * 1_000) / (htotal * vtotal);
        if (1_000..=1_000_000).contains(&mhz) {
            return mhz as u32;
        }
    }
    mode.vrefresh().max(1) * 1_000
}

/// Format a DRM connector interface & index into standard Wayland/Sway naming (e.g. `"eDP-1"`, `"DP-2"`).
#[must_use]
pub fn connector_name(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

/// Select the best mode index from `modes` honoring an optional user `OutputConfig`.
///
/// Priority order:
/// 1. Configured `(width, height, refresh_mhz)` matching within ±1.5 Hz tolerance.
/// 2. Configured `(width, height)` with the highest available refresh rate.
/// 3. Connector's `PREFERRED` mode.
/// 4. Highest pixel count, breaking ties by highest refresh rate.
#[must_use]
pub fn select_mode_index(modes: &[ModeCandidate], cfg: Option<&OutputConfig>) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }

    if let Some(wanted) = cfg.and_then(|c| c.mode) {
        if let Some(target_mhz) = wanted.refresh_mhz
            && let Some((idx, _)) = modes
                .iter()
                .enumerate()
                .filter(|(_, m)| m.width == wanted.width && m.height == wanted.height)
                .min_by_key(|(_, m)| m.refresh_mhz.abs_diff(target_mhz))
                .filter(|(_, m)| m.refresh_mhz.abs_diff(target_mhz) <= 1_500)
        {
            return Some(idx);
        }

        if let Some((idx, _)) = modes
            .iter()
            .enumerate()
            .filter(|(_, m)| m.width == wanted.width && m.height == wanted.height)
            .max_by_key(|(_, m)| m.refresh_mhz)
        {
            return Some(idx);
        }
    }

    if let Some(idx) = modes.iter().position(|m| m.preferred) {
        return Some(idx);
    }

    modes
        .iter()
        .enumerate()
        .max_by_key(|(_, m)| (u64::from(m.width) * u64::from(m.height), m.refresh_mhz))
        .map(|(idx, _)| idx)
}

/// Quantize a fractional scale factor to `wp-fractional-scale-v1` 1/120 increments.
#[must_use]
pub fn quantize_fractional_scale(scale: f32) -> f32 {
    let clamped = scale.clamp(0.25, 8.0);
    let numerator = (clamped * 120.0).round().max(30.0);
    numerator / 120.0
}

/// Determine an output's fractional scale factor from user config or physical panel DPI.
#[must_use]
pub fn resolve_output_scale(
    physical_size: (u32, u32),
    physical_mm: (u32, u32),
    cfg: Option<&OutputConfig>,
) -> f32 {
    if let Some(explicit) = cfg.and_then(|c| c.scale) {
        return quantize_fractional_scale(explicit);
    }
    if physical_mm.0 == 0 || physical_mm.1 == 0 {
        return 1.0;
    }
    let dpi_x = (physical_size.0 as f32) / (physical_mm.0 as f32 / 25.4);
    let dpi_y = (physical_size.1 as f32) / (physical_mm.1 as f32 / 25.4);
    let dpi = (dpi_x + dpi_y) * 0.5;
    let auto = if dpi >= 240.0 {
        2.0
    } else if dpi >= 185.0 {
        1.5
    } else if dpi >= 145.0 {
        1.25
    } else {
        1.0
    };
    quantize_fractional_scale(auto)
}

/// Compute global logical `(x, y)` coordinates for a list of `(name, phys_w, phys_h, scale)` outputs.
///
/// Outputs with explicit `OutputConfig::position` keep their configured origin; remaining outputs
/// are tiled left-to-right cleanly without overlap.
#[must_use]
pub fn compute_output_positions(
    outputs: &[(String, u32, u32, f32)],
    configs: &[OutputConfig],
) -> Vec<(i32, i32)> {
    let mut positions = Vec::with_capacity(outputs.len());
    let mut cursor_x: i32 = 0;

    for (name, phys_w, _phys_h, scale) in outputs {
        let cfg = configs.iter().find(|c| c.name == *name);
        let logical_w = ((*phys_w as f32) / scale.clamp(0.25, 8.0)).round().max(1.0) as i32;
        if let Some(explicit_pos) = cfg.and_then(|c| c.position) {
            positions.push(explicit_pos);
            cursor_x = cursor_x.max(explicit_pos.0 + logical_w);
        } else {
            positions.push((cursor_x, 0));
            cursor_x += logical_w;
        }
    }

    positions
}

#[cfg(test)]
mod tests {
    use poise_shell::config::OutputModeConfig;

    use super::*;

    #[test]
    fn mode_selection_honors_explicit_config_then_preferred_then_highest() {
        let modes = vec![
            ModeCandidate {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                preferred: false,
            },
            ModeCandidate {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                preferred: false,
            },
            ModeCandidate {
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
                preferred: true,
            },
        ];

        // No config -> prefers PREFERRED flag.
        assert_eq!(select_mode_index(&modes, None), Some(2));

        // Explicit 144 Hz config -> selects index 1.
        let cfg_144 = OutputConfig {
            name: "DP-1".into(),
            mode: Some(OutputModeConfig {
                width: 2560,
                height: 1440,
                refresh_mhz: Some(144_000),
            }),
            ..OutputConfig::default()
        };
        assert_eq!(select_mode_index(&modes, Some(&cfg_144)), Some(1));

        // Resolution-only config -> picks highest refresh at that resolution.
        let cfg_res = OutputConfig {
            name: "DP-1".into(),
            mode: Some(OutputModeConfig {
                width: 2560,
                height: 1440,
                refresh_mhz: None,
            }),
            ..OutputConfig::default()
        };
        assert_eq!(select_mode_index(&modes, Some(&cfg_res)), Some(1));
    }

    #[test]
    fn fractional_scale_quantizes_and_auto_detects_hidpi_panels() {
        assert!((quantize_fractional_scale(1.25) - 1.25).abs() < 1e-6);
        assert!((quantize_fractional_scale(1.5) - 1.5).abs() < 1e-6);

        // 14-inch 2880x1800 laptop (~302x189mm, ~242 DPI) -> 2.0x
        assert_eq!(resolve_output_scale((2880, 1800), (302, 189), None), 2.0);
        // 14-inch 2560x1600 laptop (~302x189mm, ~215 DPI) -> 1.5x
        assert_eq!(resolve_output_scale((2560, 1600), (302, 189), None), 1.5);
        // 27-inch 1440p monitor (~597x336mm, ~109 DPI) -> 1.0x
        assert_eq!(resolve_output_scale((2560, 1440), (597, 336), None), 1.0);

        // Explicit override wins over DPI heuristic.
        let cfg = OutputConfig {
            name: "eDP-1".into(),
            scale: Some(1.25),
            ..OutputConfig::default()
        };
        assert_eq!(
            resolve_output_scale((2880, 1800), (302, 189), Some(&cfg)),
            1.25
        );
    }

    #[test]
    fn multi_output_layout_places_scaled_monitors_horizontally() {
        let outputs = vec![
            ("eDP-1".to_string(), 2880, 1800, 1.5), // 1920x1200 logical
            ("DP-1".to_string(), 3840, 2160, 2.0),  // 1920x1080 logical
        ];
        let positions = compute_output_positions(&outputs, &[]);
        assert_eq!(positions, vec![(0, 0), (1920, 0)]);
    }
}
