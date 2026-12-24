use poise_math::{Mat4, Oklch, Point, Rect, Squircle};
use poise_scene::{SceneGraph, SceneNodeId, SceneNodeKind, SceneOverride, SurfaceId};
use poise_wm::{NodeId, WindowId, WmCommand, WmState};

use poise_config::{InputAction, Keymap};
use poise_desktop::ItemKey;
use poise_input::{HitResult, Modifiers, SceneHit, hit_test, hit_test_scene};
use poise_look_edge::SceneReconciler;

/// The WM node that a tab slot stands for: a window by its id, an inner group by its node.
#[must_use]
pub fn tab_child_node(item: ItemKey, wm: &WmState) -> Option<NodeId> {
    match item {
        ItemKey::Window(w) => wm.window_to_node.get(&w).copied(),
        ItemKey::Group(g) => Some(NodeId(g.raw())),
    }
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
/// The surface of a window, as the look keeps it until `World` (step 5).
pub type Surfaces<'a> = &'a dyn Fn(WindowId) -> Option<SurfaceId>;

pub trait CompositionMode {
    fn name(&self) -> &'static str;

    fn as_overview(&self) -> Option<&OverviewMode> {
        None
    }

    fn as_overview_mut(&mut self) -> Option<&mut OverviewMode> {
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
        surfaces: Surfaces<'_>,
        output_rect: Rect,
    ) -> Vec<SceneOverride>;
}

/// Base mode: normal tiling/floating interaction with optional zero-copy PiP.
#[derive(Debug, Default)]
pub struct NormalMode {
    pub clone_preview_window: Option<WindowId>,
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
                Some(SceneHit::Shell { tag, .. }) => {
                    // A part the shell tagged: never a client's. Tab slots act here.
                    let Some((group, item)) = SceneReconciler::slot_of_tag(tag) else {
                        return ModeOutcome::Consumed;
                    };
                    if !*pressed {
                        return ModeOutcome::Consumed;
                    }
                    match (button, item) {
                        (PointerButton::Left, _) => match tab_child_node(item, wm) {
                            Some(child) => {
                                ModeOutcome::Action(InputAction::Wm(WmCommand::ActivateTab {
                                    container: NodeId(group.raw()),
                                    child,
                                }))
                            }
                            None => ModeOutcome::Consumed,
                        },
                        (PointerButton::Middle, ItemKey::Window(win)) => {
                            ModeOutcome::Action(InputAction::Wm(WmCommand::CloseWindow(win)))
                        }
                        _ => ModeOutcome::Consumed,
                    }
                }
                Some(SceneHit::Surface(h)) => {
                    if *pressed && let Some(win) = h.window_id {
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
        _wm: &WmState,
        surfaces: Surfaces<'_>,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let mut overrides = Vec::new();

        // Optional Picture-in-Picture zero-copy live clone preview in bottom-right corner.
        if let Some(win) = self.clone_preview_window
            && let Some(surface) = surfaces(win)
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

pub use crate::overview::OverviewMode;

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

    /// Open the overview by a key, settling open, or close it.
    pub fn toggle_overview(&mut self) {
        self.set_overview(!self.is_overview_active());
    }

    pub fn set_overview(&mut self, enabled: bool) {
        if enabled && !self.is_overview_active() {
            self.overlays.push(Box::new(OverviewMode::default()));
        } else if !enabled && self.is_overview_active() {
            self.overlays.pop();
        }
    }

    /// The overview, while it is up: on top, or under another mode opened above it.
    #[must_use]
    pub fn overview(&self) -> Option<&OverviewMode> {
        self.overlays.iter().rev().find_map(|m| m.as_overview())
    }

    pub fn overview_mut(&mut self) -> Option<&mut OverviewMode> {
        self.overlays
            .iter_mut()
            .rev()
            .find_map(|m| m.as_overview_mut())
    }

    /// Open the overview held by fingers, from closed. `false` when another mode is up.
    pub fn hold_overview(&mut self, time_ms: u32) -> bool {
        if self.is_overview_active() {
            if let Some(o) = self.overview_mut() {
                o.hold(time_ms);
            }
            return true;
        }
        if !self.overlays.is_empty() {
            return false;
        }
        self.overlays.push(Box::new(OverviewMode::held(time_ms)));
        true
    }

    /// Take the overview away wherever it is in the stack.
    pub fn close_overview(&mut self) {
        self.overlays.retain(|m| m.as_overview().is_none());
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
            other => other,
        }
    }

    #[must_use]
    pub fn scene_overrides(
        &self,
        wm: &WmState,
        surfaces: Surfaces<'_>,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        if let Some(top) = self.overlays.last() {
            top.scene_overrides(wm, surfaces, output_rect)
        } else {
            self.base.scene_overrides(wm, surfaces, output_rect)
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_look_edge::ReconcilerConfig;
    use poise_testkit::LookRig;

    use super::*;

    #[test]
    fn normal_mode_tab_clicks_activate_middle_click_closes_and_release_is_consumed() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Editor", "nvim");
        let (_w2, _) = wm.open_window("Terminal", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let bars = wm.visible_tab_bars();
        let tab0 = &bars[0].tabs[0];
        let click_pos = tab0.rect.center();

        let mut stack = CompositionModeStack::new();
        let keymap = poise_config::default_keymap("foot");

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
