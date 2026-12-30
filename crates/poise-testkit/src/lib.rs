//! For tests of the look without a shell. [`LookRig`] keeps a WM's desktop, turns agent annotations
//! into style overrides, and lets the look draw it, as `poise-shell-i3` does. Only dev-dependencies
//! use this crate.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};

use poise_desktop::{Desktop, GroupId, ItemKey, Motion, SpaceId, View};
use poise_look_edge::{ReconcilerConfig, SceneReconciler, Surroundings};
use poise_math::{Point, Rect};
use poise_presence::{Presence, ProvenanceKind};
use poise_scene::SceneGraph;
use poise_shell::{OutputInfo, World};
use poise_types::WindowId;
use poise_wm::desktop::DesktopCache;
use poise_wm::{TabSlotLayout, WmState};

/// The look, with the desktop and the agent presence that the backend keeps beside it.
/// Derefs to the [`SceneReconciler`].
#[derive(Debug, Clone)]
pub struct LookRig {
    pub look: SceneReconciler,
    pub cache: DesktopCache,
    pub presence: Presence,
    pub moved: Moved,
}

impl LookRig {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        Self {
            look: SceneReconciler::new(config),
            cache: DesktopCache::default(),
            presence: Presence::default(),
            moved: Moved::default(),
        }
    }

    /// Draw `wm` into `scene` as the backend does in `sync_scene`.
    pub fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        let styles = self.presence.styles(wm);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        let desktop = &self.moved.shown(self.cache.desktop(wm, metrics, &styles));
        let world = world_of(wm);
        let held = BTreeSet::new();
        let around = Surroundings {
            held: &held,
            layer_effects: &wm.layer_effects,
            put_away: &wm.put_away_marks,
        };
        self.look.reconcile(desktop, &world, &around, scene, now_ms);
    }

    /// Start a provenance pulse on `window`, as the backend does after an agent acted on it.
    pub fn trigger_provenance_pulse(&mut self, window: WindowId, kind: ProvenanceKind, now: u64) {
        self.presence.trigger(window, kind, now);
    }
}

/// Workspaces that show smaller, moved or see-through, as the shell's stage shows them in its
/// overview and its switcher.
#[derive(Debug, Clone, Default)]
pub struct Moved(BTreeMap<SpaceId, (Rect, View, View)>);

impl Moved {
    /// Show the workspace `name` at `scale` and `opacity`, `dx` to the side. It comes in from
    /// `from` to the side.
    ///
    /// # Panics
    /// Without such a workspace on an output.
    pub fn show(&mut self, wm: &WmState, name: &str, scale: f32, opacity: f32, dx: f32, from: f32) {
        let view = |opacity, dx| View {
            offset: Point::new(dx, 0.0),
            scale,
            opacity,
            motion: Motion::Settle,
        };
        let id = wm.find_workspace_by_name(name).expect("workspace");
        let output = wm.workspaces[&id].output.expect("on an output");
        let on = (wm.outputs[&output].rect, view(opacity, dx), view(0.0, from));
        self.0.insert(id.into(), on);
    }

    /// `desktop` with them.
    #[must_use]
    pub fn shown(&self, desktop: &Desktop) -> Desktop {
        let mut desktop = desktop.clone();
        for space in &mut desktop.spaces {
            if let Some(&(clip, view, from)) = self.0.get(&space.id) {
                space.clip = clip;
                space.view = view;
                space.enter_from = Some(from);
            }
        }
        desktop
    }
}

impl Deref for LookRig {
    type Target = SceneReconciler;

    fn deref(&self) -> &SceneReconciler {
        &self.look
    }
}

impl DerefMut for LookRig {
    fn deref_mut(&mut self) -> &mut SceneReconciler {
        &mut self.look
    }
}

/// The slot of the look that the WM's title `tab` is, as the look takes it for hover.
#[must_use]
pub fn slot_key(tab: &TabSlotLayout) -> (GroupId, ItemKey) {
    let child = if tab.is_leaf {
        tab.target_window.map_or(0, WindowId::raw)
    } else {
        tab.child_id.raw()
    };
    SceneReconciler::slot_of(tab.container_id.raw(), child, tab.is_leaf)
}

/// The `World` an engine would have beside `wm`: its outputs with the same ids, and its focused
/// output. Tests that drive the WM alone draw with this.
#[must_use]
pub fn world_of(wm: &WmState) -> World {
    let mut world = World::new();
    for o in wm.outputs.values() {
        world.adopt_output(
            o.id,
            OutputInfo {
                name: o.name.clone(),
                make: o.make.clone(),
                model: o.model.clone(),
                serial: o.serial.clone(),
                rect: o.rect,
                usable: o.usable_area,
                scale: o.scale,
                refresh_mhz: o.refresh_mhz,
            },
        );
    }
    world.set_focused_output(wm.focused_output);
    world
}
