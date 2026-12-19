use std::collections::BTreeMap;

use poise_math::{LinearRgba, Mat4, Oklch, Point, Rect, Squircle};
use poise_scene::{
    AgentStatus, SceneGraph, SceneNodeId, SceneNodeKind, SceneOverride, SceneReconciler,
};
use poise_wm::{
    GlassSurfaceKind, LayerEffects, LayoutDiff, WindowId, WmCommand, WmSnapshot, WmState,
    WorkspaceKind,
};
use serde::{Deserialize, Serialize};

use crate::hit_test::{HitResult, SceneHit, hit_test, hit_test_scene};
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
    /// Pop this mode and dispatch a non-WM or composite [`InputAction`] (e.g. `PeekWorkspace`).
    PopAction(InputAction),
    /// Pop this mode and commit an atomic labeled multi-command transaction with undo checkpoint.
    PopTransaction {
        label: String,
        commands: Vec<WmCommand>,
    },
}

/// Non-destructive composition mode trait.
///
/// Modes override scene presentation via `scene_overrides` and intercept input without
/// mutating `poise-wm` until the user commits an action.
pub trait CompositionMode {
    fn name(&self) -> &'static str;

    fn as_layout_preview(&self) -> Option<&LayoutPreviewMode> {
        None
    }

    fn as_agent_hud(&self) -> Option<&AgentHudMode> {
        None
    }

    fn as_agent_hud_mut(&mut self) -> Option<&mut AgentHudMode> {
        None
    }

    fn as_timeline_scrub(&self) -> Option<&TimelineScrubMode> {
        None
    }

    fn as_timeline_scrub_mut(&mut self) -> Option<&mut TimelineScrubMode> {
        None
    }

    fn as_command_palette(&self) -> Option<&CommandPaletteMode> {
        None
    }

    fn as_command_palette_mut(&mut self) -> Option<&mut CommandPaletteMode> {
        None
    }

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
            InputEvent::PointerButton {
                pos,
                button,
                pressed,
            } => match hit_test_scene(scene, *pos) {
                Some(SceneHit::Tab(tab)) => {
                    if !*pressed {
                        return ModeOutcome::Consumed;
                    }
                    match button {
                        PointerButton::Left => {
                            ModeOutcome::Action(InputAction::Wm(WmCommand::ActivateTab {
                                container: tab.container_id,
                                child: tab.child_id,
                            }))
                        }
                        PointerButton::Middle if tab.is_leaf => {
                            if let Some(win) = tab.window_id {
                                ModeOutcome::Action(InputAction::Wm(WmCommand::CloseWindow(win)))
                            } else {
                                ModeOutcome::Consumed
                            }
                        }
                        _ => ModeOutcome::Consumed,
                    }
                }
                Some(SceneHit::Surface(h)) => {
                    if *pressed && let Some(win) = h.window_id {
                        if h.is_clone && self.is_peek_window(wm, win) {
                            return ModeOutcome::Consumed;
                        }
                        return ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(win)));
                    }
                    ModeOutcome::ForwardToClient { hit: Some(h) }
                }
                None => ModeOutcome::ForwardToClient { hit: None },
            },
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

/// Non-destructive Ghost Layout Preview mode.
///
/// Dims the live desktop underneath and projects translucent, zero-copy `CloneNode` ghost tiles
/// and Oklch target outlines showing where every window will move/resize — without mutating
/// `poise-wm`. Press `Enter` (or call `ai.commit_preview`) to pop and commit atomically with an
/// undo checkpoint; press `Escape` (or call `ai.cancel_preview`) to pop cleanly with zero mutation.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutPreviewMode {
    pub label: String,
    pub commands: Vec<WmCommand>,
    pub diff: LayoutDiff,
    /// When set, committing this preview restores timeline keyframe `seq` atomically instead of
    /// executing `commands`.
    pub restore_seq: Option<u64>,
}

impl LayoutPreviewMode {
    #[must_use]
    pub fn new(label: impl Into<String>, commands: Vec<WmCommand>, diff: LayoutDiff) -> Self {
        Self {
            label: label.into(),
            commands,
            diff,
            restore_seq: None,
        }
    }

    /// Construct a Ghost Layout Preview Mode for a historical time-travel keyframe restore.
    #[must_use]
    pub fn from_timeline_restore(label: impl Into<String>, seq: u64, diff: LayoutDiff) -> Self {
        Self {
            label: label.into(),
            commands: Vec::new(),
            diff,
            restore_seq: Some(seq),
        }
    }

    /// Construct a preview mode by running a side-effect-free `WmState::dry_run_transaction`.
    #[must_use]
    pub fn from_wm(wm: &WmState, label: impl Into<String>, commands: Vec<WmCommand>) -> Self {
        let diff = wm.dry_run_transaction(&commands);
        Self::new(label, commands, diff)
    }
}

impl CompositionMode for LayoutPreviewMode {
    fn name(&self) -> &'static str {
        "layout_preview"
    }

    fn as_layout_preview(&self) -> Option<&LayoutPreviewMode> {
        Some(self)
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        _wm: &WmState,
        _scene: &SceneGraph,
        _keymap: &Keymap,
    ) -> ModeOutcome {
        match event {
            InputEvent::Key {
                key, pressed: true, ..
            } => {
                if key.eq_ignore_ascii_case("return") || key.eq_ignore_ascii_case("kp_enter") {
                    if let Some(seq) = self.restore_seq {
                        return ModeOutcome::PopAction(InputAction::RestoreTimelineKeyframe {
                            seq,
                            label: self.label.clone(),
                        });
                    }
                    return ModeOutcome::PopTransaction {
                        label: self.label.clone(),
                        commands: self.commands.clone(),
                    };
                }
                if key.eq_ignore_ascii_case("escape") {
                    return ModeOutcome::Pop { commit: None };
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
        // 1. Dim the live desktop underneath without hiding it so the human can compare
        //    current geometry against the projected ghost target layout.
        let mut overrides = vec![SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 40_000),
            kind: SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.008, 0.012, 0.022, 0.56),
            },
            local_rect: output_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: 600,
        }];

        // Resolve the active workspace after committing the proposed transaction.
        let target_ws_name = wm.focused_output.and_then(|oid| {
            self.diff
                .workspace_changes
                .iter()
                .find(|wc| wc.output == oid)
                .and_then(|wc| wc.after.as_deref())
        });
        let target_ws = target_ws_name
            .and_then(|name| wm.find_workspace_by_name(name))
            .or_else(|| {
                if target_ws_name.is_some() {
                    None
                } else {
                    wm.active_workspace_id()
                }
            });

        // Build per-window target rects: changed windows from LayoutDiff + unchanged windows
        // remaining on the target workspace.
        let mut tiles: BTreeMap<WindowId, (Rect, bool)> = BTreeMap::new();
        for wc in &self.diff.window_changes {
            if wc.after.is_empty() {
                continue;
            }
            if target_ws.is_some() && wc.after_workspace != target_ws {
                continue;
            }
            tiles.insert(wc.window, (wc.after, true));
        }

        if let Some(ws_id) = target_ws {
            for (&win, &nid) in &wm.window_to_node {
                if tiles.contains_key(&win) || self.diff.closed_windows.contains(&win) {
                    continue;
                }
                // Skip windows moved off this workspace by the proposed transaction.
                if self.diff.window_changes.iter().any(|wc| wc.window == win) {
                    continue;
                }
                let Some(c) = wm.containers.get(&nid) else {
                    continue;
                };
                if c.workspace == ws_id && !wm.scratchpad.contains(&nid) && !c.rect.is_empty() {
                    tiles.insert(win, (c.rect, false));
                }
            }
        }

        let mut ordered: Vec<(WindowId, Rect, bool, bool)> = tiles
            .into_iter()
            .map(|(win, (rect, changed))| {
                let is_focus = self.diff.focus_after == Some(win);
                (win, rect, changed, is_focus)
            })
            .collect();
        ordered.sort_by_key(|(win, _, changed, is_focus)| (*is_focus, *changed, win.raw()));

        // 2. Project translucent zero-copy CloneNode ghost tiles + Oklch target outlines.
        let focus_outline = Oklch::new(0.84, 0.17, 175.0, 0.98).to_linear_rgba();
        let moved_outline = Oklch::new(0.79, 0.17, 212.0, 0.96).to_linear_rgba();
        let steady_outline = Oklch::new(0.64, 0.07, 238.0, 0.72).to_linear_rgba();
        let focus_glow = Oklch::new(0.76, 0.15, 175.0, 0.22).to_linear_rgba();
        let moved_glow = Oklch::new(0.72, 0.15, 212.0, 0.18).to_linear_rgba();
        let steady_glow = Oklch::new(0.55, 0.05, 238.0, 0.10).to_linear_rgba();

        for (i, (win, target_rect, changed, is_focus)) in ordered.into_iter().enumerate() {
            let base_id = u64::MAX - 40_100 - (i as u64) * 5;
            let z_off = (i as i32) * 4;
            let outline_color = if is_focus {
                focus_outline
            } else if changed {
                moved_outline
            } else {
                steady_outline
            };
            let glow_color = if is_focus {
                focus_glow
            } else if changed {
                moved_glow
            } else {
                steady_glow
            };

            // Soft outer Oklch target aura behind ghost tile.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id),
                kind: SceneNodeKind::SolidRect { color: glow_color },
                local_rect: target_rect.expand(2.5),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(13.0)),
                z_index: 620 + z_off,
            });

            // Translucent zero-copy CloneNode showing live client pixels at the proposed rect.
            if let Some(surface) = reconciler.surface_for_window(win) {
                let ghost_rect = target_rect.inset(3.0);
                if !ghost_rect.is_empty() {
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id + 1),
                        kind: SceneNodeKind::CloneNode {
                            source: surface,
                            window: Some(win),
                            prefer_mipmapped: true,
                        },
                        local_rect: ghost_rect,
                        transform: Mat4::IDENTITY,
                        opacity: if changed || is_focus { 0.78 } else { 0.62 },
                        clip: Some(Squircle::smooth(9.0)),
                        z_index: 621 + z_off,
                    });
                }
            }

            // Crisp hollow Oklch C^2 squircle target outline ring.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 2),
                kind: SceneNodeKind::HaloOutline {
                    color: outline_color,
                    thickness: if changed || is_focus { 3.0 } else { 1.8 },
                    rim_highlight: if is_focus {
                        0.36
                    } else if changed {
                        0.28
                    } else {
                        0.12
                    },
                },
                local_rect: target_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(11.0)),
                z_index: 622 + z_off,
            });

            // Subtle target-slot beacon dot inside top-left corner of changed tiles.
            if changed && target_rect.w >= 80.0 && target_rect.h >= 48.0 {
                let dot = Rect::new(target_rect.x + 11.0, target_rect.y + 11.0, 8.0, 8.0);
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 3),
                    kind: SceneNodeKind::SolidRect {
                        color: outline_color,
                    },
                    local_rect: dot,
                    transform: Mat4::IDENTITY,
                    opacity: 0.96,
                    clip: Some(Squircle::new(4.0, 2.0)),
                    z_index: 623 + z_off,
                });
            }
        }

        // 3. Top-center frosted Liquid Glass preview banner pill (visual Enter / Esc sign-off cue).
        if output_rect.w >= 260.0 && output_rect.h >= 120.0 {
            let hud_w = (output_rect.w * 0.28).clamp(156.0, 224.0);
            let hud_h = 26.0_f32;
            let hud_rect = Rect::new(
                output_rect.x + (output_rect.w - hud_w) * 0.5,
                output_rect.y + 10.0,
                hud_w,
                hud_h,
            );
            let hud_r = hud_h * 0.5;
            let hud_material = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.50,
                reflection: 0.38,
                frost_radius: 12.0,
                frost: 0.55,
                absorb: 0.16,
                bezel: 9.0,
                thickness: 27.0,
                fill_color: "#0e1d28".to_string(),
                fill_alpha: 0.48,
                ..LayerEffects::default()
            };

            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 40_010),
                kind: SceneNodeKind::LiquidGlassRect {
                    material: Box::new(hud_material),
                    radii: [hud_r; 4],
                    feather: 1.2,
                },
                local_rect: hud_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: None,
                z_index: 700,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 40_011),
                kind: SceneNodeKind::HaloOutline {
                    color: focus_outline,
                    thickness: 1.5,
                    rim_highlight: 0.30,
                },
                local_rect: hud_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.94,
                clip: Some(Squircle::new(hud_r, 2.2)),
                z_index: 701,
            });
            // Left emerald commit indicator dot (Enter).
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 40_012),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.82, 0.17, 152.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(hud_rect.x + 11.0, hud_rect.y + 9.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 702,
            });
            // Center translucent label capsule bar.
            let bar_w = (hud_w - 52.0).max(40.0);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 40_013),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.93, 0.03, 200.0, 0.90).to_linear_rgba(),
                },
                local_rect: Rect::new(hud_rect.x + 26.0, hud_rect.y + 10.5, bar_w, 5.0),
                transform: Mat4::IDENTITY,
                opacity: 0.92,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 702,
            });
            // Right coral cancel indicator dot (Esc).
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 40_014),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.72, 0.19, 28.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(hud_rect.right() - 19.0, hud_rect.y + 9.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 702,
            });
        }

        overrides
    }
}

/// Discriminates whether an Agent Command Deck card represents a whole offscreen
/// `WorkspaceKind::Agent` sandbox or an agent-annotated window on a user workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentHudCardKind {
    AgentWorkspace {
        workspace: String,
        owner: String,
    },
    AnnotatedWindow {
        workspace: String,
        window: WindowId,
        owner: Option<String>,
    },
}

impl AgentHudCardKind {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AgentWorkspace { .. } => "agent_workspace",
            Self::AnnotatedWindow { .. } => "annotated_window",
        }
    }
}

/// Live entry displayed as a frosted Liquid Glass thumbnail card inside [`AgentHudMode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHudCard {
    pub workspace: String,
    pub owner: Option<String>,
    pub kind: AgentHudCardKind,
    pub status: AgentStatus,
    pub windows: Vec<WindowId>,
}

fn status_priority(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::Error => 4,
        AgentStatus::NeedsApproval => 3,
        AgentStatus::Working => 2,
        AgentStatus::Done => 1,
        AgentStatus::Observing => 0,
    }
}

/// Non-destructive native Liquid Glass Agent Command Deck HUD.
///
/// Renders a floating, centered linear `F16` Liquid Glass command deck displaying live zero-copy
/// `CloneNode` thumbnail cards for every active `WorkspaceKind::Agent` (and agent-annotated
/// windows) with their live Oklch status halos (`working`, `needs_approval`, `done`, `error`).
///
/// Interactive controls:
/// - `Left` / `Right` / `Tab` (`h` / `l`): cycle selected agent card
/// - `Enter`: peek selected agent workspace (or focus selected annotated window)
/// - `a`: approve the selected/latest pending human-in-the-loop approval request
/// - `x`: reject the selected/latest pending human-in-the-loop approval request
/// - `u`: trigger `poise_undo` of the last AI action
/// - `Escape` (or `Mod+Shift+A`): dismiss cleanly with zero WM mutation
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHudMode {
    pub selected_index: usize,
    pub phase_ms: u64,
    pub pending_approvals: usize,
    pub focus_guard_active: bool,
}

impl Default for AgentHudMode {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentHudMode {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            selected_index: 0,
            phase_ms: 600,
            pending_approvals: 0,
            focus_guard_active: false,
        }
    }

    #[must_use]
    pub const fn with_phase_ms(mut self, phase_ms: u64) -> Self {
        self.phase_ms = phase_ms;
        self
    }

    #[must_use]
    pub const fn with_selected_index(mut self, selected_index: usize) -> Self {
        self.selected_index = selected_index;
        self
    }

    #[must_use]
    pub const fn with_pending_approvals(mut self, pending_approvals: usize) -> Self {
        self.pending_approvals = pending_approvals;
        self
    }

    #[must_use]
    pub const fn with_focus_guard(mut self, focus_guard_active: bool) -> Self {
        self.focus_guard_active = focus_guard_active;
        self
    }

    /// Collect deterministic live cards for every `WorkspaceKind::Agent` and every
    /// agent-annotated window living on a user workspace.
    #[must_use]
    pub fn collect_cards(wm: &WmState) -> Vec<AgentHudCard> {
        let mut cards = Vec::new();

        // 1. All active offscreen Agent Workspaces sorted by name.
        let mut agent_ws: Vec<_> = wm
            .workspaces
            .values()
            .filter_map(|ws| match &ws.kind {
                WorkspaceKind::Agent { owner, .. } => Some((ws.id, ws.name.clone(), owner.clone())),
                WorkspaceKind::User => None,
            })
            .collect();
        agent_ws.sort_by(|a, b| a.1.cmp(&b.1));

        for (ws_id, ws_name, owner) in agent_ws {
            let mut ws_windows: Vec<(WindowId, Option<AgentStatus>)> = wm
                .window_to_node
                .iter()
                .filter_map(|(&win, &nid)| {
                    let c = wm.containers.get(&nid)?;
                    if c.workspace != ws_id || wm.scratchpad.contains(&nid) {
                        return None;
                    }
                    let status = c
                        .as_leaf()
                        .and_then(|m| AgentStatus::from_annotation(&m.annotation));
                    Some((win, status))
                })
                .collect();
            ws_windows.sort_by_key(|(w, _)| w.raw());

            let status = ws_windows
                .iter()
                .filter_map(|(_, st)| *st)
                .max_by_key(|st| status_priority(*st))
                .unwrap_or(AgentStatus::Working);
            let windows: Vec<WindowId> = ws_windows.into_iter().map(|(w, _)| w).collect();

            cards.push(AgentHudCard {
                workspace: ws_name.clone(),
                owner: Some(owner.clone()),
                kind: AgentHudCardKind::AgentWorkspace {
                    workspace: ws_name,
                    owner,
                },
                status,
                windows,
            });
        }

        // 2. Agent-annotated windows on regular User workspaces.
        let mut annotated: Vec<(WindowId, String, Option<String>, AgentStatus)> = wm
            .window_to_node
            .iter()
            .filter_map(|(&win, &nid)| {
                let c = wm.containers.get(&nid)?;
                if wm.scratchpad.contains(&nid) {
                    return None;
                }
                let ws = wm.workspaces.get(&c.workspace)?;
                if ws.kind.is_agent() {
                    return None;
                }
                let meta = c.as_leaf()?;
                let status = AgentStatus::from_annotation(&meta.annotation)?;
                Some((win, ws.name.clone(), meta.annotation.owner.clone(), status))
            })
            .collect();
        annotated.sort_by_key(|(w, _, _, _)| w.raw());

        for (win, ws_name, owner, status) in annotated {
            cards.push(AgentHudCard {
                workspace: ws_name.clone(),
                owner: owner.clone(),
                kind: AgentHudCardKind::AnnotatedWindow {
                    workspace: ws_name,
                    window: win,
                    owner,
                },
                status,
                windows: vec![win],
            });
        }

        cards
    }

    fn activate_card(card: &AgentHudCard) -> ModeOutcome {
        match &card.kind {
            AgentHudCardKind::AgentWorkspace { workspace, .. } => {
                ModeOutcome::PopAction(InputAction::PeekWorkspace {
                    workspace: Some(workspace.clone()),
                    style: AgentPeekStyle::Pip,
                })
            }
            AgentHudCardKind::AnnotatedWindow { window, .. } => ModeOutcome::Pop {
                commit: Some(WmCommand::FocusWindow(*window)),
            },
        }
    }
}

impl CompositionMode for AgentHudMode {
    fn name(&self) -> &'static str {
        "agent_hud"
    }

    fn as_agent_hud(&self) -> Option<&AgentHudMode> {
        Some(self)
    }

    fn as_agent_hud_mut(&mut self) -> Option<&mut AgentHudMode> {
        Some(self)
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        let cards = Self::collect_cards(wm);
        if !cards.is_empty() && self.selected_index >= cards.len() {
            self.selected_index = cards.len() - 1;
        }
        match event {
            InputEvent::PointerMotion { pos } => {
                if let Some(hit) = hit_test(scene, *pos)
                    && let Some(win) = hit.window_id
                    && let Some(idx) = cards.iter().position(|c| c.windows.contains(&win))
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
                    && let Some(card) = cards.iter().find(|c| c.windows.contains(&win))
                {
                    return Self::activate_card(card);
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
                    Some(InputAction::ToggleAgentHud)
                ) || key.eq_ignore_ascii_case("escape")
                {
                    return ModeOutcome::Pop { commit: None };
                }
                if key.eq_ignore_ascii_case("a") && !modifiers.super_key && !modifiers.ctrl {
                    let selected = cards.get(self.selected_index);
                    let workspace = selected.map(|c| c.workspace.clone());
                    let window = selected.and_then(|c| c.windows.first().copied());
                    return ModeOutcome::Action(InputAction::ApprovePendingRequest {
                        workspace,
                        window,
                    });
                }
                if key.eq_ignore_ascii_case("x") && !modifiers.super_key && !modifiers.ctrl {
                    let selected = cards.get(self.selected_index);
                    let workspace = selected.map(|c| c.workspace.clone());
                    let window = selected.and_then(|c| c.windows.first().copied());
                    return ModeOutcome::Action(InputAction::RejectPendingRequest {
                        workspace,
                        window,
                    });
                }
                if key.eq_ignore_ascii_case("u") {
                    return ModeOutcome::Pop {
                        commit: Some(WmCommand::Undo),
                    };
                }
                if key.eq_ignore_ascii_case("return") || key.eq_ignore_ascii_case("kp_enter") {
                    return match cards.get(self.selected_index) {
                        Some(card) => Self::activate_card(card),
                        None => ModeOutcome::Pop { commit: None },
                    };
                }
                if !cards.is_empty() {
                    let lower = key.to_ascii_lowercase();
                    if lower == "left"
                        || lower == "h"
                        || lower == "iso_left_tab"
                        || (lower == "tab" && modifiers.shift)
                    {
                        self.selected_index = if self.selected_index == 0 {
                            cards.len() - 1
                        } else {
                            self.selected_index - 1
                        };
                    } else if lower == "right" || lower == "l" || lower == "tab" {
                        self.selected_index = (self.selected_index + 1) % cards.len();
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
        let mut overrides = Vec::new();

        // 1. Subtle desktop dim scrim keeping the multi-window desktop visible underneath.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_000),
            kind: SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.006, 0.009, 0.017, 0.54),
            },
            local_rect: output_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: 680,
        });

        // 2. Centered floating linear-F16 Liquid Glass Command Deck shell.
        let deck_w = (output_rect.w * 0.88).clamp(280.0, 1080.0);
        let deck_h = (output_rect.h * 0.74).clamp(180.0, 560.0);
        let deck_rect = Rect::new(
            output_rect.x + (output_rect.w - deck_w) * 0.5,
            output_rect.y + (output_rect.h - deck_h) * 0.5,
            deck_w,
            deck_h,
        );
        let deck_radius = 18.0_f32;
        let deck_material = LayerEffects {
            blur: true,
            liquid_glass: true,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.50,
            reflection: 0.40,
            frost_radius: 14.0,
            frost: 0.56,
            absorb: 0.16,
            bezel: 11.0,
            thickness: 33.0,
            fill_color: "#0b1624".to_string(),
            fill_alpha: 0.50,
            ..LayerEffects::default()
        };

        // Soft ambient Oklch aura behind the floating Command Deck.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_001),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.62, 0.09, 212.0, 0.18).to_linear_rgba(),
            },
            local_rect: deck_rect.expand(4.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(deck_radius + 4.0)),
            z_index: 699,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_002),
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(deck_material),
                radii: [deck_radius; 4],
                feather: 1.2,
            },
            local_rect: deck_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: None,
            z_index: 700,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_003),
            kind: SceneNodeKind::HaloOutline {
                color: Oklch::new(0.80, 0.12, 212.0, 0.90).to_linear_rgba(),
                thickness: 1.8,
                rim_highlight: 0.34,
            },
            local_rect: deck_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.96,
            clip: Some(Squircle::smooth(deck_radius)),
            z_index: 701,
        });

        let cards = Self::collect_cards(wm);
        let selected_idx = if cards.is_empty() {
            0
        } else {
            self.selected_index.min(cards.len() - 1)
        };

        // 3. Command Deck Header Strip (beacon + title capsule + live status constellation).
        let pad = 14.0_f32;
        let header_h = 24.0_f32;
        let footer_h = 22.0_f32;
        let header_y = deck_rect.y + pad;

        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_010),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.84, 0.17, 195.0, 1.0).to_linear_rgba(),
            },
            local_rect: Rect::new(deck_rect.x + pad + 2.0, header_y + 5.0, 8.0, 8.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(4.0, 2.0)),
            z_index: 704,
        });
        let title_w = (deck_w * 0.22).clamp(64.0, 140.0);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_011),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.92, 0.03, 210.0, 0.90).to_linear_rgba(),
            },
            local_rect: Rect::new(deck_rect.x + pad + 18.0, header_y + 6.5, title_w, 5.0),
            transform: Mat4::IDENTITY,
            opacity: 0.92,
            clip: Some(Squircle::new(2.5, 2.0)),
            z_index: 704,
        });

        // Optional Focus Guard active indicator pill + pending approval count badge in header.
        let focus_guard_on = self.focus_guard_active || wm.focus_guard.enabled;
        let mut header_pill_x = deck_rect.x + pad + 18.0 + title_w + 14.0;
        if focus_guard_on {
            let fg_w = 114.0_f32;
            let fg_h = 18.0_f32;
            let fg_rect = Rect::new(header_pill_x, header_y, fg_w, fg_h);
            let fg_oklch = Oklch::new(0.84, 0.16, 158.0, 0.96);
            let mut fg_mat = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.42,
                frost_radius: 8.0,
                frost: 0.42,
                bezel: 6.0,
                thickness: 18.0,
                fill_color: "#0b241c".to_string(),
                fill_alpha: 0.64,
                ..LayerEffects::default()
            };
            fg_mat.reflection = 0.34;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_070),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.76, 0.15, 158.0, 0.24).to_linear_rgba(),
                },
                local_rect: fg_rect.expand(2.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(10.0, 2.0)),
                z_index: 703,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_071),
                kind: SceneNodeKind::LiquidGlassRect {
                    material: Box::new(fg_mat),
                    radii: [9.0; 4],
                    feather: 0.8,
                },
                local_rect: fg_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: None,
                z_index: 704,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_072),
                kind: SceneNodeKind::HaloOutline {
                    color: fg_oklch.to_linear_rgba(),
                    thickness: 1.6,
                    rim_highlight: 0.38,
                },
                local_rect: fg_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(9.0, 2.0)),
                z_index: 705,
            });
            // Emerald shield beacon dot + label capsule.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_073),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.88, 0.17, 156.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(fg_rect.x + 6.0, fg_rect.y + 5.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 706,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_074),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.93, 0.05, 158.0, 0.94).to_linear_rgba(),
                },
                local_rect: Rect::new(fg_rect.x + 19.0, fg_rect.y + 6.5, fg_w - 28.0, 5.0),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 706,
            });
            header_pill_x += fg_w + 10.0;
        }

        if self.pending_approvals > 0 {
            let pip_count = self.pending_approvals.min(5);
            let badge_w = (74.0 + (pip_count as f32) * 10.0).min(136.0);
            let badge_h = 18.0_f32;
            let badge_rect = Rect::new(header_pill_x, header_y, badge_w, badge_h);
            let amber_oklch = AgentStatus::NeedsApproval.border_oklch(self.phase_ms);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_080),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.28, 0.08, 72.0, 0.88).to_linear_rgba(),
                },
                local_rect: badge_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(9.0, 2.0)),
                z_index: 704,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_081),
                kind: SceneNodeKind::HaloOutline {
                    color: amber_oklch.to_linear_rgba(),
                    thickness: 1.8,
                    rim_highlight: 0.42,
                },
                local_rect: badge_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(9.0, 2.0)),
                z_index: 705,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_082),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.92, 0.17, 78.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(badge_rect.x + 6.0, badge_rect.y + 5.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 706,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_083),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.95, 0.06, 78.0, 0.92).to_linear_rgba(),
                },
                local_rect: Rect::new(badge_rect.x + 19.0, badge_rect.y + 6.5, 42.0, 5.0),
                transform: Mat4::IDENTITY,
                opacity: 0.95,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 706,
            });
            for pi in 0..pip_count {
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(u64::MAX - 50_084 - pi as u64),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.90, 0.18, 74.0, 1.0).to_linear_rgba(),
                    },
                    local_rect: Rect::new(
                        badge_rect.x + 67.0 + (pi as f32) * 10.0,
                        badge_rect.y + 6.0,
                        6.0,
                        6.0,
                    ),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(3.0, 2.0)),
                    z_index: 706,
                });
            }
        }

        // Header right-side live status constellation dots (one per card).
        for (i, card) in cards.iter().enumerate() {
            let rev = (cards.len() - 1 - i) as f32;
            let dot_x = deck_rect.right() - pad - 10.0 - rev * 13.0;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_020 - i as u64),
                kind: SceneNodeKind::SolidRect {
                    color: card.status.dot_oklch(self.phase_ms).to_linear_rgba(),
                },
                local_rect: Rect::new(dot_x, header_y + 5.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: if i == selected_idx { 1.0 } else { 0.72 },
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 704,
            });
        }

        // Subtle luminous header divider.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_012),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.75, 0.05, 215.0, 0.22).to_linear_rgba(),
            },
            local_rect: Rect::new(
                deck_rect.x + pad,
                header_y + header_h - 3.0,
                deck_w - pad * 2.0,
                1.2,
            ),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: 704,
        });

        // 4. Live Zero-Copy CloneNode Agent Cards Grid.
        let approval_bar_h = if self.pending_approvals > 0 {
            46.0_f32
        } else {
            0.0
        };
        let approval_bar_gap = if self.pending_approvals > 0 {
            10.0_f32
        } else {
            0.0
        };
        let cards_area = Rect::new(
            deck_rect.x + pad,
            header_y + header_h + 6.0,
            (deck_w - pad * 2.0).max(40.0),
            (deck_h - pad * 2.0 - header_h - footer_h - approval_bar_h - approval_bar_gap - 14.0)
                .max(48.0),
        );

        if !cards.is_empty() {
            let count = cards.len();
            let cols = count.min(4);
            let rows = count.div_ceil(cols).max(1);
            let card_gap = 12.0_f32;
            let cell_w = ((cards_area.w - card_gap * (cols.saturating_sub(1) as f32))
                / (cols as f32))
                .max(48.0);
            let cell_h = ((cards_area.h - card_gap * (rows.saturating_sub(1) as f32))
                / (rows as f32))
                .max(48.0);

            for (i, card) in cards.iter().enumerate() {
                let col = i % cols;
                let row = i / cols;
                let card_rect = Rect::new(
                    cards_area.x + (col as f32) * (cell_w + card_gap),
                    cards_area.y + (row as f32) * (cell_h + card_gap),
                    cell_w,
                    cell_h,
                );
                let is_selected = i == selected_idx;
                let base_id = u64::MAX - 51_000 - (i as u64) * 32;
                let status_oklch = card.status.border_oklch(self.phase_ms);
                let mut ring_oklch = status_oklch;
                if is_selected {
                    ring_oklch.l = (ring_oklch.l + 0.08).min(0.95);
                    ring_oklch.c = (ring_oklch.c + 0.03).min(0.24);
                }
                let ring_rgba = ring_oklch.to_linear_rgba();
                let aura_rgba = Oklch::new(
                    ring_oklch.l,
                    ring_oklch.c,
                    ring_oklch.h,
                    if is_selected { 0.34 } else { 0.14 },
                )
                .to_linear_rgba();

                // Outer Oklch status aura.
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id),
                    kind: SceneNodeKind::SolidRect { color: aura_rgba },
                    local_rect: card_rect.expand(if is_selected { 4.0 } else { 2.0 }),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::smooth(if is_selected { 15.0 } else { 13.0 })),
                    z_index: 710,
                });

                // Status-tinted frosted Liquid Glass card body.
                let mut card_mat = card.status.badge_glass_material();
                card_mat.frost_radius = 10.0;
                card_mat.frost = 0.48;
                card_mat.fill_alpha = if is_selected { 0.48 } else { 0.38 };
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 1),
                    kind: SceneNodeKind::LiquidGlassRect {
                        material: Box::new(card_mat),
                        radii: [12.0; 4],
                        feather: 1.0,
                    },
                    local_rect: card_rect,
                    transform: Mat4::IDENTITY,
                    opacity: 0.96,
                    clip: None,
                    z_index: 712,
                });

                // Live thumbnail preview viewport inside the card.
                let card_footer_h = 24.0_f32.min(card_rect.h * 0.28);
                let thumb_rect = Rect::new(
                    card_rect.x + 7.0,
                    card_rect.y + 7.0,
                    (card_rect.w - 14.0).max(16.0),
                    (card_rect.h - card_footer_h - 11.0).max(16.0),
                );
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 2),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.11, 0.02, 235.0, 0.92).to_linear_rgba(),
                    },
                    local_rect: thumb_rect,
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::smooth(8.0)),
                    z_index: 713,
                });

                // Project live zero-copy CloneNode tiles inside `thumb_rect`.
                let inner_thumb = thumb_rect.inset(3.0);
                let ws_area = wm
                    .find_workspace_by_name(&card.workspace)
                    .map(|ws_id| wm.workspace_area(ws_id));
                let win_count = card.windows.len();
                for (wi, &win) in card.windows.iter().take(6).enumerate() {
                    let Some(surface) = reconciler.surface_for_window(win) else {
                        continue;
                    };
                    let tile_rect = if win_count == 1 {
                        inner_thumb
                    } else if let Some(src_area) = ws_area
                        && let Some(wr) = wm.window_rect(win)
                        && !wr.is_empty()
                        && !src_area.is_empty()
                    {
                        let sx = inner_thumb.w / src_area.w.max(1.0);
                        let sy = inner_thumb.h / src_area.h.max(1.0);
                        Rect::new(
                            inner_thumb.x + (wr.x - src_area.x) * sx,
                            inner_thumb.y + (wr.y - src_area.y) * sy,
                            (wr.w * sx).max(12.0),
                            (wr.h * sy).max(12.0),
                        )
                        .inset(1.5)
                    } else {
                        let cw = inner_thumb.w / (win_count.min(6) as f32);
                        Rect::new(
                            inner_thumb.x + (wi as f32) * cw,
                            inner_thumb.y,
                            cw,
                            inner_thumb.h,
                        )
                        .inset(1.5)
                    };
                    if !tile_rect.is_empty() {
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(base_id + 10 + wi as u64),
                            kind: SceneNodeKind::CloneNode {
                                source: surface,
                                window: Some(win),
                                prefer_mipmapped: true,
                            },
                            local_rect: tile_rect,
                            transform: Mat4::IDENTITY,
                            opacity: 1.0,
                            clip: Some(Squircle::smooth(6.0)),
                            z_index: 715,
                        });
                    }
                }

                // Crisp hollow Oklch status halo ring around the card.
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 3),
                    kind: SceneNodeKind::HaloOutline {
                        color: ring_rgba,
                        thickness: if is_selected { 3.0 } else { 2.0 },
                        rim_highlight: if is_selected { 0.42 } else { 0.24 },
                    },
                    local_rect: card_rect,
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::smooth(12.0)),
                    z_index: 718,
                });

                // Card footer: luminous Oklch status dot + label capsule + selected underline.
                let foot_y = thumb_rect.bottom() + (card_footer_h - 8.0) * 0.5 + 1.0;
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 4),
                    kind: SceneNodeKind::SolidRect {
                        color: card.status.dot_oklch(self.phase_ms).to_linear_rgba(),
                    },
                    local_rect: Rect::new(card_rect.x + 10.0, foot_y, 8.0, 8.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(4.0, 2.0)),
                    z_index: 719,
                });
                let bar_w = (card_rect.w - 34.0).clamp(24.0, 120.0);
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 5),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.92, 0.03, status_oklch.h, 0.88).to_linear_rgba(),
                    },
                    local_rect: Rect::new(card_rect.x + 23.0, foot_y + 1.5, bar_w, 5.0),
                    transform: Mat4::IDENTITY,
                    opacity: if is_selected { 0.96 } else { 0.72 },
                    clip: Some(Squircle::new(2.5, 2.0)),
                    z_index: 719,
                });
                if is_selected {
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id + 6),
                        kind: SceneNodeKind::SolidRect { color: ring_rgba },
                        local_rect: Rect::new(
                            card_rect.x + card_rect.w * 0.22,
                            card_rect.bottom() - 3.5,
                            card_rect.w * 0.56,
                            2.5,
                        ),
                        transform: Mat4::IDENTITY,
                        opacity: 0.96,
                        clip: Some(Squircle::new(1.25, 2.0)),
                        z_index: 720,
                    });
                }
            }
        }

        // 4b. Liquid Glass Human-in-the-Loop Approval Action Bar (when approvals are pending).
        if self.pending_approvals > 0 {
            let bar_rect = Rect::new(
                deck_rect.x + pad,
                cards_area.bottom() + approval_bar_gap,
                (deck_w - pad * 2.0).max(160.0),
                approval_bar_h,
            );
            let amber_ring = AgentStatus::NeedsApproval.border_oklch(self.phase_ms);
            let bar_material = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.48,
                reflection: 0.38,
                frost_radius: 12.0,
                frost: 0.52,
                absorb: 0.16,
                bezel: 9.0,
                thickness: 27.0,
                fill_color: "#2b1d08".to_string(),
                fill_alpha: 0.58,
                ..LayerEffects::default()
            };
            // Warm amber ambient glow behind the approval bar.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_100),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(amber_ring.l, amber_ring.c, amber_ring.h, 0.24)
                        .to_linear_rgba(),
                },
                local_rect: bar_rect.expand(3.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(15.0)),
                z_index: 719,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_101),
                kind: SceneNodeKind::LiquidGlassRect {
                    material: Box::new(bar_material),
                    radii: [12.0; 4],
                    feather: 1.0,
                },
                local_rect: bar_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: None,
                z_index: 720,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_102),
                kind: SceneNodeKind::HaloOutline {
                    color: amber_ring.to_linear_rgba(),
                    thickness: 2.2,
                    rim_highlight: 0.42,
                },
                local_rect: bar_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(12.0)),
                z_index: 721,
            });

            // Left status beacon + summary & detail capsules.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_103),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.92, 0.18, 76.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(bar_rect.x + 14.0, bar_rect.y + 16.0, 14.0, 14.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(7.0, 2.0)),
                z_index: 722,
            });
            let summary_w = (bar_rect.w * 0.36).clamp(80.0, 240.0);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_104),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.95, 0.05, 80.0, 0.94).to_linear_rgba(),
                },
                local_rect: Rect::new(bar_rect.x + 38.0, bar_rect.y + 13.0, summary_w, 6.0),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::new(3.0, 2.0)),
                z_index: 722,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_105),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.84, 0.10, 74.0, 0.78).to_linear_rgba(),
                },
                local_rect: Rect::new(bar_rect.x + 38.0, bar_rect.y + 25.0, summary_w * 0.68, 4.5),
                transform: Mat4::IDENTITY,
                opacity: 0.90,
                clip: Some(Squircle::new(2.25, 2.0)),
                z_index: 722,
            });

            // Right action buttons: [a] Approve (emerald) & [x] Reject (coral).
            let btn_w = 96.0_f32;
            let btn_h = 26.0_f32;
            let btn_y = bar_rect.y + (bar_rect.h - btn_h) * 0.5;
            let reject_rect = Rect::new(bar_rect.right() - 12.0 - btn_w, btn_y, btn_w, btn_h);
            let approve_rect = Rect::new(reject_rect.x - 10.0 - btn_w, btn_y, btn_w, btn_h);

            // [a] Approve button
            let approve_ring = Oklch::new(0.82, 0.18, 152.0, 0.98).to_linear_rgba();
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_110),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.24, 0.09, 152.0, 0.92).to_linear_rgba(),
                },
                local_rect: approve_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(8.0, 2.0)),
                z_index: 722,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_111),
                kind: SceneNodeKind::HaloOutline {
                    color: approve_ring,
                    thickness: 1.8,
                    rim_highlight: 0.36,
                },
                local_rect: approve_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(8.0, 2.0)),
                z_index: 723,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_112),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.88, 0.18, 152.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(approve_rect.x + 10.0, approve_rect.y + 8.0, 10.0, 10.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(3.5, 2.0)),
                z_index: 724,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_113),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.95, 0.04, 152.0, 0.94).to_linear_rgba(),
                },
                local_rect: Rect::new(
                    approve_rect.x + 26.0,
                    approve_rect.y + 10.5,
                    btn_w - 38.0,
                    5.0,
                ),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 724,
            });

            // [x] Reject button
            let reject_ring = Oklch::new(0.76, 0.20, 24.0, 0.98).to_linear_rgba();
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_120),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.24, 0.10, 24.0, 0.92).to_linear_rgba(),
                },
                local_rect: reject_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(8.0, 2.0)),
                z_index: 722,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_121),
                kind: SceneNodeKind::HaloOutline {
                    color: reject_ring,
                    thickness: 1.8,
                    rim_highlight: 0.36,
                },
                local_rect: reject_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(8.0, 2.0)),
                z_index: 723,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_122),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.84, 0.20, 24.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(reject_rect.x + 10.0, reject_rect.y + 8.0, 10.0, 10.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(3.5, 2.0)),
                z_index: 724,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_123),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.95, 0.04, 24.0, 0.94).to_linear_rgba(),
                },
                local_rect: Rect::new(
                    reject_rect.x + 26.0,
                    reject_rect.y + 10.5,
                    btn_w - 38.0,
                    5.0,
                ),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 724,
            });
        }

        // 5. Bottom Control Cue Strip (Nav / Enter peek / u undo / Esc dismiss).
        let cues = [
            Oklch::new(0.80, 0.15, 200.0, 1.0).to_linear_rgba(),
            Oklch::new(0.80, 0.16, 152.0, 1.0).to_linear_rgba(),
            Oklch::new(0.82, 0.17, 74.0, 1.0).to_linear_rgba(),
            Oklch::new(0.72, 0.19, 25.0, 1.0).to_linear_rgba(),
        ];
        let cue_w = 42.0_f32;
        let cue_gap = 12.0_f32;
        let total_cues_w = cues.len() as f32 * cue_w + (cues.len() - 1) as f32 * cue_gap;
        let cue_start_x = deck_rect.x + (deck_w - total_cues_w) * 0.5;
        let cue_y = deck_rect.bottom() - pad - 12.0;

        for (i, dot_color) in cues.into_iter().enumerate() {
            let cx = cue_start_x + (i as f32) * (cue_w + cue_gap);
            let cid = u64::MAX - 50_050 - (i as u64) * 3;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(cid),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.22, 0.02, 230.0, 0.65).to_linear_rgba(),
                },
                local_rect: Rect::new(cx, cue_y, cue_w, 13.0),
                transform: Mat4::IDENTITY,
                opacity: 0.92,
                clip: Some(Squircle::new(6.5, 2.0)),
                z_index: 722,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(cid + 1),
                kind: SceneNodeKind::SolidRect { color: dot_color },
                local_rect: Rect::new(cx + 4.0, cue_y + 3.5, 6.0, 6.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(3.0, 2.0)),
                z_index: 723,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(cid + 2),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.86, 0.02, 220.0, 0.78).to_linear_rgba(),
                },
                local_rect: Rect::new(cx + 13.5, cue_y + 4.5, cue_w - 18.0, 4.0),
                transform: Mat4::IDENTITY,
                opacity: 0.90,
                clip: Some(Squircle::new(2.0, 2.0)),
                z_index: 723,
            });
        }

        overrides
    }
}

/// One historical keyframe entry supplied to [`TimelineScrubMode`].
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineScrubKeyframe {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub label: String,
    pub actor: String,
    pub snapshot: WmSnapshot,
}

/// Non-destructive Interactive Timeline Scrubbing Mode (`Mod+Shift+T` or `ai.scrub_timeline`).
///
/// Dims the live desktop underneath, projects translucent zero-copy `CloneNode` ghost previews of
/// the selected historical keyframe's window geometry with Oklch target outlines, and displays a
/// floating linear `F16` Liquid Glass timeline scrubber bar at the bottom of the output showing
/// keyframe pips and the active selection highlight — without mutating `poise-wm`.
///
/// Interactive controls:
/// - `Left` / `h` and `Right` / `l` (`Home` / `End`): scrub across keyframes
/// - `Enter`: restore the selected keyframe atomically (recording an undo checkpoint)
/// - `Escape` (or `Mod+Shift+T`): cancel cleanly with zero WM mutation
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineScrubMode {
    pub keyframes: Vec<TimelineScrubKeyframe>,
    pub selected_index: usize,
}

impl TimelineScrubMode {
    #[must_use]
    pub fn new(keyframes: Vec<TimelineScrubKeyframe>, selected_seq: Option<u64>) -> Self {
        let selected_index = selected_seq
            .and_then(|seq| keyframes.iter().position(|k| k.seq == seq))
            .unwrap_or_else(|| keyframes.len().saturating_sub(1));
        Self {
            keyframes,
            selected_index,
        }
    }

    #[must_use]
    pub fn selected_keyframe(&self) -> Option<&TimelineScrubKeyframe> {
        self.keyframes.get(self.selected_index)
    }

    pub fn select_seq(&mut self, seq: u64) -> bool {
        if let Some(idx) = self.keyframes.iter().position(|k| k.seq == seq) {
            self.selected_index = idx;
            true
        } else {
            false
        }
    }

    fn scrubber_bar_rect(output_rect: Rect) -> Rect {
        let bar_w = (output_rect.w * 0.78)
            .clamp(240.0, 820.0)
            .min(output_rect.w - 24.0);
        let bar_h = if output_rect.h < 420.0 { 52.0 } else { 62.0 };
        Rect::new(
            output_rect.x + (output_rect.w - bar_w) * 0.5,
            output_rect.bottom() - bar_h - 12.0,
            bar_w.max(120.0),
            bar_h,
        )
    }
}

impl CompositionMode for TimelineScrubMode {
    fn name(&self) -> &'static str {
        "timeline_scrub"
    }

    fn as_timeline_scrub(&self) -> Option<&TimelineScrubMode> {
        Some(self)
    }

    fn as_timeline_scrub_mut(&mut self) -> Option<&mut TimelineScrubMode> {
        Some(self)
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        _wm: &WmState,
        _scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        if !self.keyframes.is_empty() && self.selected_index >= self.keyframes.len() {
            self.selected_index = self.keyframes.len() - 1;
        }
        match event {
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => {
                if matches!(
                    keymap.lookup(*modifiers, key),
                    Some(InputAction::ToggleTimelineScrub)
                ) || key.eq_ignore_ascii_case("escape")
                {
                    return ModeOutcome::Pop { commit: None };
                }
                if key.eq_ignore_ascii_case("return") || key.eq_ignore_ascii_case("kp_enter") {
                    return match self.selected_keyframe() {
                        Some(kf) => ModeOutcome::PopAction(InputAction::RestoreTimelineKeyframe {
                            seq: kf.seq,
                            label: kf.label.clone(),
                        }),
                        None => ModeOutcome::Pop { commit: None },
                    };
                }
                if !self.keyframes.is_empty() {
                    match key.to_ascii_lowercase().as_str() {
                        "left" | "h" => {
                            self.selected_index = self.selected_index.saturating_sub(1);
                        }
                        "right" | "l" => {
                            if self.selected_index + 1 < self.keyframes.len() {
                                self.selected_index += 1;
                            }
                        }
                        "home" => {
                            self.selected_index = 0;
                        }
                        "end" => {
                            self.selected_index = self.keyframes.len() - 1;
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
        // 1. Dim the live desktop underneath without hiding it so the user sees live geometry
        //    compared against the selected historical keyframe's translucent ghost projection.
        let mut overrides = vec![SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 60_000),
            kind: SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.006, 0.010, 0.020, 0.58),
            },
            local_rect: output_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: 640,
        }];

        let focus_outline = Oklch::new(0.84, 0.17, 174.0, 0.98).to_linear_rgba();
        let moved_outline = Oklch::new(0.78, 0.18, 258.0, 0.96).to_linear_rgba();
        let steady_outline = Oklch::new(0.64, 0.07, 232.0, 0.72).to_linear_rgba();
        let focus_glow = Oklch::new(0.76, 0.15, 174.0, 0.24).to_linear_rgba();
        let moved_glow = Oklch::new(0.72, 0.16, 258.0, 0.20).to_linear_rgba();
        let steady_glow = Oklch::new(0.55, 0.05, 232.0, 0.10).to_linear_rgba();

        // 2. Project translucent zero-copy CloneNode ghost previews for the selected historical
        //    keyframe's window geometry with Oklch target rings.
        if let Some(selected) = self.selected_keyframe() {
            let snap = &selected.snapshot;
            let target_ws = snap
                .active_workspace_id()
                .or_else(|| wm.active_workspace_id());

            if let Some(ws_id) = target_ws {
                let mut tiles: Vec<(WindowId, Rect, bool, bool)> = snap
                    .workspace_window_rects(ws_id)
                    .into_iter()
                    .map(|(win, hist_rect)| {
                        let live_rect = wm.window_rect(win);
                        let live_ws = wm.window_workspace(win);
                        let changed = live_ws != Some(ws_id)
                            || live_rect.is_none_or(|lr| !lr.approx_eq(hist_rect, 0.5));
                        let is_focus = snap.focused_window() == Some(win);
                        (win, hist_rect, changed, is_focus)
                    })
                    .collect();
                tiles.sort_by_key(|(win, _, changed, is_focus)| (*is_focus, *changed, win.raw()));

                for (i, (win, target_rect, changed, is_focus)) in tiles.into_iter().enumerate() {
                    let base_id = u64::MAX - 60_200 - (i as u64) * 5;
                    let z_off = (i as i32) * 4;
                    let outline_color = if is_focus {
                        focus_outline
                    } else if changed {
                        moved_outline
                    } else {
                        steady_outline
                    };
                    let glow_color = if is_focus {
                        focus_glow
                    } else if changed {
                        moved_glow
                    } else {
                        steady_glow
                    };

                    // Soft outer Oklch target aura behind ghost tile.
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id),
                        kind: SceneNodeKind::SolidRect { color: glow_color },
                        local_rect: target_rect.expand(2.5),
                        transform: Mat4::IDENTITY,
                        opacity: 1.0,
                        clip: Some(Squircle::smooth(13.0)),
                        z_index: 650 + z_off,
                    });

                    // Translucent zero-copy CloneNode displaying live window texture at the
                    // historical keyframe's geometry.
                    if let Some(surface) = reconciler.surface_for_window(win) {
                        let ghost_rect = target_rect.inset(3.0);
                        if !ghost_rect.is_empty() {
                            overrides.push(SceneOverride::InjectNode {
                                id: SceneNodeId(base_id + 1),
                                kind: SceneNodeKind::CloneNode {
                                    source: surface,
                                    window: Some(win),
                                    prefer_mipmapped: true,
                                },
                                local_rect: ghost_rect,
                                transform: Mat4::IDENTITY,
                                opacity: if changed || is_focus { 0.80 } else { 0.62 },
                                clip: Some(Squircle::smooth(9.0)),
                                z_index: 651 + z_off,
                            });
                        }
                    }

                    // Crisp hollow Oklch C^2 squircle target outline ring.
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id + 2),
                        kind: SceneNodeKind::HaloOutline {
                            color: outline_color,
                            thickness: if changed || is_focus { 3.0 } else { 1.8 },
                            rim_highlight: if is_focus {
                                0.38
                            } else if changed {
                                0.28
                            } else {
                                0.14
                            },
                        },
                        local_rect: target_rect,
                        transform: Mat4::IDENTITY,
                        opacity: 1.0,
                        clip: Some(Squircle::smooth(11.0)),
                        z_index: 652 + z_off,
                    });

                    // Top-left time-travel delta beacon dot on moved/resized ghost tiles.
                    if (changed || is_focus) && target_rect.w >= 72.0 && target_rect.h >= 44.0 {
                        let dot = Rect::new(target_rect.x + 11.0, target_rect.y + 11.0, 8.0, 8.0);
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(base_id + 3),
                            kind: SceneNodeKind::SolidRect {
                                color: outline_color,
                            },
                            local_rect: dot,
                            transform: Mat4::IDENTITY,
                            opacity: 0.96,
                            clip: Some(Squircle::new(4.0, 2.0)),
                            z_index: 653 + z_off,
                        });
                    }
                }
            }
        }

        // 3. Floating bottom linear-F16 Liquid Glass timeline scrubber bar with keyframe pips and
        //    active selection highlight.
        if output_rect.w >= 240.0 && output_rect.h >= 120.0 {
            let bar_rect = Self::scrubber_bar_rect(output_rect);
            let bar_radius = 18.0_f32;
            let bar_material = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.50,
                reflection: 0.42,
                frost_radius: 14.0,
                frost: 0.56,
                absorb: 0.16,
                bezel: 10.0,
                thickness: 30.0,
                fill_color: "#0c1728".to_string(),
                fill_alpha: 0.48,
                ..LayerEffects::default()
            };

            // Soft outer Oklch halo glow beneath the floating scrubber bar.
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_010),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.68, 0.14, 224.0, 0.22).to_linear_rgba(),
                },
                local_rect: bar_rect.expand(3.5),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(bar_radius + 3.5)),
                z_index: 729,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_011),
                kind: SceneNodeKind::LiquidGlassRect {
                    material: Box::new(bar_material),
                    radii: [bar_radius; 4],
                    feather: 1.2,
                },
                local_rect: bar_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: None,
                z_index: 730,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_012),
                kind: SceneNodeKind::HaloOutline {
                    color: Oklch::new(0.82, 0.15, 218.0, 0.94).to_linear_rgba(),
                    thickness: 1.8,
                    rim_highlight: 0.36,
                },
                local_rect: bar_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::smooth(bar_radius)),
                z_index: 731,
            });

            // Header row inside scrubber bar: Enter emerald dot, center label capsule, Esc coral dot.
            let header_y = bar_rect.y + 10.0;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_013),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.82, 0.17, 152.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(bar_rect.x + 16.0, header_y, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 733,
            });
            let cap_w = (bar_rect.w * 0.32).clamp(64.0, 180.0);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_014),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.93, 0.03, 210.0, 0.90).to_linear_rgba(),
                },
                local_rect: Rect::new(
                    bar_rect.x + (bar_rect.w - cap_w) * 0.5,
                    header_y + 1.5,
                    cap_w,
                    5.0,
                ),
                transform: Mat4::IDENTITY,
                opacity: 0.92,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 733,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_015),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.72, 0.19, 28.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(bar_rect.right() - 24.0, header_y, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 733,
            });

            // Timeline rail + progress fill + keyframe pips.
            let track_pad = 26.0_f32;
            let track_x = bar_rect.x + track_pad;
            let track_w = (bar_rect.w - track_pad * 2.0).max(40.0);
            let track_y = bar_rect.bottom() - 19.0;
            let track_h = 4.0_f32;
            let rail_cy = track_y + track_h * 0.5;

            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 60_020),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.42, 0.04, 232.0, 0.55).to_linear_rgba(),
                },
                local_rect: Rect::new(track_x, track_y, track_w, track_h),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(2.0, 2.0)),
                z_index: 733,
            });

            let count = self.keyframes.len();
            if count > 0 {
                // Show up to 24 evenly spaced visible pips (windowed around selected_index if larger).
                let max_pips = 24usize;
                let (start_idx, visible_count) = if count <= max_pips {
                    (0, count)
                } else {
                    let half = max_pips / 2;
                    let start = self
                        .selected_index
                        .saturating_sub(half)
                        .min(count - max_pips);
                    (start, max_pips)
                };
                let sel_vis = self
                    .selected_index
                    .saturating_sub(start_idx)
                    .min(visible_count - 1);
                let sel_t = if visible_count <= 1 {
                    0.5
                } else {
                    sel_vis as f32 / (visible_count - 1) as f32
                };

                // Luminous Oklch progress fill from left rail edge up to the selected pip.
                let fill_w = (track_w * sel_t).max(4.0);
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(u64::MAX - 60_021),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.80, 0.17, 192.0, 0.92).to_linear_rgba(),
                    },
                    local_rect: Rect::new(track_x, track_y, fill_w, track_h),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(2.0, 2.0)),
                    z_index: 734,
                });

                for vis_i in 0..visible_count {
                    let kf_idx = start_idx + vis_i;
                    let kf = &self.keyframes[kf_idx];
                    let t = if visible_count <= 1 {
                        0.5
                    } else {
                        vis_i as f32 / (visible_count - 1) as f32
                    };
                    let cx = track_x + track_w * t;
                    let is_selected = kf_idx == self.selected_index;
                    let pip_id = u64::MAX - 60_040 - (vis_i as u64) * 3;

                    if is_selected {
                        // Concentric glowing Oklch playhead halo + bright core!
                        let outer_r = 9.0_f32;
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(pip_id),
                            kind: SceneNodeKind::SolidRect {
                                color: Oklch::new(0.82, 0.17, 174.0, 0.36).to_linear_rgba(),
                            },
                            local_rect: Rect::new(
                                cx - outer_r,
                                rail_cy - outer_r,
                                outer_r * 2.0,
                                outer_r * 2.0,
                            ),
                            transform: Mat4::IDENTITY,
                            opacity: 1.0,
                            clip: Some(Squircle::new(outer_r, 2.0)),
                            z_index: 736,
                        });
                        let ring_r = 6.5_f32;
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(pip_id + 1),
                            kind: SceneNodeKind::HaloOutline {
                                color: focus_outline,
                                thickness: 2.0,
                                rim_highlight: 0.40,
                            },
                            local_rect: Rect::new(
                                cx - ring_r,
                                rail_cy - ring_r,
                                ring_r * 2.0,
                                ring_r * 2.0,
                            ),
                            transform: Mat4::IDENTITY,
                            opacity: 1.0,
                            clip: Some(Squircle::new(ring_r, 2.0)),
                            z_index: 737,
                        });
                        let core_r = 4.0_f32;
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(pip_id + 2),
                            kind: SceneNodeKind::SolidRect {
                                color: Oklch::new(0.96, 0.04, 178.0, 1.0).to_linear_rgba(),
                            },
                            local_rect: Rect::new(
                                cx - core_r,
                                rail_cy - core_r,
                                core_r * 2.0,
                                core_r * 2.0,
                            ),
                            transform: Mat4::IDENTITY,
                            opacity: 1.0,
                            clip: Some(Squircle::new(core_r, 2.0)),
                            z_index: 738,
                        });
                    } else {
                        let pip_r = 4.0_f32;
                        let pip_color = if kf.label.starts_with("mark:") {
                            Oklch::new(0.84, 0.17, 74.0, 0.96).to_linear_rgba()
                        } else if kf_idx < self.selected_index {
                            Oklch::new(0.76, 0.14, 212.0, 0.92).to_linear_rgba()
                        } else {
                            Oklch::new(0.64, 0.06, 240.0, 0.80).to_linear_rgba()
                        };
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(pip_id),
                            kind: SceneNodeKind::SolidRect { color: pip_color },
                            local_rect: Rect::new(
                                cx - pip_r,
                                rail_cy - pip_r,
                                pip_r * 2.0,
                                pip_r * 2.0,
                            ),
                            transform: Mat4::IDENTITY,
                            opacity: 1.0,
                            clip: Some(Squircle::new(pip_r, 2.0)),
                            z_index: 735,
                        });
                    }
                }
            }
        }

        overrides
    }
}

/// Quick suggestion chip displayed inside [`CommandPaletteMode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteSuggestion {
    pub label: String,
    pub intent: String,
    /// Category tag used for Oklch color coding (`"profile"`, `"recipe"`, `"spatial"`, `"agent"`, `"timeline"`, `"mode"`).
    pub category: String,
}

impl PaletteSuggestion {
    #[must_use]
    pub fn new(
        label: impl Into<String>,
        intent: impl Into<String>,
        category: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            intent: intent.into(),
            category: category.into(),
        }
    }
}

/// Non-destructive native linear `F16` Liquid Glass Command Palette Mode (`Mod+P`).
///
/// Renders a floating, centered Liquid Glass Command Palette with an Oklch active border
/// and suggestion/profile/recipe chips over a subtly dimmed desktop — and when a spatial
/// preview (`LayoutDiff`) is attached, simultaneously projects translucent zero-copy
/// `CloneNode` target ghost tiles underneath with Oklch target outlines.
#[derive(Debug, Clone)]
pub struct CommandPaletteMode {
    pub query: String,
    pub suggestions: Vec<PaletteSuggestion>,
    pub selected_index: usize,
    pub using_suggestion: bool,
    pub preview_diff: Option<LayoutDiff>,
    pub preview_summary: Option<String>,
    pub preview_confidence: Option<f32>,
    pub phase_ms: u64,
}

impl Default for CommandPaletteMode {
    fn default() -> Self {
        Self::new(Self::default_suggestions())
    }
}

impl CommandPaletteMode {
    #[must_use]
    pub fn default_suggestions() -> Vec<PaletteSuggestion> {
        vec![
            PaletteSuggestion::new("deep-code", "apply profile deep-code", "profile"),
            PaletteSuggestion::new("pr-review", "apply profile pr-review", "profile"),
            PaletteSuggestion::new("side-by-side", "recipe side-by-side", "recipe"),
            PaletteSuggestion::new("ai-swarm-watch", "apply profile ai-swarm-watch", "agent"),
            PaletteSuggestion::new("scrub timeline", "scrub timeline", "timeline"),
            PaletteSuggestion::new("agent hud", "hud", "mode"),
        ]
    }

    #[must_use]
    pub fn new(suggestions: Vec<PaletteSuggestion>) -> Self {
        let suggestions = if suggestions.is_empty() {
            Self::default_suggestions()
        } else {
            suggestions
        };
        Self {
            query: String::new(),
            suggestions,
            selected_index: 0,
            using_suggestion: false,
            preview_diff: None,
            preview_summary: None,
            preview_confidence: None,
            phase_ms: 0,
        }
    }

    #[must_use]
    pub fn with_query(mut self, query: impl Into<String>) -> Self {
        self.query = query.into();
        self.using_suggestion = false;
        self.sync_suggestion_highlight();
        self
    }

    #[must_use]
    pub fn with_spatial_preview(
        mut self,
        diff: LayoutDiff,
        summary: impl Into<String>,
        confidence: f32,
    ) -> Self {
        self.preview_diff = Some(diff);
        self.preview_summary = Some(summary.into());
        self.preview_confidence = Some(confidence.clamp(0.0, 1.0));
        self
    }

    #[must_use]
    pub const fn with_phase_ms(mut self, phase_ms: u64) -> Self {
        self.phase_ms = phase_ms;
        self
    }

    pub fn set_spatial_preview(
        &mut self,
        diff: Option<LayoutDiff>,
        summary: Option<String>,
        confidence: Option<f32>,
    ) {
        self.preview_diff = diff;
        self.preview_summary = summary;
        self.preview_confidence = confidence.map(|c| c.clamp(0.0, 1.0));
    }

    #[must_use]
    pub fn selected_suggestion(&self) -> Option<&PaletteSuggestion> {
        self.suggestions.get(self.selected_index)
    }

    /// Resolve the effective intent string dispatched when `Enter` is pressed.
    #[must_use]
    pub fn effective_intent(&self) -> Option<String> {
        let trimmed = self.query.trim();
        if !self.using_suggestion && !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        if let Some(sel) = self.selected_suggestion() {
            return Some(sel.intent.clone());
        }
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        None
    }

    fn sync_suggestion_highlight(&mut self) {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        if let Some(idx) = self.suggestions.iter().position(|s| {
            s.label.to_ascii_lowercase().contains(&q) || s.intent.to_ascii_lowercase().contains(&q)
        }) {
            self.selected_index = idx;
        }
    }

    fn cycle_next(&mut self) {
        if !self.suggestions.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.suggestions.len();
            self.using_suggestion = true;
        }
    }

    fn cycle_prev(&mut self) {
        if !self.suggestions.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.suggestions.len() - 1
            } else {
                self.selected_index - 1
            };
            self.using_suggestion = true;
        }
    }

    /// Compute the centered floating Liquid Glass Command Palette card bounds.
    #[must_use]
    pub fn palette_card_rect(output_rect: Rect) -> Rect {
        let max_w = (output_rect.w - 36.0).max(240.0);
        let card_w = (output_rect.w * 0.70).clamp(320.0, 680.0).min(max_w);
        let max_h = (output_rect.h - 48.0).max(144.0);
        let card_h = (output_rect.h * 0.45).clamp(160.0, 204.0).min(max_h);
        let x = output_rect.x + (output_rect.w - card_w) * 0.5;
        let y = output_rect.y + ((output_rect.h - card_h) * 0.42).max(20.0);
        Rect::new(x, y, card_w, card_h)
    }

    /// Compute chip rectangles inside the lower section of the Command Palette card (up to 6 chips).
    #[must_use]
    pub fn chip_rects(card_rect: Rect, count: usize) -> Vec<Rect> {
        let visible = count.min(6);
        if visible == 0 {
            return Vec::new();
        }
        let cols = if card_rect.w >= 380.0 {
            3usize.min(visible)
        } else {
            2usize.min(visible)
        };
        let rows = visible.div_ceil(cols);
        let pad_x = 16.0_f32;
        let top_y = card_rect.y + 66.0;
        let bottom_reserve = 24.0_f32;
        let gap_x = 9.0_f32;
        let gap_y = 8.0_f32;
        let avail_w =
            (card_rect.w - pad_x * 2.0 - gap_x * (cols.saturating_sub(1) as f32)).max(60.0);
        let avail_h =
            (card_rect.bottom() - bottom_reserve - top_y - gap_y * (rows.saturating_sub(1) as f32))
                .max(20.0);
        let chip_w = avail_w / (cols as f32);
        let chip_h = (avail_h / (rows as f32)).clamp(18.0, 34.0);

        let mut rects = Vec::with_capacity(visible);
        for i in 0..visible {
            let r = i / cols;
            let c = i % cols;
            rects.push(Rect::new(
                card_rect.x + pad_x + (c as f32) * (chip_w + gap_x),
                top_y + (r as f32) * (chip_h + gap_y),
                chip_w,
                chip_h,
            ));
        }
        rects
    }

    fn category_color(category: &str) -> LinearRgba {
        match category {
            "profile" => Oklch::new(0.82, 0.17, 155.0, 1.0).to_linear_rgba(),
            "recipe" => Oklch::new(0.82, 0.16, 198.0, 1.0).to_linear_rgba(),
            "spatial" => Oklch::new(0.78, 0.18, 268.0, 1.0).to_linear_rgba(),
            "agent" => Oklch::new(0.84, 0.17, 78.0, 1.0).to_linear_rgba(),
            "timeline" => Oklch::new(0.80, 0.17, 40.0, 1.0).to_linear_rgba(),
            _ => Oklch::new(0.78, 0.14, 232.0, 1.0).to_linear_rgba(),
        }
    }
}

fn keysym_to_palette_char(key: &str, modifiers: Modifiers) -> Option<char> {
    if modifiers.ctrl || modifiers.alt || modifiers.super_key {
        return None;
    }
    let lower = key.to_ascii_lowercase();
    let ch = match lower.as_str() {
        "space" => ' ',
        "minus" => {
            if modifiers.shift {
                '_'
            } else {
                '-'
            }
        }
        "underscore" => '_',
        "colon" => ':',
        "semicolon" => {
            if modifiers.shift {
                ':'
            } else {
                ';'
            }
        }
        "percent" => '%',
        "asterisk" => '*',
        "period" => '.',
        "slash" => '/',
        "comma" => ',',
        "plus" => '+',
        "equal" => {
            if modifiers.shift {
                '+'
            } else {
                '='
            }
        }
        "numbersign" => '#',
        _ => {
            let mut chars = key.chars();
            let first = chars.next()?;
            if chars.next().is_some() || !first.is_ascii_graphic() {
                return None;
            }
            if modifiers.shift {
                match first {
                    '5' => '%',
                    '8' => '*',
                    '3' => '#',
                    '-' => '_',
                    ';' => ':',
                    '=' => '+',
                    c => c.to_ascii_uppercase(),
                }
            } else {
                first
            }
        }
    };
    Some(ch)
}

impl CompositionMode for CommandPaletteMode {
    fn name(&self) -> &'static str {
        "command_palette"
    }

    fn as_command_palette(&self) -> Option<&CommandPaletteMode> {
        Some(self)
    }

    fn as_command_palette_mut(&mut self) -> Option<&mut CommandPaletteMode> {
        Some(self)
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        _scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        match event {
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => {
                let lower = key.to_ascii_lowercase();
                if lower == "escape" {
                    return ModeOutcome::Pop { commit: None };
                }
                if matches!(
                    keymap.lookup(*modifiers, key),
                    Some(InputAction::ToggleCommandPalette)
                ) {
                    return ModeOutcome::Pop { commit: None };
                }
                match lower.as_str() {
                    "return" | "kp_enter" => {
                        if let Some(query) = self.effective_intent() {
                            return ModeOutcome::PopAction(InputAction::SubmitPaletteIntent {
                                query,
                            });
                        }
                        ModeOutcome::Pop { commit: None }
                    }
                    "tab" => {
                        if modifiers.shift {
                            self.cycle_prev();
                        } else {
                            self.cycle_next();
                        }
                        ModeOutcome::Consumed
                    }
                    "iso_left_tab" | "up" => {
                        self.cycle_prev();
                        ModeOutcome::Consumed
                    }
                    "down" => {
                        self.cycle_next();
                        ModeOutcome::Consumed
                    }
                    "backspace" => {
                        self.query.pop();
                        self.using_suggestion = false;
                        self.sync_suggestion_highlight();
                        ModeOutcome::Consumed
                    }
                    _ => {
                        if let Some(ch) = keysym_to_palette_char(key, *modifiers) {
                            if self.query.len() < 256 {
                                self.query.push(ch);
                            }
                            self.using_suggestion = false;
                            self.sync_suggestion_highlight();
                        }
                        ModeOutcome::Consumed
                    }
                }
            }
            InputEvent::Key { pressed: false, .. } => ModeOutcome::Consumed,
            InputEvent::PointerMotion { pos } => {
                let output_rect = wm
                    .focused_output
                    .and_then(|oid| wm.outputs.get(&oid))
                    .map_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect);
                let card = Self::palette_card_rect(output_rect);
                let chips = Self::chip_rects(card, self.suggestions.len());
                for (i, rect) in chips.iter().enumerate() {
                    if rect.contains(*pos) {
                        self.selected_index = i;
                        break;
                    }
                }
                ModeOutcome::Consumed
            }
            InputEvent::PointerButton {
                pos,
                button: PointerButton::Left,
                pressed: true,
            } => {
                let output_rect = wm
                    .focused_output
                    .and_then(|oid| wm.outputs.get(&oid))
                    .map_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect);
                let card = Self::palette_card_rect(output_rect);
                let chips = Self::chip_rects(card, self.suggestions.len());
                for (i, rect) in chips.iter().enumerate() {
                    if rect.contains(*pos)
                        && let Some(sug) = self.suggestions.get(i)
                    {
                        return ModeOutcome::PopAction(InputAction::SubmitPaletteIntent {
                            query: sug.intent.clone(),
                        });
                    }
                }
                if !card.contains(*pos) {
                    return ModeOutcome::Pop { commit: None };
                }
                ModeOutcome::Consumed
            }
            InputEvent::PointerButton { .. } => ModeOutcome::Consumed,
        }
    }

    fn scene_overrides(
        &self,
        wm: &WmState,
        reconciler: &SceneReconciler,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        // 1. Subtle linear dark veil over the live desktop so the Liquid Glass palette
        //    and any projected spatial ghost tiles read with effortless visual contrast.
        let mut overrides = vec![SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_000),
            kind: SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.005, 0.009, 0.018, 0.56),
            },
            local_rect: output_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: 640,
        }];

        // 2. When a spatial intent preview (`LayoutDiff`) is attached, simultaneously project
        //    translucent zero-copy `CloneNode` target ghost tiles with Oklch target outlines!
        let primary_outline = Oklch::new(0.84, 0.17, 174.0, 0.98).to_linear_rgba();
        let secondary_outline = Oklch::new(0.78, 0.18, 258.0, 0.96).to_linear_rgba();
        let steady_outline = Oklch::new(0.64, 0.07, 232.0, 0.72).to_linear_rgba();
        let primary_glow = Oklch::new(0.76, 0.15, 174.0, 0.24).to_linear_rgba();
        let secondary_glow = Oklch::new(0.72, 0.16, 258.0, 0.20).to_linear_rgba();
        let steady_glow = Oklch::new(0.55, 0.05, 232.0, 0.10).to_linear_rgba();

        if let Some(diff) = &self.preview_diff {
            let target_ws = diff
                .window_changes
                .iter()
                .find_map(|wc| wc.after_workspace)
                .or_else(|| wm.active_workspace_id());

            let mut tile_map: BTreeMap<WindowId, (Rect, bool)> = BTreeMap::new();
            for wc in &diff.window_changes {
                if wc.after.is_empty() {
                    continue;
                }
                if target_ws.is_some() && wc.after_workspace != target_ws {
                    continue;
                }
                tile_map.insert(wc.window, (wc.after, true));
            }
            if let Some(ws_id) = target_ws {
                for (&win, &nid) in &wm.window_to_node {
                    if tile_map.contains_key(&win) || diff.closed_windows.contains(&win) {
                        continue;
                    }
                    if diff.window_changes.iter().any(|wc| wc.window == win) {
                        continue;
                    }
                    let Some(c) = wm.containers.get(&nid) else {
                        continue;
                    };
                    if c.workspace == ws_id && !wm.scratchpad.contains(&nid) && !c.rect.is_empty() {
                        tile_map.insert(win, (c.rect, false));
                    }
                }
            }

            let mut tiles: Vec<(WindowId, Rect, bool, bool)> = tile_map
                .into_iter()
                .map(|(win, (target_rect, changed))| {
                    let is_primary =
                        diff.focus_after == Some(win) || target_rect.w >= output_rect.w * 0.50;
                    (win, target_rect, changed, is_primary)
                })
                .collect();
            tiles.sort_by_key(|(win, _, changed, is_primary)| (*is_primary, *changed, win.raw()));

            for (i, (win, target_rect, changed, is_primary)) in tiles.into_iter().enumerate() {
                let base_id = u64::MAX - 70_200 - (i as u64) * 6;
                let z_off = (i as i32) * 4;
                let outline_color = if is_primary && changed {
                    primary_outline
                } else if changed {
                    secondary_outline
                } else {
                    steady_outline
                };
                let glow_color = if is_primary && changed {
                    primary_glow
                } else if changed {
                    secondary_glow
                } else {
                    steady_glow
                };

                // Outer Oklch target aura
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id),
                    kind: SceneNodeKind::SolidRect { color: glow_color },
                    local_rect: target_rect.expand(2.5),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::smooth(13.0)),
                    z_index: 650 + z_off,
                });

                // Translucent zero-copy CloneNode at the target layout rectangle
                if let Some(surface) = reconciler.surface_for_window(win) {
                    let ghost_rect = target_rect.inset(3.0);
                    if !ghost_rect.is_empty() {
                        overrides.push(SceneOverride::InjectNode {
                            id: SceneNodeId(base_id + 1),
                            kind: SceneNodeKind::CloneNode {
                                source: surface,
                                window: Some(win),
                                prefer_mipmapped: true,
                            },
                            local_rect: ghost_rect,
                            transform: Mat4::IDENTITY,
                            opacity: if changed { 0.80 } else { 0.62 },
                            clip: Some(Squircle::smooth(9.0)),
                            z_index: 651 + z_off,
                        });
                    }
                }

                // Crisp hollow Oklch C^2 squircle target ring
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(base_id + 2),
                    kind: SceneNodeKind::HaloOutline {
                        color: outline_color,
                        thickness: if changed { 3.0 } else { 1.8 },
                        rim_highlight: if is_primary {
                            0.38
                        } else if changed {
                            0.28
                        } else {
                            0.14
                        },
                    },
                    local_rect: target_rect,
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::smooth(11.0)),
                    z_index: 652 + z_off,
                });

                // Top-left spatial target beacon dot + proportional width ratio pill
                if changed && target_rect.w >= 88.0 && target_rect.h >= 48.0 {
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id + 3),
                        kind: SceneNodeKind::SolidRect {
                            color: outline_color,
                        },
                        local_rect: Rect::new(target_rect.x + 12.0, target_rect.y + 12.0, 8.0, 8.0),
                        transform: Mat4::IDENTITY,
                        opacity: 0.96,
                        clip: Some(Squircle::new(4.0, 2.0)),
                        z_index: 653 + z_off,
                    });
                    let ratio_w =
                        ((target_rect.w / output_rect.w.max(1.0)) * 72.0).clamp(16.0, 72.0);
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(base_id + 4),
                        kind: SceneNodeKind::SolidRect {
                            color: outline_color,
                        },
                        local_rect: Rect::new(
                            target_rect.x + 26.0,
                            target_rect.y + 13.5,
                            ratio_w,
                            5.0,
                        ),
                        transform: Mat4::IDENTITY,
                        opacity: 0.88,
                        clip: Some(Squircle::new(2.5, 2.0)),
                        z_index: 653 + z_off,
                    });
                }
            }
        }

        // 3. Floating centered linear F16 Liquid Glass Command Palette card!
        if output_rect.w >= 260.0 && output_rect.h >= 180.0 {
            let card_rect = Self::palette_card_rect(output_rect);
            let card_radius = 20.0_f32;
            let phase_rad = (self.phase_ms as f32) * 0.004;
            let rim_pulse = 0.38 + 0.06 * phase_rad.sin();

            let card_material = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.52,
                reflection: 0.46,
                frost_radius: 16.0,
                frost: 0.54,
                absorb: 0.16,
                bezel: 11.0,
                thickness: 33.0,
                fill_color: "#0b1526".to_string(),
                fill_alpha: 0.50,
                ..LayerEffects::default()
            };

            let focus_rim = if self.preview_diff.is_some() {
                Oklch::new(0.84, 0.17, 178.0, 0.96).to_linear_rgba()
            } else {
                Oklch::new(0.82, 0.16, 214.0, 0.95).to_linear_rgba()
            };

            // Outer ambient Oklch glow behind the floating palette card
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_010),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.70, 0.16, 206.0, 0.24).to_linear_rgba(),
                },
                local_rect: card_rect.expand(4.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(card_radius + 4.0)),
                z_index: 739,
            });

            // Main frosted linear F16 Liquid Glass palette surface
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_011),
                kind: SceneNodeKind::LiquidGlassRect {
                    material: Box::new(card_material),
                    radii: [card_radius; 4],
                    feather: 1.2,
                },
                local_rect: card_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: None,
                z_index: 740,
            });

            // Active Oklch C^2 squircle focus border around palette card
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_012),
                kind: SceneNodeKind::HaloOutline {
                    color: focus_rim,
                    thickness: 2.0,
                    rim_highlight: rim_pulse,
                },
                local_rect: card_rect,
                transform: Mat4::IDENTITY,
                opacity: 0.98,
                clip: Some(Squircle::smooth(card_radius)),
                z_index: 741,
            });

            // Inset frosted search/intent input well
            let input_rect = Rect::new(
                card_rect.x + 16.0,
                card_rect.y + 14.0,
                (card_rect.w - 32.0).max(120.0),
                36.0,
            );
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_013),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.16, 0.028, 232.0, 0.72).to_linear_rgba(),
                },
                local_rect: input_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(10.0)),
                z_index: 742,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_014),
                kind: SceneNodeKind::HaloOutline {
                    color: Oklch::new(0.78, 0.14, 198.0, 0.78).to_linear_rgba(),
                    thickness: 1.4,
                    rim_highlight: 0.30,
                },
                local_rect: input_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(10.0)),
                z_index: 743,
            });

            // Left glowing AI intent prompt orb inside input well
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_015),
                kind: SceneNodeKind::SolidRect { color: focus_rim },
                local_rect: Rect::new(input_rect.x + 12.0, input_rect.y + 12.0, 12.0, 12.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(6.0, 2.0)),
                z_index: 744,
            });

            // Right confidence / preview status pill inside input well
            let badge_w = if self.preview_diff.is_some() {
                64.0
            } else {
                42.0
            };
            let badge_rect = Rect::new(
                input_rect.right() - badge_w - 8.0,
                input_rect.y + 8.0,
                badge_w,
                20.0,
            );
            let badge_color = if self.preview_diff.is_some() {
                Oklch::new(0.80, 0.17, 158.0, 0.28).to_linear_rgba()
            } else {
                Oklch::new(0.68, 0.10, 224.0, 0.22).to_linear_rgba()
            };
            let badge_rim = if self.preview_diff.is_some() {
                Oklch::new(0.84, 0.17, 158.0, 0.94).to_linear_rgba()
            } else {
                Oklch::new(0.76, 0.10, 224.0, 0.72).to_linear_rgba()
            };
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_016),
                kind: SceneNodeKind::SolidRect { color: badge_color },
                local_rect: badge_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(6.0)),
                z_index: 744,
            });
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_017),
                kind: SceneNodeKind::HaloOutline {
                    color: badge_rim,
                    thickness: 1.2,
                    rim_highlight: 0.28,
                },
                local_rect: badge_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(6.0)),
                z_index: 745,
            });
            let conf_fill = self.preview_confidence.unwrap_or(0.65).clamp(0.25, 1.0);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_018),
                kind: SceneNodeKind::SolidRect { color: badge_rim },
                local_rect: Rect::new(
                    badge_rect.x + 7.0,
                    badge_rect.y + 7.5,
                    (badge_rect.w - 14.0) * conf_fill,
                    5.0,
                ),
                transform: Mat4::IDENTITY,
                opacity: 0.94,
                clip: Some(Squircle::new(2.5, 2.0)),
                z_index: 745,
            });

            // Tokenized query visual capsules + bright vertical typing caret
            let max_token_right = badge_rect.x - 12.0;
            let mut cursor_x = input_rect.x + 32.0;
            let token_y = input_rect.y + 14.5;
            if self.query.trim().is_empty() {
                // Subtle placeholder bar when query is empty
                let ph_w = (max_token_right - cursor_x).clamp(24.0, 140.0);
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(u64::MAX - 70_020),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.64, 0.04, 224.0, 0.42).to_linear_rgba(),
                    },
                    local_rect: Rect::new(cursor_x, token_y, ph_w, 7.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(3.5, 2.0)),
                    z_index: 744,
                });
            } else {
                for (tok_i, word) in self.query.split_whitespace().take(12).enumerate() {
                    let w = ((word.len() as f32) * 6.0 + 8.0).clamp(14.0, 64.0);
                    if cursor_x + w > max_token_right {
                        break;
                    }
                    let is_highlight = word.ends_with('%')
                        || matches!(
                            word.to_ascii_lowercase().as_str(),
                            "left" | "right" | "top" | "bottom" | "put" | "tile" | "pin"
                        );
                    let tok_color = if is_highlight {
                        Oklch::new(0.86, 0.16, 184.0, 0.94).to_linear_rgba()
                    } else {
                        Oklch::new(0.94, 0.03, 215.0, 0.90).to_linear_rgba()
                    };
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(u64::MAX - 70_020 - (tok_i as u64)),
                        kind: SceneNodeKind::SolidRect { color: tok_color },
                        local_rect: Rect::new(cursor_x, token_y, w, 7.0),
                        transform: Mat4::IDENTITY,
                        opacity: 1.0,
                        clip: Some(Squircle::new(3.5, 2.0)),
                        z_index: 744,
                    });
                    cursor_x += w + 5.0;
                }
            }

            // Luminous vertical typing caret inside input well
            let caret_x = cursor_x.min(max_token_right);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_035),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.95, 0.08, 182.0, 0.98).to_linear_rgba(),
                },
                local_rect: Rect::new(caret_x, input_rect.y + 9.0, 2.5, 18.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(1.2, 2.0)),
                z_index: 745,
            });

            // Thin horizontal luminous divider hairline between input well and suggestion chips
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_036),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.72, 0.06, 224.0, 0.24).to_linear_rgba(),
                },
                local_rect: Rect::new(
                    card_rect.x + 16.0,
                    card_rect.y + 57.0,
                    (card_rect.w - 32.0).max(40.0),
                    1.5,
                ),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: None,
                z_index: 744,
            });

            // Suggestion / profile / recipe / mode chips grid
            let chip_rects = Self::chip_rects(card_rect, self.suggestions.len());
            let chip_glass_material = LayerEffects {
                blur: true,
                liquid_glass: true,
                surface: GlassSurfaceKind::ConvexSquircle,
                refraction: 1.44,
                reflection: 0.34,
                frost_radius: 10.0,
                frost: 0.44,
                absorb: 0.12,
                bezel: 6.0,
                thickness: 18.0,
                fill_color: "#122138".to_string(),
                fill_alpha: 0.46,
                ..LayerEffects::default()
            };

            for (i, chip_rect) in chip_rects.into_iter().enumerate() {
                let Some(sug) = self.suggestions.get(i) else {
                    continue;
                };
                let is_selected = i == self.selected_index;
                let cat_color = Self::category_color(&sug.category);
                let chip_base = u64::MAX - 70_050 - (i as u64) * 5;

                // Selected chip gets frosted LiquidGlassRect elevation + luminous Oklch HaloOutline;
                // unselected chips get sleek translucent dark-glass pills with category dot + label bar.
                if is_selected {
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(chip_base),
                        kind: SceneNodeKind::LiquidGlassRect {
                            material: Box::new(chip_glass_material.clone()),
                            radii: [10.0; 4],
                            feather: 1.0,
                        },
                        local_rect: chip_rect,
                        transform: Mat4::IDENTITY,
                        opacity: 0.98,
                        clip: None,
                        z_index: 745,
                    });
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(chip_base + 1),
                        kind: SceneNodeKind::HaloOutline {
                            color: cat_color,
                            thickness: 2.0,
                            rim_highlight: 0.40,
                        },
                        local_rect: chip_rect,
                        transform: Mat4::IDENTITY,
                        opacity: 0.98,
                        clip: Some(Squircle::smooth(10.0)),
                        z_index: 746,
                    });
                } else {
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(chip_base),
                        kind: SceneNodeKind::SolidRect {
                            color: Oklch::new(0.20, 0.03, 232.0, 0.62).to_linear_rgba(),
                        },
                        local_rect: chip_rect,
                        transform: Mat4::IDENTITY,
                        opacity: 1.0,
                        clip: Some(Squircle::smooth(10.0)),
                        z_index: 745,
                    });
                    overrides.push(SceneOverride::InjectNode {
                        id: SceneNodeId(chip_base + 1),
                        kind: SceneNodeKind::HaloOutline {
                            color: Oklch::new(0.58, 0.05, 228.0, 0.44).to_linear_rgba(),
                            thickness: 1.0,
                            rim_highlight: 0.16,
                        },
                        local_rect: chip_rect,
                        transform: Mat4::IDENTITY,
                        opacity: 0.90,
                        clip: Some(Squircle::smooth(10.0)),
                        z_index: 746,
                    });
                }

                // Category-colored Oklch dot on left side of chip
                let dot_y = chip_rect.y + (chip_rect.h - 8.0) * 0.5;
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(chip_base + 2),
                    kind: SceneNodeKind::SolidRect { color: cat_color },
                    local_rect: Rect::new(chip_rect.x + 10.0, dot_y, 8.0, 8.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(4.0, 2.0)),
                    z_index: 747,
                });

                // Proportional suggestion label capsule bar
                let bar_max = (chip_rect.w - 34.0).max(18.0);
                let bar_w = ((sug.label.len() as f32) * 5.8).clamp(24.0, bar_max);
                let bar_y = chip_rect.y + (chip_rect.h - 5.0) * 0.5;
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(chip_base + 3),
                    kind: SceneNodeKind::SolidRect {
                        color: if is_selected {
                            Oklch::new(0.95, 0.03, 210.0, 0.96).to_linear_rgba()
                        } else {
                            Oklch::new(0.78, 0.03, 224.0, 0.72).to_linear_rgba()
                        },
                    },
                    local_rect: Rect::new(chip_rect.x + 24.0, bar_y, bar_w, 5.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(2.5, 2.0)),
                    z_index: 747,
                });
            }

            // Bottom subtle action legend dots (emerald Enter, cyan Tab, coral Esc)
            let legend_y = card_rect.bottom() - 15.0;
            let legend_specs = [
                (
                    card_rect.x + 22.0,
                    Oklch::new(0.82, 0.17, 152.0, 1.0).to_linear_rgba(),
                    34.0_f32,
                ),
                (
                    card_rect.x + 76.0,
                    Oklch::new(0.80, 0.15, 206.0, 1.0).to_linear_rgba(),
                    30.0_f32,
                ),
                (
                    card_rect.right() - 62.0,
                    Oklch::new(0.72, 0.19, 28.0, 1.0).to_linear_rgba(),
                    28.0_f32,
                ),
            ];
            for (i, (lx, color, lw)) in legend_specs.into_iter().enumerate() {
                let lid = u64::MAX - 70_090 - (i as u64) * 2;
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(lid),
                    kind: SceneNodeKind::SolidRect { color },
                    local_rect: Rect::new(lx, legend_y, 7.0, 7.0),
                    transform: Mat4::IDENTITY,
                    opacity: 0.96,
                    clip: Some(Squircle::new(3.5, 2.0)),
                    z_index: 748,
                });
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(lid + 1),
                    kind: SceneNodeKind::SolidRect {
                        color: Oklch::new(0.74, 0.03, 224.0, 0.56).to_linear_rgba(),
                    },
                    local_rect: Rect::new(lx + 11.0, legend_y + 1.5, lw, 4.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(2.0, 2.0)),
                    z_index: 748,
                });
            }
        }

        // Keep `wm` referenced cleanly (used in future workspace badges / live indicators).
        let _ = wm;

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

    #[must_use]
    pub fn is_layout_preview_active(&self) -> bool {
        self.active_mode_name() == "layout_preview"
    }

    #[must_use]
    pub fn is_agent_hud_active(&self) -> bool {
        self.active_mode_name() == "agent_hud"
    }

    #[must_use]
    pub fn is_timeline_scrub_active(&self) -> bool {
        self.active_mode_name() == "timeline_scrub"
    }

    #[must_use]
    pub fn is_command_palette_active(&self) -> bool {
        self.active_mode_name() == "command_palette"
    }

    #[must_use]
    pub fn active_command_palette(&self) -> Option<&CommandPaletteMode> {
        self.overlays.last().and_then(|m| m.as_command_palette())
    }

    pub fn active_command_palette_mut(&mut self) -> Option<&mut CommandPaletteMode> {
        self.overlays
            .last_mut()
            .and_then(|m| m.as_command_palette_mut())
    }

    /// Push or replace the active non-destructive [`CommandPaletteMode`] on top of the stack.
    pub fn enter_command_palette(&mut self, mode: CommandPaletteMode) {
        if self.is_command_palette_active() {
            self.overlays.pop();
        }
        self.overlays.push(Box::new(mode));
    }

    /// Exit [`CommandPaletteMode`] cleanly without mutating `poise-wm`.
    pub fn exit_command_palette(&mut self) -> Option<CommandPaletteMode> {
        let mode = self.active_command_palette()?.clone();
        self.overlays.pop();
        Some(mode)
    }

    pub fn toggle_command_palette(&mut self) {
        if self.is_command_palette_active() {
            self.overlays.pop();
        } else {
            self.overlays.push(Box::new(CommandPaletteMode::default()));
        }
    }

    #[must_use]
    pub fn active_timeline_scrub(&self) -> Option<&TimelineScrubMode> {
        self.overlays.last().and_then(|m| m.as_timeline_scrub())
    }

    pub fn active_timeline_scrub_mut(&mut self) -> Option<&mut TimelineScrubMode> {
        self.overlays
            .last_mut()
            .and_then(|m| m.as_timeline_scrub_mut())
    }

    /// Push or replace the active non-destructive [`TimelineScrubMode`] on top of the stack.
    pub fn enter_timeline_scrub(&mut self, mode: TimelineScrubMode) {
        if self.is_timeline_scrub_active() {
            self.overlays.pop();
        }
        self.overlays.push(Box::new(mode));
    }

    /// Exit [`TimelineScrubMode`] cleanly without mutating `poise-wm`.
    pub fn exit_timeline_scrub(&mut self) -> Option<TimelineScrubMode> {
        let mode = self.active_timeline_scrub()?.clone();
        self.overlays.pop();
        Some(mode)
    }

    #[must_use]
    pub fn active_agent_hud(&self) -> Option<&AgentHudMode> {
        self.overlays.last().and_then(|m| m.as_agent_hud())
    }

    pub fn active_agent_hud_mut(&mut self) -> Option<&mut AgentHudMode> {
        self.overlays.last_mut().and_then(|m| m.as_agent_hud_mut())
    }

    pub fn toggle_agent_hud(&mut self) {
        if self.is_agent_hud_active() {
            self.overlays.pop();
        } else {
            self.overlays.push(Box::new(AgentHudMode::new()));
        }
    }

    pub fn set_agent_hud(&mut self, enabled: bool) {
        if enabled && !self.is_agent_hud_active() {
            self.overlays.push(Box::new(AgentHudMode::new()));
        } else if !enabled && self.is_agent_hud_active() {
            self.overlays.pop();
        }
    }

    #[must_use]
    pub fn active_layout_preview(&self) -> Option<&LayoutPreviewMode> {
        self.overlays.last().and_then(|m| m.as_layout_preview())
    }

    /// Push or replace the active non-destructive `LayoutPreviewMode` on top of the stack.
    pub fn enter_layout_preview(&mut self, preview: LayoutPreviewMode) {
        if self.is_layout_preview_active() {
            self.overlays.pop();
        }
        self.overlays.push(Box::new(preview));
    }

    /// Pop and return the active `LayoutPreviewMode` (for `ai.commit_preview` / `ai.cancel_preview`).
    pub fn take_layout_preview(&mut self) -> Option<LayoutPreviewMode> {
        let preview = self.active_layout_preview()?.clone();
        self.overlays.pop();
        Some(preview)
    }

    /// Cancel an active `LayoutPreviewMode`, popping it cleanly without mutating `poise-wm`.
    pub fn cancel_layout_preview(&mut self) -> Option<LayoutPreviewMode> {
        self.take_layout_preview()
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

        match outcome {
            ModeOutcome::Pop { commit } => {
                self.overlays.pop();
                if let Some(cmd) = commit {
                    return ModeOutcome::Action(InputAction::Wm(cmd));
                }
                ModeOutcome::Consumed
            }
            ModeOutcome::PopAction(action) => {
                self.overlays.pop();
                ModeOutcome::Action(action)
            }
            ModeOutcome::PopTransaction { label, commands } => {
                self.overlays.pop();
                ModeOutcome::Action(InputAction::CommitTransaction { label, commands })
            }
            other => other,
        }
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

    #[test]
    fn layout_preview_mode_projects_ghost_clones_and_supports_enter_commit_or_escape_cancel() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("terminal", "foot");
        let orig_r1 = wm.window_rect(w1).unwrap();
        let orig_r2 = wm.window_rect(w2).unwrap();

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let proposed_cmds = vec![
            WmCommand::SetLayout(poise_wm::LayoutMode::SplitV),
            WmCommand::FocusWindow(w1),
        ];
        let preview = LayoutPreviewMode::from_wm(&wm, "preview:splitv", proposed_cmds.clone());
        assert!(preview.diff.changed);
        assert_eq!(preview.diff.window_changes.len(), 2);

        // Enter LayoutPreviewMode: WM state stays 100% unchanged!
        let mut stack = CompositionModeStack::new();
        let keymap = Keymap::default_sway_like("foot");
        stack.enter_layout_preview(preview);
        assert!(stack.is_layout_preview_active());
        assert_eq!(stack.active_mode_name(), "layout_preview");
        assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);
        assert_eq!(wm.window_rect(w2).unwrap(), orig_r2);

        // Apply overrides and verify translucent CloneNode ghost tiles + HaloOutline rings + Liquid Glass HUD.
        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);
        let paint = scene.collect_paint_order();
        let clones: Vec<_> = paint.iter().filter(|n| n.is_clone()).collect();
        let outlines: Vec<_> = paint
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::HaloOutline { .. }))
            .collect();
        let glass_hud: Vec<_> = paint.iter().filter(|n| n.glass.is_some()).collect();
        assert_eq!(
            clones.len(),
            2,
            "expected 2 zero-copy ghost CloneNode tiles"
        );
        assert!(clones.iter().all(|c| c.opacity < 0.9 && c.opacity > 0.5));
        assert!(outlines.len() >= 2, "expected Oklch target outlines");
        assert_eq!(
            glass_hud.len(),
            1,
            "expected Liquid Glass preview HUD banner"
        );

        // Escape cancels cleanly without mutating WM!
        let cancel_outcome = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Escape".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(cancel_outcome, ModeOutcome::Consumed);
        assert!(!stack.is_layout_preview_active());
        assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);
        assert_eq!(wm.window_rect(w2).unwrap(), orig_r2);

        // Re-enter and press Enter -> pops mode and emits atomic CommitTransaction!
        stack.enter_layout_preview(LayoutPreviewMode::from_wm(
            &wm,
            "preview:splitv",
            proposed_cmds.clone(),
        ));
        let commit_outcome = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Return".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_layout_preview_active());
        assert_eq!(
            commit_outcome,
            ModeOutcome::Action(InputAction::CommitTransaction {
                label: "preview:splitv".to_string(),
                commands: proposed_cmds,
            })
        );
    }

    #[test]
    fn agent_hud_mode_renders_live_clones_and_supports_keyboard_navigation_peek_undo_and_escape() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (human_w, _) = wm.open_window("notes", "helix");
        wm.annotate_window(
            human_w,
            poise_wm::AgentAnnotation {
                badge: Some("REVIEW".into()),
                status: Some("needs_approval".into()),
                owner: Some("reviewer".into()),
                ..poise_wm::AgentAnnotation::default()
            },
        );

        let (ws_alpha, _) = wm
            .create_agent_workspace("agent:alpha", "alpha", poise_math::Size::new(960.0, 600.0))
            .expect("agent:alpha");
        let (a1, _) = wm
            .open_window_on_workspace(ws_alpha, "alpha-code", "helix")
            .expect("a1");
        wm.annotate_window(
            a1,
            poise_wm::AgentAnnotation {
                badge: Some("BUILD".into()),
                status: Some("working".into()),
                owner: Some("alpha".into()),
                ..poise_wm::AgentAnnotation::default()
            },
        );

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let mut stack = CompositionModeStack::new();
        let keymap = Keymap::default_sway_like("foot");
        // Mod+Shift+A keybinding maps to ToggleAgentHud.
        assert_eq!(
            keymap.lookup(Modifiers::SUPER_SHIFT, "a"),
            Some(&InputAction::ToggleAgentHud)
        );

        stack.toggle_agent_hud();
        assert!(stack.is_agent_hud_active());
        assert_eq!(stack.active_mode_name(), "agent_hud");

        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);
        let paint = scene.collect_paint_order();
        let clones: Vec<_> = paint.iter().filter(|n| n.is_clone()).collect();
        let glass: Vec<_> = paint.iter().filter(|n| n.glass.is_some()).collect();
        assert_eq!(
            clones.len(),
            2,
            "expected 2 live CloneNode cards (agent:alpha + annotated human window)"
        );
        assert!(
            glass.len() >= 3,
            "expected deck LiquidGlassRect + 2 card LiquidGlassRects"
        );

        // Tab selects card 1 (annotated human window), Left returns to card 0 (agent:alpha).
        let nav_right = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Tab".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(nav_right, ModeOutcome::Consumed);
        assert_eq!(stack.active_agent_hud().unwrap().selected_index, 1);

        let nav_left = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Left".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(nav_left, ModeOutcome::Consumed);
        assert_eq!(stack.active_agent_hud().unwrap().selected_index, 0);

        // Enter on card 0 (agent:alpha) pops HUD and peeks agent:alpha!
        let enter_outcome = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Return".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_agent_hud_active());
        assert_eq!(
            enter_outcome,
            ModeOutcome::Action(InputAction::PeekWorkspace {
                workspace: Some("agent:alpha".to_string()),
                style: AgentPeekStyle::Pip,
            })
        );

        // Re-open HUD, press `u` -> pops HUD and emits WmCommand::Undo!
        stack.set_agent_hud(true);
        let undo_outcome = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "u".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_agent_hud_active());
        assert_eq!(
            undo_outcome,
            ModeOutcome::Action(InputAction::Wm(WmCommand::Undo))
        );

        // Re-open HUD, press Escape -> pops cleanly with zero WM mutation!
        stack.set_agent_hud(true);
        let esc_outcome = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Escape".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_agent_hud_active());
        assert_eq!(esc_outcome, ModeOutcome::Consumed);
    }

    #[test]
    fn timeline_scrub_mode_projects_ghost_clones_and_supports_scrub_enter_and_escape() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("term", "foot");
        let snap1 = WmSnapshot::capture(&wm);
        let r1_splith = wm.window_rect(w1).unwrap();

        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::SplitV));
        let snap2 = WmSnapshot::capture(&wm);
        let r1_splitv = wm.window_rect(w1).unwrap();
        assert_ne!(r1_splith, r1_splitv);

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let keymap = Keymap::default_sway_like("foot");
        assert_eq!(
            keymap.lookup(Modifiers::SUPER_SHIFT, "t"),
            Some(&InputAction::ToggleTimelineScrub)
        );

        let keyframes = vec![
            TimelineScrubKeyframe {
                seq: 1,
                timestamp_ms: 100,
                label: "mark:splith".to_string(),
                actor: "human".to_string(),
                snapshot: snap1,
            },
            TimelineScrubKeyframe {
                seq: 2,
                timestamp_ms: 200,
                label: "layout:splitv".to_string(),
                actor: "alpha".to_string(),
                snapshot: snap2,
            },
        ];

        let mut stack = CompositionModeStack::new();
        stack.enter_timeline_scrub(TimelineScrubMode::new(keyframes.clone(), None));
        assert!(stack.is_timeline_scrub_active());
        assert_eq!(stack.active_mode_name(), "timeline_scrub");
        assert_eq!(stack.active_timeline_scrub().unwrap().selected_index, 1);

        // Press Left / h to scrub back to keyframe seq 1 without mutating wm!
        let left = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Left".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(left, ModeOutcome::Consumed);
        assert_eq!(stack.active_timeline_scrub().unwrap().selected_index, 0);
        assert_eq!(wm.window_rect(w1).unwrap(), r1_splitv);

        // Verify scene overrides project translucent zero-copy CloneNodes + Liquid Glass scrubber bar.
        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);
        let paint = scene.collect_paint_order();
        let clones: Vec<_> = paint.iter().filter(|n| n.is_clone()).collect();
        let glass: Vec<_> = paint.iter().filter(|n| n.glass.is_some()).collect();
        assert_eq!(clones.len(), 2, "expected 2 historical ghost CloneNodes");
        assert_eq!(
            glass.len(),
            1,
            "expected 1 Liquid Glass timeline scrubber bar"
        );

        // Enter restores selected keyframe seq 1 atomically!
        let enter = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Return".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_timeline_scrub_active());
        assert_eq!(
            enter,
            ModeOutcome::Action(InputAction::RestoreTimelineKeyframe {
                seq: 1,
                label: "mark:splith".to_string(),
            })
        );

        // Re-enter and press Escape -> cancels cleanly with zero mutation!
        stack.enter_timeline_scrub(TimelineScrubMode::new(keyframes, Some(1)));
        assert_eq!(stack.active_timeline_scrub().unwrap().selected_index, 0);
        let esc = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Escape".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_timeline_scrub_active());
        assert_eq!(esc, ModeOutcome::Consumed);
        assert_eq!(wm.window_rect(w2).unwrap().h, r1_splitv.h);
    }

    #[test]
    fn command_palette_mode_typing_suggestions_preview_commit_and_escape() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("terminal", "foot");
        let (w2, _) = wm.open_window("browser", "firefox");
        let orig_r1 = wm.window_rect(w1).unwrap();
        let orig_r2 = wm.window_rect(w2).unwrap();

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig::default());
        reconciler.reconcile(&wm, &mut scene, 0);

        let keymap = Keymap::default_sway_like("foot");
        assert_eq!(
            keymap.lookup(Modifiers::SUPER, "p"),
            Some(&InputAction::ToggleCommandPalette)
        );

        let mut stack = CompositionModeStack::new();
        let ws_id = wm.active_workspace_id().unwrap();
        let solved = poise_wm::solve_spatial_constraints(
            wm.workspace_area(ws_id),
            wm.inner_gap,
            &[
                poise_wm::PaneConstraint {
                    window_id: w1,
                    role: poise_wm::PaneRole::Primary,
                    weight: 60.0,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: Some(poise_wm::PinnedEdge::Left),
                },
                poise_wm::PaneConstraint {
                    window_id: w2,
                    role: poise_wm::PaneRole::Secondary,
                    weight: 40.0,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: Some(poise_wm::PinnedEdge::Right),
                },
            ],
        );
        let diff = wm.dry_run_solved_layout("1", &solved);
        stack.enter_command_palette(
            CommandPaletteMode::default()
                .with_query("put")
                .with_spatial_preview(diff, "Arrange terminal left 60% + browser right 40%", 0.96),
        );
        assert!(stack.is_command_palette_active());
        assert_eq!(stack.active_mode_name(), "command_palette");

        // Scene overrides emit both translucent ghost CloneNodes AND Liquid Glass palette card!
        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        scene.set_overrides(overrides);
        let paint = scene.collect_paint_order();
        assert_eq!(paint.iter().filter(|n| n.is_clone()).count(), 2);
        assert!(paint.iter().filter(|n| n.glass.is_some()).count() >= 2);
        assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);

        // Typing characters + Backspace updates query cleanly.
        for key in ["space", "h", "u", "d", "x", "BackSpace"] {
            let out = stack.handle_event(
                &InputEvent::Key {
                    modifiers: Modifiers::NONE,
                    key: key.to_string(),
                    pressed: true,
                },
                &wm,
                &scene,
                &keymap,
            );
            assert_eq!(out, ModeOutcome::Consumed);
        }
        assert_eq!(stack.active_command_palette().unwrap().query, "put hud");

        // Enter submits typed query and pops palette cleanly.
        let enter = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Return".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert!(!stack.is_command_palette_active());
        assert_eq!(
            enter,
            ModeOutcome::Action(InputAction::SubmitPaletteIntent {
                query: "put hud".to_string(),
            })
        );

        // Re-open, cycle suggestions with Tab / Down, and Enter dispatches selected suggestion.
        stack.toggle_command_palette();
        let tab = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Tab".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(tab, ModeOutcome::Consumed);
        assert_eq!(stack.active_command_palette().unwrap().selected_index, 1);
        let enter_sug = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Return".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(
            enter_sug,
            ModeOutcome::Action(InputAction::SubmitPaletteIntent {
                query: "apply profile pr-review".to_string(),
            })
        );

        // Re-open and press Escape -> dismisses with zero WM mutation.
        stack.toggle_command_palette();
        let esc = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "Escape".to_string(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(esc, ModeOutcome::Consumed);
        assert!(!stack.is_command_palette_active());
        assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);
        assert_eq!(wm.window_rect(w2).unwrap(), orig_r2);
    }

    #[test]
    fn agent_hud_shortcuts_approve_and_reject_and_renders_focus_guard_bar() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let _ = wm.open_window("editor", "helix");
        let (ws_id, _) = wm
            .create_agent_workspace("agent:beta", "runner", poise_math::Size::new(640.0, 360.0))
            .unwrap();
        let (b1, _) = wm
            .open_window_on_workspace(ws_id, "browser", "foot")
            .unwrap();
        wm.annotate_window(
            b1,
            poise_wm::AgentAnnotation {
                badge: Some("APPROVE".into()),
                status: Some("needs_approval".into()),
                owner: Some("runner".into()),
                ..poise_wm::AgentAnnotation::default()
            },
        );
        wm.focus_guard.enabled = true;

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig::default());
        reconciler.reconcile(&wm, &mut scene, 600);
        let keymap = Keymap::default_sway_like("foot");

        let mut stack = CompositionModeStack::new();
        stack.push(Box::new(
            AgentHudMode::new()
                .with_pending_approvals(2)
                .with_focus_guard(true),
        ));

        let overrides = stack.scene_overrides(&wm, &reconciler, Rect::new(0.0, 0.0, 1280.0, 720.0));
        // Should emit Liquid Glass nodes for Deck + Focus Guard pill + card + Approval Action Bar.
        let glass_count = overrides
            .iter()
            .filter(|o| {
                matches!(
                    o,
                    SceneOverride::InjectNode {
                        kind: SceneNodeKind::LiquidGlassRect { .. },
                        ..
                    }
                )
            })
            .count();
        assert!(
            glass_count >= 4,
            "expected >= 4 glass nodes, got {glass_count}"
        );

        // Pressing `a` dispatches ApprovePendingRequest targeting the selected card.
        let approve_out = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "a".into(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(
            approve_out,
            ModeOutcome::Action(InputAction::ApprovePendingRequest {
                workspace: Some("agent:beta".into()),
                window: Some(b1),
            })
        );

        // Pressing `x` dispatches RejectPendingRequest targeting the selected card.
        let reject_out = stack.handle_event(
            &InputEvent::Key {
                modifiers: Modifiers::NONE,
                key: "x".into(),
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(
            reject_out,
            ModeOutcome::Action(InputAction::RejectPendingRequest {
                workspace: Some("agent:beta".into()),
                window: Some(b1),
            })
        );
    }

    #[test]
    fn normal_mode_tab_clicks_activate_middle_click_closes_and_release_is_consumed() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Editor", "nvim");
        let (_w2, _) = wm.open_window("Terminal", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let bars = wm.visible_tab_bars();
        let tab0 = &bars[0].tabs[0];
        let click_pos = tab0.rect.center();

        let mut stack = CompositionModeStack::new();
        let keymap = Keymap::default_sway_like("foot");

        // Left press on tab 0 dispatches ActivateTab.
        let left = stack.handle_event(
            &InputEvent::PointerButton {
                pos: click_pos,
                button: PointerButton::Left,
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(
            left,
            ModeOutcome::Action(InputAction::Wm(WmCommand::ActivateTab {
                container: tab0.container_id,
                child: tab0.child_id,
            }))
        );

        // Middle press on leaf tab 0 dispatches CloseWindow(w1).
        let middle = stack.handle_event(
            &InputEvent::PointerButton {
                pos: click_pos,
                button: PointerButton::Middle,
                pressed: true,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(
            middle,
            ModeOutcome::Action(InputAction::Wm(WmCommand::CloseWindow(w1)))
        );

        // Button release on tab bar is consumed rather than leaked to a client.
        let release = stack.handle_event(
            &InputEvent::PointerButton {
                pos: click_pos,
                button: PointerButton::Left,
                pressed: false,
            },
            &wm,
            &scene,
            &keymap,
        );
        assert_eq!(release, ModeOutcome::Consumed);
    }
}
