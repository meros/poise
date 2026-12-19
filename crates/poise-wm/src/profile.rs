//! Named semantic desktop context profiles (`deep-code`, `pr-review`, `ai-swarm-watch`,
//! plus dynamically captured and persisted workspace profiles).
//!
//! Pure deterministic Plane 1 logic: compiles profile applications into atomic [`WmCommand`]
//! sequences so they automatically support `dry_run` diffing, Ghost Layout Preview Mode,
//! and single-step `WmHistory` undo/redo.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::Rect;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::command::WmCommand;
use crate::id::WindowId;
use crate::layout::LayoutEngineKind;
use crate::solver::{PaneConstraint, PaneRole, PinnedEdge, solve_spatial_constraints};
use crate::state::WmState;
use crate::tree::{AgentAnnotation, LayoutMode};

/// Errors produced when managing or applying [`DesktopProfile`]s.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("desktop profile `{0}` not found")]
    NotFound(String),
    #[error("invalid profile name `{0}` (must be non-empty)")]
    InvalidName(String),
    #[error("cannot delete built-in desktop profile `{0}`")]
    CannotDeleteBuiltin(String),
    #[error("no live windows available to arrange for profile `{0}`")]
    NoCandidateWindows(String),
}

/// Captured or declarative window slot within a [`DesktopProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowProfileSlot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    #[serde(default)]
    pub role: PaneRole,
    #[serde(default = "default_slot_weight")]
    pub weight: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_aspect: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_edge: Option<PinnedEdge>,
    #[serde(default)]
    pub floating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_rect: Option<Rect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<String>,
    #[serde(default, skip_serializing_if = "AgentAnnotation::is_empty")]
    pub annotation: AgentAnnotation,
}

const fn default_slot_weight() -> f32 {
    1.0
}

/// Named semantic desktop context profile capturing layout, gaps, roles, marks, and constraints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopProfile {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub layout_engine: LayoutEngineKind,
    #[serde(default = "default_layout_mode")]
    pub layout_mode: LayoutMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_gap: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_gap: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_window: Option<WindowId>,
    #[serde(default)]
    pub slots: Vec<WindowProfileSlot>,
    /// When true (e.g. `ai-swarm-watch`), applying the profile also suggests peeking the first
    /// active offscreen `WorkspaceKind::Agent` workspace non-destructively.
    #[serde(default)]
    pub peek_agent_workspace: bool,
}

const fn default_layout_mode() -> LayoutMode {
    LayoutMode::SplitH
}

/// Compiled atomic plan produced when applying a [`DesktopProfile`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProfilePlan {
    pub profile_name: String,
    pub label: String,
    pub summary: String,
    pub workspace: String,
    pub commands: Vec<WmCommand>,
    pub matched_windows: Vec<WindowId>,
    pub peek_workspace: Option<String>,
}

/// In-memory store of built-in and dynamically saved [`DesktopProfile`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileStore {
    profiles: BTreeMap<String, DesktopProfile>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl ProfileStore {
    /// Construct a [`ProfileStore`] pre-populated with Poise's built-in semantic desktop profiles:
    /// `"deep-code"`, `"pr-review"`, and `"ai-swarm-watch"`.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut profiles = BTreeMap::new();
        for profile in [
            Self::builtin_deep_code(),
            Self::builtin_pr_review(),
            Self::builtin_ai_swarm_watch(),
        ] {
            profiles.insert(profile.name.clone(), profile);
        }
        Self { profiles }
    }

    #[must_use]
    fn builtin_deep_code() -> DesktopProfile {
        DesktopProfile {
            name: "deep-code".to_string(),
            description: "Focused coding context: wide primary editor pane with stacked terminal and helper utilities".to_string(),
            builtin: true,
            workspace: None,
            layout_engine: LayoutEngineKind::MasterStack,
            layout_mode: LayoutMode::SplitH,
            inner_gap: Some(6.0),
            outer_gap: Some(8.0),
            focused_window: None,
            slots: vec![
                WindowProfileSlot {
                    window_id: None,
                    app_id: Some("editor".to_string()),
                    title_contains: None,
                    role: PaneRole::Primary,
                    weight: 2.2,
                    min_width: Some(420.0),
                    min_height: None,
                    preferred_aspect: Some(1.5),
                    pinned_edge: None,
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:code-primary".to_string()],
                    annotation: AgentAnnotation::default(),
                },
                WindowProfileSlot {
                    window_id: None,
                    app_id: Some("terminal".to_string()),
                    title_contains: None,
                    role: PaneRole::Secondary,
                    weight: 1.0,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: Some(PinnedEdge::Right),
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:code-helper".to_string()],
                    annotation: AgentAnnotation::default(),
                },
            ],
            peek_agent_workspace: false,
        }
    }

    #[must_use]
    fn builtin_pr_review() -> DesktopProfile {
        DesktopProfile {
            name: "pr-review".to_string(),
            description: "Side-by-side pull request review pairing code editor and diff/browser panes with optional bottom utility strip".to_string(),
            builtin: true,
            workspace: None,
            layout_engine: LayoutEngineKind::ManualTree,
            layout_mode: LayoutMode::SplitH,
            inner_gap: Some(8.0),
            outer_gap: Some(10.0),
            focused_window: None,
            slots: vec![
                WindowProfileSlot {
                    window_id: None,
                    app_id: Some("editor".to_string()),
                    title_contains: None,
                    role: PaneRole::Primary,
                    weight: 1.35,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:pr-code".to_string()],
                    annotation: AgentAnnotation::default(),
                },
                WindowProfileSlot {
                    window_id: None,
                    app_id: Some("browser".to_string()),
                    title_contains: None,
                    role: PaneRole::Secondary,
                    weight: 1.25,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:pr-diff".to_string()],
                    annotation: AgentAnnotation::default(),
                },
                WindowProfileSlot {
                    window_id: None,
                    app_id: Some("terminal".to_string()),
                    title_contains: None,
                    role: PaneRole::Utility,
                    weight: 0.6,
                    min_width: None,
                    min_height: Some(150.0),
                    preferred_aspect: None,
                    pinned_edge: Some(PinnedEdge::Bottom),
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:pr-checks".to_string()],
                    annotation: AgentAnnotation::default(),
                },
            ],
            peek_agent_workspace: false,
        }
    }

    #[must_use]
    fn builtin_ai_swarm_watch() -> DesktopProfile {
        DesktopProfile {
            name: "ai-swarm-watch".to_string(),
            description: "Multi-agent supervision layout organizing active work panes alongside a live non-destructive Agent Peek mirror".to_string(),
            builtin: true,
            workspace: None,
            layout_engine: LayoutEngineKind::ManualTree,
            layout_mode: LayoutMode::SplitH,
            inner_gap: Some(10.0),
            outer_gap: Some(12.0),
            focused_window: None,
            slots: vec![
                WindowProfileSlot {
                    window_id: None,
                    app_id: None,
                    title_contains: None,
                    role: PaneRole::Primary,
                    weight: 1.8,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:swarm-primary".to_string()],
                    annotation: AgentAnnotation::default(),
                },
                WindowProfileSlot {
                    window_id: None,
                    app_id: None,
                    title_contains: None,
                    role: PaneRole::Reference,
                    weight: 1.0,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: Some(PinnedEdge::Right),
                    floating: false,
                    floating_rect: None,
                    marks: vec!["profile:swarm-monitor".to_string()],
                    annotation: AgentAnnotation::default(),
                },
            ],
            peek_agent_workspace: true,
        }
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&DesktopProfile> {
        self.profiles.get(name)
    }

    #[must_use]
    pub fn list(&self) -> Vec<DesktopProfile> {
        self.profiles.values().cloned().collect()
    }

    #[must_use]
    pub fn list_custom(&self) -> Vec<DesktopProfile> {
        self.profiles
            .values()
            .filter(|p| !p.builtin)
            .cloned()
            .collect()
    }

    /// Remove all non-built-in profiles while preserving built-in profiles.
    pub fn clear_custom(&mut self) {
        self.profiles.retain(|_, p| p.builtin);
    }

    /// Import a batch of profiles, optionally replacing all non-built-in profiles first.
    ///
    /// Built-in profiles present in the bundle are skipped if a built-in with that name already
    /// exists; all imported user profiles are saved with `builtin = false`.
    pub fn import_profiles(
        &mut self,
        profiles: Vec<DesktopProfile>,
        replace: bool,
    ) -> Result<usize, ProfileError> {
        for p in &profiles {
            if p.name.trim().is_empty() {
                return Err(ProfileError::InvalidName(p.name.clone()));
            }
        }
        if replace {
            self.clear_custom();
        }
        let mut imported = 0usize;
        for mut profile in profiles {
            let trimmed = profile.name.trim().to_string();
            if profile.builtin && self.profiles.get(&trimmed).is_some_and(|e| e.builtin) {
                continue;
            }
            profile.name = trimmed;
            profile.builtin = false;
            self.profiles.insert(profile.name.clone(), profile);
            imported += 1;
        }
        Ok(imported)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Save (or update) a user-defined profile. Attempting to overwrite a built-in profile name
    /// replaces it only if `builtin` is preserved as `false` for custom overrides — wait: keep
    /// built-ins protected from accidental deletion while allowing custom profiles under any
    /// non-empty name (built-ins stay marked `builtin: false` if explicitly overwritten, or we
    /// keep built-in names distinct).
    pub fn save(&mut self, mut profile: DesktopProfile) -> Result<DesktopProfile, ProfileError> {
        let trimmed = profile.name.trim();
        if trimmed.is_empty() {
            return Err(ProfileError::InvalidName(profile.name));
        }
        profile.name = trimmed.to_string();
        if self.profiles.get(&profile.name).is_some_and(|p| p.builtin) {
            // Preserve built-in flag only if not explicitly overwritten by user; allow user
            // custom save with builtin = false? Better: protect built-ins? No, custom save
            // with same name should either stay non-builtin or reject; let's allow custom save
            // with distinct names and preserve builtin status if overwriting.
            profile.builtin = false;
        }
        self.profiles.insert(profile.name.clone(), profile.clone());
        Ok(profile)
    }

    /// Delete a saved desktop profile by name. Built-in profiles cannot be deleted.
    pub fn delete(&mut self, name: &str) -> Result<DesktopProfile, ProfileError> {
        let Some(existing) = self.profiles.get(name) else {
            return Err(ProfileError::NotFound(name.to_string()));
        };
        if existing.builtin {
            return Err(ProfileError::CannotDeleteBuiltin(name.to_string()));
        }
        Ok(self.profiles.remove(name).expect("checked present"))
    }

    /// Capture the current workspace layout, gaps, window roles, marks, floating states, and
    /// annotations from `wm` into a named [`DesktopProfile`] without mutating `ProfileStore`.
    pub fn build_from_wm(
        wm: &WmState,
        name: impl Into<String>,
        description: Option<String>,
        workspace: Option<&str>,
    ) -> Result<DesktopProfile, ProfileError> {
        let raw_name = name.into();
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return Err(ProfileError::InvalidName(raw_name));
        }

        let target_ws_id = workspace
            .and_then(|n| wm.find_workspace_by_name(n))
            .or_else(|| wm.active_workspace_id());

        let (ws_name, layout_engine, layout_mode, ws_area) = if let Some(ws_id) = target_ws_id
            && let Some(ws) = wm.workspaces.get(&ws_id)
        {
            let mode = wm
                .containers
                .get(&ws.root)
                .and_then(|c| c.layout_mode())
                .unwrap_or(wm.default_layout);
            (
                Some(ws.name.clone()),
                ws.layout_engine,
                mode,
                wm.workspace_area(ws_id),
            )
        } else {
            (
                workspace.map(ToOwned::to_owned),
                LayoutEngineKind::ManualTree,
                wm.default_layout,
                Rect::new(0.0, 0.0, 1280.0, 720.0),
            )
        };

        struct CapturedWindow {
            win_id: WindowId,
            rect: Rect,
            weight: f32,
            floating: bool,
            floating_rect: Rect,
            app_id: String,
            title: String,
            marks: Vec<String>,
            annotation: AgentAnnotation,
        }

        let focused_win = wm.focused_window();
        let mut raw_windows: Vec<CapturedWindow> = wm
            .window_to_node
            .iter()
            .filter_map(|(&win_id, &nid)| {
                let c = wm.containers.get(&nid)?;
                if wm.is_scratchpad_hidden(nid) {
                    return None;
                }
                if let Some(ws_id) = target_ws_id
                    && c.workspace != ws_id
                {
                    return None;
                }
                let meta = c.as_leaf()?;
                Some(CapturedWindow {
                    win_id,
                    rect: c.rect,
                    weight: wm.relative_size(nid),
                    floating: wm.is_floating(nid),
                    floating_rect: if c.floating { c.floating_rect } else { c.rect },
                    app_id: meta.app_id.clone(),
                    title: meta.title.clone(),
                    marks: c.marks.clone(),
                    annotation: meta.annotation.clone(),
                })
            })
            .collect();

        // Sort deterministically: focused or largest area first so role inference is stable.
        raw_windows.sort_by(|a, b| {
            let a_focus = focused_win == Some(a.win_id);
            let b_focus = focused_win == Some(b.win_id);
            b_focus
                .cmp(&a_focus)
                .then_with(|| {
                    let area_a = a.rect.w * a.rect.h;
                    let area_b = b.rect.w * b.rect.h;
                    area_b
                        .partial_cmp(&area_a)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.win_id.raw().cmp(&b.win_id.raw()))
        });

        let total_tiled_area: f32 = raw_windows
            .iter()
            .filter(|w| !w.floating)
            .map(|w| (w.rect.w * w.rect.h).max(1.0))
            .sum::<f32>()
            .max(1.0);

        let tiled_count = raw_windows.iter().filter(|w| !w.floating).count().max(1) as f32;
        let slots: Vec<WindowProfileSlot> = raw_windows
            .into_iter()
            .enumerate()
            .map(|(idx, cw)| {
                let role = match idx {
                    0 => PaneRole::Primary,
                    1 => PaneRole::Secondary,
                    2 => PaneRole::Reference,
                    _ => PaneRole::Utility,
                };
                let area_share =
                    ((cw.rect.w * cw.rect.h).max(1.0) / total_tiled_area) * tiled_count;
                let effective_weight = if (cw.weight - 1.0).abs() > 0.05 {
                    cw.weight.clamp(0.25, 6.0)
                } else {
                    area_share.clamp(0.4, 4.0)
                };
                let pinned_edge = infer_pinned_edge(cw.rect, ws_area, idx);
                WindowProfileSlot {
                    window_id: Some(cw.win_id),
                    app_id: (!cw.app_id.is_empty()).then_some(cw.app_id),
                    title_contains: (!cw.title.is_empty()).then_some(cw.title),
                    role,
                    weight: effective_weight,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge,
                    floating: cw.floating,
                    floating_rect: cw.floating.then_some(cw.floating_rect),
                    marks: cw.marks,
                    annotation: cw.annotation,
                }
            })
            .collect();

        let desc = description.unwrap_or_else(|| {
            format!(
                "Captured desktop profile `{trimmed}` ({} windows on workspace `{}`)",
                slots.len(),
                ws_name.as_deref().unwrap_or("1")
            )
        });

        let profile = DesktopProfile {
            name: trimmed.to_string(),
            description: desc,
            builtin: false,
            workspace: ws_name,
            layout_engine,
            layout_mode,
            inner_gap: Some(wm.inner_gap),
            outer_gap: Some(wm.outer_gap),
            focused_window: focused_win,
            slots,
            peek_agent_workspace: false,
        };
        Ok(profile)
    }

    /// Compile applying profile `name` against the current `wm` into an atomic [`ProfilePlan`]
    /// (`Vec<WmCommand>` + optional non-destructive `peek_workspace`).
    pub fn compile_apply(
        &self,
        wm: &WmState,
        name: &str,
        workspace_override: Option<&str>,
    ) -> Result<ProfilePlan, ProfileError> {
        let Some(profile) = self.profiles.get(name) else {
            return Err(ProfileError::NotFound(name.to_string()));
        };

        let target_ws = workspace_override
            .map(ToOwned::to_owned)
            .or_else(|| profile.workspace.clone())
            .or_else(|| {
                wm.active_workspace_id()
                    .and_then(|id| wm.workspaces.get(&id))
                    .map(|w| w.name.clone())
            })
            .unwrap_or_else(|| "1".to_string());

        let target_ws_id = wm.find_workspace_by_name(&target_ws);
        let is_agent_ws = target_ws_id
            .and_then(|id| wm.workspaces.get(&id))
            .is_some_and(|w| w.kind.is_agent());

        // Gather live candidate windows. For user workspaces, prefer non-agent windows first so
        // built-in profiles never yank sandboxed offscreen agent windows onto the user desktop!
        let mut all_candidates: Vec<LiveWindowInfo> = wm
            .window_to_node
            .iter()
            .filter_map(|(&win_id, &nid)| {
                let c = wm.containers.get(&nid)?;
                if wm.is_scratchpad_hidden(nid) {
                    return None;
                }
                let meta = c.as_leaf()?;
                let ws = wm.workspaces.get(&c.workspace)?;
                Some(LiveWindowInfo {
                    id: win_id,
                    app_id: meta.app_id.clone(),
                    title: meta.title.clone(),
                    marks: c.marks.clone(),
                    workspace: ws.name.clone(),
                    is_agent_ws: ws.kind.is_agent(),
                    has_annotation: !meta.annotation.is_empty(),
                })
            })
            .collect();
        all_candidates.sort_by_key(|w| w.id.raw());

        // Restrict candidate pool for built-ins to non-agent workspaces unless explicitly targeting
        // an agent workspace.
        let candidates: Vec<LiveWindowInfo> = if profile.builtin && !is_agent_ws {
            all_candidates
                .iter()
                .filter(|w| !w.is_agent_ws)
                .cloned()
                .collect()
        } else {
            all_candidates.clone()
        };

        if candidates.is_empty() && !profile.slots.is_empty() {
            return Err(ProfileError::NoCandidateWindows(profile.name.clone()));
        }

        let mut matched: Vec<(WindowId, WindowProfileSlot)> = Vec::new();
        let mut used: BTreeSet<WindowId> = BTreeSet::new();

        for slot in &profile.slots {
            if let Some(win) =
                match_slot_window(slot, &candidates, &used, &target_ws, profile.builtin)
            {
                used.insert(win);
                matched.push((win, slot.clone()));
            }
        }

        // Include any remaining tiled windows already on `target_ws` as secondary/utility slots so
        // no live window on that workspace gets stranded outside the solved layout.
        for cand in &candidates {
            if !used.contains(&cand.id) && cand.workspace == target_ws {
                used.insert(cand.id);
                let role = if matched.is_empty() {
                    PaneRole::Primary
                } else if matched.len() == 1 {
                    PaneRole::Secondary
                } else {
                    PaneRole::Utility
                };
                matched.push((
                    cand.id,
                    WindowProfileSlot {
                        window_id: Some(cand.id),
                        app_id: Some(cand.app_id.clone()),
                        title_contains: None,
                        role,
                        weight: role.default_weight(),
                        min_width: None,
                        min_height: None,
                        preferred_aspect: None,
                        pinned_edge: None,
                        floating: false,
                        floating_rect: None,
                        marks: Vec::new(),
                        annotation: AgentAnnotation::default(),
                    },
                ));
            }
        }

        let mut commands = Vec::new();
        if !is_agent_ws {
            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::SetWorkspaceEngine(profile.layout_engine));
        }

        if profile.inner_gap.is_some() || profile.outer_gap.is_some() {
            commands.push(WmCommand::SetGaps {
                inner: profile.inner_gap,
                outer: profile.outer_gap,
            });
        }

        let mut tiled_constraints: Vec<PaneConstraint> = Vec::new();
        let mut matched_windows: Vec<WindowId> = Vec::new();

        for (win, slot) in &matched {
            matched_windows.push(*win);
            commands.push(WmCommand::AssignWindowToWorkspace {
                window: *win,
                workspace: target_ws.clone(),
            });
            if !is_agent_ws {
                commands.push(WmCommand::FocusWindow(*win));
                commands.push(WmCommand::SetFloating(slot.floating));
                for mark in &slot.marks {
                    commands.push(WmCommand::Mark {
                        mark: mark.clone(),
                        add: true,
                        toggle: false,
                    });
                }
            }
            if !slot.annotation.is_empty() {
                commands.push(WmCommand::AnnotateWindow {
                    window: *win,
                    annotation: slot.annotation.clone(),
                });
            }
            if !slot.floating {
                tiled_constraints.push(PaneConstraint {
                    window_id: *win,
                    role: slot.role,
                    weight: slot.weight.max(0.1),
                    min_width: slot.min_width,
                    min_height: slot.min_height,
                    preferred_aspect: slot.preferred_aspect,
                    pinned_edge: slot.pinned_edge,
                });
            }
        }

        let bounds = target_ws_id
            .map(|id| wm.workspace_area(id))
            .or_else(|| {
                wm.focused_output
                    .and_then(|oid| wm.outputs.get(&oid))
                    .map(|o| o.usable_area)
            })
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0));
        let gap = profile.inner_gap.unwrap_or(wm.inner_gap);

        if !tiled_constraints.is_empty() {
            let solved = solve_spatial_constraints(bounds, gap, &tiled_constraints);
            commands.push(WmCommand::ApplySolvedLayout {
                workspace: target_ws.clone(),
                layout: solved,
            });
        }

        if !is_agent_ws {
            let focus_target = profile
                .focused_window
                .filter(|w| matched_windows.contains(w))
                .or_else(|| matched_windows.first().copied());
            if let Some(win) = focus_target {
                commands.push(WmCommand::FocusWindow(win));
            }
        }

        let peek_workspace = if profile.peek_agent_workspace {
            wm.workspaces
                .values()
                .filter(|ws| ws.kind.is_agent())
                .map(|ws| ws.name.clone())
                .min()
        } else {
            None
        };

        let summary = format!(
            "Applied desktop profile `{}` on workspace `{target_ws}` ({} windows matched)",
            profile.name,
            matched_windows.len()
        );

        Ok(ProfilePlan {
            profile_name: profile.name.clone(),
            label: format!("profile:{}", profile.name),
            summary,
            workspace: target_ws,
            commands,
            matched_windows,
            peek_workspace,
        })
    }
}

#[derive(Debug, Clone)]
struct LiveWindowInfo {
    id: WindowId,
    app_id: String,
    title: String,
    marks: Vec<String>,
    workspace: String,
    is_agent_ws: bool,
    has_annotation: bool,
}

fn infer_pinned_edge(rect: Rect, area: Rect, idx: usize) -> Option<PinnedEdge> {
    if idx == 0 || rect.is_empty() || area.is_empty() {
        return None;
    }
    let width_ratio = rect.w / area.w.max(1.0);
    let height_ratio = rect.h / area.h.max(1.0);
    let tol = 20.0;
    if height_ratio > 0.72 && width_ratio < 0.42 {
        if (rect.x - area.x).abs() <= tol {
            return Some(PinnedEdge::Left);
        }
        if (rect.right() - area.right()).abs() <= tol {
            return Some(PinnedEdge::Right);
        }
    }
    if width_ratio > 0.72 && height_ratio < 0.42 {
        if (rect.y - area.y).abs() <= tol {
            return Some(PinnedEdge::Top);
        }
        if (rect.bottom() - area.bottom()).abs() <= tol {
            return Some(PinnedEdge::Bottom);
        }
    }
    None
}

fn is_editor_hint(app_id: &str, title: &str) -> bool {
    let a = app_id.to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    [
        "code",
        "vscode",
        "zed",
        "nvim",
        "neovim",
        "helix",
        "hx",
        "emacs",
        "vim",
        "cursor",
        "idea",
        "rustrover",
        "editor",
    ]
    .iter()
    .any(|kw| a.contains(kw) || t.contains(kw))
}

fn is_browser_hint(app_id: &str, title: &str) -> bool {
    let a = app_id.to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    [
        "firefox",
        "chromium",
        "chrome",
        "brave",
        "zen",
        "browser",
        "github",
        "pull request",
        "pr ",
        "diff",
    ]
    .iter()
    .any(|kw| a.contains(kw) || t.contains(kw))
}

fn is_terminal_hint(app_id: &str, title: &str) -> bool {
    let a = app_id.to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    [
        "foot",
        "alacritty",
        "kitty",
        "wezterm",
        "ghostty",
        "term",
        "shell",
        "bash",
        "zsh",
        "fish",
        "btop",
        "logs",
    ]
    .iter()
    .any(|kw| a.contains(kw) || t.contains(kw))
}

fn match_slot_window(
    slot: &WindowProfileSlot,
    candidates: &[LiveWindowInfo],
    used: &BTreeSet<WindowId>,
    target_ws: &str,
    builtin: bool,
) -> Option<WindowId> {
    // 1. Exact WindowId match.
    if let Some(wid) = slot.window_id
        && !used.contains(&wid)
        && candidates.iter().any(|c| c.id == wid)
    {
        return Some(wid);
    }

    // 2. Mark match.
    if !slot.marks.is_empty()
        && let Some(c) = candidates.iter().find(|c| {
            !used.contains(&c.id) && slot.marks.iter().any(|m| c.marks.iter().any(|cm| cm == m))
        })
    {
        return Some(c.id);
    }

    // 3. Semantic role / app_id match.
    if let Some(app_hint) = slot.app_id.as_deref() {
        let lower = app_hint.to_ascii_lowercase();
        let found = if builtin {
            match lower.as_str() {
                "editor" => candidates
                    .iter()
                    .find(|c| !used.contains(&c.id) && is_editor_hint(&c.app_id, &c.title)),
                "browser" => candidates
                    .iter()
                    .find(|c| !used.contains(&c.id) && is_browser_hint(&c.app_id, &c.title)),
                "terminal" => candidates
                    .iter()
                    .find(|c| !used.contains(&c.id) && is_terminal_hint(&c.app_id, &c.title)),
                _ => candidates.iter().find(|c| {
                    !used.contains(&c.id)
                        && (c.app_id.eq_ignore_ascii_case(app_hint)
                            || c.app_id.to_ascii_lowercase().contains(&lower))
                }),
            }
        } else {
            candidates.iter().find(|c| {
                !used.contains(&c.id)
                    && (c.app_id.eq_ignore_ascii_case(app_hint)
                        || c.app_id.to_ascii_lowercase().contains(&lower))
            })
        };
        if let Some(c) = found {
            return Some(c.id);
        }
    }

    // 4. Title match.
    if let Some(title_hint) = slot.title_contains.as_deref() {
        let lower = title_hint.to_ascii_lowercase();
        if let Some(c) = candidates
            .iter()
            .find(|c| !used.contains(&c.id) && c.title.to_ascii_lowercase().contains(&lower))
        {
            return Some(c.id);
        }
    }

    // 5. Fallback: prefer windows already on target workspace (or annotated for swarm watch),
    //    then any unused candidate.
    candidates
        .iter()
        .find(|c| !used.contains(&c.id) && c.workspace == target_ws)
        .or_else(|| {
            candidates
                .iter()
                .find(|c| !used.contains(&c.id) && c.has_annotation)
        })
        .or_else(|| candidates.iter().find(|c| !used.contains(&c.id)))
        .map(|c| c.id)
}

#[cfg(test)]
mod tests {
    use poise_math::Size;

    use super::*;

    #[test]
    fn builtins_exist_and_cannot_be_deleted() {
        let mut store = ProfileStore::with_builtins();
        assert_eq!(store.len(), 3);
        assert!(store.get("deep-code").is_some());
        assert!(store.get("pr-review").is_some());
        assert!(store.get("ai-swarm-watch").is_some());
        assert_eq!(
            store.delete("deep-code"),
            Err(ProfileError::CannotDeleteBuiltin("deep-code".to_string()))
        );
    }

    #[test]
    fn save_apply_and_undo_custom_desktop_profile() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.inner_gap = 12.0;
        wm.outer_gap = 16.0;
        let (w_code, _) = wm.open_window("lib.rs - Helix", "helix");
        let (w_term, _) = wm.open_window("cargo test", "foot");
        wm.apply(WmCommand::FocusWindow(w_code));
        wm.apply(WmCommand::Mark {
            mark: "main-editor".to_string(),
            add: true,
            toggle: false,
        });
        wm.annotate_window(
            w_term,
            AgentAnnotation {
                badge: Some("TESTS".to_string()),
                status: Some("working".to_string()),
                owner: Some("agent-1".to_string()),
                tags: BTreeMap::new(),
            },
        );

        let saved = wm
            .save_profile("my-rust-dev", Some("Saved Rust setup".into()), None)
            .expect("capture profile");
        assert!(!saved.builtin);
        assert_eq!(saved.slots.len(), 2);
        assert_eq!(saved.inner_gap, Some(12.0));

        // Perturb layout and gaps.
        wm.apply_transaction(
            "perturb",
            vec![
                WmCommand::SetGaps {
                    inner: Some(2.0),
                    outer: Some(2.0),
                },
                WmCommand::SetLayout(LayoutMode::SplitV),
            ],
        );
        assert!((wm.inner_gap - 2.0).abs() < 0.01);

        // Compile and apply saved profile atomically with undo checkpoint.
        let plan = wm
            .profiles
            .compile_apply(&wm, "my-rust-dev", None)
            .expect("compile saved profile");
        assert_eq!(plan.matched_windows.len(), 2);
        let dry = wm.dry_run_transaction(&plan.commands);
        assert!(dry.changed);

        let outcome = wm.apply_transaction(&plan.label, plan.commands);
        assert!(outcome.checkpoint_id.is_some());
        assert!((wm.inner_gap - 12.0).abs() < 0.01);
        assert!(wm.check_invariants().is_ok());

        // Single undo reverts profile application cleanly!
        wm.undo().expect("undo profile apply");
        assert!((wm.inner_gap - 2.0).abs() < 0.01);
        assert!(wm.check_invariants().is_ok());

        // Delete custom profile cleanly.
        let deleted = wm.profiles.delete("my-rust-dev").expect("delete custom");
        assert_eq!(deleted.name, "my-rust-dev");
        assert!(wm.profiles.get("my-rust-dev").is_none());
    }

    #[test]
    fn builtin_ai_swarm_watch_suggests_agent_workspace_peek() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (_w1, _) = wm.open_window("notes", "helix");
        let (_w2, _) = wm.open_window("logs", "foot");
        wm.create_agent_workspace("agent:alpha", "alpha", Size::new(1000.0, 700.0))
            .expect("agent ws");

        let plan = wm
            .profiles
            .compile_apply(&wm, "ai-swarm-watch", None)
            .expect("compile ai-swarm-watch");
        assert_eq!(plan.peek_workspace.as_deref(), Some("agent:alpha"));
        assert_eq!(plan.matched_windows.len(), 2);
    }
}
