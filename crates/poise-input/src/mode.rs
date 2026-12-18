use poise_math::{LinearRgba, Mat4, Oklch, Point, Rect, Squircle};
use poise_scene::{SceneGraph, SceneNodeId, SceneNodeKind, SceneOverride, SceneReconciler};
use poise_wm::{WindowId, WmCommand, WmState};
use serde::{Deserialize, Serialize};

use crate::hit_test::{HitResult, hit_test};
use crate::keymap::{InputAction, Keymap, Modifiers};

/// Presentation layout for non-destructive zero-copy Agent Peek overlays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentPeekStyle {
    /// Floating Picture-in-Picture mirror card in the upper-right corner.
    #[default]
    Pip,
    /// Right-edge vertical split mirror panel.
    Split,
}

impl AgentPeekStyle {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pip => "pip",
            Self::Split => "split",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pip" | "card" | "floating" => Some(Self::Pip),
            "split" | "side" | "right" => Some(Self::Split),
            _ => None,
        }
    }
}

/// Active non-destructive Agent Peek override configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPeekState {
    pub workspace: String,
    pub style: AgentPeekStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
    Other(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    PointerMotion {
        pos: Point,
    },
    PointerButton {
        pos: Point,
        button: PointerButton,
        pressed: bool,
    },
    Key {
        modifiers: Modifiers,
        key: String,
        pressed: bool,
    },
}

/// Outcome returned by the active `CompositionMode` when processing an `InputEvent`.
#[derive(Debug, Clone, PartialEq)]
pub enum ModeOutcome {
    /// Forward the event directly to the focused/hovered Wayland client.
    ForwardToClient { hit: Option<HitResult> },
    /// Dispatch a high-level action (WM command, spawn, mode toggle, quit).
    Action(InputAction),
    /// Event consumed internally by the composition mode (e.g. hover highlight in Overview).
    Consumed,
    /// Pop this mode and optionally commit one atomic WM command.
    Pop { commit: Option<WmCommand> },
}

/// Non-destructive composition mode trait.
///
/// Modes override scene presentation via `scene_overrides` and intercept input without
/// mutating `poise-wm` until the user commits an action.
pub trait CompositionMode {
    fn name(&self) -> &'static str;

    fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome;

    fn scene_overrides(
        &self,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride>;
}

/// Base mode: normal tiling/floating interaction with optional zero-copy PiP and Agent Peek.
#[derive(Debug, Default)]
pub struct NormalMode {
    pub clone_preview_window: Option<WindowId>,
    pub agent_peek: Option<AgentPeekState>,
}

impl NormalMode {
    fn is_peek_window(&self, wm: &WmState, win: WindowId) -> bool {
        let Some(peek) = &self.agent_peek else {
            return false;
        };
        let Some(ws_id) = wm.window_workspace(win) else {
            return false;
        };
        wm.workspaces
            .get(&ws_id)
            .is_some_and(|ws| ws.name == peek.workspace)
    }

    fn agent_peek_overrides(
        peek: &AgentPeekState,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let Some(ws_id) = wm.find_workspace_by_name(&peek.workspace) else {
            return Vec::new();
        };

        let frame_rect = match peek.style {
            AgentPeekStyle::Pip => {
                let w = (output_rect.w * 0.34).clamp(240.0, 520.0);
                let h = (output_rect.h * 0.34).clamp(150.0, 320.0);
                Rect::new(output_rect.right() - w - 20.0, output_rect.y + 20.0, w, h)
            }
            AgentPeekStyle::Split => {
                let w = (output_rect.w * 0.38).clamp(280.0, (output_rect.w * 0.5).max(280.0));
                let h = (output_rect.h - 24.0).max(120.0);
                Rect::new(output_rect.right() - w - 12.0, output_rect.y + 12.0, w, h)
            }
        };

        let accent = Oklch::new(0.76, 0.16, 175.0, 1.0).to_linear_rgba();
        let backdrop = Oklch::new(0.14, 0.02, 225.0, 0.94).to_linear_rgba();
        let tile_frame = Oklch::new(0.62, 0.10, 175.0, 0.88).to_linear_rgba();

        let mut overrides = vec![
            SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 30_000),
                kind: SceneNodeKind::SolidRect { color: accent },
                local_rect: frame_rect.expand(2.5),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::smooth(14.0)),
                z_index: 860,
            },
            SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 30_001),
                kind: SceneNodeKind::SolidRect { color: backdrop },
                local_rect: frame_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.94,
                clip: Some(Squircle::smooth(12.0)),
                z_index: 861,
            },
        ];

        let mut ws_windows: Vec<(WindowId, Rect)> = wm
            .window_to_node
            .iter()
            .filter_map(|(&win, &nid)| {
                let c = wm.containers.get(&nid)?;
                if c.workspace != ws_id || wm.scratchpad.contains(&nid) {
                    return None;
                }
                Some((win, c.rect))
            })
            .collect();
        ws_windows.sort_by_key(|(w, _)| w.raw());

        if ws_windows.is_empty() {
            return overrides;
        }

        let inner = frame_rect.inset(8.0);
        let src_area = wm.workspace_area(ws_id);
        let src_w = src_area.w.max(1.0);
        let src_h = src_area.h.max(1.0);
        let scale_x = inner.w / src_w;
        let scale_y = inner.h / src_h;
        let count = ws_windows.len();

        for (i, (win, win_rect)) in ws_windows.into_iter().enumerate() {
            let Some(surface) = reconciler.surface_for_window(win) else {
                continue;
            };
            let tile_rect = if !win_rect.is_empty() {
                let rx = inner.x + (win_rect.x - src_area.x) * scale_x;
                let ry = inner.y + (win_rect.y - src_area.y) * scale_y;
                let rw = (win_rect.w * scale_x).max(24.0);
                let rh = (win_rect.h * scale_y).max(24.0);
                Rect::new(rx, ry, rw, rh).inset(2.0)
            } else {
                let cell_w = inner.w / (count as f32);
                Rect::new(inner.x + (i as f32) * cell_w, inner.y, cell_w, inner.h).inset(2.0)
            };

            let base_id = u64::MAX - 30_100 - (i as u64) * 2;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id),
                kind: SceneNodeKind::SolidRect { color: tile_frame },
                local_rect: tile_rect.expand(1.5),
                transform: Mat4::IDENTITY,
                opacity: 0.92,
                clip: Some(Squircle::smooth(8.0)),
                z_index: 862,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 1),
                kind: SceneNodeKind::CloneNode {
                    source: surface,
                    window: Some(win),
                    prefer_mipmapped: true,
                },
                local_rect: tile_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(6.0)),
                z_index: 863,
            });
        }

        overrides
    }
}

impl CompositionMode for NormalMode {
    fn name(&self) -> &'static str {
        "normal"
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        match event {
            InputEvent::Key {
                modifiers,
                key,
                pressed,
            } => {
                if let Some(binding) = keymap.lookup_full(
                    &wm.active_binding_mode,
                    *modifiers,
                    key,
                    *pressed,
                    false,
                    false,
                ) {
                    return ModeOutcome::Action(binding.action.clone());
                }
                ModeOutcome::ForwardToClient { hit: None }
            }
            InputEvent::PointerMotion { pos } => ModeOutcome::ForwardToClient {
                hit: hit_test(scene, *pos),
            },
            InputEvent::PointerButton { pos, pressed, .. } => {
                let hit = hit_test(scene, *pos);
                if *pressed
                    && let Some(h) = hit
                    && let Some(win) = h.window_id
                {
                    if h.is_clone && self.is_peek_window(wm, win) {
                        return ModeOutcome::Consumed;
                    }
                    return ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(win)));
                }
                ModeOutcome::ForwardToClient { hit }
            }
        }
    }

    fn scene_overrides(
        &self,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let mut overrides = Vec::new();

        // Optional non-destructive Agent Peek overlay mirroring an offscreen Agent Workspace.
        if let Some(peek) = &self.agent_peek {
            overrides.extend(Self::agent_peek_overrides(
                peek,
                wm,
                reconciler,
                output_rect,
            ));
        }

        // Optional Picture-in-Picture zero-copy live clone preview in bottom-right corner.
        if let Some(win) = self.clone_preview_window
            && let Some(surface) = reconciler.surface_for_window(win)
        {
            let pip_w = (output_rect.w * 0.24).clamp(180.0, 360.0);
            let pip_h = (output_rect.h * 0.24).clamp(110.0, 220.0);
            let pip_rect = Rect::new(
                output_rect.right() - pip_w - 20.0,
                output_rect.bottom() - pip_h - 20.0,
                pip_w,
                pip_h,
            );
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 200),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.75, 0.14, 235.0, 1.0).to_linear_rgba(),
                },
                local_rect: pip_rect.expand(2.0),
                transform: Mat4::IDENTITY,
                opacity: 0.95,
                clip: Some(Squircle::smooth(10.0)),
                z_index: 900,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 199),
                kind: SceneNodeKind::CloneNode {
                    source: surface,
                    window: Some(win),
                    prefer_mipmapped: true,
                },
                local_rect: pip_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(8.0)),
                z_index: 901,
            });
        }

        overrides
    }
}

/// Non-destructive Exposé / Workspace Overview mode.
///
/// Renders zero-copy `CloneNode` tiles for every managed window in an interactive grid
/// without mutating `poise-wm`; clicking a tile or pressing Enter focuses that window
/// atomically and exits overview.
#[derive(Debug, Default)]
pub struct OverviewMode {
    pub selected_index: usize,
    pub hovered_window: Option<WindowId>,
}

impl OverviewMode {
    fn all_windows(wm: &WmState) -> Vec<WindowId> {
        wm.window_to_node.keys().copied().collect()
    }
}

impl CompositionMode for OverviewMode {
    fn name(&self) -> &'static str {
        "overview"
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        let windows = Self::all_windows(wm);
        match event {
            InputEvent::PointerMotion { pos } => {
                self.hovered_window = hit_test(scene, *pos).and_then(|h| h.window_id);
                if let Some(hw) = self.hovered_window
                    && let Some(idx) = windows.iter().position(|&w| w == hw)
                {
                    self.selected_index = idx;
                }
                ModeOutcome::Consumed
            }
            InputEvent::PointerButton {
                pos,
                button: PointerButton::Left,
                pressed: true,
            } => {
                if let Some(hit) = hit_test(scene, *pos)
                    && let Some(win) = hit.window_id
                {
                    return ModeOutcome::Pop {
                        commit: Some(WmCommand::FocusWindow(win)),
                    };
                }
                ModeOutcome::Pop { commit: None }
            }
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => {
                if matches!(
                    keymap.lookup(*modifiers, key),
                    Some(InputAction::ToggleOverview)
                ) || key.eq_ignore_ascii_case("escape")
                {
                    return ModeOutcome::Pop { commit: None };
                }
                if key.eq_ignore_ascii_case("return") {
                    let chosen = self
                        .hovered_window
                        .or_else(|| windows.get(self.selected_index).copied());
                    return ModeOutcome::Pop {
                        commit: chosen.map(WmCommand::FocusWindow),
                    };
                }
                if !windows.is_empty() {
                    match key.to_ascii_lowercase().as_str() {
                        "h" | "left" => {
                            self.selected_index = self.selected_index.saturating_sub(1);
                            self.hovered_window = windows.get(self.selected_index).copied();
                        }
                        "l" | "right" | "tab" => {
                            self.selected_index = (self.selected_index + 1) % windows.len();
                            self.hovered_window = windows.get(self.selected_index).copied();
                        }
                        _ => {}
                    }
                }
                ModeOutcome::Consumed
            }
            _ => ModeOutcome::Consumed,
        }
    }

    fn scene_overrides(
        &self,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let mut overrides = vec![SceneOverride::HideBaseLayer {
            backdrop_color: LinearRgba::new(0.015, 0.018, 0.03, 1.0),
        }];

        let windows = Self::all_windows(wm);
        if windows.is_empty() {
            return overrides;
        }

        let count = windows.len();
        let cols = (count as f32).sqrt().ceil().max(1.0) as usize;
        let rows = count.div_ceil(cols).max(1);
        let margin = 48.0;
        let gap = 28.0;
        let grid_w =
            (output_rect.w - 2.0 * margin - gap * (cols.saturating_sub(1) as f32)).max(64.0);
        let grid_h =
            (output_rect.h - 2.0 * margin - gap * (rows.saturating_sub(1) as f32)).max(64.0);
        let cell_w = grid_w / (cols as f32);
        let cell_h = grid_h / (rows as f32);

        let selected_win = self
            .hovered_window
            .or_else(|| windows.get(self.selected_index).copied());
        let highlight = Oklch::new(0.78, 0.16, 235.0, 1.0).to_linear_rgba();
        let subtle = Oklch::new(0.32, 0.02, 240.0, 1.0).to_linear_rgba();

        for (i, win) in windows.into_iter().enumerate() {
            let Some(surface) = reconciler.surface_for_window(win) else {
                continue;
            };
            let col = i % cols;
            let row = i / cols;
            let x = output_rect.x + margin + (col as f32) * (cell_w + gap);
            let y = output_rect.y + margin + (row as f32) * (cell_h + gap);
            let tile_rect = Rect::new(x, y, cell_w, cell_h);
            let is_selected = selected_win == Some(win);
            let base_id = u64::MAX - 10_000 - (i as u64) * 2;

            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id),
                kind: SceneNodeKind::SolidRect {
                    color: if is_selected { highlight } else { subtle },
                },
                local_rect: tile_rect.expand(if is_selected { 3.0 } else { 1.5 }),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(12.0)),
                z_index: 500,
            });

            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 1),
                kind: SceneNodeKind::CloneNode {
                    source: surface,
                    window: Some(win),
                    prefer_mipmapped: true,
                },
                local_rect: tile_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(10.0)),
                z_index: 501,
            });
        }

        overrides
    }
}

/// Non-destructive Composition Mode Stack (`NormalMode` permanently at bottom).
pub struct CompositionModeStack {
    base: NormalMode,
    overlays: Vec<Box<dyn CompositionMode>>,
}

impl Default for CompositionModeStack {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositionModeStack {
    #[must_use]
    pub fn new() -> Self {
        Self {
            base: NormalMode::default(),
            overlays: Vec::new(),
        }
    }

    #[must_use]
    pub fn active_mode_name(&self) -> &'static str {
        self.overlays
            .last()
            .map_or_else(|| self.base.name(), |m| m.name())
    }

    #[must_use]
    pub fn is_overview_active(&self) -> bool {
        self.active_mode_name() == "overview"
    }

    pub fn push(&mut self, mode: Box<dyn CompositionMode>) {
        self.overlays.push(mode);
    }

    pub fn pop(&mut self) -> bool {
        self.overlays.pop().is_some()
    }

    pub fn toggle_overview(&mut self) {
        if self.is_overview_active() {
            self.overlays.pop();
        } else {
            self.overlays.push(Box::new(OverviewMode::default()));
        }
    }

    pub fn set_overview(&mut self, enabled: bool) {
        if enabled && !self.is_overview_active() {
            self.overlays.push(Box::new(OverviewMode::default()));
        } else if !enabled && self.is_overview_active() {
            self.overlays.pop();
        }
    }

    #[must_use]
    pub fn clone_preview_window(&self) -> Option<WindowId> {
        self.base.clone_preview_window
    }

    pub fn set_clone_preview(&mut self, window: Option<WindowId>) {
        self.base.clone_preview_window = window;
    }

    pub fn toggle_clone_preview(&mut self, window: Option<WindowId>) {
        if self.base.clone_preview_window.is_some() {
            self.base.clone_preview_window = None;
        } else {
            self.base.clone_preview_window = window;
        }
    }

    #[must_use]
    pub fn peek_workspace(&self) -> Option<&str> {
        self.base.agent_peek.as_ref().map(|p| p.workspace.as_str())
    }

    #[must_use]
    pub fn peek_style(&self) -> Option<AgentPeekStyle> {
        self.base.agent_peek.as_ref().map(|p| p.style)
    }

    pub fn set_agent_peek(&mut self, workspace: Option<String>, style: AgentPeekStyle) {
        self.base.agent_peek = workspace.map(|ws| AgentPeekState {
            workspace: ws,
            style,
        });
    }

    pub fn clear_agent_peek(&mut self) {
        self.base.agent_peek = None;
    }

    pub fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        let outcome = if let Some(top) = self.overlays.last_mut() {
            top.handle_event(event, wm, scene, keymap)
        } else {
            self.base.handle_event(event, wm, scene, keymap)
        };

        if let ModeOutcome::Pop { commit } = outcome {
            self.overlays.pop();
            if let Some(cmd) = commit {
                return ModeOutcome::Action(InputAction::Wm(cmd));
            }
            return ModeOutcome::Consumed;
        }
        outcome
    }

    #[must_use]
    pub fn scene_overrides(
        &self,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        if let Some(top) = self.overlays.last() {
            top.scene_overrides(wm, reconciler, output_rect)
        } else {
            self.base.scene_overrides(wm, reconciler, output_rect)
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_scene::ReconcilerConfig;

    use super::*;

    #[test]
    fn overview_mode_is_non_destructive_and_commits_focus_on_click() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("first", "app");
        let (w2, _) = wm.open_window("second", "app");
        assert_eq!(wm.focused_window(), Some(w2));

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig::default());
        reconciler.reconcile(&wm, &mut scene, 0);

        let mut stack = CompositionModeStack::new();
        let keymap = Keymap::default_sway_like("foot");
        stack.toggle_overview();
        assert!(stack.is_overview_active());

        // Apply non-destructive overrides to scene; WM state is completely untouched.
        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);
        assert_eq!(wm.focused_window(), Some(w2));

        // Click first tile in overview grid (left half of 1280x720).
        let outcome = stack.handle_event(
            &InputEvent::PointerButton {
                pos: Point::new(200.0, 300.0),
                button: PointerButton::Left,
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_overview_active());
        assert_eq!(
            outcome,
            ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(w1)))
        );
    }

    #[test]
    fn agent_peek_renders_zero_copy_clones_and_hit_tests_without_stealing_focus() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (user_win, _) = wm.open_window("user-code", "nvim");
        let user_ws = wm.active_workspace_id().unwrap();

        let (agent_ws, _) = wm
            .create_agent_workspace("agent-1", "claude", poise_math::Size::new(800.0, 600.0))
            .expect("agent ws");
        let (a1, _) = wm
            .open_window_on_workspace(agent_ws, "agent-browser", "chromium")
            .expect("a1");
        let (a2, _) = wm
            .open_window_on_workspace(agent_ws, "agent-logs", "foot")
            .expect("a2");
        assert_eq!(wm.focused_window(), Some(user_win));
        assert!(!wm.is_window_visible(a1));
        assert!(!wm.is_window_visible(a2));

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig::default());
        reconciler.reconcile(&wm, &mut scene, 0);

        let mut stack = CompositionModeStack::new();
        let keymap = Keymap::default_sway_like("foot");
        stack.set_agent_peek(Some("agent-1".to_string()), AgentPeekStyle::Pip);
        assert_eq!(stack.peek_workspace(), Some("agent-1"));
        assert_eq!(stack.peek_style(), Some(AgentPeekStyle::Pip));

        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);

        let paint = scene.collect_paint_order();
        let clones: Vec<_> = paint.iter().filter(|n| n.is_clone()).collect();
        assert_eq!(
            clones.len(),
            2,
            "expected 2 zero-copy CloneNode tiles for offscreen agent windows"
        );
        assert!(clones.iter().all(|c| c.clip.is_some()));

        // Hit-test directly inside the first CloneNode tile!
        let center_a1 = clones[0].local_rect.center();
        let hit = hit_test(&scene, center_a1).expect("should hit AgentPeek CloneNode");
        assert!(hit.is_clone);
        assert!(hit.window_id == Some(a1) || hit.window_id == Some(a2));

        // Clicking inside the AgentPeek clone is non-destructive (consumed, never steals focus!).
        let outcome = stack.handle_event(
            &InputEvent::PointerButton {
                pos: center_a1,
                button: PointerButton::Left,
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(outcome, ModeOutcome::Consumed);
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert_eq!(wm.focused_window(), Some(user_win));

        // Switch style to Split mirror and confirm right-edge layout dimensions.
        stack.set_agent_peek(Some("agent-1".to_string()), AgentPeekStyle::Split);
        let split_overrides =
            stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(split_overrides);
        let split_paint = scene.collect_paint_order();
        let split_clones: Vec<_> = split_paint.iter().filter(|n| n.is_clone()).collect();
        assert_eq!(split_clones.len(), 2);
        assert!(split_clones[0].local_rect.h > clones[0].local_rect.h);
        assert!(split_clones[0].local_rect.x > 700.0);

        // Clearing peek removes all injected clones cleanly.
        stack.clear_agent_peek();
        scene.set_overrides(stack.scene_overrides(
            &wm,
            &reconciler,
            Rect::new(0.0, 0.0, 1280.0, 720.0),
        ));
        assert_eq!(
            scene
                .collect_paint_order()
                .iter()
                .filter(|n| n.is_clone())
                .count(),
            0
        );
    }
}
