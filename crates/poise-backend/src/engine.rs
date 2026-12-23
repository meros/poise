//! What the engine offers the shell (`poise_shell::Engine`, contract 1).

use std::collections::BTreeSet;

use poise_scene::{SceneGraph, SurfaceId};
use poise_shell::{Engine, World};
use poise_types::WindowId;
use smithay::reexports::wayland_server::Resource;

use crate::state::PoiseState;

impl Engine for PoiseState {
    fn world(&self) -> &World {
        &self.world
    }

    fn scene(&self) -> &SceneGraph {
        &self.scene
    }

    fn now_ms(&self) -> u64 {
        PoiseState::now_ms(self)
    }

    fn window_surface(&self, window: WindowId) -> Option<SurfaceId> {
        let toplevel = self.window_toplevels.get(&window)?;
        self.surface_to_id.get(&toplevel.wl_surface().id()).copied()
    }

    fn held(&self) -> &BTreeSet<WindowId> {
        self.transactions.held()
    }
}
