//! From the config and what was asked since to a mode, a scale and a place for each screen.

use std::collections::BTreeMap;

use poise_shell::EngineConfig;
use poise_shell::config::OutputConfig;
use poise_types::{AdaptiveSync, OutputModeInfo, OutputTransform};
use tracing::warn;

use super::head::{HeadInfo, mode_name};

/// Owned form of [`ResolvedHead`] carried between resolve and apply.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadPlan {
    pub name: String,
    pub enabled: bool,
    pub mode: OutputModeInfo,
    pub position: (i32, i32),
    pub scale: f64,
    pub transform: OutputTransform,
    pub adaptive_sync: AdaptiveSync,
    /// `hdr on|off`; `None`: on where the screen supports it.
    pub hdr: Option<bool>,
    /// `sdr_brightness <nits>`; `None` follows the backlight.
    pub sdr_brightness: Option<f32>,
    /// `overlays on|off`; `None`: on where the driver is not known for trouble.
    pub overlays: Option<bool>,
    /// It should be on, and the card lights no more screens.
    pub left_out: bool,
}

pub(super) const NO_SCREEN_LEFT: &str = "the card cannot light one more screen";

impl HeadPlan {
    /// True when applying this plan would change nothing for `head`.
    #[must_use]
    pub fn is_noop_for(&self, head: &HeadInfo) -> bool {
        if !self.enabled {
            return !head.enabled;
        }
        head.enabled
            && head.current_mode == Some(self.mode)
            && head.position == self.position
            && (head.scale - self.scale).abs() < 1e-6
            && head.transform == self.transform
            && head.adaptive_sync == self.adaptive_sync
    }

    /// What applying this plan changes on `head` while it is lit, for the log. `None` when that
    /// is nothing, and when the head goes on or off, which has its own line.
    #[must_use]
    pub fn change_for(&self, head: &HeadInfo) -> Option<String> {
        if !self.enabled || !head.enabled || self.is_noop_for(head) {
            return None;
        }
        let line = |mode: Option<OutputModeInfo>, (x, y), scale: f64, transform, vrr| {
            let mode = mode.map_or_else(|| "no mode".to_string(), |m| mode_name(&m));
            let transform = OutputTransform::sway_name(transform);
            format!("{mode} pos {x},{y} scale {scale:.3} transform {transform} vrr {vrr}")
        };
        Some(format!(
            "{}: {} -> {}",
            self.name,
            line(
                head.current_mode,
                head.position,
                head.scale,
                head.transform,
                head.adaptive_sync.name()
            ),
            line(
                Some(self.mode),
                self.position,
                self.scale,
                self.transform,
                self.adaptive_sync.name()
            ),
        ))
    }
}

/// Effective config for `head`: Sway config entries, then runtime overrides (`*`, then its own).
#[must_use]
pub fn effective_config(
    config: &EngineConfig,
    overrides: &BTreeMap<String, OutputConfig>,
    head: &HeadInfo,
) -> Option<OutputConfig> {
    let base = config.output_config_for(&head.name, &head.identifier());
    let mut merged = [overrides.get("*"), overrides.get(&head.name)]
        .into_iter()
        .flatten()
        .fold(base, |under, o| {
            Some(under.map_or_else(|| o.clone(), |u| o.merged_over(&u)))
        })?;
    merged.name.clone_from(&head.name);
    Some(merged)
}

fn find_mode(head: &HeadInfo, w: u32, h: u32, refresh: Option<u32>) -> Option<OutputModeInfo> {
    let same_size = head.modes.iter().filter(|m| m.width == w && m.height == h);
    match refresh {
        Some(r) => same_size
            .min_by_key(|m| m.refresh_mhz.abs_diff(r))
            .filter(|m| m.refresh_mhz.abs_diff(r) <= 1_500)
            .copied(),
        None => same_size.max_by_key(|m| m.refresh_mhz).copied(),
    }
}

/// Resolve the target state of every head (pure).
///
/// `strict` turns per-head problems into an error for the whole request; otherwise the head
/// keeps its current state and a warning is logged.
///
/// `most`: the card lights no more screens than this. Those that are lit go first, then the order of
/// the heads. The rest are [`HeadPlan::left_out`].
pub fn resolve_plan(
    config: &EngineConfig,
    candidate: &BTreeMap<String, OutputConfig>,
    heads: &BTreeMap<String, HeadInfo>,
    strict: bool,
    most: Option<usize>,
) -> Result<Vec<HeadPlan>, String> {
    let mut ordered: Vec<&HeadInfo> = heads.values().collect();
    ordered.sort_by_key(|h| h.order);

    let mut plans: Vec<(HeadPlan, bool)> = Vec::with_capacity(ordered.len());
    for head in &ordered {
        let cfg = effective_config(config, candidate, head);
        let vrr_asked = strict
            && candidate
                .get(&head.name)
                .is_some_and(|c| c.adaptive_sync == Some(AdaptiveSync::Always));
        match resolve_head(head, cfg.as_ref(), vrr_asked) {
            Ok(p) => plans.push(p),
            Err(err) if strict => return Err(format!("{}: {err}", head.name)),
            Err(err) => {
                // A mode of another monitor costs only the mode, not the place and the scale.
                let without_mode = cfg.map(|c| OutputConfig { mode: None, ..c });
                let plan = match resolve_head(head, without_mode.as_ref(), false) {
                    Ok(plan) => {
                        warn!(output = %head.name, "ignoring the configured mode: {err}");
                        plan
                    }
                    Err(_) => {
                        warn!(output = %head.name, "ignoring output config: {err}");
                        resolve_head(head, None, false)
                            .map_err(|e| format!("{}: {e}", head.name))?
                    }
                };
                plans.push(plan);
            }
        }
    }

    if !plans.is_empty() && !plans.iter().any(|(p, _)| p.enabled) {
        if strict {
            return Err("refusing to disable every output".to_string());
        }
        // Lenient: keep the first head that can light up (e.g. the laptop panel after the
        // external monitor was unplugged while the lid binding had disabled it).
        if let Some((first, _)) = plans.first_mut() {
            warn!(output = %first.name, "all outputs disabled; keeping this one enabled");
            first.enabled = true;
        }
    }

    let lit = |p: &HeadPlan| heads.get(&p.name).is_some_and(|h| h.enabled);
    let mut wanted: Vec<_> = plans.iter_mut().map(|p| &mut p.0).collect();
    wanted.retain(|p| p.enabled);
    wanted.sort_by_key(|p| !lit(p));
    for plan in wanted.into_iter().skip(most.unwrap_or(usize::MAX)) {
        plan.enabled = false;
        plan.left_out = true;
    }

    // Layout: explicit positions stay; the rest go to the right of everything placed so far.
    let mut right_edge = 0;
    for (plan, explicit) in &plans {
        if plan.enabled && *explicit {
            let (lw, _) = HeadInfo::logical_size(plan.mode, plan.transform, plan.scale);
            right_edge = right_edge.max(plan.position.0 + lw);
        }
    }
    for (plan, explicit) in &mut plans {
        if plan.enabled && !*explicit {
            let (lw, _) = HeadInfo::logical_size(plan.mode, plan.transform, plan.scale);
            plan.position = (right_edge, 0);
            right_edge += lw;
        }
    }
    Ok(plans.into_iter().map(|(p, _)| p).collect())
}

/// Returns the plan and whether its position was explicitly configured. `vrr_asked`: this request
/// itself turns adaptive sync on, so it fails on a head without it. From the config file or the
/// default it only means "where supported", and the rest of the head's settings still apply.
fn resolve_head(
    head: &HeadInfo,
    cfg: Option<&OutputConfig>,
    vrr_asked: bool,
) -> Result<(HeadPlan, bool), String> {
    let enabled = cfg.is_none_or(OutputConfig::is_enabled);
    let current_or_preferred = head
        .current_mode
        .filter(|_| head.enabled && !head.choose_mode)
        .or_else(|| head.preferred_mode())
        .ok_or_else(|| "output reports no modes".to_string())?;

    let mode = match cfg.and_then(|c| c.mode) {
        Some(want) => {
            if let Some(found) = find_mode(head, want.width, want.height, want.refresh_mhz) {
                found
            } else if head.caps.custom_modes {
                OutputModeInfo {
                    width: want.width,
                    height: want.height,
                    refresh_mhz: want.refresh_mhz.unwrap_or(60_000),
                    preferred: false,
                }
            } else {
                return Err(format!(
                    "mode {}x{}{} not supported",
                    want.width,
                    want.height,
                    want.refresh_mhz
                        .map(|r| format!("@{:.3}Hz", f64::from(r) / 1000.0))
                        .unwrap_or_default()
                ));
            }
        }
        None => current_or_preferred,
    };
    let mode = head.usable_mode(mode);
    if enabled
        && !head.caps.mode_changes
        && head.enabled
        && head.current_mode.is_some_and(|cur| cur != mode)
    {
        return Err("this backend cannot change the mode".to_string());
    }

    let scale = cfg
        .and_then(|c| c.scale)
        .map(f64::from)
        .or_else(|| head.enabled.then_some(head.scale))
        .unwrap_or(head.auto_scale);
    if !(0.25..=8.0).contains(&scale) || !scale.is_finite() {
        return Err(format!("scale {scale} out of range"));
    }
    // Quantize to wp-fractional-scale-v1 1/120 steps.
    let scale = (scale * 120.0).round() / 120.0;

    let transform = cfg.and_then(|c| c.transform).unwrap_or(if head.enabled {
        head.transform
    } else {
        OutputTransform::Normal
    });
    if enabled && !head.caps.supports_transform(transform) {
        return Err(format!("transform {} not supported", transform.sway_name()));
    }

    let adaptive_sync = if head.caps.adaptive_sync {
        cfg.and_then(|c| c.adaptive_sync).unwrap_or_default()
    } else if enabled && vrr_asked {
        return Err("adaptive sync not supported".to_string());
    } else {
        AdaptiveSync::Off
    };

    let explicit = cfg.and_then(|c| c.position);
    Ok((
        HeadPlan {
            name: head.name.clone(),
            enabled,
            mode,
            position: explicit.unwrap_or(head.position),
            scale,
            transform,
            adaptive_sync,
            hdr: cfg.and_then(|c| c.hdr),
            sdr_brightness: cfg.and_then(|c| c.sdr_brightness),
            overlays: cfg.and_then(|c| c.overlays),
            left_out: false,
        },
        explicit.is_some(),
    ))
}
