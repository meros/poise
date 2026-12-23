//! What the shell's AI tools get from the engine (`poise_shell_i3::ai::AiEngine`): capture,
//! injected input, the lock, layer surfaces and buffers, the scene, and (until step 8) the WM
//! that the engine still holds and what it does with the shell's actions.

use std::collections::BTreeMap;

use poise_render::RgbaFrame;
use poise_shell::{Delivered, InjectRefused, Injection};
use poise_shell_i3::ai::{AiEngine, LayerSurfaceInfo};
use poise_shell_i3::{ShellAction, ShellI3};
use poise_types::{LayerAnchor, LayerExclusiveZone, WindowId};
use poise_wm::{TransactionOutcome, WmEvent, WmState};

use crate::state::PoiseState;

fn anchor_names(anchor: LayerAnchor) -> Vec<String> {
    let mut names = Vec::new();
    if anchor.contains(LayerAnchor::TOP) {
        names.push("top".to_string());
    }
    if anchor.contains(LayerAnchor::BOTTOM) {
        names.push("bottom".to_string());
    }
    if anchor.contains(LayerAnchor::LEFT) {
        names.push("left".to_string());
    }
    if anchor.contains(LayerAnchor::RIGHT) {
        names.push("right".to_string());
    }
    names
}

fn exclusive_zone_i32(zone: LayerExclusiveZone) -> i32 {
    match zone {
        LayerExclusiveZone::Exclusive(px) => px.round() as i32,
        LayerExclusiveZone::Neutral => 0,
        LayerExclusiveZone::DontCare => -1,
    }
}

impl AiEngine for PoiseState {
    fn wm(&self) -> &WmState {
        &self.wm
    }

    fn wm_mut(&mut self) -> &mut WmState {
        &mut self.wm
    }

    fn shell(&self) -> &ShellI3 {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut ShellI3 {
        &mut self.shell
    }

    fn shell_and_wm(&mut self) -> (&mut ShellI3, &mut WmState) {
        (&mut self.shell, &mut self.wm)
    }

    fn now_ms(&self) -> u64 {
        PoiseState::now_ms(self)
    }

    fn sync_scene(&mut self) {
        PoiseState::sync_scene(self, 0.0);
    }

    fn process_wm_events(&mut self, events: Vec<WmEvent>) {
        PoiseState::process_wm_events(self, events);
    }

    fn is_session_locked(&self) -> bool {
        PoiseState::is_session_locked(self)
    }

    fn refuse_while_locked(&self, what: &'static str) -> Result<(), String> {
        PoiseState::refuse_while_locked(self, what).map_err(|e| e.to_string())
    }

    fn capture_window_rgba(&self, window: WindowId) -> Result<(RgbaFrame, bool), String> {
        PoiseState::capture_window_rgba(self, window)
    }

    fn window_buffer_sizes(&self) -> BTreeMap<WindowId, (u32, u32)> {
        let mut sizes = BTreeMap::new();
        for &win_id in self.wm.window_to_node.keys() {
            if let Some(sid) = self.window_surface_id(win_id)
                && let Some(src) = self.scene.surfaces.get(sid)
                && let Some(buf) = src.effective_buffer(false)
            {
                sizes.insert(win_id, (buf.width, buf.height));
            }
        }
        sizes
    }

    fn layer_surfaces(&self) -> Vec<LayerSurfaceInfo> {
        self.layer_surfaces
            .values()
            .map(|l| {
                let cfg = l.layer_surface.current_config();
                LayerSurfaceInfo {
                    id: l.id,
                    namespace: l.namespace.clone(),
                    layer: format!("{:?}", l.layer).to_ascii_lowercase(),
                    output: l
                        .output_id
                        .and_then(|oid| self.wm.outputs.get(&oid))
                        .map(|o| o.name.clone()),
                    rect: l.rect,
                    anchor: anchor_names(cfg.anchor),
                    exclusive_zone: exclusive_zone_i32(cfg.exclusive_zone),
                    interactivity: format!("{:?}", l.keyboard_interactivity).to_ascii_lowercase(),
                    mapped: l.mapped,
                }
            })
            .collect()
    }

    fn inject_input(
        &mut self,
        window: WindowId,
        injection: &Injection,
    ) -> Result<Delivered, InjectRefused> {
        PoiseState::inject_input(self, window, injection)
    }

    fn run_shell_actions(&mut self, actions: Vec<ShellAction>) {
        PoiseState::run_shell_actions(self, actions);
    }

    fn commit_layout_preview(&mut self) -> Option<TransactionOutcome> {
        PoiseState::commit_layout_preview(self)
    }
}
