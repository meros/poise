//! The window that the pointer carries or drags: one step writes only its geometry.

use poise_desktop::{Desktop, Motion, Surroundings};
use poise_math::Rect;
use poise_scene::{SceneGraph, Transition};
use poise_types::WindowId;

use super::{SceneReconciler, WindowVisualState};

impl SceneReconciler {
    /// Draw a window that the pointer holds at its new place, when that is all that differs
    /// between the desktop drawn last (`from`) and `desktop` (`to_rev`): only its own nodes are
    /// written, and nothing is allocated. Then [`Self::reconcile_if_changed`] has nothing left to
    /// do, unless something else changed as well. Returns `false`, with nothing written, when
    /// the window needs a full pass.
    pub fn move_held_window(
        &mut self,
        window: WindowId,
        (from, to_rev): (u64, u64),
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let drawn = self
            .last_inputs
            .as_ref()
            .is_some_and(|l| l.desktop_rev == from && l.revision == self.revision);
        if !drawn
            || !self.at_rest(window)
            || around.held.contains(&window)
            || self.settle.is_held(window)
        {
            return false;
        }
        let (Some(p), Some(nodes), Some(seen)) = (
            desktop.placement(window),
            self.window_nodes.get(&window).copied(),
            self.window_visuals.get(&window).copied(),
        ) else {
            return false;
        };
        let same_size = |a: Rect, b: Rect| (a.w - b.w).abs() < 0.01 && (a.h - b.h).abs() < 0.01;
        if (p.carried.is_none() && (p.motion != Motion::Follow || p.group.is_some()))
            || p.carried.is_some() != seen.carried
            || !seen.last_visible
            || !self.placement_visible(desktop, p, scene)
            || !same_size(seen.outer, p.outer)
            || !same_size(seen.content, p.content)
        {
            return false;
        }
        let to = self.geometry(p, p.outer, p.content);
        self.place_frame(
            p,
            nodes.group_node,
            (to, None),
            Transition::Jump,
            scene,
            now_ms,
        );
        self.window_visuals.insert(
            window,
            WindowVisualState {
                outer: p.outer,
                content: p.content,
                ..seen
            },
        );
        if let Some(last) = &mut self.last_inputs {
            last.desktop_rev = to_rev;
        }
        true
    }
}
