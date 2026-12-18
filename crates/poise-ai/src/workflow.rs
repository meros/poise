//! Pure-Rust Declarative Multi-Step AI Workflow Runner (`poise_ai::workflow`).
//!
//! Executes structured sequences of compositor operations with:
//! - Up-front capability & workspace-sandbox pre-flight validation (`atomic: true` rejects
//!   unauthorized workflows cleanly before a single mutation occurs).
//! - Automatic `WmHistory` / `WmRollbackToken` checkpointing & rollback on runtime error
//!   (`rollback_on_error: true`).
//! - Structured [`WorkflowRunReport`] with per-step status (`Ok | Failed | Skipped`),
//!   touched workspaces/windows, and optional captured PNG payload references.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::Size;
use poise_wm::{
    AgentAnnotation, PaneConstraint, PaneRole, WindowId, WmCommand, WmState, parse_sway_commands,
    solve_spatial_constraints,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::capabilities::{AgentCapabilities, Capability};
use crate::protocol::{AiBackendError, AiControlBackend, WindowCaptureResult};
use crate::recipe::{WorkspaceRecipe, compile_recipe};
use crate::virtual_input::{
    KeyAction, KeyStroke, PointerAction, VirtualInputCommand, VirtualModifiers,
    VirtualPointerButton, encode_text_to_keystrokes, parse_key_name,
};

const fn default_true() -> bool {
    true
}

/// Declarative multi-step workflow plan executed by `ai.run_workflow` / `poise_run_workflow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// When `true` (default), up-front capability & workspace-sandbox pre-flight validation must
    /// pass for EVERY step before step 0 executes; any violation rejects the whole workflow with
    /// zero partial side effects.
    #[serde(default = "default_true")]
    pub atomic: bool,
    /// When `true` (default), captures a `WmState` + `WmHistory` rollback checkpoint before
    /// executing and restores it automatically if any step fails at runtime.
    #[serde(default = "default_true")]
    pub rollback_on_error: bool,
    #[serde(default)]
    pub steps: Vec<WorkflowStep>,
}

impl Default for WorkflowPlan {
    fn default() -> Self {
        Self {
            name: None,
            atomic: true,
            rollback_on_error: true,
            steps: Vec::new(),
        }
    }
}

/// One typed step inside a [`WorkflowPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkflowStep {
    CreateAgentWorkspace {
        name: String,
        #[serde(default)]
        owner: Option<String>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        height: Option<f32>,
    },
    AssignWindow {
        window_id: u64,
        workspace: String,
    },
    SolveLayout {
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        constraints: Vec<PaneConstraint>,
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        label: Option<String>,
    },
    ApplyRecipe {
        recipe: String,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        target_window: Option<u64>,
    },
    AnnotateWindow {
        window_id: u64,
        #[serde(default)]
        badge: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        owner: Option<String>,
        #[serde(default)]
        tags: Option<BTreeMap<String, String>>,
        #[serde(default)]
        clear: bool,
    },
    ClickWindow {
        window_id: u64,
        x: f64,
        y: f64,
        #[serde(default)]
        button: VirtualPointerButton,
        #[serde(default)]
        action: PointerAction,
    },
    ScrollWindow {
        window_id: u64,
        x: f64,
        y: f64,
        #[serde(default)]
        dx: f64,
        dy: f64,
    },
    SendKey {
        window_id: u64,
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default)]
        action: KeyAction,
    },
    TypeText {
        window_id: u64,
        text: String,
    },
    CaptureWindow {
        window_id: u64,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default = "default_true")]
        include_png: bool,
    },
    PeekWorkspace {
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        style: Option<String>,
    },
    PreviewLayout {
        #[serde(default)]
        commands: Option<Vec<String>>,
        #[serde(default)]
        recipe: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        target_window: Option<u64>,
        #[serde(default)]
        label: Option<String>,
    },
}

impl WorkflowStep {
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::CreateAgentWorkspace { .. } => "create_agent_workspace",
            Self::AssignWindow { .. } => "assign_window",
            Self::SolveLayout { .. } => "solve_layout",
            Self::ApplyRecipe { .. } => "apply_recipe",
            Self::AnnotateWindow { .. } => "annotate_window",
            Self::ClickWindow { .. } => "click_window",
            Self::ScrollWindow { .. } => "scroll_window",
            Self::SendKey { .. } => "send_key",
            Self::TypeText { .. } => "type_text",
            Self::CaptureWindow { .. } => "capture_window",
            Self::PeekWorkspace { .. } => "peek_workspace",
            Self::PreviewLayout { .. } => "preview_layout",
        }
    }

    #[must_use]
    pub const fn required_capability(&self) -> Capability {
        match self {
            Self::CreateAgentWorkspace { .. }
            | Self::AssignWindow { .. }
            | Self::SolveLayout { .. }
            | Self::ApplyRecipe { .. }
            | Self::PreviewLayout { .. } => Capability::ArrangeWindows,
            Self::AnnotateWindow { .. } => Capability::Annotate,
            Self::ClickWindow { .. }
            | Self::ScrollWindow { .. }
            | Self::SendKey { .. }
            | Self::TypeText { .. } => Capability::InjectInput,
            Self::CaptureWindow { .. } => Capability::CaptureWindow,
            Self::PeekWorkspace { .. } => Capability::ReadTree,
        }
    }

    #[must_use]
    pub fn primary_window_id(&self) -> Option<u64> {
        match self {
            Self::AssignWindow { window_id, .. }
            | Self::AnnotateWindow { window_id, .. }
            | Self::ClickWindow { window_id, .. }
            | Self::ScrollWindow { window_id, .. }
            | Self::SendKey { window_id, .. }
            | Self::TypeText { window_id, .. }
            | Self::CaptureWindow { window_id, .. } => Some(*window_id),
            Self::ApplyRecipe { target_window, .. } | Self::PreviewLayout { target_window, .. } => {
                *target_window
            }
            Self::SolveLayout { constraints, .. } => {
                constraints.first().map(|first| first.window_id.raw())
            }
            Self::CreateAgentWorkspace { .. } | Self::PeekWorkspace { .. } => None,
        }
    }

    #[must_use]
    pub fn primary_workspace(&self) -> Option<&str> {
        match self {
            Self::CreateAgentWorkspace { name, .. } => Some(name.as_str()),
            Self::AssignWindow { workspace, .. } => Some(workspace.as_str()),
            Self::SolveLayout { workspace, .. }
            | Self::ApplyRecipe { workspace, .. }
            | Self::PeekWorkspace { workspace, .. }
            | Self::PreviewLayout { workspace, .. } => workspace.as_deref(),
            _ => None,
        }
    }
}

/// Execution outcome of an individual step inside [`WorkflowRunReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepStatus {
    Ok,
    Failed,
    Skipped,
}

/// Captured PNG payload reference produced by a `CaptureWindow` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCaptureRef {
    pub step_index: usize,
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub mime_type: String,
    pub from_frozen_snapshot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
}

/// Structured per-step report entry inside [`WorkflowRunReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStepReport {
    pub index: usize,
    pub step: String,
    pub status: WorkflowStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<WorkflowCaptureRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

/// Structured report returned by `ai.run_workflow` / `poise_run_workflow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunReport {
    pub name: String,
    pub succeeded: bool,
    pub atomic: bool,
    pub rolled_back: bool,
    pub preflight_passed: bool,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub steps: Vec<WorkflowStepReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<WorkflowCaptureRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspaces_touched: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows_touched: Vec<u64>,
}

/// Pre-flight validation error returned before any step executes when `atomic: true`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WorkflowPreflightError {
    #[error("workflow pre-flight denied at step {step_index} ({step}): {reason}")]
    PermissionDenied {
        step_index: usize,
        step: &'static str,
        reason: String,
    },
    #[error("workflow pre-flight invalid step {step_index} ({step}): {reason}")]
    InvalidParams {
        step_index: usize,
        step: &'static str,
        reason: String,
    },
}

fn live_window_workspace_name(wm: &WmState, win: WindowId) -> Option<String> {
    let ws_id = wm.window_workspace(win)?;
    wm.workspaces.get(&ws_id).map(|w| w.name.clone())
}

fn validate_single_step(
    index: usize,
    step: &WorkflowStep,
    caps: &AgentCapabilities,
    wm: &WmState,
    sim_window_ws: &mut BTreeMap<u64, String>,
) -> Result<(), WorkflowPreflightError> {
    let kind = step.kind_name();
    let req_cap = step.required_capability();
    if let Err(reason) = caps.require(req_cap) {
        return Err(WorkflowPreflightError::PermissionDenied {
            step_index: index,
            step: kind,
            reason,
        });
    }

    let check_ws = |ws: &str| -> Result<(), WorkflowPreflightError> {
        caps.require_workspace(ws)
            .map_err(|reason| WorkflowPreflightError::PermissionDenied {
                step_index: index,
                step: kind,
                reason,
            })
    };

    let check_win =
        |win_id: u64, sim: &BTreeMap<u64, String>| -> Result<(), WorkflowPreflightError> {
            if caps.allowed_workspaces.is_none() {
                return Ok(());
            }
            let ws = sim
                .get(&win_id)
                .cloned()
                .or_else(|| live_window_workspace_name(wm, WindowId(win_id)));
            if let Some(ws_name) = ws {
                check_ws(&ws_name)?;
            }
            Ok(())
        };

    match step {
        WorkflowStep::CreateAgentWorkspace { name, .. } => {
            if name.trim().is_empty() {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: "workspace name must not be empty".to_string(),
                });
            }
            check_ws(name)?;
        }
        WorkflowStep::AssignWindow {
            window_id,
            workspace,
        } => {
            if workspace.trim().is_empty() {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: "target workspace name must not be empty".to_string(),
                });
            }
            check_win(*window_id, sim_window_ws)?;
            check_ws(workspace)?;
            sim_window_ws.insert(*window_id, workspace.clone());
        }
        WorkflowStep::SolveLayout {
            workspace,
            constraints,
            ..
        } => {
            if let Some(ws) = workspace.as_deref() {
                check_ws(ws)?;
            } else if let Some(first) = constraints.first() {
                check_win(first.window_id.raw(), sim_window_ws)?;
            } else if caps.allowed_workspaces.is_some()
                && let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|id| wm.workspaces.get(&id))
            {
                check_ws(&active.name)?;
            }
            for c in constraints {
                check_win(c.window_id.raw(), sim_window_ws)?;
            }
        }
        WorkflowStep::ApplyRecipe {
            recipe,
            workspace,
            target_window,
        } => {
            WorkspaceRecipe::parse(recipe).map_err(|e| WorkflowPreflightError::InvalidParams {
                step_index: index,
                step: kind,
                reason: e.to_string(),
            })?;
            if let Some(ws) = workspace.as_deref() {
                check_ws(ws)?;
            } else if caps.allowed_workspaces.is_some()
                && let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|id| wm.workspaces.get(&id))
            {
                check_ws(&active.name)?;
            }
            if let Some(tw) = *target_window {
                check_win(tw, sim_window_ws)?;
            }
        }
        WorkflowStep::AnnotateWindow { window_id, .. } => {
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::ClickWindow {
            window_id, x, y, ..
        } => {
            if !x.is_finite() || !y.is_finite() {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: "click coordinates x and y must be finite".to_string(),
                });
            }
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::ScrollWindow {
            window_id,
            x,
            y,
            dx,
            dy,
        } => {
            if !x.is_finite() || !y.is_finite() || !dx.is_finite() || !dy.is_finite() {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: "scroll coordinates and deltas must be finite".to_string(),
                });
            }
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::SendKey {
            window_id,
            key,
            modifiers,
            ..
        } => {
            parse_key_name(key).map_err(|reason| WorkflowPreflightError::InvalidParams {
                step_index: index,
                step: kind,
                reason,
            })?;
            VirtualModifiers::from_names(modifiers).map_err(|reason| {
                WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason,
                }
            })?;
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::TypeText { window_id, text } => {
            encode_text_to_keystrokes(text).map_err(|reason| {
                WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason,
                }
            })?;
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::CaptureWindow { window_id, .. } => {
            check_win(*window_id, sim_window_ws)?;
        }
        WorkflowStep::PeekWorkspace { workspace, style } => {
            if let Some(ws) = workspace.as_deref() {
                check_ws(ws)?;
            }
            if let Some(st) = style.as_deref()
                && !matches!(
                    st.trim().to_ascii_lowercase().as_str(),
                    "pip" | "card" | "floating" | "split" | "side" | "right"
                )
            {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: format!("invalid peek style `{st}` (expected `pip` or `split`)"),
                });
            }
        }
        WorkflowStep::PreviewLayout {
            commands,
            recipe,
            workspace,
            target_window,
            ..
        } => {
            if commands.is_none() && recipe.is_none() {
                return Err(WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: "preview_layout step requires `commands` or `recipe`".to_string(),
                });
            }
            if let Some(cmds) = commands {
                let joined = cmds.join("; ");
                let parsed = parse_sway_commands(&joined).map_err(|e| {
                    WorkflowPreflightError::InvalidParams {
                        step_index: index,
                        step: kind,
                        reason: format!("command parse error: {e}"),
                    }
                })?;
                for c in &parsed {
                    match c {
                        WmCommand::Exec(_) => {
                            caps.require(Capability::Spawn).map_err(|reason| {
                                WorkflowPreflightError::PermissionDenied {
                                    step_index: index,
                                    step: kind,
                                    reason,
                                }
                            })?;
                        }
                        WmCommand::AnnotateWindow { .. } => {
                            caps.require(Capability::Annotate).map_err(|reason| {
                                WorkflowPreflightError::PermissionDenied {
                                    step_index: index,
                                    step: kind,
                                    reason,
                                }
                            })?;
                        }
                        WmCommand::FocusWorkspace(ws)
                        | WmCommand::FocusWorkspaceNumber(ws)
                        | WmCommand::MoveToWorkspace(ws)
                        | WmCommand::MoveToWorkspaceNumber(ws) => check_ws(ws)?,
                        _ => {}
                    }
                }
            }
            if let Some(r) = recipe.as_deref() {
                WorkspaceRecipe::parse(r).map_err(|e| WorkflowPreflightError::InvalidParams {
                    step_index: index,
                    step: kind,
                    reason: e.to_string(),
                })?;
            }
            if let Some(ws) = workspace.as_deref() {
                check_ws(ws)?;
            }
            if let Some(tw) = *target_window {
                check_win(tw, sim_window_ws)?;
            }
        }
    }

    Ok(())
}

/// Up-front capability & workspace-sandbox pre-flight validation across EVERY step in `plan`.
pub fn validate_workflow_preflight(
    plan: &WorkflowPlan,
    caps: &AgentCapabilities,
    wm: &WmState,
) -> Result<(), WorkflowPreflightError> {
    let mut sim_window_ws: BTreeMap<u64, String> = BTreeMap::new();
    for (idx, step) in plan.steps.iter().enumerate() {
        validate_single_step(idx, step, caps, wm, &mut sim_window_ws)?;
    }
    Ok(())
}

/// Execute a validated [`WorkflowPlan`] against `backend`.
///
/// - When `plan.atomic` is `true`, runs [`validate_workflow_preflight`] up-front and returns
///   `Err(WorkflowPreflightError)` with zero side effects if any step fails authorization or
///   static validation.
/// - When `plan.rollback_on_error` is `true`, captures a [`poise_wm::WmRollbackToken`] before
///   running step 0 and automatically restores `WmState` if any step fails at runtime.
pub fn execute_workflow<B: AiControlBackend>(
    plan: &WorkflowPlan,
    caps: &AgentCapabilities,
    backend: &mut B,
) -> Result<WorkflowRunReport, WorkflowPreflightError> {
    if plan.atomic {
        validate_workflow_preflight(plan, caps, backend.wm())?;
    }

    let workflow_name = plan
        .name
        .clone()
        .unwrap_or_else(|| format!("workflow:{}steps", plan.steps.len()));

    let rollback_token = plan
        .rollback_on_error
        .then(|| backend.capture_rollback_token());

    let mut step_reports: Vec<WorkflowStepReport> = Vec::with_capacity(plan.steps.len());
    let mut captures: Vec<WorkflowCaptureRef> = Vec::new();
    let mut workspaces_set: BTreeSet<String> = BTreeSet::new();
    let mut windows_set: BTreeSet<u64> = BTreeSet::new();
    let mut completed_steps = 0usize;
    let mut failed_at: Option<usize> = None;

    for (idx, step) in plan.steps.iter().enumerate() {
        if failed_at.is_some() {
            step_reports.push(WorkflowStepReport {
                index: idx,
                step: step.kind_name().to_string(),
                status: WorkflowStepStatus::Skipped,
                workspace: step.primary_workspace().map(ToOwned::to_owned),
                window_id: step.primary_window_id(),
                detail: Some("skipped after earlier step failure".to_string()),
                capture: None,
                output: None,
            });
            continue;
        }

        // Even when `atomic == false`, enforce capability & workspace scope per step!
        if !plan.atomic {
            let mut sim = BTreeMap::new();
            if let Err(err) = validate_single_step(idx, step, caps, backend.wm(), &mut sim) {
                step_reports.push(WorkflowStepReport {
                    index: idx,
                    step: step.kind_name().to_string(),
                    status: WorkflowStepStatus::Failed,
                    workspace: step.primary_workspace().map(ToOwned::to_owned),
                    window_id: step.primary_window_id(),
                    detail: Some(err.to_string()),
                    capture: None,
                    output: None,
                });
                failed_at = Some(idx);
                continue;
            }
        }

        match execute_single_step(idx, &workflow_name, step, caps, backend) {
            Ok(outcome) => {
                completed_steps += 1;
                if let Some(ws) = &outcome.workspace {
                    workspaces_set.insert(ws.clone());
                }
                if let Some(wid) = outcome.window_id {
                    windows_set.insert(wid);
                }
                for wid in &outcome.extra_windows {
                    windows_set.insert(*wid);
                }
                if let Some(cap) = outcome.capture.clone() {
                    captures.push(cap);
                }
                step_reports.push(WorkflowStepReport {
                    index: idx,
                    step: step.kind_name().to_string(),
                    status: WorkflowStepStatus::Ok,
                    workspace: outcome.workspace,
                    window_id: outcome.window_id,
                    detail: outcome.detail,
                    capture: outcome.capture,
                    output: outcome.output,
                });
            }
            Err(err_msg) => {
                step_reports.push(WorkflowStepReport {
                    index: idx,
                    step: step.kind_name().to_string(),
                    status: WorkflowStepStatus::Failed,
                    workspace: step.primary_workspace().map(ToOwned::to_owned),
                    window_id: step.primary_window_id(),
                    detail: Some(err_msg),
                    capture: None,
                    output: None,
                });
                failed_at = Some(idx);
            }
        }
    }

    let succeeded = failed_at.is_none();
    let mut rolled_back = false;
    if !succeeded && let Some(token) = rollback_token {
        backend.restore_rollback_token(token, format!("workflow_rollback:{workflow_name}"));
        rolled_back = true;
    }

    Ok(WorkflowRunReport {
        name: workflow_name,
        succeeded,
        atomic: plan.atomic,
        rolled_back,
        preflight_passed: true,
        total_steps: plan.steps.len(),
        completed_steps,
        steps: step_reports,
        captures,
        workspaces_touched: workspaces_set.into_iter().collect(),
        windows_touched: windows_set.into_iter().collect(),
    })
}

struct StepExecOutcome {
    workspace: Option<String>,
    window_id: Option<u64>,
    extra_windows: Vec<u64>,
    detail: Option<String>,
    capture: Option<WorkflowCaptureRef>,
    output: Option<Value>,
}

fn execute_single_step<B: AiControlBackend>(
    index: usize,
    workflow_name: &str,
    step: &WorkflowStep,
    caps: &AgentCapabilities,
    backend: &mut B,
) -> Result<StepExecOutcome, String> {
    match step {
        WorkflowStep::CreateAgentWorkspace {
            name,
            owner,
            width,
            height,
        } => {
            if let Some(existing_id) = backend.wm().find_workspace_by_name(name)
                && !backend.wm().workspaces[&existing_id].kind.is_agent()
            {
                return Err(format!(
                    "workspace `{name}` already exists as a user workspace"
                ));
            }
            let owner = owner.clone().unwrap_or_else(|| "agent".to_string());
            let w = width.unwrap_or(1280.0).max(64.0);
            let h = height.unwrap_or(720.0).max(64.0);
            let _ = backend
                .apply_transaction(
                    format!("{workflow_name}:step{index}:create_agent_workspace:{name}"),
                    vec![WmCommand::CreateAgentWorkspace {
                        name: name.clone(),
                        owner: owner.clone(),
                        width: w,
                        height: h,
                    }],
                )
                .map_err(|e| e.to_string())?;
            let ws_id = backend
                .wm()
                .find_workspace_by_name(name)
                .map_or(0, |id| id.0);
            Ok(StepExecOutcome {
                workspace: Some(name.clone()),
                window_id: None,
                extra_windows: Vec::new(),
                detail: Some(format!("created agent workspace `{name}` ({w}x{h})")),
                capture: None,
                output: Some(json!({
                    "workspace_id": ws_id,
                    "name": name,
                    "owner": owner,
                    "logical_size": Size::new(w, h),
                    "kind": "agent",
                })),
            })
        }
        WorkflowStep::AssignWindow {
            window_id,
            workspace,
        } => {
            let win = WindowId(*window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(format!("window {window_id} not found"));
            }
            if let Some(cur_ws) = live_window_workspace_name(backend.wm(), win) {
                caps.require_workspace(&cur_ws)?;
            }
            caps.require_workspace(workspace)?;
            let tx = backend
                .apply_transaction(
                    format!("{workflow_name}:step{index}:assign_window:{window_id}"),
                    vec![WmCommand::AssignWindowToWorkspace {
                        window: win,
                        workspace: workspace.clone(),
                    }],
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: Some(workspace.clone()),
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!(
                    "assigned window {window_id} to workspace `{workspace}`"
                )),
                capture: None,
                output: Some(json!(tx)),
            })
        }
        WorkflowStep::SolveLayout {
            workspace,
            constraints,
            gap,
            label,
        } => {
            let ws_name = if let Some(explicit) = workspace.clone() {
                explicit
            } else if let Some(first) = constraints.first()
                && let Some(ws) = live_window_workspace_name(backend.wm(), first.window_id)
            {
                ws
            } else if let Some(active_id) = backend.wm().active_workspace_id()
                && let Some(ws) = backend.wm().workspaces.get(&active_id)
            {
                ws.name.clone()
            } else {
                return Err("no active workspace found for solve_layout".to_string());
            };
            caps.require_workspace(&ws_name)?;
            let ws_id = backend
                .wm()
                .find_workspace_by_name(&ws_name)
                .ok_or_else(|| format!("workspace `{ws_name}` not found"))?;

            for c in constraints {
                if !backend.wm().window_to_node.contains_key(&c.window_id) {
                    return Err(format!("window {} not found", c.window_id.raw()));
                }
                if let Some(cur_ws) = live_window_workspace_name(backend.wm(), c.window_id) {
                    caps.require_workspace(&cur_ws)?;
                }
            }

            let mut ws_tiled: Vec<WindowId> = backend
                .wm()
                .window_to_node
                .iter()
                .filter_map(|(&win, &nid)| {
                    let c = backend.wm().containers.get(&nid)?;
                    if c.workspace != ws_id || backend.wm().scratchpad.contains(&nid) {
                        return None;
                    }
                    if c.as_leaf().is_some_and(|m| m.floating) {
                        return None;
                    }
                    Some(win)
                })
                .collect();
            ws_tiled.sort_by_key(|w| w.raw());

            let mut effective = constraints.clone();
            if effective.is_empty() {
                for (i, win) in ws_tiled.into_iter().enumerate() {
                    let role = if i == 0 {
                        PaneRole::Primary
                    } else {
                        PaneRole::Secondary
                    };
                    effective.push(PaneConstraint::new(win, role));
                }
            } else {
                let explicit: BTreeSet<WindowId> = effective.iter().map(|c| c.window_id).collect();
                for win in ws_tiled {
                    if !explicit.contains(&win) {
                        effective.push(PaneConstraint::new(win, PaneRole::Utility));
                    }
                }
            }
            if effective.is_empty() {
                return Err(format!("workspace `{ws_name}` has no windows to solve"));
            }

            let bounds = backend.wm().workspace_area(ws_id);
            let eff_gap = gap.unwrap_or(backend.wm().inner_gap);
            let solved = solve_spatial_constraints(bounds, eff_gap, &effective);
            let tx_label = label
                .clone()
                .unwrap_or_else(|| format!("{workflow_name}:step{index}:solve_layout:{ws_name}"));
            let extra_windows: Vec<u64> = solved
                .placements
                .iter()
                .map(|p| p.window_id.raw())
                .collect();
            let tx = backend
                .apply_transaction(
                    tx_label,
                    vec![WmCommand::ApplySolvedLayout {
                        workspace: ws_name.clone(),
                        layout: solved.clone(),
                    }],
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: Some(ws_name),
                window_id: extra_windows.first().copied(),
                extra_windows,
                detail: Some(format!(
                    "solved {} pane placements",
                    solved.placements.len()
                )),
                capture: None,
                output: Some(json!({
                    "placements": solved.placements.len(),
                    "checkpoint_id": tx.checkpoint_id,
                    "changed": tx.diff.changed,
                })),
            })
        }
        WorkflowStep::ApplyRecipe {
            recipe,
            workspace,
            target_window,
        } => {
            let parsed = WorkspaceRecipe::parse(recipe).map_err(|e| e.to_string())?;
            let plan = compile_recipe(
                backend.wm(),
                parsed,
                workspace.as_deref(),
                target_window.map(WindowId),
            )
            .map_err(|e| e.to_string())?;
            let cmds: Vec<WmCommand> = if caps.annotate {
                plan.commands
            } else {
                plan.commands
                    .into_iter()
                    .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                    .collect()
            };
            let tx = backend
                .apply_transaction(format!("{workflow_name}:step{index}:{}", plan.label), cmds)
                .map_err(|e| e.to_string())?;
            if let Some(pip_win) = plan.pip_window {
                let _ = backend.toggle_pip(Some(pip_win));
            }
            Ok(StepExecOutcome {
                workspace: workspace.clone(),
                window_id: *target_window,
                extra_windows: Vec::new(),
                detail: Some(plan.summary),
                capture: None,
                output: Some(json!(tx)),
            })
        }
        WorkflowStep::AnnotateWindow {
            window_id,
            badge,
            status,
            owner,
            tags,
            clear,
        } => {
            let win = WindowId(*window_id);
            let existing = backend
                .wm()
                .window_annotation(win)
                .cloned()
                .ok_or_else(|| format!("window {window_id} not found"))?;
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let next = if *clear {
                AgentAnnotation::default()
            } else {
                let mut merged = existing;
                if badge.is_some() {
                    merged.badge = badge.clone();
                }
                if status.is_some() {
                    merged.status = status.clone();
                }
                if owner.is_some() {
                    merged.owner = owner.clone();
                }
                if let Some(t) = tags {
                    for (k, v) in t {
                        merged.tags.insert(k.clone(), v.clone());
                    }
                }
                merged
            };
            let _ = backend
                .apply_transaction(
                    format!("{workflow_name}:step{index}:annotate:{window_id}"),
                    vec![WmCommand::AnnotateWindow {
                        window: win,
                        annotation: next.clone(),
                    }],
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!("annotated window {window_id}")),
                capture: None,
                output: Some(json!({ "window_id": window_id, "annotations": next })),
            })
        }
        WorkflowStep::ClickWindow {
            window_id,
            x,
            y,
            button,
            action,
        } => {
            let win = WindowId(*window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(format!("window {window_id} not found"));
            }
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ClickWindow {
                        x: *x,
                        y: *y,
                        button: *button,
                        action: *action,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!("clicked window {window_id} at ({x}, {y})")),
                capture: None,
                output: Some(json!(res)),
            })
        }
        WorkflowStep::ScrollWindow {
            window_id,
            x,
            y,
            dx,
            dy,
        } => {
            let win = WindowId(*window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(format!("window {window_id} not found"));
            }
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ScrollWindow {
                        x: *x,
                        y: *y,
                        dx: *dx,
                        dy: *dy,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!("scrolled window {window_id} by ({dx}, {dy})")),
                capture: None,
                output: Some(json!(res)),
            })
        }
        WorkflowStep::SendKey {
            window_id,
            key,
            modifiers,
            action,
        } => {
            let win = WindowId(*window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(format!("window {window_id} not found"));
            }
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let evdev_code = parse_key_name(key)?;
            let mods = VirtualModifiers::from_names(modifiers)?;
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::SendKey {
                        key: key.clone(),
                        stroke: KeyStroke {
                            evdev_code,
                            modifiers: mods,
                            action: *action,
                        },
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!("sent key `{key}` to window {window_id}")),
                capture: None,
                output: Some(json!(res)),
            })
        }
        WorkflowStep::TypeText { window_id, text } => {
            let win = WindowId(*window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(format!("window {window_id} not found"));
            }
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let strokes = encode_text_to_keystrokes(text)?;
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::TypeText {
                        text: text.clone(),
                        strokes,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!(
                    "typed {} chars into window {window_id}",
                    text.len()
                )),
                capture: None,
                output: Some(json!(res)),
            })
        }
        WorkflowStep::CaptureWindow {
            window_id,
            max_width,
            include_png,
        } => {
            let win = WindowId(*window_id);
            let ws = live_window_workspace_name(backend.wm(), win);
            if let Some(ref w) = ws {
                caps.require_workspace(w)?;
            }
            let cap: WindowCaptureResult = backend
                .capture_window(win, *max_width)
                .map_err(|e: AiBackendError| e.to_string())?;
            let capture_ref = WorkflowCaptureRef {
                step_index: index,
                window_id: cap.window_id,
                width: cap.width,
                height: cap.height,
                original_width: cap.original_width,
                original_height: cap.original_height,
                mime_type: cap.mime_type.clone(),
                from_frozen_snapshot: cap.from_frozen_snapshot,
                png_base64: include_png.then_some(cap.png_base64),
            };
            Ok(StepExecOutcome {
                workspace: ws,
                window_id: Some(*window_id),
                extra_windows: Vec::new(),
                detail: Some(format!(
                    "captured window {window_id} ({}x{})",
                    cap.width, cap.height
                )),
                capture: Some(capture_ref),
                output: Some(json!({
                    "window_id": cap.window_id,
                    "width": cap.width,
                    "height": cap.height,
                    "mime_type": cap.mime_type,
                })),
            })
        }
        WorkflowStep::PeekWorkspace { workspace, style } => {
            if let Some(ws) = workspace.as_deref() {
                caps.require_workspace(ws)?;
            }
            let res = backend
                .peek_workspace(workspace.clone(), style.clone())
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: res.workspace.clone(),
                window_id: None,
                extra_windows: Vec::new(),
                detail: Some(if res.active {
                    format!(
                        "peeking workspace `{}`",
                        res.workspace.as_deref().unwrap_or("")
                    )
                } else {
                    "cleared workspace peek".to_string()
                }),
                capture: None,
                output: Some(json!(res)),
            })
        }
        WorkflowStep::PreviewLayout {
            commands,
            recipe,
            workspace,
            target_window,
            label,
        } => {
            let (lbl, wm_cmds) = if let Some(cmd_list) = commands {
                let parsed = parse_sway_commands(&cmd_list.join("; "))
                    .map_err(|e| format!("command parse error: {e}"))?;
                let lbl = label
                    .clone()
                    .unwrap_or_else(|| format!("{workflow_name}:step{index}:preview"));
                (lbl, parsed)
            } else if let Some(recipe_name) = recipe {
                let parsed = WorkspaceRecipe::parse(recipe_name).map_err(|e| e.to_string())?;
                let plan = compile_recipe(
                    backend.wm(),
                    parsed,
                    workspace.as_deref(),
                    target_window.map(WindowId),
                )
                .map_err(|e| e.to_string())?;
                let lbl = label.clone().unwrap_or(plan.label);
                (lbl, plan.commands)
            } else {
                return Err("preview_layout step requires `commands` or `recipe`".to_string());
            };
            let diff = backend.wm().dry_run_transaction(&wm_cmds);
            let res = backend
                .preview_layout(lbl, wm_cmds, diff)
                .map_err(|e| e.to_string())?;
            Ok(StepExecOutcome {
                workspace: workspace.clone(),
                window_id: *target_window,
                extra_windows: Vec::new(),
                detail: Some(format!("entered layout preview `{}`", res.label)),
                capture: None,
                output: Some(json!(res)),
            })
        }
    }
}
