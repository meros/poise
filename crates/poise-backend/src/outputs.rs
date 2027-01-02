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

mod asked;
mod head;
mod plan;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use poise_shell::EngineConfig;
use poise_shell::config::OutputConfig;
use poise_types::{DisabledOutput, OutputDirective, OutputId, OutputModeInfo, OutputTransform};
use poise_wayland::LayoutId;
use serde::{Deserialize, Serialize};
use smithay::utils::Transform;
use tracing::{info, warn};

use crate::state::PoiseState;
use head::same_mode;

pub use head::{HeadCaps, HeadInfo, Reread, TestMonitor, TestRefusal, mode_name};
pub use plan::{HeadPlan, effective_config, resolve_plan};

/// Whether an output that supports HDR10 shows it when nothing in the config or over IPC says
/// `hdr on|off`. Off because HDR has not been tried on a laptop's own panel: it is not known
/// yet whether such a panel still follows the backlight in HDR. Flip this to `true` after a trial.
pub const HDR_BY_DEFAULT: bool = false;

/// Who dims SDR white when the backlight setting goes down while the output is HDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HdrDimming {
    /// The panel scales the whole picture, as in SDR: Poise sends white at the backlight's top.
    Panel,
    /// The panel shows PQ as sent: Poise sends white at the backlight's setting. So does the one
    /// panel this was tried on (docs/HARDWARE.md).
    #[default]
    Poise,
}

/// How a screen that is lit goes from SDR to HDR and back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HdrSwitch {
    /// It is dark for a moment. After a sleep an SDR picture comes first, as one panel stayed black
    /// without (docs/HARDWARE.md).
    #[default]
    Dark,
    /// Straight to the new picture, also after a sleep.
    Direct,
}

/// Where an output request came from (decides strictness and how the answer is delivered).
#[derive(Debug)]
pub enum RequestOrigin {
    /// Startup or hotplug: lenient, a bad entry keeps the head as it is. Lays the outputs out with
    /// the overrides there are when its turn comes, those of a command before it too.
    Reconcile,
    /// Reload: as [`Self::Reconcile`], but back to the config, without what commands set.
    /// `changed`: the config has other output settings now.
    Reload { changed: bool },
    /// Sway IPC `output ...` (including switch bindings): strict, errors are logged. The directives
    /// are laid over the overrides when the request's turn comes, so that they add to what the
    /// requests before it set.
    Ipc {
        names: Vec<String>,
        directives: Vec<OutputDirective>,
    },
    /// `zwlr_output_configuration_v1.apply`/`test`.
    Protocol {
        layout: LayoutId,
        serial: u32,
        /// The outputs it names.
        names: Vec<String>,
    },
}

impl RequestOrigin {
    fn is_strict(&self) -> bool {
        !matches!(self, Self::Reconcile | Self::Reload { .. })
    }

    /// Whether it wants this output on, beside all that was asked before.
    fn asks_to_light(&self, output: &str) -> bool {
        match self {
            Self::Reconcile | Self::Reload { .. } => false,
            Self::Ipc { names, directives } => {
                let lights = |d| matches!(d, &OutputDirective::Enable | &OutputDirective::Toggle);
                names.iter().any(|n| n == output) && directives.iter().any(lights)
            }
            // It names all of them, and those that are off too.
            Self::Protocol { names, .. } => names.iter().any(|n| n == output),
        }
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

/// The part of an override that a `wlr-output-management` client can set.
pub(crate) fn arranged(o: &OutputConfig) -> OutputConfig {
    OutputConfig {
        hdr: None,
        sdr_brightness: None,
        overlays: None,
        ..o.clone()
    }
}

/// All output-management state owned by `PoiseState`.
#[derive(Default)]
pub struct OutputManagement {
    pub heads: BTreeMap<String, HeadInfo>,
    /// Runtime overrides layered over the Sway config (IPC, protocol, switch bindings).
    pub overrides: BTreeMap<String, OutputConfig>,
    /// What `wlr-output-management` clients arranged, by output name: part of [`Self::overrides`],
    /// and stays over a reload that brings no new output settings. Without it every reload would
    /// move the outputs and the windows on them, until the client puts its layout back.
    pub(crate) arranged: BTreeMap<String, OutputConfig>,
    pub pending: Vec<OutputRequest>,
    /// By output name.
    hdr_tries: BTreeMap<String, HdrTry>,
    last_hdr_try: u64,
    /// Heads changed since the manager clients last heard ([`PoiseState::flush_output_heads`]).
    heads_dirty: bool,
    pub next_order: u64,
    pub pending_gamma: Vec<GammaChange>,
    /// Last gamma ramp applied to virtual heads (inspection / Tier 3 tests).
    pub virtual_gamma: HashMap<OutputId, Vec<u16>>,
    /// A backlight setting changed: SDR white of the HDR outputs may follow it.
    pub backlight_changed: bool,
    pub hdr_dimming: HdrDimming,
    pub hdr_switch: HdrSwitch,
    /// [`hold_hdr_off`] did something, and nobody has asked for HDR since.
    pub(crate) hdr_held: bool,
    /// The card has so many CRTCs, and so many screens can be lit. `None`: any number.
    pub most_lit: Option<usize>,
    /// The heads that stay dark for that, as the log has them.
    left_out: Vec<String>,
    /// Lid switch state as last reported (`lid:on` = closed).
    pub lid_closed: Option<bool>,
    /// By port ([`TestRefusal`]).
    pub test_refusals: BTreeMap<String, TestRefusal>,
    /// For the backend to take over ([`TestMonitor`]).
    pub test_monitors: Vec<TestMonitor>,
    /// `poise_test_bad_link`: ports whose link seems bad at the next look.
    pub test_bad_links: Vec<String>,
}

impl OutputManagement {
    /// Whether the backend must act: on a request, a gamma ramp or the backlight setting.
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.pending.is_empty() || !self.pending_gamma.is_empty() || self.backlight_changed
    }

    /// The overrides after a reload that brings no new output settings.
    fn overrides_after_reload(&self) -> BTreeMap<String, OutputConfig> {
        let mut kept = self.arranged.clone();
        for (name, o) in &self.overrides {
            // A closed lid's output stays off, and one that a command turned on stays on.
            if o.enabled == Some(true) && kept.contains_key(name)
                || o.enabled == Some(false) && self.lid_closed == Some(true)
            {
                kept.entry(name.clone())
                    .or_insert_with(|| OutputConfig::named(name.clone()))
                    .enabled = o.enabled;
            }
        }
        kept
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
/// causes does not repeat. A command for the output, or a reload, goes before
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

/// Whether what [`hold_hdr_off`] did still stands.
fn holds_hdr_off(overrides: &BTreeMap<String, OutputConfig>) -> bool {
    overrides.get("*").is_some_and(|o| o.hdr == Some(false))
        && !overrides.values().any(|o| o.hdr == Some(true))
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
                head.link_failed = existing.link_failed;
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

    /// The link of the head failed twice with this mode. Returns whether another mode follows.
    pub(crate) fn link_mode_failed(&mut self, name: &str, mode: OutputModeInfo) -> bool {
        let follows = self.frame_mode_refused(name, mode, "the link does not carry the mode");
        if let Some(head) = self.output_mgmt.heads.get_mut(name) {
            head.link_failed = true;
        }
        follows
    }

    /// A frame with a new mode was refused, although the test before passed: other screens took the
    /// bandwidth meanwhile. Returns whether another mode follows.
    pub(crate) fn frame_mode_refused(
        &mut self,
        name: &str,
        mode: OutputModeInfo,
        why: &str,
    ) -> bool {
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
        warn!(output = %name, %refused, "{why}; trying a lower mode");
        self.request_output_reconcile();
        true
    }

    /// Something changed that may let a refused mode work: a plug event, or the session is back.
    /// Takes effect with the next reconcile; a mode that is refused again changes nothing.
    pub fn try_refused_modes_again(&mut self) {
        for head in self.output_mgmt.heads.values_mut() {
            if !head.link_failed && !std::mem::take(&mut head.refused).is_empty() {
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

    /// Forget what commands set, those that still wait too, and queue a lenient re-application of
    /// the config. When it brings other output settings (`changed`), what clients arranged goes too.
    pub fn request_output_reload(&mut self, changed: bool) {
        self.output_mgmt.pending.push(OutputRequest {
            candidate: BTreeMap::new(),
            test_only: false,
            origin: RequestOrigin::Reload { changed },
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
                .position(|r| {
                    matches!(
                        r.origin,
                        RequestOrigin::Reconcile | RequestOrigin::Reload { .. }
                    )
                })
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
        if let RequestOrigin::Reload { changed } = request.origin {
            om.hdr_tries.clear();
            if changed {
                om.arranged.clear();
            } else {
                request.candidate = om.overrides_after_reload();
            }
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
            && *serial != self.clients.heads_serial()
        {
            return Some(OutputJob {
                request,
                plan: Err("cancelled".to_string()),
                changes: Vec::new(),
            });
        }
        let strict = request.origin.is_strict();
        let mut plan = resolve_plan(
            &self.engine_config,
            &request.candidate,
            &self.output_mgmt.heads,
            strict,
            self.output_mgmt.most_lit,
        );
        if let Ok(heads) = &plan {
            let mut left_out = heads.iter().filter(|p| p.left_out);
            match left_out.find(|p| request.origin.asks_to_light(&p.name)) {
                Some(p) => plan = Err(format!("{}: {}", p.name, plan::NO_SCREEN_LEFT)),
                None => self.tell_of_left_out(heads),
            }
        }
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

    fn tell_of_left_out(&mut self, plan: &[HeadPlan]) {
        let names = plan.iter().filter(|p| p.left_out).map(|p| p.name.clone());
        let names: Vec<_> = names.collect();
        if self.output_mgmt.left_out != names {
            if !names.is_empty() {
                warn!(outputs = ?names, "stay dark: {}", plan::NO_SCREEN_LEFT);
            }
            self.output_mgmt.left_out = names;
        }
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
            RequestOrigin::Reconcile | RequestOrigin::Reload { .. } => {
                "config or hotplug".to_string()
            }
            RequestOrigin::Ipc { .. } => "sway output command".to_string(),
            RequestOrigin::Protocol { layout, .. } => self.layout_program(*layout),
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
                if let RequestOrigin::Protocol { names, .. } = &request.origin {
                    for name in names {
                        if let Some(o) = request.candidate.get(name) {
                            self.output_mgmt.arranged.insert(name.clone(), arranged(o));
                        }
                    }
                }
                self.output_mgmt.overrides = request.candidate;
                if self.output_mgmt.hdr_held && !holds_hdr_off(&self.output_mgmt.overrides) {
                    self.output_mgmt.hdr_held = false;
                    self.deliver(&poise_shell::Event::HdrHeldOff(false));
                }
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
        if let RequestOrigin::Protocol { layout, .. } = &request.origin {
            self.clients.finish_layout(*layout, asked::answer(&outcome));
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
            plan.transform,
        );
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
        self.update_managed_output(
            id,
            plan.mode.width,
            plan.mode.height,
            plan.mode.refresh_mhz as i32,
            plan.position,
            plan.scale as f32,
            plan.transform,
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
            self.show_heads();
        }
    }

    /// Clear runtime overrides and re-apply config (Sway `reload`), then re-run lid bindings
    /// so a closed lid keeps its output disabled.
    pub fn reload_outputs(&mut self) {
        self.request_output_reload(true);
        if self.output_mgmt.lid_closed == Some(true) {
            self.handle_switch_trigger("lid:on");
        }
    }
}

#[cfg(test)]
mod tests;
