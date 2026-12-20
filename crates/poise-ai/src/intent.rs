//! Pure-Rust deterministic Natural-Language Spatial Intent Compiler.
//!
//! Compiles plain-English desktop intents against a live [`SemanticDesktopSnapshot`]
//! into typed [`CompiledIntent`] execution plans with zero LLM/network latency,
//! zero regex dependencies, and strict panic-free guarantees under fuzzing.
//!
//! Supported intent families:
//! - **Spatial layouts with weights & edges:** `"put terminal left 60% and browser right"`,
//!   `"tile editor 70% logs 30%"`, `"pin notes right 25%"`, `"put editor top 65% and terminal bottom"`.
//! - **Named profiles & workspace recipes:** `"apply profile deep-code"`, `"switch to pr-review"`,
//!   `"recipe side-by-side"`.
//! - **Agent workspaces, peek & semantic routing:** `"peek agent:runner"`, `"split peek agent:web"`,
//!   `"stop peeking"`, `"route agent-* to agent:sandbox nofocus"`.
//! - **Time travel & transactional undo/redo:** `"undo"`, `"undo 2 steps"`, `"redo"`,
//!   `"scrub timeline"`, `"mark checkpoint before-refactor"`.
//! - **Annotations, modes & capture:** `"tag browser needs_approval"`, `"mark focused working"`,
//!   `"overview"`, `"hud"`, `"capture focused"`, `"focus browser"`.

use std::collections::BTreeSet;

use poise_wm::{LayoutDiff, WindowId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::overlay::{CalloutAccent, CalloutKind};
use crate::recipe::WorkspaceRecipe;
use crate::rules::{FocusPolicy, RuleAction, RuleMatcher, SemanticRule};
use crate::snapshot::{SemanticDesktopSnapshot, SemanticWindow};
use crate::solver::{PaneConstraint, PaneRole, PinnedEdge};

/// Built-in desktop profile names recognized without requiring a profile catalog lookup.
const BUILTIN_PROFILES: &[&str] = &["deep-code", "pr-review", "ai-swarm-watch"];

/// Errors returned when a natural-language intent cannot be compiled against the live desktop.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IntentCompileError {
    #[error("intent text must not be empty")]
    EmptyInput,
    #[error("could not compile intent `{0}`")]
    UnrecognizedIntent(String),
    #[error("no open window matches `{0}`")]
    WindowNotFound(String),
    #[error("missing required argument: {0}")]
    MissingArgument(String),
    #[error("invalid intent parameter: {0}")]
    InvalidParameter(String),
}

/// Constraint-based spatial layout specification compiled from natural language,
/// directly consumable by `ai.solve_layout` / `solve_spatial_constraints`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConstraintLayoutSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub constraints: Vec<PaneConstraint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Typed executable plan produced by [`compile_intent`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntentAction {
    /// Constraint-based spatial layout (`ai.solve_layout`).
    SolveLayout(ConstraintLayoutSpec),
    /// Apply a named desktop context profile (`ai.apply_profile`).
    ApplyProfile {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
    },
    /// Apply a built-in workspace recipe (`ai.apply_recipe`).
    ApplyRecipe {
        recipe: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_window: Option<u64>,
    },
    /// Peek an offscreen agent workspace (`pip` / `split`) or clear active peek (`workspace: None`).
    PeekWorkspace {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<String>,
    },
    /// Register a semantic auto-routing rule (`ai.add_rule`).
    AddRule { rule: SemanticRule },
    /// Undo one or more transactional checkpoints (`ai.undo`).
    Undo { steps: u32 },
    /// Redo one or more transactional checkpoints (`ai.redo`).
    Redo { steps: u32 },
    /// Enter, exit, or toggle Interactive Timeline Scrubbing Mode (`ai.scrub_timeline`).
    ScrubTimeline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
    },
    /// Record an explicit named checkpoint on the session timeline (`ai.timeline_mark`).
    TimelineMark { label: String },
    /// Attach or update structured agent annotation metadata on a matched window.
    AnnotateWindow {
        window_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        #[serde(default)]
        clear: bool,
    },
    /// Toggle Exposé Overview mode (`ai.toggle_overview`).
    ToggleOverview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
    /// Toggle Liquid Glass Agent Command Deck HUD (`ai.toggle_agent_hud`).
    ToggleAgentHud {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
    /// Capture a matched window to PNG (`poise.capture_window`).
    CaptureWindow {
        window_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<u32>,
    },
    /// Focus a matched window (`poise.focus_window`).
    FocusWindow { window_id: u64 },
    /// Enable or disable Spotlight Focus Dimming (`ai.set_spotlight`).
    SetSpotlight {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dim_opacity: Option<f32>,
        #[serde(default)]
        focus_windows: Vec<u64>,
    },
    /// Clear active spatial callouts globally or for a single window (`ai.clear_callouts`).
    ClearCallouts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
    },
    /// Place a spatial callout on a matched window (`ai.set_callouts`).
    AddCallout {
        window_id: u64,
        callout_kind: CalloutKind,
        accent: CalloutAccent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Stop the currently active guided walkthrough (`ai.stop_walkthrough`).
    StopWalkthrough,
    /// Enable or disable Human-Priority Focus Guard (`ai.set_focus_guard`).
    SetFocusGuard {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_ms: Option<u64>,
    },
    /// List human-in-the-loop approval requests (`ai.list_approvals`).
    ListApprovals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// Approve a pending human-in-the-loop request (`ai.approve_request`).
    ApproveRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Reject a pending human-in-the-loop request (`ai.reject_request`).
    RejectRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl IntentAction {
    /// Whether this action represents a spatial workspace arrangement capable of Ghost Layout Preview.
    #[must_use]
    pub const fn supports_spatial_preview(&self) -> bool {
        matches!(
            self,
            Self::SolveLayout(_) | Self::ApplyProfile { .. } | Self::ApplyRecipe { .. }
        )
    }
}

/// Deterministic compiled natural-language intent ready for dry-run, ghost preview, or execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledIntent {
    pub summary: String,
    pub confidence: f32,
    pub matched_windows: Vec<u64>,
    pub plan: IntentAction,
}

/// Request parameters for `ai.compile_intent` / `poise_run_intent`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileIntentParams {
    pub text: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub preview: bool,
    /// When omitted (`None`), executes live iff `!dry_run && !preview`.
    /// When explicitly `Some(false)` with `!preview`, performs a side-effect-free dry run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute: Option<bool>,
}

/// Structured result returned by `ai.compile_intent` / `poise_run_intent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompileIntentResult {
    pub text: String,
    pub compiled: CompiledIntent,
    pub dry_run: bool,
    pub preview: bool,
    pub executed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<LayoutDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

/// Structured result returned by `ai.toggle_command_palette` / `poise_toggle_command_palette`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandPaletteResult {
    pub active: bool,
    pub composition_mode: String,
    pub query: String,
    pub suggestion_count: usize,
    pub selected_index: usize,
    pub has_spatial_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_summary: Option<String>,
}

/// Compile a natural-language desktop intent against a live [`SemanticDesktopSnapshot`].
pub fn compile_intent(
    text: &str,
    snapshot: &SemanticDesktopSnapshot,
) -> Result<CompiledIntent, IntentCompileError> {
    compile_intent_with_profiles(text, snapshot, &[])
}

/// Compile a natural-language desktop intent against a live [`SemanticDesktopSnapshot`]
/// and an optional list of custom saved desktop profile names.
pub fn compile_intent_with_profiles(
    text: &str,
    snapshot: &SemanticDesktopSnapshot,
    known_profiles: &[String],
) -> Result<CompiledIntent, IntentCompileError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(IntentCompileError::EmptyInput);
    }

    let raw_tokens = tokenize_intent(trimmed);
    if raw_tokens.is_empty() {
        return Err(IntentCompileError::EmptyInput);
    }
    let lower: Vec<String> = raw_tokens.iter().map(|t| t.to_ascii_lowercase()).collect();
    let lref: Vec<&str> = lower.iter().map(String::as_str).collect();

    // 1. Time travel & undo/redo
    if let Some(res) = try_compile_time_travel(&raw_tokens, &lref)? {
        return Ok(res);
    }

    // 2. Agent workspaces, peek & semantic routing
    if let Some(res) = try_compile_peek_and_routing(&raw_tokens, &lref, snapshot)? {
        return Ok(res);
    }

    // 3. Profiles & recipes
    if let Some(res) = try_compile_profile_or_recipe(&raw_tokens, &lref, known_profiles)? {
        return Ok(res);
    }

    // 4. Modes (overview, hud) & capture
    if let Some(res) = try_compile_modes_and_capture(&raw_tokens, &lref, snapshot)? {
        return Ok(res);
    }

    // 4b. Spotlight dimming, spatial callouts & walkthrough stop
    if let Some(res) = try_compile_overlays_and_spotlight(&raw_tokens, &lref, snapshot)? {
        return Ok(res);
    }

    // 4c. Human-Priority Focus Guard & Approval Queue intents
    if let Some(res) = try_compile_approvals_and_focus_guard(&raw_tokens, &lref)? {
        return Ok(res);
    }

    // 5. Annotations (`tag <win> <status>`, `mark <win> <status>`)
    if let Some(res) = try_compile_annotation(&raw_tokens, &lref, snapshot)? {
        return Ok(res);
    }

    // 6. Spatial layout compilation (`put ...`, `tile ...`, `pin ...`, `split ...`, `place ...`)
    if let Some(res) = try_compile_spatial_layout(&raw_tokens, &lref, snapshot)? {
        return Ok(res);
    }

    // 7. Focus window (`focus <target>`)
    if matches!(lref.first().copied(), Some("focus" | "activate")) && lref.len() >= 2 {
        let query = raw_tokens[1..].join(" ");
        let (win_id, conf) = resolve_window(snapshot, &query, &BTreeSet::new())
            .ok_or_else(|| IntentCompileError::WindowNotFound(query.clone()))?;
        return Ok(CompiledIntent {
            summary: format!("Focus window #{win_id} (`{query}`)"),
            confidence: conf,
            matched_windows: vec![win_id],
            plan: IntentAction::FocusWindow { window_id: win_id },
        });
    }

    Err(IntentCompileError::UnrecognizedIntent(trimmed.to_string()))
}

// ---------------------------------------------------------------------------
// Tokenization
// ---------------------------------------------------------------------------

fn tokenize_intent(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;

    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            Some(_) => cur.push(ch),
            None => match ch {
                '"' | '\'' => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                    quote = Some(ch);
                }
                ',' | ';' => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

// ---------------------------------------------------------------------------
// 1. Time travel & undo/redo
// ---------------------------------------------------------------------------

fn try_compile_time_travel(
    raw: &[String],
    lower: &[&str],
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    match lower {
        ["undo"] => Ok(Some(CompiledIntent {
            summary: "Undo 1 step".to_string(),
            confidence: 1.0,
            matched_windows: Vec::new(),
            plan: IntentAction::Undo { steps: 1 },
        })),
        ["undo", n] | ["undo", n, "step" | "steps" | "time" | "times"] => {
            let steps = parse_step_count(n)?;
            Ok(Some(CompiledIntent {
                summary: format!("Undo {steps} {}", if steps == 1 { "step" } else { "steps" }),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::Undo { steps },
            }))
        }
        ["redo"] => Ok(Some(CompiledIntent {
            summary: "Redo 1 step".to_string(),
            confidence: 1.0,
            matched_windows: Vec::new(),
            plan: IntentAction::Redo { steps: 1 },
        })),
        ["redo", n] | ["redo", n, "step" | "steps" | "time" | "times"] => {
            let steps = parse_step_count(n)?;
            Ok(Some(CompiledIntent {
                summary: format!("Redo {steps} {}", if steps == 1 { "step" } else { "steps" }),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::Redo { steps },
            }))
        }
        ["scrub", "timeline"]
        | ["timeline", "scrub"]
        | ["open", "timeline"]
        | ["time", "travel"]
        | ["timeline"] => Ok(Some(CompiledIntent {
            summary: "Enter Interactive Timeline Scrubbing Mode".to_string(),
            confidence: 0.98,
            matched_windows: Vec::new(),
            plan: IntentAction::ScrubTimeline {
                enabled: Some(true),
                seq: None,
            },
        })),
        ["close", "timeline"] | ["exit", "timeline"] | ["stop", "scrubbing"] => {
            Ok(Some(CompiledIntent {
                summary: "Exit Interactive Timeline Scrubbing Mode".to_string(),
                confidence: 0.98,
                matched_windows: Vec::new(),
                plan: IntentAction::ScrubTimeline {
                    enabled: Some(false),
                    seq: None,
                },
            }))
        }
        ["toggle", "timeline"] => Ok(Some(CompiledIntent {
            summary: "Toggle Interactive Timeline Scrubbing Mode".to_string(),
            confidence: 0.98,
            matched_windows: Vec::new(),
            plan: IntentAction::ScrubTimeline {
                enabled: None,
                seq: None,
            },
        })),
        ["scrub", "timeline", n] | ["timeline", "scrub", n] => {
            let seq = n
                .trim_start_matches('#')
                .parse::<u64>()
                .map_err(|_| IntentCompileError::InvalidParameter(format!("invalid seq `{n}`")))?;
            Ok(Some(CompiledIntent {
                summary: format!("Scrub timeline to keyframe #{seq}"),
                confidence: 0.98,
                matched_windows: Vec::new(),
                plan: IntentAction::ScrubTimeline {
                    enabled: Some(true),
                    seq: Some(seq),
                },
            }))
        }
        ["mark", "checkpoint", ..]
        | ["timeline", "mark", ..]
        | ["checkpoint", ..]
        | ["save", "checkpoint", ..] => {
            let start = if matches!(lower[0], "checkpoint") {
                1
            } else {
                2
            };
            if raw.len() <= start {
                return Err(IntentCompileError::MissingArgument(
                    "checkpoint label".to_string(),
                ));
            }
            let label = raw[start..].join("-");
            Ok(Some(CompiledIntent {
                summary: format!("Mark timeline checkpoint `{label}`"),
                confidence: 0.98,
                matched_windows: Vec::new(),
                plan: IntentAction::TimelineMark { label },
            }))
        }
        _ => Ok(None),
    }
}

fn parse_step_count(raw: &str) -> Result<u32, IntentCompileError> {
    let n = raw
        .parse::<u32>()
        .map_err(|_| IntentCompileError::InvalidParameter(format!("invalid step count `{raw}`")))?;
    if n == 0 {
        return Err(IntentCompileError::InvalidParameter(
            "step count must be >= 1".to_string(),
        ));
    }
    Ok(n.min(64))
}

// ---------------------------------------------------------------------------
// 2. Agent workspaces, peek & semantic routing
// ---------------------------------------------------------------------------

fn try_compile_peek_and_routing(
    raw: &[String],
    lower: &[&str],
    snapshot: &SemanticDesktopSnapshot,
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    // Stop peeking
    if matches!(
        lower,
        ["stop", "peeking"]
            | ["stop", "peek"]
            | ["unpeek"]
            | ["clear", "peek"]
            | ["hide", "peek"]
            | ["peek", "off" | "stop" | "clear" | "none"]
    ) {
        return Ok(Some(CompiledIntent {
            summary: "Clear active Agent Peek overlay".to_string(),
            confidence: 1.0,
            matched_windows: Vec::new(),
            plan: IntentAction::PeekWorkspace {
                workspace: None,
                style: None,
            },
        }));
    }

    // Split / PiP peek
    if matches!(
        lower.first().copied(),
        Some("peek") | Some("split") | Some("pip")
    ) {
        let mut style: Option<&'static str> = None;
        let mut ws_idx: Option<usize> = None;

        if lower[0] == "peek" {
            let mut i = 1;
            if lower.get(i).copied() == Some("workspace") {
                i += 1;
            }
            if let Some(&tok) = lower.get(i)
                && matches!(tok, "split" | "pip")
            {
                style = Some(if tok == "split" { "split" } else { "pip" });
                i += 1;
            }
            if lower.get(i).copied() == Some("workspace") {
                i += 1;
            }
            if i < raw.len() {
                ws_idx = Some(i);
                if let Some(&after) = lower.get(i + 1)
                    && matches!(after, "split" | "pip")
                {
                    style = Some(if after == "split" { "split" } else { "pip" });
                }
            }
        } else if lower.len() >= 3 && lower[1] == "peek" {
            style = Some(if lower[0] == "split" { "split" } else { "pip" });
            let mut i = 2;
            if lower.get(i).copied() == Some("workspace") {
                i += 1;
            }
            if i < raw.len() {
                ws_idx = Some(i);
            }
        }

        if let Some(idx) = ws_idx {
            let requested = raw[idx].clone();
            let resolved_ws = resolve_workspace_name(snapshot, &requested);
            let style_str = style.unwrap_or("pip").to_string();
            let conf = if snapshot.workspaces.iter().any(|w| w.name == resolved_ws) {
                0.98
            } else {
                0.86
            };
            return Ok(Some(CompiledIntent {
                summary: format!("Peek workspace `{resolved_ws}` ({style_str})"),
                confidence: conf,
                matched_windows: Vec::new(),
                plan: IntentAction::PeekWorkspace {
                    workspace: Some(resolved_ws),
                    style: Some(style_str),
                },
            }));
        } else if lower[0] == "peek" {
            return Err(IntentCompileError::MissingArgument(
                "workspace name to peek".to_string(),
            ));
        }
    }

    // Semantic auto-routing: `route <pattern> to <workspace> [nofocus|peek|focus]`
    if lower[0] == "route" {
        let mut idx = 1;
        if matches!(lower.get(idx).copied(), Some("app" | "window" | "windows")) {
            idx += 1;
        }
        let Some(to_pos) = lower.iter().position(|&t| t == "to") else {
            return Err(IntentCompileError::MissingArgument(
                "routing target (`to <workspace>`)".to_string(),
            ));
        };
        if to_pos <= idx || to_pos + 1 >= raw.len() {
            return Err(IntentCompileError::MissingArgument(
                "pattern and target workspace".to_string(),
            ));
        }
        let pattern = raw[idx..to_pos].join(" ");
        let target_ws = raw[to_pos + 1].clone();
        let mut focus_policy = FocusPolicy::Focus;
        for &opt in &lower[(to_pos + 2)..] {
            if let Some(parsed) = FocusPolicy::parse(opt) {
                focus_policy = parsed;
            } else if opt == "no" {
                // Handle split `"no focus"`
                focus_policy = FocusPolicy::NoFocus;
            }
        }

        let auto_create_agent_workspace = target_ws.starts_with("agent:")
            || target_ws.starts_with("agent-")
            || target_ws.starts_with("agent_");
        let rule_id = format!(
            "intent-route-{}-to-{}",
            sanitize_slug(&pattern),
            sanitize_slug(&target_ws)
        );
        let rule = SemanticRule {
            id: rule_id,
            description: Some(format!(
                "Route `{pattern}` to `{target_ws}` ({})",
                focus_policy.as_str()
            )),
            matcher: RuleMatcher {
                app_id_glob: Some(pattern.clone()),
                title_contains: None,
                initial_only: true,
            },
            action: RuleAction {
                assign_workspace: Some(target_ws.clone()),
                auto_create_agent_workspace,
                floating: None,
                mark: None,
                annotation: None,
                focus_policy,
            },
            priority: 10,
        };
        return Ok(Some(CompiledIntent {
            summary: format!(
                "Add semantic route `{pattern}` -> `{target_ws}` ({})",
                focus_policy.as_str()
            ),
            confidence: 0.96,
            matched_windows: Vec::new(),
            plan: IntentAction::AddRule { rule },
        }));
    }

    Ok(None)
}

fn resolve_workspace_name(snapshot: &SemanticDesktopSnapshot, requested: &str) -> String {
    if let Some(ws) = snapshot
        .workspaces
        .iter()
        .find(|w| w.name.eq_ignore_ascii_case(requested))
    {
        return ws.name.clone();
    }
    requested.to_string()
}

fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | ':' | '*') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "rule".to_string()
    } else {
        trimmed.chars().take(32).collect()
    }
}

// ---------------------------------------------------------------------------
// 3. Profiles & recipes
// ---------------------------------------------------------------------------

fn try_compile_profile_or_recipe(
    raw: &[String],
    lower: &[&str],
    known_profiles: &[String],
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    // Explicit profile commands: `apply profile <name>`, `use profile <name>`, `profile <name>`, `switch to profile <name>`
    match lower {
        ["apply" | "use" | "load" | "activate", "profile", ..] => {
            if raw.len() < 3 {
                return Err(IntentCompileError::MissingArgument(
                    "profile name".to_string(),
                ));
            }
            let name = normalize_kebab(&raw[2..]);
            return Ok(Some(build_profile_intent(name, known_profiles)));
        }
        ["switch", "to", "profile", ..] => {
            if raw.len() < 4 {
                return Err(IntentCompileError::MissingArgument(
                    "profile name".to_string(),
                ));
            }
            let name = normalize_kebab(&raw[3..]);
            return Ok(Some(build_profile_intent(name, known_profiles)));
        }
        ["profile", ..] if raw.len() >= 2 => {
            let name = normalize_kebab(&raw[1..]);
            return Ok(Some(build_profile_intent(name, known_profiles)));
        }
        _ => {}
    }

    // Explicit recipe commands: `recipe <name>`, `apply recipe <name>`, `use recipe <name>`
    match lower {
        ["apply" | "use" | "run", "recipe", ..] => {
            if raw.len() < 3 {
                return Err(IntentCompileError::MissingArgument(
                    "recipe name".to_string(),
                ));
            }
            let candidate = normalize_kebab(&raw[2..]);
            let parsed = WorkspaceRecipe::parse(&candidate)
                .map_err(|e| IntentCompileError::InvalidParameter(e.to_string()))?;
            return Ok(Some(build_recipe_intent(parsed)));
        }
        ["recipe", ..] => {
            if raw.len() < 2 {
                return Err(IntentCompileError::MissingArgument(
                    "recipe name".to_string(),
                ));
            }
            let candidate = normalize_kebab(&raw[1..]);
            let parsed = WorkspaceRecipe::parse(&candidate)
                .map_err(|e| IntentCompileError::InvalidParameter(e.to_string()))?;
            return Ok(Some(build_recipe_intent(parsed)));
        }
        _ => {}
    }

    // Shorthand: `switch to <profile-or-recipe>`
    if lower.len() >= 3 && lower[0] == "switch" && lower[1] == "to" {
        let candidate = normalize_kebab(&raw[2..]);
        if let Ok(recipe) = WorkspaceRecipe::parse(&candidate) {
            return Ok(Some(build_recipe_intent(recipe)));
        }
        return Ok(Some(build_profile_intent(candidate, known_profiles)));
    }

    // Bare recipe or built-in/known profile name (e.g. `"side-by-side"`, `"deep-code"`, `"pr-review"`)
    let joined = normalize_kebab(raw);
    if let Ok(recipe) = WorkspaceRecipe::parse(&joined) {
        return Ok(Some(build_recipe_intent(recipe)));
    }
    if is_known_profile(&joined, known_profiles) {
        return Ok(Some(build_profile_intent(joined, known_profiles)));
    }

    Ok(None)
}

fn normalize_kebab(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|t| t.trim().to_ascii_lowercase().replace('_', "-"))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn is_known_profile(name: &str, known_profiles: &[String]) -> bool {
    BUILTIN_PROFILES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
        || known_profiles.iter().any(|p| p.eq_ignore_ascii_case(name))
}

fn build_profile_intent(name: String, known_profiles: &[String]) -> CompiledIntent {
    let conf = if is_known_profile(&name, known_profiles) {
        0.98
    } else {
        0.88
    };
    CompiledIntent {
        summary: format!("Apply desktop profile `{name}`"),
        confidence: conf,
        matched_windows: Vec::new(),
        plan: IntentAction::ApplyProfile {
            name,
            workspace: None,
        },
    }
}

fn build_recipe_intent(recipe: WorkspaceRecipe) -> CompiledIntent {
    let name = recipe.name().to_string();
    CompiledIntent {
        summary: format!("Apply workspace recipe `{name}`"),
        confidence: 0.98,
        matched_windows: Vec::new(),
        plan: IntentAction::ApplyRecipe {
            recipe: name,
            workspace: None,
            target_window: None,
        },
    }
}

// ---------------------------------------------------------------------------
// 4. Modes & capture
// ---------------------------------------------------------------------------

fn try_compile_modes_and_capture(
    raw: &[String],
    lower: &[&str],
    snapshot: &SemanticDesktopSnapshot,
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    match lower {
        ["overview"] | ["toggle", "overview"] | ["expose"] => {
            return Ok(Some(CompiledIntent {
                summary: "Toggle Exposé Overview mode".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleOverview { enabled: None },
            }));
        }
        ["open" | "show" | "enter", "overview"] => {
            return Ok(Some(CompiledIntent {
                summary: "Open Exposé Overview mode".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleOverview {
                    enabled: Some(true),
                },
            }));
        }
        ["close" | "hide" | "exit", "overview"] => {
            return Ok(Some(CompiledIntent {
                summary: "Close Exposé Overview mode".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleOverview {
                    enabled: Some(false),
                },
            }));
        }
        ["hud"] | ["agent", "hud"] | ["toggle", "hud"] | ["toggle", "agent", "hud"] => {
            return Ok(Some(CompiledIntent {
                summary: "Toggle Liquid Glass Agent Command Deck HUD".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleAgentHud { enabled: None },
            }));
        }
        ["open" | "show" | "enter", "hud"] | ["open" | "show" | "enter", "agent", "hud"] => {
            return Ok(Some(CompiledIntent {
                summary: "Open Liquid Glass Agent Command Deck HUD".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleAgentHud {
                    enabled: Some(true),
                },
            }));
        }
        ["close" | "hide" | "exit", "hud"] | ["close" | "hide" | "exit", "agent", "hud"] => {
            return Ok(Some(CompiledIntent {
                summary: "Close Liquid Glass Agent Command Deck HUD".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ToggleAgentHud {
                    enabled: Some(false),
                },
            }));
        }
        _ => {}
    }

    if matches!(lower.first().copied(), Some("capture" | "screenshot")) {
        let query = if raw.len() >= 2 {
            raw[1..].join(" ")
        } else {
            "focused".to_string()
        };
        let (win_id, conf) = resolve_window(snapshot, &query, &BTreeSet::new())
            .ok_or_else(|| IntentCompileError::WindowNotFound(query.clone()))?;
        return Ok(Some(CompiledIntent {
            summary: format!("Capture window #{win_id} (`{query}`)"),
            confidence: conf,
            matched_windows: vec![win_id],
            plan: IntentAction::CaptureWindow {
                window_id: win_id,
                max_width: None,
            },
        }));
    }

    Ok(None)
}

// ---------------------------------------------------------------------------
// 4b. Spotlight Focus Dimming, Spatial Callouts & Walkthrough Controls
// ---------------------------------------------------------------------------

fn parse_duration_ms(raw: &str) -> Option<u64> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(ms) = lower.strip_suffix("ms") {
        return ms.parse::<u64>().ok();
    }
    if let Some(secs) = lower.strip_suffix('s') {
        return secs.parse::<u64>().ok().map(|s| s.saturating_mul(1_000));
    }
    lower.parse::<u64>().ok()
}

fn try_compile_approvals_and_focus_guard(
    raw: &[String],
    lower: &[&str],
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    // Enable Focus Guard:
    // "enable focus guard", "enable focus guard 3000ms", "focus guard on", "turn on focus guard"
    match lower {
        ["enable" | "start" | "activate", "focus", "guard"]
        | ["focus", "guard", "on" | "enable" | "enabled"]
        | ["turn", "on", "focus", "guard"] => {
            return Ok(Some(CompiledIntent {
                summary: "Enable Human-Priority Focus Guard".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::SetFocusGuard {
                    enabled: true,
                    cooldown_ms: None,
                },
            }));
        }
        ["enable" | "start" | "activate", "focus", "guard", dur]
        | ["focus", "guard", "on" | "enable", dur] => {
            if let Some(ms) = parse_duration_ms(dur) {
                return Ok(Some(CompiledIntent {
                    summary: format!("Enable Human-Priority Focus Guard ({ms}ms cooldown)"),
                    confidence: 1.0,
                    matched_windows: Vec::new(),
                    plan: IntentAction::SetFocusGuard {
                        enabled: true,
                        cooldown_ms: Some(ms),
                    },
                }));
            }
        }
        ["disable" | "stop" | "deactivate", "focus", "guard"]
        | ["focus", "guard", "off" | "disable" | "disabled"]
        | ["turn", "off", "focus", "guard"] => {
            return Ok(Some(CompiledIntent {
                summary: "Disable Human-Priority Focus Guard".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::SetFocusGuard {
                    enabled: false,
                    cooldown_ms: None,
                },
            }));
        }
        ["list" | "show", "approvals"] | ["approvals"] => {
            return Ok(Some(CompiledIntent {
                summary: "List human-in-the-loop approval requests".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ListApprovals { status: None },
            }));
        }
        ["pending", "approvals"]
        | ["list" | "show", "pending", "approvals"]
        | ["list" | "show", "approvals", "pending"] => {
            return Ok(Some(CompiledIntent {
                summary: "List pending approval requests".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ListApprovals {
                    status: Some("pending".to_string()),
                },
            }));
        }
        ["approve"]
        | ["approve", "pending" | "latest" | "next" | "request"]
        | ["approve", "pending" | "latest", "request"] => {
            return Ok(Some(CompiledIntent {
                summary: "Approve latest pending request".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ApproveRequest { id: None },
            }));
        }
        ["approve", _] => {
            let req_id = raw[1].clone();
            return Ok(Some(CompiledIntent {
                summary: format!("Approve request `{req_id}`"),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ApproveRequest { id: Some(req_id) },
            }));
        }
        ["approve", "request", _] => {
            let req_id = raw[2].clone();
            return Ok(Some(CompiledIntent {
                summary: format!("Approve request `{req_id}`"),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::ApproveRequest { id: Some(req_id) },
            }));
        }
        ["reject" | "deny"]
        | ["reject" | "deny", "pending" | "latest" | "next" | "request"]
        | ["reject" | "deny", "pending" | "latest", "request"] => {
            return Ok(Some(CompiledIntent {
                summary: "Reject latest pending request".to_string(),
                confidence: 1.0,
                matched_windows: Vec::new(),
                plan: IntentAction::RejectRequest {
                    id: None,
                    reason: None,
                },
            }));
        }
        _ => {}
    }

    if matches!(lower.first().copied(), Some("reject" | "deny")) && raw.len() >= 2 {
        let (target_id, reason_start) = if matches!(lower[1], "pending" | "latest" | "next") {
            let start = if lower.get(2).copied() == Some("request") {
                3
            } else {
                2
            };
            (None, start)
        } else if lower[1] == "request" && raw.len() >= 3 {
            (Some(raw[2].clone()), 3)
        } else {
            (Some(raw[1].clone()), 2)
        };
        let reason = if raw.len() > reason_start {
            Some(raw[reason_start..].join(" "))
        } else {
            None
        };
        let summary = match &target_id {
            Some(id) => format!("Reject request `{id}`"),
            None => "Reject latest pending request".to_string(),
        };
        return Ok(Some(CompiledIntent {
            summary,
            confidence: 1.0,
            matched_windows: Vec::new(),
            plan: IntentAction::RejectRequest {
                id: target_id,
                reason,
            },
        }));
    }

    Ok(None)
}

fn try_compile_overlays_and_spotlight(
    raw: &[String],
    lower: &[&str],
    snapshot: &SemanticDesktopSnapshot,
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    let first = *lower.first().unwrap_or(&"");
    let second = lower.get(1).copied().unwrap_or("");

    // Clear/disable spotlight: "clear spotlight", "unspotlight", "spotlight off",
    // "disable spotlight", "stop spotlight", "reset spotlight".
    if first == "unspotlight"
        || (matches!(
            first,
            "clear" | "disable" | "stop" | "reset" | "hide" | "end"
        ) && second == "spotlight")
        || (first == "spotlight"
            && matches!(
                second,
                "off" | "clear" | "disable" | "stop" | "reset" | "none"
            ))
    {
        return Ok(Some(CompiledIntent {
            summary: "Disable spotlight focus dimming".to_string(),
            confidence: 0.99,
            matched_windows: Vec::new(),
            plan: IntentAction::SetSpotlight {
                enabled: false,
                dim_opacity: None,
                focus_windows: Vec::new(),
            },
        }));
    }

    // Stop active walkthrough: "stop walkthrough", "end walkthrough", "clear walkthrough".
    if matches!(first, "stop" | "end" | "clear" | "cancel" | "exit")
        && matches!(second, "walkthrough" | "guide" | "tour")
    {
        return Ok(Some(CompiledIntent {
            summary: "Stop active guided walkthrough".to_string(),
            confidence: 0.98,
            matched_windows: Vec::new(),
            plan: IntentAction::StopWalkthrough,
        }));
    }

    // Clear spatial callouts: "clear callouts", "clear overlays", "clear callouts on terminal",
    // "clear terminal callouts", "remove callouts", "hide callouts".
    if matches!(first, "clear" | "remove" | "hide" | "reset")
        && (matches!(second, "callout" | "callouts" | "overlay" | "overlays")
            || lower
                .last()
                .is_some_and(|&t| matches!(t, "callout" | "callouts" | "overlay" | "overlays")))
    {
        let mut target_tokens: Vec<&str> = Vec::new();
        if matches!(second, "callout" | "callouts" | "overlay" | "overlays") {
            let mut idx = 2;
            if matches!(lower.get(idx).copied(), Some("on" | "for" | "in" | "from")) {
                idx += 1;
            }
            for t in &raw[idx..] {
                target_tokens.push(t.as_str());
            }
        } else if raw.len() >= 3 {
            // e.g. "clear terminal callouts"
            for t in &raw[1..raw.len() - 1] {
                if !matches!(t.to_ascii_lowercase().as_str(), "all" | "the") {
                    target_tokens.push(t.as_str());
                }
            }
        }
        if target_tokens.is_empty()
            || (target_tokens.len() == 1 && target_tokens[0].eq_ignore_ascii_case("all"))
        {
            return Ok(Some(CompiledIntent {
                summary: "Clear all spatial callouts".to_string(),
                confidence: 0.98,
                matched_windows: Vec::new(),
                plan: IntentAction::ClearCallouts { window_id: None },
            }));
        }
        let query = target_tokens.join(" ");
        let (win_id, conf) = resolve_window(snapshot, &query, &BTreeSet::new())
            .ok_or_else(|| IntentCompileError::WindowNotFound(query.clone()))?;
        return Ok(Some(CompiledIntent {
            summary: format!("Clear spatial callouts on window #{win_id} (`{query}`)"),
            confidence: conf,
            matched_windows: vec![win_id],
            plan: IntentAction::ClearCallouts {
                window_id: Some(win_id),
            },
        }));
    }

    // Spotlight windows: "spotlight focused", "spotlight terminal",
    // "spotlight terminal and browser", "spotlight editor 70%".
    if first == "spotlight" {
        if raw.len() < 2 {
            // Default bare "spotlight" to the currently focused window.
            let (win_id, conf) = resolve_window(snapshot, "focused", &BTreeSet::new())
                .ok_or_else(|| IntentCompileError::WindowNotFound("focused".to_string()))?;
            return Ok(Some(CompiledIntent {
                summary: format!("Spotlight focused window #{win_id}"),
                confidence: conf,
                matched_windows: vec![win_id],
                plan: IntentAction::SetSpotlight {
                    enabled: true,
                    dim_opacity: None,
                    focus_windows: vec![win_id],
                },
            }));
        }

        // Extract optional trailing dim opacity (e.g. "70%" or "dim 0.75").
        let mut dim_opacity: Option<f32> = None;
        let mut end = raw.len();
        if end >= 3 && matches!(lower[end - 2], "dim" | "opacity") {
            if let Some(op) = parse_dim_opacity(lower[end - 1]) {
                dim_opacity = Some(op);
                end -= 2;
            }
        } else if end >= 3
            && lower[end - 1].ends_with('%')
            && let Some(op) = parse_dim_opacity(lower[end - 1])
        {
            dim_opacity = Some(op);
            end -= 1;
        }

        let start = if matches!(lower.get(1).copied(), Some("on" | "window" | "windows")) && end > 2
        {
            2
        } else {
            1
        };

        // Split clauses by `and` / `+` / `,` so "spotlight terminal and browser" works cleanly.
        let mut clauses: Vec<Vec<String>> = Vec::new();
        let mut cur: Vec<String> = Vec::new();
        for (raw_tok, low_tok) in raw[start..end].iter().zip(&lower[start..end]) {
            if matches!(*low_tok, "and" | "+" | "&") {
                if !cur.is_empty() {
                    clauses.push(std::mem::take(&mut cur));
                }
            } else {
                cur.push(raw_tok.clone());
            }
        }
        if !cur.is_empty() {
            clauses.push(cur);
        }
        if clauses.is_empty() {
            return Err(IntentCompileError::MissingArgument(
                "spotlight target window".to_string(),
            ));
        }

        let mut used = BTreeSet::new();
        let mut matched = Vec::new();
        let mut min_conf = 1.0_f32;
        for clause in clauses {
            let query = clause.join(" ");
            let (win_id, conf) = resolve_window(snapshot, &query, &used)
                .ok_or_else(|| IntentCompileError::WindowNotFound(query.clone()))?;
            used.insert(win_id);
            matched.push(win_id);
            min_conf = min_conf.min(conf);
        }
        let ids_str = matched
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(Some(CompiledIntent {
            summary: format!("Spotlight {ids_str}"),
            confidence: min_conf.clamp(0.0, 1.0),
            matched_windows: matched.clone(),
            plan: IntentAction::SetSpotlight {
                enabled: true,
                dim_opacity,
                focus_windows: matched,
            },
        }));
    }

    // Quick spatial callout intents: "highlight <win> [accent] [label...]",
    // "callout <win> [accent] [label...]", "beacon <win> [accent] [label...]".
    if matches!(first, "highlight" | "callout" | "beacon") && raw.len() >= 2 {
        let kind = match first {
            "highlight" => CalloutKind::Highlight,
            "beacon" => CalloutKind::PointerBeacon,
            _ => CalloutKind::CalloutCard,
        };
        let target_query = &raw[1];
        let (win_id, conf) = resolve_window(snapshot, target_query, &BTreeSet::new())
            .ok_or_else(|| IntentCompileError::WindowNotFound(target_query.clone()))?;
        let mut accent = CalloutAccent::Info;
        let mut label_start = 2;
        if let Some(tok) = lower.get(2)
            && let Some(parsed) = CalloutAccent::parse(tok)
        {
            accent = parsed;
            label_start = 3;
        }
        let label = if label_start < raw.len() {
            Some(raw[label_start..].join(" "))
        } else {
            None
        };
        return Ok(Some(CompiledIntent {
            summary: format!(
                "Add {} {} callout on window #{win_id}",
                accent.as_str(),
                kind.as_str()
            ),
            confidence: conf,
            matched_windows: vec![win_id],
            plan: IntentAction::AddCallout {
                window_id: win_id,
                callout_kind: kind,
                accent,
                label,
            },
        }));
    }

    Ok(None)
}

fn parse_dim_opacity(raw: &str) -> Option<f32> {
    if let Some(pct) = raw.strip_suffix('%') {
        let v: f32 = pct.parse().ok()?;
        if v.is_finite() && (0.0..=100.0).contains(&v) {
            return Some((v / 100.0).clamp(0.0, 0.95));
        }
        return None;
    }
    let v: f32 = raw.parse().ok()?;
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Some(v.clamp(0.0, 0.95))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 5. Annotations (`tag browser needs_approval`, `mark focused working`)
// ---------------------------------------------------------------------------

fn try_compile_annotation(
    raw: &[String],
    lower: &[&str],
    snapshot: &SemanticDesktopSnapshot,
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    if !matches!(lower.first().copied(), Some("tag" | "annotate" | "mark")) {
        return Ok(None);
    }
    if raw.len() < 3 {
        return Err(IntentCompileError::MissingArgument(
            "window selector and annotation status/badge".to_string(),
        ));
    }

    // Support optional `as` separator: `tag browser as needs_approval`
    let (target_query, tag_raw) = if let Some(as_pos) = lower.iter().position(|&t| t == "as")
        && as_pos >= 2
        && as_pos + 1 < raw.len()
    {
        (raw[1..as_pos].join(" "), raw[(as_pos + 1)..].join("_"))
    } else {
        (raw[1].clone(), raw[2..].join("_"))
    };

    let (win_id, conf) = resolve_window(snapshot, &target_query, &BTreeSet::new())
        .ok_or_else(|| IntentCompileError::WindowNotFound(target_query.clone()))?;

    let norm = tag_raw.trim().to_ascii_lowercase().replace('-', "_");
    if matches!(norm.as_str(), "clear" | "none" | "reset") {
        return Ok(Some(CompiledIntent {
            summary: format!("Clear annotations on window #{win_id} (`{target_query}`)"),
            confidence: conf,
            matched_windows: vec![win_id],
            plan: IntentAction::AnnotateWindow {
                window_id: win_id,
                badge: None,
                status: None,
                owner: None,
                clear: true,
            },
        }));
    }

    let (status, badge) = match norm.as_str() {
        "working" | "busy" | "running" => {
            (Some("working".to_string()), Some("WORKING".to_string()))
        }
        "needs_approval" | "approval" | "approve" | "review" => (
            Some("needs_approval".to_string()),
            Some("APPROVAL".to_string()),
        ),
        "done" | "complete" | "completed" | "ok" => {
            (Some("done".to_string()), Some("DONE".to_string()))
        }
        "error" | "failed" | "fail" => (Some("error".to_string()), Some("ERROR".to_string())),
        "observing" | "watching" | "watch" => {
            (Some("observing".to_string()), Some("OBSERVING".to_string()))
        }
        "idle" => (Some("idle".to_string()), Some("IDLE".to_string())),
        _ => (Some(norm.clone()), Some(tag_raw.to_ascii_uppercase())),
    };

    Ok(Some(CompiledIntent {
        summary: format!(
            "Annotate window #{win_id} (`{target_query}`) as `{}`",
            status.as_deref().unwrap_or(&norm)
        ),
        confidence: conf,
        matched_windows: vec![win_id],
        plan: IntentAction::AnnotateWindow {
            window_id: win_id,
            badge,
            status,
            owner: None,
            clear: false,
        },
    }))
}

// ---------------------------------------------------------------------------
// 6. Spatial Layout Compiler (`put ...`, `tile ...`, `pin ...`, `split ...`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedSpatialClause {
    window_query: String,
    edge: Option<PinnedEdge>,
    percent: Option<f32>,
}

fn try_compile_spatial_layout(
    raw: &[String],
    lower: &[&str],
    snapshot: &SemanticDesktopSnapshot,
) -> Result<Option<CompiledIntent>, IntentCompileError> {
    let head = lower[0];
    let is_pin = matches!(head, "pin" | "dock" | "snap");
    let is_spatial_verb = is_pin
        || matches!(
            head,
            "put" | "place" | "tile" | "arrange" | "split" | "layout" | "move"
        );
    if !is_spatial_verb {
        return Ok(None);
    }

    if raw.len() < 2 {
        return Err(IntentCompileError::MissingArgument(
            "spatial window specification".to_string(),
        ));
    }

    let body_raw = &raw[1..];
    let body_lower = &lower[1..];
    let clauses = parse_spatial_clauses(body_raw, body_lower)?;
    if clauses.is_empty() {
        return Err(IntentCompileError::MissingArgument(
            "at least one window target".to_string(),
        ));
    }

    // Resolve windows deterministically without mapping two clauses to the same window.
    let mut used = BTreeSet::new();
    let mut resolved: Vec<(u64, f32, ParsedSpatialClause)> = Vec::with_capacity(clauses.len());
    for clause in clauses {
        let (win_id, conf) = resolve_window(snapshot, &clause.window_query, &used)
            .ok_or_else(|| IntentCompileError::WindowNotFound(clause.window_query.clone()))?;
        used.insert(win_id);
        resolved.push((win_id, conf, clause));
    }

    // Target workspace: active workspace if any resolved window is there, else first resolved window's workspace.
    let target_workspace = resolved
        .iter()
        .find_map(|(id, _, _)| {
            let win = snapshot.windows.iter().find(|w| w.id == *id)?;
            if snapshot.active_workspace.as_deref() == Some(win.workspace.as_str()) {
                Some(win.workspace.clone())
            } else {
                None
            }
        })
        .or_else(|| {
            resolved
                .first()
                .and_then(|(id, _, _)| snapshot.windows.iter().find(|w| w.id == *id))
                .map(|w| w.workspace.clone())
        })
        .or_else(|| snapshot.active_workspace.clone());

    let matched_windows: Vec<u64> = resolved.iter().map(|(id, _, _)| *id).collect();
    let avg_conf = if resolved.is_empty() {
        0.0
    } else {
        (resolved.iter().map(|(_, c, _)| *c).sum::<f32>() / resolved.len() as f32).clamp(0.0, 1.0)
    };

    // Single-window pin/dock: e.g. `"pin notes right 25%"`
    if resolved.len() == 1 {
        let (win_id, _, clause) = &resolved[0];
        let edge = clause.edge.unwrap_or(PinnedEdge::Right);
        let pct = clause.percent.unwrap_or(25.0).clamp(16.0, 45.0);
        let rest_pct = (100.0 - pct).max(10.0);

        let mut constraints = vec![PaneConstraint {
            window_id: WindowId(*win_id),
            role: PaneRole::Reference,
            weight: pct,
            min_width: None,
            min_height: None,
            preferred_aspect: None,
            pinned_edge: Some(edge),
        }];

        // Include remaining tiled windows on the target workspace scaled to `rest_pct`
        // so the constraint solver gives the pinned pane its exact requested share!
        let mut rest_windows: Vec<&SemanticWindow> = snapshot
            .windows
            .iter()
            .filter(|w| {
                w.id != *win_id
                    && !w.floating
                    && target_workspace
                        .as_deref()
                        .is_none_or(|ws| w.workspace == ws)
            })
            .collect();
        rest_windows.sort_by_key(|w| w.id);

        if !rest_windows.is_empty() {
            let per_rest = rest_pct / (rest_windows.len() as f32);
            for (i, w) in rest_windows.into_iter().enumerate() {
                constraints.push(PaneConstraint {
                    window_id: WindowId(w.id),
                    role: if i == 0 {
                        PaneRole::Primary
                    } else {
                        PaneRole::Secondary
                    },
                    weight: per_rest,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                });
            }
        }

        let summary = format!(
            "Pin `{}` (#{win_id}) {} ({pct:.0}%)",
            clause.window_query,
            edge_name(edge)
        );
        return Ok(Some(CompiledIntent {
            summary: summary.clone(),
            confidence: avg_conf,
            matched_windows,
            plan: IntentAction::SolveLayout(ConstraintLayoutSpec {
                workspace: target_workspace,
                constraints,
                label: Some(format!("intent:pin:{win_id}")),
            }),
        }));
    }

    // Multi-window layout: compute normalized percentage weights across all clauses.
    let explicit_sum: f32 = resolved
        .iter()
        .filter_map(|(_, _, c)| c.percent)
        .sum::<f32>();
    let unspecified_count = resolved
        .iter()
        .filter(|(_, _, c)| c.percent.is_none())
        .count();
    let default_each = if unspecified_count > 0 {
        let rem = (100.0 - explicit_sum).max(10.0 * unspecified_count as f32);
        rem / (unspecified_count as f32)
    } else {
        50.0
    };

    let mut weights: Vec<f32> = resolved
        .iter()
        .map(|(_, _, c)| c.percent.unwrap_or(default_each).clamp(5.0, 95.0))
        .collect();
    let total_w: f32 = weights.iter().sum::<f32>().max(1.0);
    for w in &mut weights {
        *w = (*w / total_w) * 100.0;
    }

    // Pick primary pane index (largest weight, breaking ties by first mentioned).
    let mut primary_idx = 0usize;
    for i in 1..weights.len() {
        if weights[i] > weights[primary_idx] + 0.01 {
            primary_idx = i;
        }
    }

    // Special handling for 2-pane opposite-edge layouts where one pane asks for > 65%:
    // `solve_spatial_constraints` caps a pinned Primary edge strip at 0.65, so when
    // e.g. Left=75% and Right=25%, pinning ONLY the smaller opposite edge (Right=25%)
    // leaves Left unpinned Primary and yields exact 75%/25% geometry!
    let mut edges: Vec<Option<PinnedEdge>> = resolved.iter().map(|(_, _, c)| c.edge).collect();
    if resolved.len() == 2 {
        let opposite_pair = matches!(
            (edges[0], edges[1]),
            (Some(PinnedEdge::Left), Some(PinnedEdge::Right))
                | (Some(PinnedEdge::Right), Some(PinnedEdge::Left))
                | (Some(PinnedEdge::Top), Some(PinnedEdge::Bottom))
                | (Some(PinnedEdge::Bottom), Some(PinnedEdge::Top))
        );
        if opposite_pair {
            if weights[0] > 65.0 && weights[1] <= 45.0 {
                edges[0] = None;
            } else if weights[1] > 65.0 && weights[0] <= 45.0 {
                edges[1] = None;
            }
        }
    }

    let mut constraints = Vec::with_capacity(resolved.len());
    let mut summary_parts = Vec::with_capacity(resolved.len());
    for (idx, (win_id, _, clause)) in resolved.iter().enumerate() {
        let role = if idx == primary_idx {
            PaneRole::Primary
        } else if idx == 1 {
            PaneRole::Secondary
        } else {
            PaneRole::Reference
        };
        constraints.push(PaneConstraint {
            window_id: WindowId(*win_id),
            role,
            weight: weights[idx],
            min_width: None,
            min_height: None,
            preferred_aspect: None,
            pinned_edge: edges[idx],
        });
        let edge_desc = clause
            .edge
            .map(|e| format!(" {}", edge_name(e)))
            .unwrap_or_default();
        summary_parts.push(format!(
            "`{}`{} {:.0}%",
            clause.window_query, edge_desc, weights[idx]
        ));
    }

    let summary = format!("Arrange {}", summary_parts.join(" + "));
    Ok(Some(CompiledIntent {
        summary,
        confidence: avg_conf,
        matched_windows,
        plan: IntentAction::SolveLayout(ConstraintLayoutSpec {
            workspace: target_workspace,
            constraints,
            label: Some("intent:solve_layout".to_string()),
        }),
    }))
}

fn parse_spatial_clauses(
    raw: &[String],
    lower: &[&str],
) -> Result<Vec<ParsedSpatialClause>, IntentCompileError> {
    // Strategy: walk tokens left-to-right.
    // A clause starts with a window selector token (skipping filler words like `and`, `with`, `on`, `the`, `at`, `to`),
    // followed optionally by an edge (`left`, `right`, `top`, `bottom`) and/or a percentage (`60%`, `60`).
    let mut clauses = Vec::new();
    let mut i = 0usize;

    while i < raw.len() {
        // Skip connectors and filler prepositions between clauses.
        if matches!(
            lower[i],
            "and" | "with" | "on" | "the" | "at" | "to" | "by" | "vs" | "plus" | "+"
        ) {
            i += 1;
            continue;
        }

        // Ignore stray leading edge/percent without a target.
        if parse_edge_token(lower[i]).is_some() || parse_percent_token(lower[i]).is_some() {
            if let Some(last) = clauses.last_mut() {
                let last: &mut ParsedSpatialClause = last;
                if let Some(edge) = parse_edge_token(lower[i])
                    && last.edge.is_none()
                {
                    last.edge = Some(edge);
                    i += 1;
                    continue;
                }
                if let Some(pct) = parse_percent_token(lower[i])
                    && last.percent.is_none()
                {
                    last.percent = Some(pct);
                    i += 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        let window_query = raw[i].clone();
        i += 1;

        let mut edge: Option<PinnedEdge> = None;
        let mut percent: Option<f32> = None;

        // Consume optional filler + edge + percent modifiers belonging to this window.
        while i < raw.len() {
            let tok = lower[i];
            if matches!(tok, "on" | "at" | "to" | "the") {
                // Only skip preposition if followed by an edge or percent.
                if i + 1 < raw.len()
                    && (parse_edge_token(lower[i + 1]).is_some()
                        || parse_percent_token(lower[i + 1]).is_some())
                {
                    i += 1;
                    continue;
                }
                break;
            }
            if let Some(e) = parse_edge_token(tok)
                && edge.is_none()
            {
                edge = Some(e);
                i += 1;
                continue;
            }
            if let Some(p) = parse_percent_token(tok)
                && percent.is_none()
            {
                percent = Some(p);
                i += 1;
                continue;
            }
            break;
        }

        clauses.push(ParsedSpatialClause {
            window_query,
            edge,
            percent,
        });
    }

    if clauses.is_empty() {
        return Err(IntentCompileError::MissingArgument(
            "window targets".to_string(),
        ));
    }

    Ok(clauses)
}

fn parse_edge_token(tok: &str) -> Option<PinnedEdge> {
    match tok {
        "left" => Some(PinnedEdge::Left),
        "right" => Some(PinnedEdge::Right),
        "top" | "up" => Some(PinnedEdge::Top),
        "bottom" | "down" => Some(PinnedEdge::Bottom),
        _ => None,
    }
}

fn parse_percent_token(tok: &str) -> Option<f32> {
    let trimmed = tok.trim();
    if let Some(num) = trimmed.strip_suffix('%') {
        let v = num.parse::<f32>().ok()?;
        if v.is_finite() && v > 0.0 && v <= 100.0 {
            return Some(v);
        }
    }
    None
}

const fn edge_name(edge: PinnedEdge) -> &'static str {
    match edge {
        PinnedEdge::Left => "left",
        PinnedEdge::Right => "right",
        PinnedEdge::Top => "top",
        PinnedEdge::Bottom => "bottom",
    }
}

// ---------------------------------------------------------------------------
// Deterministic window resolver
// ---------------------------------------------------------------------------

fn resolve_window(
    snapshot: &SemanticDesktopSnapshot,
    query: &str,
    exclude: &BTreeSet<u64>,
) -> Option<(u64, f32)> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }

    // 1. Special focused/current/active selectors.
    if matches!(q.as_str(), "focused" | "current" | "active" | "this") {
        let id = snapshot.focused_window?;
        if !exclude.contains(&id) {
            return Some((id, 1.0));
        }
    }

    // 2. Explicit numeric window ID (`#42`, `window:42`, `win:42`, or raw number).
    let numeric = q
        .strip_prefix('#')
        .or_else(|| q.strip_prefix("window:"))
        .or_else(|| q.strip_prefix("win:"))
        .unwrap_or(&q);
    if let Ok(raw_id) = numeric.parse::<u64>()
        && !exclude.contains(&raw_id)
        && snapshot.windows.iter().any(|w| w.id == raw_id)
    {
        return Some((raw_id, 1.0));
    }

    // 3. Deterministic ranked matching against app_id, marks, title, and semantic aliases.
    let active_ws = snapshot.active_workspace.as_deref();
    let mut best: Option<(u32, bool, bool, u64, f32)> = None;

    for win in &snapshot.windows {
        if exclude.contains(&win.id) {
            continue;
        }
        let Some(score) = window_match_score(win, &q) else {
            continue;
        };
        let score_rank = (score * 1000.0).round() as u32;
        let on_active = active_ws == Some(win.workspace.as_str());
        let visible = win.visible;
        let replace = match best {
            None => true,
            Some((best_rank, best_active, best_vis, best_id, _)) => {
                (score_rank, on_active, visible, std::cmp::Reverse(win.id))
                    > (best_rank, best_active, best_vis, std::cmp::Reverse(best_id))
            }
        };
        if replace {
            best = Some((score_rank, on_active, visible, win.id, score));
        }
    }

    best.map(|(_, _, _, id, conf)| (id, conf))
}

fn window_match_score(win: &SemanticWindow, q: &str) -> Option<f32> {
    let app = win.app_id.to_ascii_lowercase();
    let title = win.title.to_ascii_lowercase();

    // Exact app_id or mark match
    if app == q || win.marks.iter().any(|m| m.eq_ignore_ascii_case(q)) {
        return Some(1.0);
    }
    // Exact title match
    if title == q {
        return Some(0.96);
    }
    // Prefix match on app_id
    if !app.is_empty() && app.starts_with(q) {
        return Some(0.92);
    }
    // Substring match on app_id or marks
    if app.contains(q) || win.marks.iter().any(|m| m.to_ascii_lowercase().contains(q)) {
        return Some(0.88);
    }
    // Substring match on title
    if title.contains(q) {
        return Some(0.84);
    }
    // Semantic alias fallback (so `"terminal"` matches `foot`, `"browser"` matches `firefox`, etc.)
    for &alias in semantic_aliases(q) {
        if app == alias || app.contains(alias) || title.contains(alias) {
            return Some(0.80);
        }
    }
    None
}

fn semantic_aliases(query: &str) -> &'static [&'static str] {
    match query {
        "terminal" | "term" | "shell" | "console" => &[
            "foot",
            "alacritty",
            "kitty",
            "wezterm",
            "ghostty",
            "terminal",
            "term",
            "bash",
            "zsh",
            "fish",
        ],
        "browser" | "web" | "docs" => &[
            "firefox",
            "chromium",
            "chrome",
            "brave",
            "qutebrowser",
            "browser",
            "zen",
            "epiphany",
        ],
        "editor" | "code" | "ide" => &[
            "helix", "hx", "nvim", "neovim", "vim", "vscode", "code", "zed", "emacs", "editor",
        ],
        "logs" | "log" | "monitor" | "telemetry" => &["logs", "log", "btop", "htop", "journal"],
        "notes" | "note" | "markdown" => &["notes", "obsidian", "logseq", "note"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_wm::{AgentAnnotation, LayoutEngineKind};
    use proptest::prelude::*;

    use super::*;
    use crate::snapshot::{HistorySummary, SemanticOutput, SemanticWorkspace};

    fn sample_snapshot() -> SemanticDesktopSnapshot {
        let rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        SemanticDesktopSnapshot {
            outputs: vec![SemanticOutput {
                id: 1,
                name: "DP-1".to_string(),
                make: "Poise".to_string(),
                model: "Virtual".to_string(),
                rect,
                usable_area: rect,
                scale: 1.0,
                refresh_mhz: 60_000,
                power: true,
                active_workspace: "1".to_string(),
                active_workspace_id: 1,
                focused: true,
            }],
            workspaces: vec![
                SemanticWorkspace {
                    id: 1,
                    name: "1".to_string(),
                    num: Some(1),
                    output: Some("DP-1".to_string()),
                    kind: "user".to_string(),
                    owner: None,
                    logical_size: None,
                    layout: "splith".to_string(),
                    layout_engine: LayoutEngineKind::ManualTree,
                    focused: true,
                    focused_window: Some(10),
                    window_ids: vec![10, 11, 12, 13],
                },
                SemanticWorkspace {
                    id: 2,
                    name: "agent:runner".to_string(),
                    num: None,
                    output: None,
                    kind: "agent".to_string(),
                    owner: Some("claude".to_string()),
                    logical_size: None,
                    layout: "splith".to_string(),
                    layout_engine: LayoutEngineKind::ManualTree,
                    focused: false,
                    focused_window: None,
                    window_ids: Vec::new(),
                },
            ],
            windows: vec![
                SemanticWindow {
                    id: 10,
                    node_id: 100,
                    app_id: "foot".to_string(),
                    title: "terminal — zsh".to_string(),
                    title_format: None,
                    pid: None,
                    rect: Rect::new(0.0, 0.0, 400.0, 720.0),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    focused: true,
                    visible: true,
                    marks: vec!["term".to_string()],
                    workspace_id: 1,
                    workspace: "1".to_string(),
                    has_buffer: true,
                    buffer_size: Some((400, 720)),
                    annotations: AgentAnnotation::default(),
                },
                SemanticWindow {
                    id: 11,
                    node_id: 101,
                    app_id: "firefox".to_string(),
                    title: "Poise Docs — Browser".to_string(),
                    title_format: None,
                    pid: None,
                    rect: Rect::new(400.0, 0.0, 440.0, 720.0),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    focused: false,
                    visible: true,
                    marks: vec!["browser".to_string()],
                    workspace_id: 1,
                    workspace: "1".to_string(),
                    has_buffer: true,
                    buffer_size: Some((440, 720)),
                    annotations: AgentAnnotation::default(),
                },
                SemanticWindow {
                    id: 12,
                    node_id: 102,
                    app_id: "helix".to_string(),
                    title: "main.rs - editor".to_string(),
                    title_format: None,
                    pid: None,
                    rect: Rect::new(840.0, 0.0, 220.0, 720.0),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    focused: false,
                    visible: true,
                    marks: Vec::new(),
                    workspace_id: 1,
                    workspace: "1".to_string(),
                    has_buffer: true,
                    buffer_size: Some((220, 720)),
                    annotations: AgentAnnotation::default(),
                },
                SemanticWindow {
                    id: 13,
                    node_id: 103,
                    app_id: "obsidian".to_string(),
                    title: "Daily Notes & Logs".to_string(),
                    title_format: None,
                    pid: None,
                    rect: Rect::new(1060.0, 0.0, 220.0, 720.0),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    focused: false,
                    visible: true,
                    marks: vec!["notes".to_string()],
                    workspace_id: 1,
                    workspace: "1".to_string(),
                    has_buffer: true,
                    buffer_size: Some((220, 720)),
                    annotations: AgentAnnotation::default(),
                },
            ],
            layer_surfaces: Vec::new(),
            focused_output: Some("DP-1".to_string()),
            focused_window: Some(10),
            active_workspace: Some("1".to_string()),
            composition_mode: "normal".to_string(),
            pip_window: None,
            peek_workspace: None,
            peek_style: None,
            preview_label: None,
            session_locked: false,
            inner_gap: 8.0,
            outer_gap: 8.0,
            history: HistorySummary::default(),
            focus_guard: crate::focus_guard::FocusGuardStatus::default(),
            pending_approvals: 0,
        }
    }

    #[test]
    fn compiles_weighted_left_right_spatial_intent() {
        let snap = sample_snapshot();
        let compiled =
            compile_intent("put terminal left 60% and browser right", &snap).expect("compile");
        assert_eq!(compiled.matched_windows, vec![10, 11]);
        assert!(compiled.confidence >= 0.8);
        match compiled.plan {
            IntentAction::SolveLayout(spec) => {
                assert_eq!(spec.workspace.as_deref(), Some("1"));
                assert_eq!(spec.constraints.len(), 2);
                assert_eq!(spec.constraints[0].window_id, WindowId(10));
                assert_eq!(spec.constraints[0].pinned_edge, Some(PinnedEdge::Left));
                assert!((spec.constraints[0].weight - 60.0).abs() < 0.1);
                assert_eq!(spec.constraints[1].window_id, WindowId(11));
                assert_eq!(spec.constraints[1].pinned_edge, Some(PinnedEdge::Right));
                assert!((spec.constraints[1].weight - 40.0).abs() < 0.1);
            }
            other => panic!("expected SolveLayout, got {other:?}"),
        }
    }

    #[test]
    fn compiles_tile_and_pin_intents() {
        let snap = sample_snapshot();
        let tiled = compile_intent("tile editor 70% logs 30%", &snap).expect("tile");
        assert_eq!(tiled.matched_windows, vec![12, 13]);
        match tiled.plan {
            IntentAction::SolveLayout(spec) => {
                assert_eq!(spec.constraints.len(), 2);
                assert_eq!(spec.constraints[0].role, PaneRole::Primary);
                assert!((spec.constraints[0].weight - 70.0).abs() < 0.1);
                assert!((spec.constraints[1].weight - 30.0).abs() < 0.1);
            }
            other => panic!("expected SolveLayout, got {other:?}"),
        }

        let pinned = compile_intent("pin notes right 25%", &snap).expect("pin");
        assert_eq!(pinned.matched_windows, vec![13]);
        match pinned.plan {
            IntentAction::SolveLayout(spec) => {
                assert_eq!(spec.constraints[0].window_id, WindowId(13));
                assert_eq!(spec.constraints[0].pinned_edge, Some(PinnedEdge::Right));
                assert!((spec.constraints[0].weight - 25.0).abs() < 0.1);
                // Other 3 workspace windows scaled to 75% total
                let rest_w: f32 = spec.constraints[1..].iter().map(|c| c.weight).sum();
                assert!((rest_w - 75.0).abs() < 0.1);
            }
            other => panic!("expected SolveLayout, got {other:?}"),
        }
    }

    #[test]
    fn compiles_profiles_recipes_peek_routing_timetravel_and_annotations() {
        let snap = sample_snapshot();

        assert!(matches!(
            compile_intent("apply profile deep-code", &snap).unwrap().plan,
            IntentAction::ApplyProfile { ref name, .. } if name == "deep-code"
        ));
        assert!(matches!(
            compile_intent("switch to pr-review", &snap).unwrap().plan,
            IntentAction::ApplyProfile { ref name, .. } if name == "pr-review"
        ));
        assert!(matches!(
            compile_intent("recipe side-by-side", &snap).unwrap().plan,
            IntentAction::ApplyRecipe { ref recipe, .. } if recipe == "side-by-side"
        ));
        assert!(matches!(
            compile_intent("peek agent:runner", &snap).unwrap().plan,
            IntentAction::PeekWorkspace {
                workspace: Some(ref ws),
                style: Some(ref st),
            } if ws == "agent:runner" && st == "pip"
        ));
        assert!(matches!(
            compile_intent("split peek agent:web", &snap).unwrap().plan,
            IntentAction::PeekWorkspace {
                workspace: Some(ref ws),
                style: Some(ref st),
            } if ws == "agent:web" && st == "split"
        ));
        assert!(matches!(
            compile_intent("stop peeking", &snap).unwrap().plan,
            IntentAction::PeekWorkspace {
                workspace: None,
                style: None,
            }
        ));
        match compile_intent("route agent-* to agent:sandbox nofocus", &snap)
            .unwrap()
            .plan
        {
            IntentAction::AddRule { rule } => {
                assert_eq!(rule.matcher.app_id_glob.as_deref(), Some("agent-*"));
                assert_eq!(
                    rule.action.assign_workspace.as_deref(),
                    Some("agent:sandbox")
                );
                assert!(rule.action.auto_create_agent_workspace);
                assert_eq!(rule.action.focus_policy, FocusPolicy::NoFocus);
            }
            other => panic!("expected AddRule, got {other:?}"),
        }

        assert_eq!(
            compile_intent("undo", &snap).unwrap().plan,
            IntentAction::Undo { steps: 1 }
        );
        assert_eq!(
            compile_intent("undo 2 steps", &snap).unwrap().plan,
            IntentAction::Undo { steps: 2 }
        );
        assert_eq!(
            compile_intent("redo", &snap).unwrap().plan,
            IntentAction::Redo { steps: 1 }
        );
        assert!(matches!(
            compile_intent("scrub timeline", &snap).unwrap().plan,
            IntentAction::ScrubTimeline {
                enabled: Some(true),
                seq: None
            }
        ));
        assert_eq!(
            compile_intent("mark checkpoint before-refactor", &snap)
                .unwrap()
                .plan,
            IntentAction::TimelineMark {
                label: "before-refactor".to_string()
            }
        );

        match compile_intent("tag browser needs_approval", &snap)
            .unwrap()
            .plan
        {
            IntentAction::AnnotateWindow {
                window_id,
                status,
                badge,
                clear,
                ..
            } => {
                assert_eq!(window_id, 11);
                assert_eq!(status.as_deref(), Some("needs_approval"));
                assert_eq!(badge.as_deref(), Some("APPROVAL"));
                assert!(!clear);
            }
            other => panic!("expected AnnotateWindow, got {other:?}"),
        }

        match compile_intent("mark focused working", &snap).unwrap().plan {
            IntentAction::AnnotateWindow {
                window_id, status, ..
            } => {
                assert_eq!(window_id, 10);
                assert_eq!(status.as_deref(), Some("working"));
            }
            other => panic!("expected AnnotateWindow, got {other:?}"),
        }

        assert!(matches!(
            compile_intent("overview", &snap).unwrap().plan,
            IntentAction::ToggleOverview { enabled: None }
        ));
        assert!(matches!(
            compile_intent("hud", &snap).unwrap().plan,
            IntentAction::ToggleAgentHud { enabled: None }
        ));
        assert!(matches!(
            compile_intent("capture focused", &snap).unwrap().plan,
            IntentAction::CaptureWindow { window_id: 10, .. }
        ));

        // Spotlight & spatial callout natural-language intents.
        assert_eq!(
            compile_intent("spotlight focused", &snap).unwrap().plan,
            IntentAction::SetSpotlight {
                enabled: true,
                dim_opacity: None,
                focus_windows: vec![10],
            }
        );
        assert_eq!(
            compile_intent("spotlight terminal", &snap).unwrap().plan,
            IntentAction::SetSpotlight {
                enabled: true,
                dim_opacity: None,
                focus_windows: vec![10],
            }
        );
        assert_eq!(
            compile_intent("spotlight terminal and browser 70%", &snap)
                .unwrap()
                .plan,
            IntentAction::SetSpotlight {
                enabled: true,
                dim_opacity: Some(0.7),
                focus_windows: vec![10, 11],
            }
        );
        assert_eq!(
            compile_intent("clear spotlight", &snap).unwrap().plan,
            IntentAction::SetSpotlight {
                enabled: false,
                dim_opacity: None,
                focus_windows: Vec::new(),
            }
        );
        assert_eq!(
            compile_intent("clear callouts", &snap).unwrap().plan,
            IntentAction::ClearCallouts { window_id: None }
        );
        assert_eq!(
            compile_intent("clear callouts on browser", &snap)
                .unwrap()
                .plan,
            IntentAction::ClearCallouts {
                window_id: Some(11),
            }
        );
        assert_eq!(
            compile_intent("highlight browser warning check errors", &snap)
                .unwrap()
                .plan,
            IntentAction::AddCallout {
                window_id: 11,
                callout_kind: CalloutKind::Highlight,
                accent: CalloutAccent::Warning,
                label: Some("check errors".to_string()),
            }
        );
        assert_eq!(
            compile_intent("stop walkthrough", &snap).unwrap().plan,
            IntentAction::StopWalkthrough
        );
    }

    #[test]
    fn compiles_focus_guard_and_approval_queue_intents() {
        let snap = sample_snapshot();
        assert_eq!(
            compile_intent("enable focus guard", &snap).unwrap().plan,
            IntentAction::SetFocusGuard {
                enabled: true,
                cooldown_ms: None,
            }
        );
        assert_eq!(
            compile_intent("enable focus guard 3500ms", &snap)
                .unwrap()
                .plan,
            IntentAction::SetFocusGuard {
                enabled: true,
                cooldown_ms: Some(3_500),
            }
        );
        assert_eq!(
            compile_intent("disable focus guard", &snap).unwrap().plan,
            IntentAction::SetFocusGuard {
                enabled: false,
                cooldown_ms: None,
            }
        );
        assert_eq!(
            compile_intent("list approvals", &snap).unwrap().plan,
            IntentAction::ListApprovals { status: None }
        );
        assert_eq!(
            compile_intent("pending approvals", &snap).unwrap().plan,
            IntentAction::ListApprovals {
                status: Some("pending".to_string()),
            }
        );
        assert_eq!(
            compile_intent("approve pending", &snap).unwrap().plan,
            IntentAction::ApproveRequest { id: None }
        );
        assert_eq!(
            compile_intent("approve apr-7", &snap).unwrap().plan,
            IntentAction::ApproveRequest {
                id: Some("apr-7".to_string()),
            }
        );
        assert_eq!(
            compile_intent("reject pending", &snap).unwrap().plan,
            IntentAction::RejectRequest {
                id: None,
                reason: None,
            }
        );
        assert_eq!(
            compile_intent("reject apr-7 unsafe click", &snap)
                .unwrap()
                .plan,
            IntentAction::RejectRequest {
                id: Some("apr-7".to_string()),
                reason: Some("unsafe click".to_string()),
            }
        );
    }

    proptest! {
        #[test]
        fn proptest_compile_intent_is_panic_free_and_deterministic(input in ".*") {
            let snap = sample_snapshot();
            let first = compile_intent(&input, &snap);
            let second = compile_intent(&input, &snap);
            prop_assert_eq!(&first, &second);
            if let Ok(compiled) = first {
                prop_assert!(compiled.confidence.is_finite());
                prop_assert!((0.0..=1.0).contains(&compiled.confidence));
                prop_assert!(!compiled.summary.is_empty());
                for win_id in &compiled.matched_windows {
                    prop_assert!(snap.windows.iter().any(|w| w.id == *win_id));
                }
            }
        }
    }
}
