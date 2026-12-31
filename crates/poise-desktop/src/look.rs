//! The look's side of contract 2, as the backend holds it: one value chosen at start, the same
//! interface for every look. In step 6 this becomes the look half of the shell.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};

use poise_math::{LinearRgba, Point, Rect};
use poise_scene::{SceneGraph, SceneNodeId, SurfaceId};
use poise_shell::World;
use poise_types::{LayerEffects, OutputId, PartStyle, StyledPart, WindowId};

use crate::{Desktop, GroupId, ItemKey, LookMetrics, Part};

/// Where the panel of an output shows the windows that are put away in the scratchpad
/// (`poise_put_away_marks`), counted from the corner of the output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PutAwayMarks {
    /// Where the next one gets its mark.
    pub next: Rect,
    pub windows: BTreeMap<WindowId, Rect>,
}

impl PutAwayMarks {
    #[must_use]
    pub fn of(&self, window: WindowId) -> Rect {
        self.windows.get(&window).copied().unwrap_or(self.next)
    }
}

/// What the look reads beside the [`Desktop`] and the engine's [`World`]: the windows the engine's
/// transactions hold, and the materials.
#[derive(Debug, Clone, Copy)]
pub struct Surroundings<'a> {
    /// Windows whose layout change waits in a transaction (the engine's settle rule):
    /// the look keeps showing them, and the tiled windows of their spaces, as it last drew them,
    /// with their frozen frame, until the transaction applies. Engine state.
    pub held: &'a BTreeSet<WindowId>,
    /// Materials for layer-shell namespaces, straight from the config, and `tab-strip` for the
    /// titles of groups.
    pub layer_effects: &'a BTreeMap<String, LayerEffects>,
    /// A window that is put away goes to its mark, and comes out of it. An output without a panel
    /// that says so has none. New marks alone draw nothing.
    pub put_away: &'a BTreeMap<OutputId, PutAwayMarks>,
}

/// A part of an item under a point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartAt {
    pub item: ItemKey,
    pub part: Part,
}

/// The line around the picture that is picked, and how round a picture is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickMark {
    pub color: LinearRgba,
    pub width: f32,
    /// Between the picture and the line.
    pub gap: f32,
    /// Of the picture. The line goes around the same middle.
    pub radius: f32,
}

/// How a look wants the panels (`bottom` and `top` layers) of an output drawn while something
/// fullscreen comes or goes there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Panels {
    /// As without anything fullscreen.
    Above,
    /// Below what comes or goes: at height `z`, faded to `opacity`.
    Under { z: i32, opacity: f32 },
    /// Not drawn.
    Hidden,
}

/// A look: metrics for layout, a scene from a desktop, and what its parts mean.
pub trait Look: Any {
    /// The metrics for each output, by its scale. Kept until the outputs change, so that asking
    /// every frame allocates nothing.
    fn output_metrics(
        &mut self,
        scales: &BTreeMap<OutputId, f32>,
    ) -> &BTreeMap<OutputId, LookMetrics>;

    /// The metrics of `output` as [`Look::output_metrics`] last made them, or those at scale 1.
    fn metrics_of(&self, output: Option<OutputId>) -> &LookMetrics;

    /// Make `scene` show `desktop` on the outputs of `world`; the background goes where its
    /// seat's focused output is.
    fn draw(
        &mut self,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    );

    /// [`Look::draw`], but only when it could change something; returns whether it drew.
    /// `desktop_rev` changes whenever the desktop was made anew. A look that keeps no record of
    /// what it drew last draws every time.
    fn draw_if_changed(
        &mut self,
        desktop_rev: u64,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let _ = desktop_rev;
        self.draw(desktop, world, around, scene, now_ms);
        true
    }

    /// Draw a window that the pointer holds at its new place, when that is all that differs
    /// between the desktop drawn last (revision `revs.0`) and `desktop` (`revs.1`), so that a
    /// drag step writes the nodes of one window. Called before [`Look::draw_if_changed`], which
    /// draws whatever this left out: a look may always answer `false`.
    fn move_held_window(
        &mut self,
        window: WindowId,
        revs: (u64, u64),
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let _ = (window, revs, desktop, around, scene, now_ms);
        false
    }

    /// How this look wants a part that stands beside the windows, with what the config or a panel
    /// sets for it. The shell draws some of them itself, such as pins and the errors of the config.
    fn style(&self, part: StyledPart) -> PartStyle;

    /// How this look marks the picture that is picked, for what the shell draws itself.
    fn mark(&self) -> PickMark;

    /// Take everything this look drew out of `scene`: another look takes over.
    fn clear(&mut self, scene: &mut SceneGraph);

    /// Forget what was drawn last, so that the next [`Look::draw_if_changed`] draws.
    fn invalidate(&mut self) {}

    /// What the look reads of the windows' surfaces, folded into one number that changes when
    /// that does. 0 for a look that does not tell.
    fn surface_facts(&self, scene: &SceneGraph) -> u64 {
        let _ = scene;
        0
    }

    /// Whether the look waits for a new window to settle (its first buffer or a timeout): the
    /// engine keeps making frames meanwhile, though nothing moves. A look that jumps never waits.
    fn is_settling(&self) -> bool {
        false
    }

    /// Whether the look runs a timed effect of its own (an open, close or resize
    /// animation): the engine keeps drawing until it ends. A look without effects has none.
    fn has_running_effects(&self) -> bool {
        false
    }

    /// How the panels of `output` are drawn while something fullscreen comes or goes there.
    /// `None` when nothing does: then they hide where something fullscreen is.
    fn panels(&self, output: OutputId) -> Option<Panels> {
        let _ = output;
        None
    }

    /// The surface the engine made for a window. The look keeps the map.
    fn bind_surface(&mut self, window: WindowId, surface: SurfaceId);
    fn unbind_surface(&mut self, window: WindowId);
    fn surface_for_window(&self, window: WindowId) -> Option<SurfaceId>;

    /// The node that draws a window's surface, where its popups attach.
    fn anchor_node(&self, window: WindowId) -> Option<SceneNodeId>;

    /// Buffers the look still draws after their surface let them go, such as the last frame of a
    /// closing window.
    fn retained_buffer_ids(&self) -> Vec<u64> {
        Vec::new()
    }

    /// The part under `point` on the scene as last drawn, of what is on top there. Whose frame it
    /// is, also where the frame has no part, is in the tag there ([`crate::frame_tag`]).
    fn part_at(&self, _scene: &SceneGraph, _point: Point) -> Option<PartAt> {
        None
    }

    /// Hover on a title slot. Returns whether a redraw is needed.
    fn set_hovered_tab(&mut self, _hovered: Option<(GroupId, ItemKey)>) -> bool {
        false
    }

    /// Hover on a button of a window's title bar. Returns whether a redraw is needed.
    fn set_hovered_button(&mut self, _hovered: Option<(WindowId, Part)>) -> bool {
        false
    }

    /// For what only one look has, such as the edge look's config.
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}
