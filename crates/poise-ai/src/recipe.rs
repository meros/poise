//! Declarative workspace arrangement and built-in semantic workspace recipes.
//!
//! Recipes compile deterministically into an atomic sequence of [`WmCommand`]s
//! (plus optional composition-mode actions like PiP preview) so they support
//! `dry_run` diffing and single-step `undo()`.

use std::collections::BTreeMap;

use poise_wm::{
    AgentAnnotation, LayoutEngineKind, LayoutMode, SplitOrientation, WindowId, WmCommand, WmState,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RecipeError {
    #[error(
        "unknown workspace recipe `{0}` (available: focus-code, review-pr, side-by-side, pip-watch)"
    )]
    UnknownRecipe(String),
    #[error("invalid layout `{0}` (expected splith, splitv, tabbed, or stacked)")]
    InvalidLayout(String),
    #[error("invalid layout engine `{0}` (expected manual or master-stack)")]
    InvalidEngine(String),
    #[error("window {0} not found")]
    WindowNotFound(u64),
    #[error("no windows available to arrange for recipe `{0}`")]
    NoCandidateWindows(String),
}

/// Declarative specification for `poise.arrange_workspace` / `poise_arrange_workspace`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArrangeWorkspaceSpec {
    #[serde(default)]
    pub workspace: Option<String>,
    /// `"splith"`, `"splitv"`, `"tabbed"`, or `"stacked"`.
    #[serde(default)]
    pub layout: Option<String>,
    /// `"manual"` or `"master-stack"`.
    #[serde(default)]
    pub engine: Option<String>,
    /// Ordered list of window IDs to place on the workspace (untiling/unfloating as needed).
    #[serde(default)]
    pub windows: Vec<u64>,
    #[serde(default)]
    pub focus_window: Option<u64>,
    #[serde(default)]
    pub inner_gap: Option<f32>,
    #[serde(default)]
    pub outer_gap: Option<f32>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Built-in semantic workspace recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceRecipe {
    FocusCode,
    ReviewPr,
    SideBySide,
    PipWatch,
}

impl WorkspaceRecipe {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FocusCode => "focus-code",
            Self::ReviewPr => "review-pr",
            Self::SideBySide => "side-by-side",
            Self::PipWatch => "pip-watch",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::FocusCode => {
                "Master-stack coding layout focusing the editor with helper panes stacked"
            }
            Self::ReviewPr => {
                "Side-by-side PR review layout pairing code editor and browser/diff pane"
            }
            Self::SideBySide => "Even horizontal split across windows on the target workspace",
            Self::PipWatch => {
                "Pin a secondary/media window as a live Picture-in-Picture clone while keeping focus on primary work"
            }
        }
    }

    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::FocusCode,
            Self::ReviewPr,
            Self::SideBySide,
            Self::PipWatch,
        ]
    }

    pub fn parse(name: &str) -> Result<Self, RecipeError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "focus-code" | "focus_code" => Ok(Self::FocusCode),
            "review-pr" | "review_pr" => Ok(Self::ReviewPr),
            "side-by-side" | "side_by_side" => Ok(Self::SideBySide),
            "pip-watch" | "pip_watch" => Ok(Self::PipWatch),
            other => Err(RecipeError::UnknownRecipe(other.to_string())),
        }
    }
}

/// Optional parameters when applying a [`WorkspaceRecipe`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeParams {
    pub recipe: String,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub target_window: Option<u64>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Compiled atomic plan produced by a recipe or declarative arrangement.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipePlan {
    pub label: String,
    pub summary: String,
    pub commands: Vec<WmCommand>,
    /// Optional Picture-in-Picture window to enable (for `pip-watch`).
    pub pip_window: Option<WindowId>,
}

fn parse_layout_mode(raw: &str) -> Result<LayoutMode, RecipeError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "splith" | "horizontal" | "h" => Ok(LayoutMode::SplitH),
        "splitv" | "vertical" | "v" => Ok(LayoutMode::SplitV),
        "tabbed" | "tabs" => Ok(LayoutMode::Tabbed),
        "stacked" | "stacking" => Ok(LayoutMode::Stacked),
        other => Err(RecipeError::InvalidLayout(other.to_string())),
    }
}

fn parse_layout_engine(raw: &str) -> Result<LayoutEngineKind, RecipeError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" | "manual-tree" | "manual_tree" => Ok(LayoutEngineKind::ManualTree),
        "master" | "master-stack" | "master_stack" => Ok(LayoutEngineKind::MasterStack),
        other => Err(RecipeError::InvalidEngine(other.to_string())),
    }
}

/// Compile a declarative [`ArrangeWorkspaceSpec`] into an atomic [`RecipePlan`].
pub fn compile_arrange_workspace(
    wm: &WmState,
    spec: &ArrangeWorkspaceSpec,
) -> Result<RecipePlan, RecipeError> {
    for &raw_id in &spec.windows {
        if !wm.window_to_node.contains_key(&WindowId(raw_id)) {
            return Err(RecipeError::WindowNotFound(raw_id));
        }
    }
    if let Some(focus_id) = spec.focus_window
        && !wm.window_to_node.contains_key(&WindowId(focus_id))
    {
        return Err(RecipeError::WindowNotFound(focus_id));
    }

    let target_ws = spec
        .workspace
        .clone()
        .or_else(|| {
            wm.active_workspace_id()
                .and_then(|id| wm.workspaces.get(&id))
                .map(|w| w.name.clone())
        })
        .unwrap_or_else(|| "1".to_string());

    let engine = match spec.engine.as_deref() {
        Some(raw) => Some(parse_layout_engine(raw)?),
        None => None,
    };
    let layout = match spec.layout.as_deref() {
        Some(raw) => Some(parse_layout_mode(raw)?),
        None => None,
    };

    let mut commands = Vec::new();
    commands.push(WmCommand::FocusWorkspace(target_ws.clone()));

    if let Some(eng) = engine {
        commands.push(WmCommand::SetWorkspaceEngine(eng));
    }

    for &raw_id in &spec.windows {
        let win = WindowId(raw_id);
        commands.push(WmCommand::FocusWindow(win));
        commands.push(WmCommand::SetFloating(false));
        commands.push(WmCommand::MoveToWorkspace(target_ws.clone()));
    }

    commands.push(WmCommand::FocusWorkspace(target_ws.clone()));

    if let Some(first_win) = spec.windows.first().copied() {
        commands.push(WmCommand::FocusWindow(WindowId(first_win)));
    }
    if let Some(mode) = layout {
        commands.push(WmCommand::SetLayout(mode));
    }

    if spec.inner_gap.is_some() || spec.outer_gap.is_some() {
        commands.push(WmCommand::SetGaps {
            inner: spec.inner_gap,
            outer: spec.outer_gap,
        });
    }

    if let Some(focus_id) = spec.focus_window {
        commands.push(WmCommand::FocusWindow(WindowId(focus_id)));
    }

    let label = format!("arrange_workspace:{target_ws}");
    let summary = format!(
        "Arrange workspace `{target_ws}` ({} windows, engine={:?}, layout={:?})",
        spec.windows.len(),
        engine,
        layout
    );

    Ok(RecipePlan {
        label,
        summary,
        commands,
        pip_window: None,
    })
}

fn is_editor_window(app_id: &str, title: &str) -> bool {
    let app = app_id.to_ascii_lowercase();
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
    ]
    .iter()
    .any(|kw| app.contains(kw) || t.contains(kw))
}

fn is_browser_or_review_window(app_id: &str, title: &str) -> bool {
    let app = app_id.to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    [
        "firefox",
        "chromium",
        "chrome",
        "brave",
        "zen",
        "safari",
        "epiphany",
        "github",
        "pull request",
        "diff",
    ]
    .iter()
    .any(|kw| app.contains(kw) || t.contains(kw))
}

fn is_media_or_watch_window(app_id: &str, title: &str) -> bool {
    let app = app_id.to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    [
        "mpv", "vlc", "obs", "youtube", "twitch", "video", "meet", "teams", "browser", "firefox",
        "chromium",
    ]
    .iter()
    .any(|kw| app.contains(kw) || t.contains(kw))
}

fn all_window_info(wm: &WmState) -> Vec<(WindowId, String, String, String)> {
    wm.window_to_node
        .iter()
        .filter_map(|(&win_id, &node_id)| {
            let c = wm.containers.get(&node_id)?;
            let meta = c.as_leaf()?;
            let ws_name = wm
                .workspaces
                .get(&c.workspace)
                .map_or_else(|| c.workspace.0.to_string(), |w| w.name.clone());
            Some((win_id, meta.app_id.clone(), meta.title.clone(), ws_name))
        })
        .collect()
}

/// Compile a built-in [`WorkspaceRecipe`] against the current [`WmState`].
pub fn compile_recipe(
    wm: &WmState,
    recipe: WorkspaceRecipe,
    workspace: Option<&str>,
    target_window: Option<WindowId>,
) -> Result<RecipePlan, RecipeError> {
    if let Some(win) = target_window
        && !wm.window_to_node.contains_key(&win)
    {
        return Err(RecipeError::WindowNotFound(win.raw()));
    }

    let windows = all_window_info(wm);
    if windows.is_empty() {
        return Err(RecipeError::NoCandidateWindows(recipe.name().to_string()));
    }

    let target_ws = workspace
        .map(ToOwned::to_owned)
        .or_else(|| {
            wm.active_workspace_id()
                .and_then(|id| wm.workspaces.get(&id))
                .map(|w| w.name.clone())
        })
        .unwrap_or_else(|| "1".to_string());

    let mut commands = Vec::new();
    let mut pip_window = None;

    let summary = match recipe {
        WorkspaceRecipe::FocusCode => {
            let primary = target_window
                .or_else(|| {
                    windows
                        .iter()
                        .find(|(_, app, title, _)| is_editor_window(app, title))
                        .map(|(w, _, _, _)| *w)
                })
                .or_else(|| wm.focused_window())
                .unwrap_or(windows[0].0);

            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack));
            commands.push(WmCommand::FocusWindow(primary));
            commands.push(WmCommand::SetFloating(false));
            commands.push(WmCommand::MoveToWorkspace(target_ws.clone()));
            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::FocusWindow(primary));
            commands.push(WmCommand::AnnotateWindow {
                window: primary,
                annotation: AgentAnnotation {
                    badge: Some("CODE".to_string()),
                    status: Some("focused".to_string()),
                    owner: Some("recipe:focus-code".to_string()),
                    tags: BTreeMap::new(),
                },
            });
            format!(
                "Applied focus-code on workspace `{target_ws}` with master window {}",
                primary.raw()
            )
        }
        WorkspaceRecipe::ReviewPr => {
            let code_win = target_window
                .or_else(|| {
                    windows
                        .iter()
                        .find(|(_, app, title, _)| is_editor_window(app, title))
                        .map(|(w, _, _, _)| *w)
                })
                .unwrap_or(windows[0].0);
            let review_win = windows
                .iter()
                .find(|(w, app, title, _)| {
                    *w != code_win && is_browser_or_review_window(app, title)
                })
                .or_else(|| windows.iter().find(|(w, _, _, _)| *w != code_win))
                .map(|(w, _, _, _)| *w);

            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree));
            for w in std::iter::once(code_win).chain(review_win) {
                commands.push(WmCommand::FocusWindow(w));
                commands.push(WmCommand::SetFloating(false));
                commands.push(WmCommand::MoveToWorkspace(target_ws.clone()));
            }
            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::FocusWindow(code_win));
            commands.push(WmCommand::SetLayout(LayoutMode::SplitH));
            commands.push(WmCommand::AnnotateWindow {
                window: code_win,
                annotation: AgentAnnotation {
                    badge: Some("CODE".to_string()),
                    status: Some("review".to_string()),
                    owner: Some("recipe:review-pr".to_string()),
                    tags: BTreeMap::new(),
                },
            });
            if let Some(rw) = review_win {
                commands.push(WmCommand::AnnotateWindow {
                    window: rw,
                    annotation: AgentAnnotation {
                        badge: Some("PR".to_string()),
                        status: Some("review".to_string()),
                        owner: Some("recipe:review-pr".to_string()),
                        tags: BTreeMap::new(),
                    },
                });
            }
            format!(
                "Applied review-pr on workspace `{target_ws}` pairing {} with {:?}",
                code_win.raw(),
                review_win.map(WindowId::raw)
            )
        }
        WorkspaceRecipe::SideBySide => {
            let ws_windows: Vec<WindowId> = windows
                .iter()
                .filter(|(_, _, _, ws)| ws == &target_ws)
                .map(|(w, _, _, _)| *w)
                .collect();
            let chosen: Vec<WindowId> = if ws_windows.len() >= 2 {
                ws_windows
            } else {
                windows.iter().take(2).map(|(w, _, _, _)| *w).collect()
            };

            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            commands.push(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree));
            for &w in &chosen {
                commands.push(WmCommand::FocusWindow(w));
                commands.push(WmCommand::SetFloating(false));
                commands.push(WmCommand::MoveToWorkspace(target_ws.clone()));
            }
            commands.push(WmCommand::FocusWorkspace(target_ws.clone()));
            if let Some(&first) = chosen.first() {
                commands.push(WmCommand::FocusWindow(first));
                commands.push(WmCommand::Split(SplitOrientation::Horizontal));
                commands.push(WmCommand::SetLayout(LayoutMode::SplitH));
            }
            if let Some(target) = target_window {
                commands.push(WmCommand::FocusWindow(target));
            }
            format!(
                "Applied side-by-side on workspace `{target_ws}` across {} windows",
                chosen.len()
            )
        }
        WorkspaceRecipe::PipWatch => {
            let watch_win = target_window
                .or_else(|| {
                    windows
                        .iter()
                        .find(|(_, app, title, _)| is_media_or_watch_window(app, title))
                        .map(|(w, _, _, _)| *w)
                })
                .or_else(|| {
                    let focused = wm.focused_window();
                    windows
                        .iter()
                        .find(|(w, _, _, _)| Some(*w) != focused)
                        .map(|(w, _, _, _)| *w)
                })
                .unwrap_or(windows[0].0);

            pip_window = Some(watch_win);
            commands.push(WmCommand::AnnotateWindow {
                window: watch_win,
                annotation: AgentAnnotation {
                    badge: Some("PIP".to_string()),
                    status: Some("watching".to_string()),
                    owner: Some("recipe:pip-watch".to_string()),
                    tags: BTreeMap::new(),
                },
            });
            format!(
                "Pinned window {} into live PiP watch preview",
                watch_win.raw()
            )
        }
    };

    Ok(RecipePlan {
        label: format!("recipe:{}", recipe.name()),
        summary,
        commands,
        pip_window,
    })
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    #[test]
    fn recipes_compile_and_execute_atomically_with_undo() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w_code, _) = wm.open_window("main.rs - Neovim", "nvim");
        let (w_web, _) = wm.open_window("PR #42 - Firefox", "firefox");
        wm.apply(WmCommand::FocusWindow(w_web));
        wm.apply(WmCommand::MoveToWorkspace("2".to_string()));
        wm.apply(WmCommand::FocusWorkspace("1".to_string()));

        // Compile & dry-run review-pr onto workspace 1.
        let plan = compile_recipe(&wm, WorkspaceRecipe::ReviewPr, Some("1"), None)
            .expect("compile review-pr");
        let dry = wm.dry_run_transaction(&plan.commands);
        assert!(dry.changed);
        // Live state untouched after dry run: w_web still on workspace 2.
        assert_ne!(wm.window_workspace(w_code), wm.window_workspace(w_web));

        // Commit recipe atomically, then undo in one step.
        let outcome = wm.apply_transaction(&plan.label, plan.commands);
        assert!(outcome.checkpoint_id.is_some());
        assert_eq!(wm.window_workspace(w_code), wm.window_workspace(w_web));
        assert_eq!(
            wm.window_annotation(w_code).unwrap().badge.as_deref(),
            Some("CODE")
        );
        assert_eq!(
            wm.window_annotation(w_web).unwrap().badge.as_deref(),
            Some("PR")
        );
        assert!(wm.check_invariants().is_ok());

        wm.undo().expect("undo recipe");
        assert_ne!(wm.window_workspace(w_code), wm.window_workspace(w_web));
        assert!(wm.window_annotation(w_code).unwrap().is_empty());
        assert!(wm.check_invariants().is_ok());
    }

    #[test]
    fn arrange_workspace_compiles_and_validates() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("a", "foot");
        let (w2, _) = wm.open_window("b", "foot");

        let spec = ArrangeWorkspaceSpec {
            workspace: Some("3".to_string()),
            layout: Some("tabbed".to_string()),
            engine: Some("manual".to_string()),
            windows: vec![w1.raw(), w2.raw()],
            focus_window: Some(w1.raw()),
            inner_gap: Some(6.0),
            outer_gap: Some(10.0),
            dry_run: false,
        };
        let plan = compile_arrange_workspace(&wm, &spec).expect("valid arrange");
        let outcome = wm.apply_transaction(plan.label, plan.commands);
        assert!(outcome.diff.changed);
        assert_eq!(wm.focused_window(), Some(w1));
        assert!((wm.inner_gap - 6.0).abs() < 0.01);
        assert!(wm.check_invariants().is_ok());

        // Missing window ID returns error cleanly.
        let bad = ArrangeWorkspaceSpec {
            windows: vec![9999],
            ..ArrangeWorkspaceSpec::default()
        };
        assert_eq!(
            compile_arrange_workspace(&wm, &bad),
            Err(RecipeError::WindowNotFound(9999))
        );
    }
}
