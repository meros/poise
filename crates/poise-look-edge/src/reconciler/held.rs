//! The window that the pointer carries: one step of a drag writes only its nodes.

use poise_desktop::{Desktop, Motion, Surroundings};
use poise_math::Rect;
use poise_scene::{NodeView, SceneGraph};
use poise_types::WindowId;

use super::nodes::{set_node_rect, shadow_rect};
use super::{SceneReconciler, WindowVisualState};
use crate::edge::Place;

impl SceneReconciler {
    /// Whether the pointer carried `window` in the last pass, and nothing else of it changes with
    /// time but the size of the copy, which is a spring in the scene.
    fn is_carried(&self, window: WindowId) -> bool {
        (self.window_nodes.get(&window)).is_some_and(|n| n.carried && n.view_node.is_some())
            && !self.settle.is_opening(window)
            && !self.settle.is_below(window)
            && !self.open_anims.contains_key(&window)
    }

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
        let carried = desktop.placement(window).and_then(|p| p.carried);
        if !drawn
            || !(self.at_rest(window) || carried.is_some() && self.is_carried(window))
            || around.held.contains(&window)
            || self.settle.is_held(window)
        {
            return false;
        }
        let (Some(p), Some(entry), Some(seen)) = (
            desktop.placement(window),
            self.window_nodes.get(&window).copied(),
            self.window_visuals.get(&window).copied(),
        ) else {
            return false;
        };
        let same_size = |a: Rect, b: Rect| (a.w - b.w).abs() < 0.01 && (a.h - b.h).abs() < 0.01;
        if let Some(pivot) = carried {
            // Only where the pointer is differs: the whole copy hangs under its view node.
            let (Some(node), Some(view)) = (entry.view_node, p.view) else {
                return false;
            };
            if !seen.last_visible
                || seen.last_target_rect != p.outer
                || seen.last_content_rect != p.content
            {
                return false;
            }
            let to = NodeView {
                offset: view.offset,
                scale: view.scale,
                opacity: view.opacity,
            };
            scene.carry_view(node, to, pivot, self.spring_for(Motion::Settle), now_ms);
            if let Some(last) = &mut self.last_inputs {
                last.desktop_rev = to_rev;
            }
            return true;
        }
        if p.motion != Motion::Follow
            || p.group.is_some()
            || !seen.last_visible
            || !self.placement_visible(desktop, p, scene)
            || !same_size(seen.last_target_rect, p.outer)
            || !same_size(seen.last_content_rect, p.content)
        {
            return false;
        }

        let style = &p.frame.style;
        let border_w = self.metrics.1.border_width(p.frame.kind, style, p.zoom);
        let frame = self.edge_frame(p, desktop, border_w, false, true, now_ms);
        for (id, rect) in [
            (entry.group_node, p.outer),
            (entry.blur_node, p.content),
            (entry.shadow_node, shadow_rect(p.outer, &frame.shadow)),
            (entry.border_node, p.outer),
            (entry.surface_node, p.content),
        ] {
            set_node_rect(scene, id, rect, false, self.config.spring);
        }
        let place = Place {
            group: entry.group_node,
            visible: true,
            outer: p.outer,
            content: p.content,
            border_w,
            ring_out: 0.0,
            radius: seen.last_outer_clip.map_or(0.0, |c| c.radius),
            opacity: style.opacity.unwrap_or(1.0),
            parts: seen.dress.parts,
            scale: 1.0 / p.zoom,
            animate: false,
            spring: self.config.spring,
        };
        self.draw_edge_window(scene, p, &frame, &place, around.layer_effects, now_ms);
        self.window_visuals.insert(
            window,
            WindowVisualState {
                last_target_rect: p.outer,
                last_content_rect: p.content,
                ..seen
            },
        );
        if let Some(last) = &mut self.last_inputs {
            last.desktop_rev = to_rev;
        }
        true
    }
}
