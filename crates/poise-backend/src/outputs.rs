//! Output configuration pipeline shared by every backend.
//!
//! All output changes flow through one path:
//!
//! 1. A *request* carries a candidate set of runtime overrides (Sway `output` IPC commands, lid
//!    switch bindings, `wlr-output-management` apply/test, config reload, hotplug).
//! 2. [`resolve_plan`] merges the Sway config (`output *`, `output <name>`, identifier entries)
//!    with the candidate overrides for every known head and resolves concrete modes, scales and
//!    positions (pure, unit-tested).
//! 3. The backend validates the plan against hardware (DRM) or its virtual subset
//!    (headless/nested) and applies it through [`PoiseState::enable_head`],
//!    [`PoiseState::disable_head`] and [`PoiseState::reconfigure_head`].
//! 4. [`PoiseState::finish_output_job`] commits the overrides, broadcasts the new head state to
//!    `zwlr_output_manager_v1` clients, and answers the protocol client.
//!
//! Sway IPC and `WmState` follow each head at once ([`PoiseState::output_heads_changed`]). The
//! manager clients hear of a change when it is complete, in one `done` with one serial
//! ([`PoiseState::flush_output_heads`]): a client that answers a half-way state is cancelled.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use poise_shell::EngineConfig;
use poise_shell::config::OutputConfig;
use poise_types::{
    AdaptiveSync, DisabledOutput, OutputDirective, OutputId, OutputModeInfo, OutputTransform,
};
use smithay::utils::Transform;
use tracing::{info, warn};
use wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_v1::ZwlrGammaControlV1;
use wayland_protocols_wlr::output_management::v1::server::zwlr_output_configuration_v1::ZwlrOutputConfigurationV1;
use wayland_server::Resource;
use wayland_server::backend::GlobalId;

use crate::drm::hdr::HDR_BY_DEFAULT;
use crate::protocols::output_management::ManagerInstance;
use crate::state::PoiseState;

/// Everything Poise knows about one connected output ("head"), enabled or not.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub physical_mm: (i32, i32),
    pub modes: Vec<OutputModeInfo>,
    /// Current mode when enabled.
    pub current_mode: Option<OutputModeInfo>,
    pub enabled: bool,
    pub position: (i32, i32),
    pub transform: OutputTransform,
    pub scale: f64,
    /// When this head may vary its refresh rate. `Off` where it cannot.
    pub adaptive_sync: AdaptiveSync,
    /// The refresh rate varies now: `adaptive_sync` asks for it and KMS accepted it.
    pub vrr_active: bool,
    /// Scale picked when nothing configures one (DPI heuristic on DRM, 1.0 for virtual heads).
    pub auto_scale: f64,
    pub output_id: Option<OutputId>,
    pub caps: HeadCaps,
    /// Registration order (auto-layout places heads left to right in this order).
    pub order: u64,
    /// Modes that the hardware refused. The best one below them is used instead, until something
    /// changes ([`PoiseState::try_refused_modes_again`]).
    pub refused: Vec<OutputModeInfo>,
    /// Pick the mode as for a new head, instead of keeping the one it has.
    pub choose_mode: bool,
}

/// A connector that stays connected, read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reread {
    Same,
    /// The same monitor with other modes: the link got faster or slower, or a dock was slow.
    NewModes,
    /// Another monitor on the same port.
    OtherMonitor,
}

/// `poise_test_refuse_modes`: pretend that the hardware takes nothing larger than this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestRefusal {
    pub width: u32,
    pub height: u32,
    /// Let the test pass and refuse the frame, as when screens share too little bandwidth.
    pub late: bool,
}

impl TestMonitor {
    #[must_use]
    pub fn has_size(&self, (w, h): (u16, u16)) -> bool {
        let size = (u32::from(w), u32::from(h));
        self.modes.iter().any(|m| (m.width, m.height) == size)
    }
}

impl TestRefusal {
    #[must_use]
    pub fn refuses(&self, mode: &OutputModeInfo) -> bool {
        area(mode) > u64::from(self.width) * u64::from(self.height)
    }
}

/// `poise_test_monitor`: pretend that this monitor is on the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestMonitor {
    pub port: String,
    pub serial: String,
    /// It has just these modes, the preferred one first.
    pub modes: Vec<OutputModeInfo>,
}

/// A mode with fewer frames a second (films) is the last choice.
const SLOW_MODE_MHZ: u32 = 29_000;

fn area(m: &OutputModeInfo) -> u64 {
    u64::from(m.width) * u64::from(m.height)
}

fn pixel_rate(m: &OutputModeInfo) -> u64 {
    area(m) * u64::from(m.refresh_mhz)
}

fn same_mode(a: &OutputModeInfo, b: &OutputModeInfo) -> bool {
    (a.width, a.height, a.refresh_mhz) == (b.width, b.height, b.refresh_mhz)
}

/// `1920x1080@60.000Hz`, for the log.
#[must_use]
pub fn mode_name(m: &OutputModeInfo) -> String {
    let hz = f64::from(m.refresh_mhz) / 1000.0;
    format!("{}x{}@{hz:.3}Hz", m.width, m.height)
}

/// What a backend can do with a head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeadCaps {
    /// Accept arbitrary `WxH@R` modes (virtual heads).
    pub custom_modes: bool,
    /// Accept a different mode at all (false for a nested window sized by the host).
    pub mode_changes: bool,
    /// Bitmask of supported transforms, indexed by `OutputTransform::wl_value`.
    pub transforms: u8,
    pub adaptive_sync: bool,
    /// Entries per gamma ramp (0 = no gamma control).
    pub gamma_size: u32,
    /// HDR is switched on the connector (KMS), not just in the colour description.
    pub kms_hdr: bool,
}

impl HeadCaps {
    pub const NORMAL_ONLY: u8 = 1;
    pub const ALL_TRANSFORMS: u8 = 0xff;

    #[must_use]
    pub fn supports_transform(&self, t: OutputTransform) -> bool {
        self.transforms & (1 << t.wl_value()) != 0
    }
}

impl HeadInfo {
    /// Sway output identifier (`"Make Model Serial"`).
    #[must_use]
    pub fn identifier(&self) -> String {
        format!("{} {} {}", self.make, self.model, self.serial)
            .trim()
            .to_string()
    }

    #[must_use]
    pub fn description(&self) -> String {
        format!("{} ({})", self.identifier(), self.name)
    }

    #[must_use]
    pub fn preferred_mode(&self) -> Option<OutputModeInfo> {
        self.modes
            .iter()
            .find(|m| m.preferred)
            .or_else(|| {
                self.modes
                    .iter()
                    .max_by_key(|m| (u64::from(m.width) * u64::from(m.height), m.refresh_mhz))
            })
            .copied()
    }

    /// Whether the monitor said what it is.
    #[must_use]
    pub fn is_identified(&self) -> bool {
        !(matches!(self.make.as_str(), "" | "Unknown") && self.serial.is_empty())
    }

    /// What `seen` means, which was read from the port of this head.
    #[must_use]
    pub fn reread(&self, seen: &Self) -> Reread {
        let id = |h: &Self| (h.make.clone(), h.model.clone(), h.serial.clone());
        if seen.is_identified() && id(self) != id(seen) {
            Reread::OtherMonitor
        } else if self.modes != seen.modes {
            // Also a monitor that does not say now what it is: docks lose the EDID for a moment.
            Reread::NewModes
        } else {
            Reread::Same
        }
    }

    fn is_refused(&self, mode: &OutputModeInfo) -> bool {
        self.refused.iter().any(|r| same_mode(r, mode))
    }

    /// `want`, or the best mode below it when the hardware refused it: the same size with a lower
    /// refresh rate first, then smaller sizes. When all are refused, the last one tried.
    #[must_use]
    pub fn usable_mode(&self, want: OutputModeInfo) -> OutputModeInfo {
        if !self.is_refused(&want) {
            return want;
        }
        self.modes
            .iter()
            .filter(|m| !self.is_refused(m) && pixel_rate(m) < pixel_rate(&want))
            .max_by_key(|m| (m.refresh_mhz >= SLOW_MODE_MHZ, area(m), m.refresh_mhz))
            .or(self.refused.last())
            .copied()
            .unwrap_or(want)
    }

    /// The setting a wlr-output-management client means by on or off. "On" where it was already
    /// reported as on (a saved layout applied again) keeps the rule in use.
    #[must_use]
    pub fn adaptive_sync_asked(&self, on: bool) -> AdaptiveSync {
        if on && self.enabled && self.adaptive_sync.allowed() {
            self.adaptive_sync
        } else {
            AdaptiveSync::from(on)
        }
    }

    /// Logical size (after transform and scale) for a given mode.
    #[must_use]
    pub fn logical_size(
        mode: OutputModeInfo,
        transform: OutputTransform,
        scale: f64,
    ) -> (i32, i32) {
        let (w, h) = transform.transformed_size(mode.width, mode.height);
        let s = scale.clamp(0.25, 8.0);
        (
            (f64::from(w) / s).round().max(1.0) as i32,
            (f64::from(h) / s).round().max(1.0) as i32,
        )
    }
}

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
}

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

/// Where an output request came from (decides strictness and how the answer is delivered).
#[derive(Debug)]
pub enum RequestOrigin {
    /// Startup or hotplug: lenient, a bad entry keeps the head as it is. Lays the outputs out with
    /// the overrides there are when its turn comes, those of a command before it too.
    Reconcile,
    /// Reload: as [`Self::Reconcile`], but back to the config, without overrides.
    Reload,
    /// Sway IPC `output ...` (including switch bindings): strict, errors are logged. The directives
    /// are laid over the overrides when the request's turn comes, so that they add to what the
    /// requests before it set.
    Ipc {
        names: Vec<String>,
        directives: Vec<OutputDirective>,
    },
    /// `zwlr_output_configuration_v1.apply`/`test`.
    Protocol {
        config: ZwlrOutputConfigurationV1,
        serial: u32,
    },
}

impl RequestOrigin {
    fn is_strict(&self) -> bool {
        !matches!(self, Self::Reconcile | Self::Reload)
    }
}

#[derive(Debug)]
pub struct OutputRequest {
    /// The overrides once this is applied; for [`RequestOrigin::Ipc`] and
    /// [`RequestOrigin::Reconcile`] known when its turn comes.
    pub candidate: BTreeMap<String, OutputConfig>,
    pub test_only: bool,
    pub origin: RequestOrigin,
}

/// A request resolved against the current heads, ready for the backend.
#[derive(Debug)]
pub struct OutputJob {
    pub request: OutputRequest,
    pub plan: Result<Vec<HeadPlan>, String>,
    /// What the plan changes on lit heads ([`HeadPlan::change_for`]), with the head's name and the
    /// mode it gets.
    changes: Vec<(String, OutputModeInfo, String)>,
}

impl OutputJob {
    #[must_use]
    pub fn test_only(&self) -> bool {
        self.request.test_only
    }

    /// Somebody asked for just this and hears of an error: a lit head then keeps what it has.
    #[must_use]
    pub fn strict(&self) -> bool {
        self.request.origin.is_strict()
    }
}

/// Gamma ramp change queued for the backend (`None` restores the identity ramp).
#[derive(Debug, Clone, PartialEq)]
pub struct GammaChange {
    pub output: OutputId,
    pub table: Option<Vec<u16>>,
}

/// How long `hdr try` waits for `hdr on`.
const HDR_TRY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(15)
};

/// `hdr try` on one output, until it is kept, ended or [`HDR_TRY`] is over.
#[derive(Debug)]
struct HdrTry {
    /// The override to go back to.
    before: Option<bool>,
    /// A later try has another one, so that the timer of this one does not end it.
    id: u64,
}

/// All output-management state owned by `PoiseState`.
#[derive(Default)]
pub struct OutputManagement {
    pub heads: BTreeMap<String, HeadInfo>,
    /// Runtime overrides layered over the Sway config (IPC, protocol, switch bindings).
    pub overrides: BTreeMap<String, OutputConfig>,
    pub pending: Vec<OutputRequest>,
    /// By output name.
    hdr_tries: BTreeMap<String, HdrTry>,
    last_hdr_try: u64,
    /// `zwlr_output_manager_v1` configuration serial.
    pub serial: u32,
    /// Heads changed since the manager clients last heard ([`PoiseState::flush_output_heads`]).
    heads_dirty: bool,
    pub next_order: u64,
    pub(crate) managers: Vec<ManagerInstance>,
    pub manager_global: Option<GlobalId>,
    pub gamma_global: Option<GlobalId>,
    pub gamma_controls: HashMap<OutputId, ZwlrGammaControlV1>,
    pub pending_gamma: Vec<GammaChange>,
    /// Last gamma ramp applied to virtual heads (inspection / Tier 3 tests).
    pub virtual_gamma: HashMap<OutputId, Vec<u16>>,
    /// A backlight setting changed: SDR white of the HDR outputs may follow it.
    pub backlight_changed: bool,
    pub hdr_dimming: crate::drm::backlight::HdrDimming,
    /// Lid switch state as last reported (`lid:on` = closed).
    pub lid_closed: Option<bool>,
    /// By port ([`TestRefusal`]).
    pub test_refusals: BTreeMap<String, TestRefusal>,
    /// For the backend to take over ([`TestMonitor`]).
    pub test_monitors: Vec<TestMonitor>,
}

impl OutputManagement {
    /// Whether the backend must act: on a request, a gamma ramp or the backlight setting.
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.pending.is_empty() || !self.pending_gamma.is_empty() || self.backlight_changed
    }

    /// The overrides without what `hdr try` only tries.
    pub(crate) fn lasting_overrides(&self) -> BTreeMap<String, OutputConfig> {
        let mut overrides = self.overrides.clone();
        for (name, tried) in &self.hdr_tries {
            if let Some(o) = overrides.get_mut(name) {
                o.hdr = tried.before;
            }
        }
        overrides
    }
}

/// For a Poise that follows one that crashed or hung: no output starts in HDR, so a crash that HDR
/// causes does not repeat. A command for the output, or a reload that changes outputs, goes before
/// this. `false` when nothing asked for HDR.
pub(crate) fn hold_hdr_off(
    config: &EngineConfig,
    overrides: &mut BTreeMap<String, OutputConfig>,
) -> bool {
    let asked = |o: &OutputConfig| o.hdr == Some(true);
    if !(HDR_BY_DEFAULT || config.outputs.iter().any(asked) || overrides.values().any(asked)) {
        return false;
    }
    for o in overrides.values_mut().filter(|o| asked(o)) {
        o.hdr = None;
    }
    overrides
        .entry("*".to_owned())
        .or_insert_with(|| OutputConfig::named("*"))
        .hdr = Some(false);
    true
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
pub fn resolve_plan(
    config: &EngineConfig,
    candidate: &BTreeMap<String, OutputConfig>,
    heads: &BTreeMap<String, HeadInfo>,
    strict: bool,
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
        },
        explicit.is_some(),
    ))
}

#[must_use]
pub fn to_smithay_transform(t: OutputTransform) -> Transform {
    match t {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}

impl PoiseState {
    /// Register (or refresh) a connected head. New heads start disabled; call
    /// [`Self::request_output_reconcile`] to light them up according to config. That job also
    /// announces the head to the manager clients.
    pub fn register_head(&mut self, mut head: HeadInfo) {
        let om = &mut self.output_mgmt;
        if let Some(existing) = om.heads.get(&head.name) {
            head.order = existing.order;
            head.enabled = existing.enabled;
            head.output_id = existing.output_id;
            head.current_mode = existing.current_mode;
            head.position = existing.position;
            // The automatic scale follows the modes.
            let auto = (existing.scale - existing.auto_scale).abs() < 1e-6;
            head.scale = if auto {
                head.auto_scale
            } else {
                existing.scale
            };
            head.transform = existing.transform;
            head.adaptive_sync = existing.adaptive_sync;
            head.vrr_active = existing.vrr_active;
            head.choose_mode = existing.choose_mode;
            if head.modes == existing.modes {
                head.refused.clone_from(&existing.refused);
            } else if !head.caps.custom_modes {
                let has = |m: &OutputModeInfo| head.modes.iter().any(|x| same_mode(x, m));
                head.choose_mode |= !existing.current_mode.as_ref().is_some_and(has)
                    || head.preferred_mode() != existing.preferred_mode();
            }
        } else {
            head.order = om.next_order;
            om.next_order += 1;
        }
        om.heads.insert(head.name.clone(), head);
        self.output_heads_changed();
    }

    /// Forget an unplugged head (disabling its output first).
    pub fn unregister_head(&mut self, name: &str) {
        // Unplugged, not turned off: a monitor that drops its link in standby must not wake up
        // from its own replug (the shell remembers it was off).
        self.unplugging_output = true;
        self.disable_head(name);
        self.unplugging_output = false;
        self.output_mgmt.heads.remove(name);
        self.output_heads_changed();
    }

    /// A frame with a new mode was refused, although the test before passed: other screens took the
    /// bandwidth meanwhile. Returns whether another mode follows.
    pub(crate) fn frame_mode_refused(&mut self, name: &str, mode: OutputModeInfo) -> bool {
        let Some(head) = self.output_mgmt.heads.get_mut(name) else {
            return false;
        };
        // Once for each mode, so this ends.
        if head.is_refused(&mode) {
            return false;
        }
        head.refused.push(mode);
        if head.modes.iter().all(|m| head.is_refused(m)) {
            return false;
        }
        head.choose_mode = true;
        let refused = mode_name(&mode);
        warn!(output = %name, %refused, "the first frame was refused; trying a lower mode");
        self.request_output_reconcile();
        true
    }

    /// Something changed that may let a refused mode work: a plug event, or the session is back.
    /// Takes effect with the next reconcile; a mode that is refused again changes nothing.
    pub fn try_refused_modes_again(&mut self) {
        for head in self.output_mgmt.heads.values_mut() {
            if !std::mem::take(&mut head.refused).is_empty() {
                head.choose_mode = true;
            }
        }
    }

    /// Find a mode for `p` that `take` accepts, from the planned one down, and leave it in `p`.
    /// `only_this`: the planned one or none. Outputs beside it may have to move when the mode is
    /// another one, so a reconcile follows then.
    pub(crate) fn settle_mode(
        &mut self,
        p: &mut HeadPlan,
        only_this: bool,
        mut take: impl FnMut(&HeadPlan) -> Result<(), String>,
    ) -> Result<(), String> {
        let want = p.mode;
        loop {
            let refused = match take(p) {
                Ok(()) => break,
                Err(err) => err,
            };
            let mode = mode_name(&p.mode);
            if only_this {
                return Err(format!("mode {mode} refused: {refused}"));
            }
            warn!(output = %p.name, %mode, "mode refused: {refused}");
            let head = self.output_mgmt.heads.get_mut(&p.name).ok_or("head gone")?;
            if !head.is_refused(&p.mode) {
                head.refused.push(p.mode);
            }
            let next = head.usable_mode(want);
            if head.is_refused(&next) {
                return Err(format!("every mode was refused, {mode} last: {refused}"));
            }
            p.mode = next;
        }
        if p.mode != want {
            info!(output = %p.name, wanted = %mode_name(&want), chosen = %mode_name(&p.mode), "using a lower mode");
            self.request_output_reconcile();
        }
        Ok(())
    }

    /// Queue a lenient re-application of config + overrides to every head.
    pub fn request_output_reconcile(&mut self) {
        self.output_mgmt.pending.push(OutputRequest {
            candidate: BTreeMap::new(),
            test_only: false,
            origin: RequestOrigin::Reconcile,
        });
    }

    /// Forget the runtime overrides, those of a command that still waits too, and queue a lenient
    /// re-application of the config.
    pub fn request_output_reload(&mut self) {
        self.output_mgmt.overrides.clear();
        self.output_mgmt.pending.push(OutputRequest {
            candidate: BTreeMap::new(),
            test_only: false,
            origin: RequestOrigin::Reload,
        });
    }

    /// Apply Sway `output <target> <directives>` (IPC command or switch binding).
    pub fn request_output_directives(&mut self, target: &str, directives: &[OutputDirective]) {
        let names: Vec<String> = if target == "*" {
            self.output_mgmt.heads.keys().cloned().collect()
        } else {
            self.output_mgmt
                .heads
                .values()
                .filter(|h| h.name == target || h.identifier() == target)
                .map(|h| h.name.clone())
                .collect()
        };
        if names.is_empty() {
            warn!(%target, "output command: no such output");
            return;
        }
        self.output_mgmt.pending.push(OutputRequest {
            candidate: BTreeMap::new(),
            test_only: false,
            origin: RequestOrigin::Ipc {
                names,
                directives: directives.to_vec(),
            },
        });
    }

    /// Pop the next queued request and resolve it against the current heads. `None` when the
    /// queue is empty; the manager clients have then heard of every change.
    pub fn next_output_job(&mut self) -> Option<OutputJob> {
        let om = &mut self.output_mgmt;
        let mut next = 0;
        if let Some(OutputRequest {
            origin: RequestOrigin::Protocol { .. },
            ..
        }) = om.pending.first()
            && om.heads_dirty
        {
            // A hotplug came after this client's request. Its reconcile goes first, so that the
            // `done` that makes the request stale shows the finished layout.
            next = om
                .pending
                .iter()
                .position(|r| matches!(r.origin, RequestOrigin::Reconcile | RequestOrigin::Reload))
                .unwrap_or(0);
        }
        if om.pending.is_empty() {
            self.flush_output_heads();
            return None;
        }
        let mut request = om.pending.remove(next);
        if matches!(
            request.origin,
            RequestOrigin::Ipc { .. } | RequestOrigin::Reconcile
        ) {
            request.candidate = om.overrides.clone();
        }
        if matches!(request.origin, RequestOrigin::Reload) {
            om.hdr_tries.clear();
        }
        let mut tries = Vec::new();
        if let RequestOrigin::Ipc { names, directives } = &request.origin {
            let asks_mode = |d: &OutputDirective| matches!(d, OutputDirective::Mode { .. });
            if directives.iter().any(asks_mode) {
                for name in names {
                    if let Some(head) = om.heads.get_mut(name) {
                        head.refused.clear();
                    }
                }
            }
            for name in names {
                let enabled = om.heads.get(name).is_some_and(|h| h.enabled);
                let entry = (request.candidate.entry(name.clone()))
                    .or_insert_with(|| OutputConfig::named(name.clone()));
                for d in directives {
                    match d {
                        OutputDirective::Hdr(_) => {
                            om.hdr_tries.remove(name);
                        }
                        OutputDirective::HdrTry => {
                            om.last_hdr_try += 1;
                            let id = om.last_hdr_try;
                            let before = entry.hdr;
                            (om.hdr_tries.entry(name.clone()))
                                .and_modify(|t| t.id = id)
                                .or_insert(HdrTry { before, id });
                            tries.push((name.clone(), id));
                        }
                        _ => {}
                    }
                    entry.apply_directive(d, enabled);
                }
            }
        }
        for (name, id) in tries {
            if let Err(err) = self.time_hdr_try(&name, id) {
                warn!("hdr try: no timer to go back, so HDR stays as it was: {err}");
                let before = self.output_mgmt.hdr_tries.remove(&name);
                if let Some(o) = request.candidate.get_mut(&name) {
                    o.hdr = before.and_then(|t| t.before);
                }
            }
        }
        if matches!(request.origin, RequestOrigin::Protocol { .. }) {
            // The serial below must count every change so far.
            self.flush_output_heads();
        }
        if let RequestOrigin::Protocol { serial, .. } = &request.origin
            && *serial != self.output_mgmt.serial
        {
            return Some(OutputJob {
                request,
                plan: Err("cancelled".to_string()),
                changes: Vec::new(),
            });
        }
        let strict = request.origin.is_strict();
        let plan = resolve_plan(
            &self.engine_config,
            &request.candidate,
            &self.output_mgmt.heads,
            strict,
        );
        let changes = plan
            .iter()
            .flatten()
            .filter_map(|p| {
                let change = p.change_for(self.output_mgmt.heads.get(&p.name)?)?;
                Some((p.name.clone(), p.mode, change))
            })
            .collect();
        Some(OutputJob {
            request,
            plan,
            changes,
        })
    }

    fn time_hdr_try(&mut self, name: &str, id: u64) -> Result<(), String> {
        let output = name.to_owned();
        let timer = Timer::from_duration(HDR_TRY);
        self.loop_handle
            .insert_source(timer, move |_, _, state| {
                state.end_hdr_try(&output, id);
                TimeoutAction::Drop
            })
            .map_err(|err| err.to_string())?;
        info!(output = %name, "HDR goes back in {HDR_TRY:?} unless `hdr on` keeps it");
        Ok(())
    }

    /// Nobody kept HDR: back to what the output had before the try.
    fn end_hdr_try(&mut self, name: &str, id: u64) {
        let om = &mut self.output_mgmt;
        if om.hdr_tries.get(name).is_none_or(|t| t.id != id) {
            return;
        }
        let before = om.hdr_tries.remove(name).and_then(|t| t.before);
        info!(output = %name, "HDR was not kept, going back");
        // A client's layout that still waits was made while HDR was tried.
        let waiting = om.pending.iter_mut().map(|r| &mut r.candidate);
        for overrides in waiting.chain([&mut om.overrides]) {
            if let Some(o) = overrides.get_mut(name) {
                o.hdr = before;
            }
        }
        self.request_output_reconcile();
    }

    /// Who asked for an output change, for the log.
    fn output_requester(&self, origin: &RequestOrigin) -> String {
        match origin {
            RequestOrigin::Reconcile | RequestOrigin::Reload => "config or hotplug".to_string(),
            RequestOrigin::Ipc { .. } => "sway output command".to_string(),
            RequestOrigin::Protocol { config, .. } => {
                let pid = config.client().and_then(|c| self.pid_of(&c));
                let name = pid.and_then(crate::state::process_name);
                format!(
                    "wlr-output-management client {} (pid {})",
                    name.as_deref().unwrap_or("unknown"),
                    pid.map_or_else(|| "unknown".to_string(), |p| p.to_string()),
                )
            }
        }
    }

    /// Complete a job after the backend validated/applied it.
    pub fn finish_output_job(&mut self, job: OutputJob, result: Result<(), String>) {
        let OutputJob {
            request,
            plan,
            changes,
        } = job;
        let outcome = plan.and(result);
        match &outcome {
            Ok(()) if !request.test_only => {
                if !changes.is_empty() {
                    let by = self.output_requester(&request.origin);
                    for (name, mode, change) in &changes {
                        // Of a mode that was refused the log told already.
                        let head = self.output_mgmt.heads.get(name);
                        if head.is_some_and(|h| h.current_mode == Some(*mode)) {
                            info!(%by, "output changed: {change}");
                        }
                    }
                }
                self.output_mgmt.overrides = request.candidate;
            }
            Ok(()) => {}
            Err(err) => match &request.origin {
                RequestOrigin::Protocol { .. } if err == "cancelled" => {}
                _ => warn!(
                    test_only = request.test_only,
                    "output configuration failed: {err}"
                ),
            },
        }
        if outcome.is_ok() && !request.test_only {
            self.output_heads_changed();
        }
        self.flush_output_heads();
        if let RequestOrigin::Protocol { config, .. } = &request.origin {
            crate::protocols::output_management::send_configuration_result(config, &outcome);
        }
        // Windows, panels and lock surfaces have their new scale and size: a frame follows, which
        // they need not wait for.
        let _ = self.display_handle.flush_clients();
    }

    /// Apply a resolved plan to virtual heads (headless / nested / offscreen).
    pub fn apply_virtual_output_plan(
        &mut self,
        plan: &[HeadPlan],
        test_only: bool,
        strict: bool,
    ) -> Result<(), String> {
        for p in plan {
            let head = self
                .output_mgmt
                .heads
                .get(&p.name)
                .ok_or_else(|| format!("{}: unknown output", p.name))?;
            if p.enabled && !head.caps.supports_transform(p.transform) {
                return Err(format!("{}: transform not supported", p.name));
            }
        }
        if test_only {
            return Ok(());
        }
        // Enable/reconfigure first so workspaces always have somewhere to go, then disable.
        let mut errors = Vec::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let Some(head) = self.output_mgmt.heads.get(&p.name) else {
                continue;
            };
            if p.is_noop_for(head) {
                continue;
            }
            let (lit, current) = (head.enabled, head.current_mode);
            let refusal = self.output_mgmt.test_refusals.get(&p.name).copied();
            let mut p = p.clone();
            let settled = self.settle_mode(&mut p, strict && lit, |p| {
                let refused = refusal.is_some_and(|r| r.refuses(&p.mode));
                if refused && current != Some(p.mode) {
                    Err("poise_test_refuse_modes".to_string())
                } else {
                    Ok(())
                }
            });
            match settled {
                Err(err) if lit => errors.push(format!("{}: {err}", p.name)),
                _ if lit => self.reconfigure_head(&p),
                _ => {
                    self.enable_head(&p);
                }
            }
        }
        for p in plan.iter().filter(|p| !p.enabled) {
            self.disable_head(&p.name);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// `poise_test_monitor` on a virtual backend: read the port again, as the DRM backend does.
    fn read_test_monitors(&mut self) {
        for monitor in std::mem::take(&mut self.output_mgmt.test_monitors) {
            let Some(head) = self.output_mgmt.heads.get(&monitor.port) else {
                continue;
            };
            let mut seen = HeadInfo {
                serial: monitor.serial,
                modes: monitor.modes,
                ..head.clone()
            };
            seen.caps.custom_modes = false;
            self.port_read_again(seen);
        }
    }

    /// `seen` is what the port of a known head says now.
    fn port_read_again(&mut self, mut seen: HeadInfo) {
        let Some(head) = self.output_mgmt.heads.get(&seen.name) else {
            return;
        };
        let reread = head.reread(&seen);
        info!(output = %seen.name, "port read again: {reread:?}");
        match reread {
            Reread::Same => return,
            Reread::NewModes => {}
            Reread::OtherMonitor => {
                self.unregister_head(&seen.name);
                seen.enabled = false;
                seen.output_id = None;
                seen.current_mode = None;
                seen.refused.clear();
            }
        }
        self.register_head(seen);
        self.request_output_reconcile();
    }

    /// Drain and apply all queued requests on a virtual backend.
    pub fn process_virtual_output_requests(&mut self) {
        self.read_test_monitors();
        while let Some(job) = self.next_output_job() {
            let result = match &job.plan {
                Ok(plan) => {
                    let plan = plan.clone();
                    self.apply_virtual_output_plan(&plan, job.test_only(), job.strict())
                }
                Err(_) => Ok(()),
            };
            self.finish_output_job(job, result);
        }
        self.process_virtual_gamma();
    }

    fn process_virtual_gamma(&mut self) {
        for change in std::mem::take(&mut self.output_mgmt.pending_gamma) {
            match change.table {
                Some(t) => {
                    self.output_mgmt.virtual_gamma.insert(change.output, t);
                }
                None => {
                    self.output_mgmt.virtual_gamma.remove(&change.output);
                }
            }
        }
    }

    /// Light up a disabled head with `plan` (creates the `wl_output` and WM output).
    pub fn enable_head(&mut self, plan: &HeadPlan) -> Option<OutputId> {
        let head = self.output_mgmt.heads.get(&plan.name)?.clone();
        if let Some(id) = head.output_id {
            self.reconfigure_head(plan);
            return Some(id);
        }
        let id = self.add_managed_output(
            &head.name,
            plan.mode.width,
            plan.mode.height,
            plan.mode.refresh_mhz as i32,
            head.physical_mm,
            [&head.make, &head.model, &head.serial],
            plan.position,
            plan.scale as f32,
        );
        if plan.transform != OutputTransform::Normal {
            self.set_output_transform(id, plan.transform);
        }
        if let Some(h) = self.output_mgmt.heads.get_mut(&plan.name) {
            h.enabled = true;
            h.output_id = Some(id);
            h.current_mode = Some(plan.mode);
            h.position = plan.position;
            h.scale = plan.scale;
            h.transform = plan.transform;
            h.adaptive_sync = plan.adaptive_sync;
            h.choose_mode = false;
        }
        info!(output = %plan.name, "output enabled");
        self.output_heads_changed();
        Some(id)
    }

    /// Change mode/position/scale/transform of an enabled head.
    pub fn reconfigure_head(&mut self, plan: &HeadPlan) {
        let Some(id) = self
            .output_mgmt
            .heads
            .get(&plan.name)
            .and_then(|h| h.output_id)
        else {
            return;
        };
        self.set_output_transform(id, plan.transform);
        self.update_managed_output(
            id,
            plan.mode.width,
            plan.mode.height,
            plan.mode.refresh_mhz as i32,
            plan.position,
            plan.scale as f32,
        );
        if let Some(h) = self.output_mgmt.heads.get_mut(&plan.name) {
            h.current_mode = Some(plan.mode);
            h.position = plan.position;
            h.scale = plan.scale;
            h.transform = plan.transform;
            h.adaptive_sync = plan.adaptive_sync;
            h.choose_mode = false;
        }
        self.output_heads_changed();
    }

    /// Turn a head off (removes the `wl_output`, migrates workspaces), keeping it listed.
    pub fn disable_head(&mut self, name: &str) {
        let Some(id) = self.output_mgmt.heads.get(name).and_then(|h| h.output_id) else {
            return;
        };
        if let Some(control) = self.output_mgmt.gamma_controls.remove(&id) {
            control.failed();
        }
        self.output_mgmt.virtual_gamma.remove(&id);
        self.disabling_output = true;
        self.remove_managed_output(id);
        self.disabling_output = false;
        if let Some(h) = self.output_mgmt.heads.get_mut(name) {
            h.enabled = false;
            h.output_id = None;
            h.vrr_active = false;
        }
        info!(output = %name, "output disabled");
        self.output_heads_changed();
    }

    /// The backend turned variable refresh on or off on `output`.
    pub fn set_vrr_active(&mut self, output: OutputId, active: bool) {
        let head = self
            .output_mgmt
            .heads
            .values_mut()
            .find(|h| h.output_id == Some(output));
        if let Some(head) = head
            && head.vrr_active != active
        {
            head.vrr_active = active;
            // `zwlr_output_manager_v1` clients see the setting, which is the same.
            self.tell_heads();
        }
    }

    /// Whether something fullscreen fills `output` and stands still: not on a locked screen, nor
    /// while a workspace slides or a switcher shows the workspaces smaller.
    #[must_use]
    pub fn output_shows_fullscreen(&self, output: OutputId) -> bool {
        !self.is_session_locked() && self.plan.hidden_panels.contains(&output)
    }

    /// Tell `World` (and so the shell's IPC `get_outputs`) what the heads are now. The
    /// `zwlr_output_manager_v1` clients hear of it from the next [`Self::flush_output_heads`]:
    /// at the end of the output job, or from a caller outside one.
    pub fn output_heads_changed(&mut self) {
        self.tell_heads();
        self.output_mgmt.heads_dirty = true;
    }

    fn tell_heads(&mut self) {
        let mut heads = BTreeMap::new();
        let mut disabled = Vec::new();
        for head in self.output_mgmt.heads.values() {
            match head.output_id.filter(|id| self.world.output(*id).is_some()) {
                Some(id) if head.enabled => {
                    heads.insert(
                        id,
                        poise_shell::OutputHead {
                            make: head.make.clone(),
                            model: head.model.clone(),
                            serial: head.serial.clone(),
                            modes: head.modes.clone(),
                            transform: head.transform,
                            adaptive_sync: head.vrr_active,
                            mode_size: head.current_mode.map(|m| (m.width, m.height)),
                        },
                    );
                }
                _ => disabled.push(DisabledOutput {
                    name: head.name.clone(),
                    make: head.make.clone(),
                    model: head.model.clone(),
                    serial: head.serial.clone(),
                    modes: head.modes.clone(),
                }),
            }
        }
        self.world.set_output_heads(heads, disabled);
        self.deliver(&poise_shell::Event::OutputHeadsChanged);
    }

    /// Tell the `zwlr_output_manager_v1` clients what changed, in one `done` with a new serial.
    pub fn flush_output_heads(&mut self) {
        if std::mem::take(&mut self.output_mgmt.heads_dirty) {
            crate::protocols::output_management::broadcast_heads(self);
        }
    }

    /// Clear runtime overrides and re-apply config (Sway `reload`), then re-run lid bindings
    /// so a closed lid keeps its output disabled.
    pub fn reload_outputs(&mut self) {
        self.request_output_reload();
        if self.output_mgmt.lid_closed == Some(true) {
            self.handle_switch_trigger("lid:on");
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_shell::config::OutputModeConfig;

    use super::*;

    fn mode(w: u32, h: u32, r: u32, preferred: bool) -> OutputModeInfo {
        OutputModeInfo {
            width: w,
            height: h,
            refresh_mhz: r,
            preferred,
        }
    }

    #[test]
    fn a_brightness_key_alone_is_work_for_the_backend() {
        let mut mgmt = OutputManagement::default();
        assert!(!mgmt.has_work());
        mgmt.backlight_changed = true;
        assert!(mgmt.has_work());
    }

    fn head(name: &str, order: u64, modes: Vec<OutputModeInfo>, auto_scale: f64) -> HeadInfo {
        HeadInfo {
            name: name.into(),
            make: "Make".into(),
            model: name.into(),
            serial: String::new(),
            physical_mm: (300, 200),
            modes,
            current_mode: None,
            enabled: false,
            position: (0, 0),
            transform: OutputTransform::Normal,
            scale: 1.0,
            adaptive_sync: AdaptiveSync::Off,
            vrr_active: false,
            auto_scale,
            output_id: None,
            caps: HeadCaps {
                custom_modes: false,
                mode_changes: true,
                transforms: HeadCaps::NORMAL_ONLY | (1 << 1),
                adaptive_sync: false,
                gamma_size: 256,
                kms_hdr: false,
            },
            order,
            refused: Vec::new(),
            choose_mode: false,
        }
    }

    fn heads() -> BTreeMap<String, HeadInfo> {
        let mut m = BTreeMap::new();
        m.insert(
            "eDP-1".into(),
            head(
                "eDP-1",
                0,
                vec![
                    mode(2880, 1800, 120_000, true),
                    mode(1920, 1200, 60_000, false),
                ],
                2.0,
            ),
        );
        m.insert(
            "DP-1".into(),
            head(
                "DP-1",
                1,
                vec![
                    mode(2560, 1440, 59_951, true),
                    mode(2560, 1440, 143_912, false),
                ],
                1.0,
            ),
        );
        m
    }

    #[test]
    fn defaults_enable_preferred_modes_and_tile_left_to_right() {
        let plan =
            resolve_plan(&EngineConfig::default(), &BTreeMap::new(), &heads(), true).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].name, "eDP-1");
        assert_eq!(plan[0].mode, mode(2880, 1800, 120_000, true));
        assert_eq!(plan[0].scale, 2.0);
        assert_eq!(plan[0].position, (0, 0));
        assert_eq!(plan[1].position, (1440, 0));
    }

    #[test]
    fn config_and_overrides_layer_and_explicit_positions_stick() {
        let mut cfg = EngineConfig::default();
        let dp = cfg.output_entry_mut("DP-1");
        dp.mode = Some(OutputModeConfig {
            width: 2560,
            height: 1440,
            refresh_mhz: Some(144_000),
        });
        dp.position = Some((0, 0));
        let mut overrides = BTreeMap::new();
        let mut o = OutputConfig::named("eDP-1");
        o.scale = Some(1.5);
        o.transform = Some(OutputTransform::Rotate90);
        overrides.insert("eDP-1".to_string(), o);

        let plan = resolve_plan(&cfg, &overrides, &heads(), true).unwrap();
        let dp = plan.iter().find(|p| p.name == "DP-1").unwrap();
        assert_eq!(dp.mode.refresh_mhz, 143_912);
        assert_eq!(dp.position, (0, 0));
        let edp = plan.iter().find(|p| p.name == "eDP-1").unwrap();
        // Rotated 2880x1800 at 1.5 -> 1200x1920 logical, placed right of DP-1 (2560 wide).
        assert_eq!(edp.position, (2560, 0));
        assert_eq!(edp.transform, OutputTransform::Rotate90);
    }

    #[test]
    fn after_a_crash_hdr_is_off_until_it_is_asked_for() {
        let on = |name: &str| OutputConfig {
            hdr: Some(true),
            scale: Some(1.5),
            ..OutputConfig::named(name)
        };
        let hdr = |cfg: &EngineConfig, ov: &BTreeMap<_, _>| {
            let plan = resolve_plan(cfg, ov, &heads(), false).unwrap();
            let p = plan.iter().find(|p| p.name == "DP-1").unwrap();
            (p.hdr, p.scale)
        };
        let by_config = EngineConfig {
            outputs: vec![on("DP-1")],
            ..EngineConfig::default()
        };
        let by_command = BTreeMap::from([("DP-1".to_owned(), on("DP-1"))]);
        for (cfg, mut ov) in [
            (by_config, BTreeMap::new()),
            (EngineConfig::default(), by_command.clone()),
        ] {
            assert_eq!(hdr(&cfg, &ov), (Some(true), 1.5));
            assert!(hold_hdr_off(&cfg, &mut ov));
            assert_eq!(hdr(&cfg, &ov), (Some(false), 1.5), "only HDR is dropped");
            ov.extend(by_command.clone());
            assert_eq!(hdr(&cfg, &ov), (Some(true), 1.5), "asked for again");
        }
        let mut nothing = BTreeMap::new();
        assert_eq!(
            hold_hdr_off(&EngineConfig::default(), &mut nothing),
            HDR_BY_DEFAULT
        );
        assert_eq!(nothing.is_empty(), !HDR_BY_DEFAULT);
    }

    #[test]
    fn the_log_says_what_changes_on_a_lit_head() {
        let mut heads = heads();
        let plan = resolve_plan(&EngineConfig::default(), &BTreeMap::new(), &heads, true).unwrap();
        let mut plan = plan[0].clone();
        // Turning a head on has its own line.
        assert_eq!(plan.change_for(&heads["eDP-1"]), None);

        let head = heads.get_mut("eDP-1").unwrap();
        head.enabled = true;
        head.current_mode = Some(plan.mode);
        head.scale = plan.scale;
        assert_eq!(plan.change_for(head), None);

        plan.mode = mode(2880, 1800, 60_000, false);
        assert_eq!(
            plan.change_for(head).as_deref(),
            Some(
                "eDP-1: 2880x1800@120.000Hz pos 0,0 scale 2.000 transform normal vrr off -> \
                 2880x1800@60.000Hz pos 0,0 scale 2.000 transform normal vrr off"
            )
        );
    }

    #[test]
    fn strict_requests_reject_unsupported_and_all_disabled() {
        let mut overrides = BTreeMap::new();
        let mut o = OutputConfig::named("DP-1");
        o.mode = Some(OutputModeConfig {
            width: 640,
            height: 480,
            refresh_mhz: None,
        });
        overrides.insert("DP-1".to_string(), o);
        let err = resolve_plan(&EngineConfig::default(), &overrides, &heads(), true).unwrap_err();
        assert!(err.contains("not supported"), "{err}");
        // Lenient: DP-1 keeps its preferred mode.
        let plan = resolve_plan(&EngineConfig::default(), &overrides, &heads(), false).unwrap();
        assert_eq!(plan[1].mode.width, 2560);

        let mut off = BTreeMap::new();
        for n in ["eDP-1", "DP-1"] {
            let mut c = OutputConfig::named(n);
            c.enabled = Some(false);
            off.insert(n.to_string(), c);
        }
        assert!(resolve_plan(&EngineConfig::default(), &off, &heads(), true).is_err());
        let plan = resolve_plan(&EngineConfig::default(), &off, &heads(), false).unwrap();
        assert!(plan[0].enabled && !plan[1].enabled);

        let mut flip = BTreeMap::new();
        let mut c = OutputConfig::named("DP-1");
        c.transform = Some(OutputTransform::Flipped);
        flip.insert("DP-1".to_string(), c);
        assert!(resolve_plan(&EngineConfig::default(), &flip, &heads(), true).is_err());
    }

    #[test]
    fn adaptive_sync_defaults_to_fullscreen_only_where_supported() {
        let mut heads = heads();
        heads.get_mut("eDP-1").unwrap().caps.adaptive_sync = true;
        let sync = |cfg: &EngineConfig, ov: &BTreeMap<_, _>, heads: &BTreeMap<_, _>, strict| {
            let plan = resolve_plan(cfg, ov, heads, strict)?;
            let of = |n: &str| plan.iter().find(|p| p.name == n).unwrap().adaptive_sync;
            Ok::<_, String>((of("eDP-1"), of("DP-1")))
        };
        let none = BTreeMap::new();
        let mut cfg = EngineConfig::default();
        for strict in [true, false] {
            assert_eq!(
                sync(&cfg, &none, &heads, strict),
                Ok((AdaptiveSync::Fullscreen, AdaptiveSync::Off))
            );
        }

        // `off` at runtime holds, and a reload (no overrides) returns to the default.
        let ask = |name: &str, when| {
            let mut c = OutputConfig::named(name);
            c.adaptive_sync = Some(when);
            BTreeMap::from([(name.to_string(), c)])
        };
        let off = ask("eDP-1", AdaptiveSync::Off);
        assert_eq!(
            sync(&cfg, &off, &heads, true),
            Ok((AdaptiveSync::Off, AdaptiveSync::Off))
        );
        heads.get_mut("eDP-1").unwrap().enabled = true;
        assert_eq!(
            sync(&cfg, &none, &heads, false),
            Ok((AdaptiveSync::Fullscreen, AdaptiveSync::Off))
        );

        // Asking for it on a head without it is an error; `output *` in the config is not, and
        // leaves that head's other settings alone.
        let on = ask("DP-1", AdaptiveSync::Always);
        assert!(sync(&cfg, &on, &heads, true).is_err());
        let all = cfg.output_entry_mut("*");
        all.adaptive_sync = Some(AdaptiveSync::Always);
        all.scale = Some(1.5);
        for strict in [true, false] {
            assert_eq!(
                sync(&cfg, &none, &heads, strict),
                Ok((AdaptiveSync::Always, AdaptiveSync::Off))
            );
            let plan = resolve_plan(&cfg, &none, &heads, strict).unwrap();
            assert!(plan.iter().all(|p| p.scale == 1.5));
        }
    }

    #[test]
    fn a_layout_sent_back_keeps_the_adaptive_sync_rule() {
        let mut h = heads().remove("eDP-1").unwrap();
        h.enabled = true;
        h.adaptive_sync = AdaptiveSync::Fullscreen;
        assert_eq!(h.adaptive_sync_asked(true), AdaptiveSync::Fullscreen);
        assert_eq!(h.adaptive_sync_asked(false), AdaptiveSync::Off);
        h.adaptive_sync = AdaptiveSync::Off;
        assert_eq!(h.adaptive_sync_asked(true), AdaptiveSync::Always);
    }

    #[test]
    fn lid_close_plan_disables_panel_and_moves_external_to_origin() {
        let mut heads = heads();
        for (i, h) in heads.values_mut().enumerate() {
            h.enabled = true;
            h.current_mode = h.preferred_mode();
            h.scale = h.auto_scale;
            h.position = if i == 0 { (0, 0) } else { (1440, 0) };
        }
        let mut overrides = BTreeMap::new();
        let mut c = OutputConfig::named("eDP-1");
        c.apply_directive(&OutputDirective::Disable, true);
        overrides.insert("eDP-1".to_string(), c);
        let plan = resolve_plan(&EngineConfig::default(), &overrides, &heads, true).unwrap();
        let edp = plan.iter().find(|p| p.name == "eDP-1").unwrap();
        let dp = plan.iter().find(|p| p.name == "DP-1").unwrap();
        assert!(!edp.enabled);
        assert!(dp.enabled);
        assert_eq!(dp.position, (0, 0));
    }

    #[test]
    fn a_refused_mode_falls_back_step_by_step() {
        let modes = vec![
            mode(3840, 2160, 60_000, true),
            mode(3840, 2160, 23_976, false),
            mode(3840, 2160, 30_000, false),
            mode(2560, 1440, 144_000, false),
            mode(2560, 1440, 59_951, false),
            mode(1920, 1080, 60_000, false),
        ];
        let mut h = head("DP-1", 0, modes.clone(), 1.0);
        let want = modes[0];
        assert_eq!(h.usable_mode(want), want);
        let mut tried = vec![want];
        while h.refused.len() < modes.len() {
            h.refused.push(*tried.last().unwrap());
            let next = h.usable_mode(want);
            if h.is_refused(&next) {
                break;
            }
            tried.push(next);
        }
        let sizes: Vec<_> = tried.iter().map(|m| (m.width, m.refresh_mhz)).collect();
        // Not 1440p at 144 Hz, which needs more than the refused one. Films' rates come last.
        assert_eq!(
            sizes,
            [
                (3840, 60_000),
                (3840, 30_000),
                (2560, 59_951),
                (1920, 60_000),
                (3840, 23_976)
            ]
        );
        // With all refused, the last one tried stays.
        assert_eq!(h.usable_mode(want).refresh_mhz, 23_976);
    }

    #[test]
    fn a_plan_leaves_out_refused_modes_also_from_the_config() {
        let mut heads = heads();
        let mut cfg = EngineConfig::default();
        cfg.output_entry_mut("DP-1").mode = Some(OutputModeConfig {
            width: 2560,
            height: 1440,
            refresh_mhz: Some(144_000),
        });
        let chosen = |heads: &BTreeMap<_, _>| {
            let plan = resolve_plan(&cfg, &BTreeMap::new(), heads, false).unwrap();
            (plan[0].mode.refresh_mhz, plan[1].mode.refresh_mhz)
        };
        assert_eq!(chosen(&heads), (120_000, 143_912));
        let dp = heads.get_mut("DP-1").unwrap();
        dp.refused.push(mode(2560, 1440, 143_912, false));
        assert_eq!(chosen(&heads), (120_000, 59_951));
    }

    #[test]
    fn a_mode_the_monitor_lacks_costs_only_the_mode() {
        let mut cfg = EngineConfig::default();
        let dp = cfg.output_entry_mut("DP-1");
        dp.scale = Some(1.5);
        dp.position = Some((5000, 0));
        dp.mode = Some(OutputModeConfig {
            width: 640,
            height: 480,
            refresh_mhz: None,
        });
        let plan = resolve_plan(&cfg, &BTreeMap::new(), &heads(), false).unwrap();
        let dp = &plan[1];
        assert_eq!(
            (dp.mode.width, dp.scale, dp.position),
            (2560, 1.5, (5000, 0))
        );
    }

    #[test]
    fn a_port_read_again_tells_monitors_and_modes_apart() {
        let old = heads().remove("DP-1").unwrap();
        assert_eq!(old.reread(&old.clone()), Reread::Same);
        let mut fewer = old.clone();
        fewer.modes.pop();
        assert_eq!(old.reread(&fewer), Reread::NewModes);
        let other = HeadInfo {
            serial: "S2".into(),
            ..old.clone()
        };
        assert_eq!(old.reread(&other), Reread::OtherMonitor);
        // A dock that loses the EDID for a moment is not another monitor; one that was slow is.
        let silent = HeadInfo {
            make: "Unknown".into(),
            model: "DP-1".into(),
            ..fewer.clone()
        };
        assert_eq!(old.reread(&silent), Reread::NewModes);
        assert_eq!(silent.reread(&old), Reread::OtherMonitor);
    }
}
