//! For tests: what the backend does between the WM and the look until `poise-shell-i3` exists
//! (step 6). [`Fx`] keeps a WM's desktop, turns agent annotations, pulses and the spotlight into
//! style overrides, and lets the look draw it. Only dev-dependencies use this crate.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};

use poise_ai::presence::{Presence, ProvenanceKind};
use poise_desktop::{GroupId, ItemKey};
use poise_look_fx::{ReconcilerConfig, SceneReconciler, Surroundings};
use poise_math::Rect;
use poise_scene::SceneGraph;
use poise_types::{OutputId, WindowId};
use poise_wm::desktop::DesktopCache;
use poise_wm::{TabSlotLayout, WmState};

/// The look, with the desktop and the agent presence that the backend keeps beside it.
/// Derefs to the [`SceneReconciler`].
#[derive(Debug, Clone)]
pub struct Fx {
    pub look: SceneReconciler,
    pub cache: DesktopCache,
    pub presence: Presence,
}

impl Fx {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        Self {
            look: SceneReconciler::new(config),
            cache: DesktopCache::default(),
            presence: Presence::default(),
        }
    }

    /// Draw `wm` into `scene` as the backend does in `sync_scene`.
    pub fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        let styles = self
            .presence
            .styles(wm, &self.look.overlays().spotlight, now_ms);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        let desktop = self.cache.desktop(wm, metrics, &styles);
        let outputs: BTreeMap<OutputId, Rect> =
            wm.outputs.values().map(|o| (o.id, o.rect)).collect();
        let frozen: BTreeSet<WindowId> = wm
            .window_to_node
            .keys()
            .copied()
            .filter(|&w| wm.configures.should_hold_snapshot(w, now_ms))
            .collect();
        let around = Surroundings {
            outputs: &outputs,
            focused_output: wm.focused_output,
            frozen: &frozen,
            layer_effects: &wm.layer_effects,
        };
        self.look.reconcile(desktop, &around, scene, now_ms);
    }

    /// Start a provenance pulse on `window`, as the backend does after an agent acted on it.
    pub fn trigger_provenance_pulse(&mut self, window: WindowId, kind: ProvenanceKind, now: u64) {
        self.presence.trigger(window, kind, now);
    }
}

impl Deref for Fx {
    type Target = SceneReconciler;

    fn deref(&self) -> &SceneReconciler {
        &self.look
    }
}

impl DerefMut for Fx {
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
