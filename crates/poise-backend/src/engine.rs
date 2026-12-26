//! What the engine offers the shell (`poise_shell::Engine`, contract 1).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::BorrowedFd;
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use poise_scene::{SceneGraph, SurfaceId};
use poise_shell::{
    Delivered, Effects, Engine, FdWatch, FdWatcher, InjectRefused, Injection, LayerSurfaceInfo,
    RgbaImage, Shell, WatchToken, World,
};
use poise_types::{LayerAnchor, LayerExclusiveZone, WindowId};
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

    fn refuse_while_locked(&self, what: &'static str) -> Result<(), String> {
        PoiseState::refuse_while_locked(self, what).map_err(|e| e.to_string())
    }

    fn capture_window(&self, window: WindowId) -> Result<(RgbaImage, bool), String> {
        let (frame, opaque) = self.capture_window_rgba(window)?;
        let image = RgbaImage {
            width: frame.width,
            height: frame.height,
            data: frame.data,
        };
        Ok((image, opaque))
    }

    fn window_buffer_sizes(&self) -> BTreeMap<WindowId, (u32, u32)> {
        let mut sizes = BTreeMap::new();
        for &win_id in self.plan.windows.keys() {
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
                        .and_then(|oid| self.world.output(oid))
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

    fn inject(
        &mut self,
        window: WindowId,
        injection: &Injection,
    ) -> Result<Delivered, InjectRefused> {
        self.inject_input(window, injection)
    }

    fn settle(&mut self, shell: &mut dyn Shell, fx: &mut Effects) {
        // Inside the keyboard's filter keyboard focus cannot change: the key's effects wait
        // for the filter to return.
        if !self.keys.in_filter {
            self.finish_shell_call(shell, fx);
        }
    }

    fn input_devices(&mut self) -> Vec<poise_shell::InputDeviceInfo> {
        self.input_device_infos()
    }

    fn fd_watch(&self) -> Option<FdWatch> {
        Some(self.fd_watch.clone())
    }

    fn ipc_relayed(&self) -> bool {
        self.ipc_relayed
    }
}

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

/// The engine's loop, for the shell's sockets: a level-triggered source per fd that only wakes
/// the loop. Each loop pass calls `Shell::poll`.
pub(crate) struct LoopWatch {
    handle: LoopHandle<'static, PoiseState>,
    tokens: RefCell<BTreeMap<WatchToken, RegistrationToken>>,
    next: Cell<u64>,
}

impl LoopWatch {
    pub(crate) fn shared(handle: LoopHandle<'static, PoiseState>) -> FdWatch {
        Rc::new(Self {
            handle,
            tokens: RefCell::new(BTreeMap::new()),
            next: Cell::new(0),
        })
    }
}

impl FdWatcher for LoopWatch {
    fn watch(&self, fd: BorrowedFd<'_>, writable: bool) -> Option<WatchToken> {
        let fd = fd.try_clone_to_owned().ok()?;
        let interest = if writable {
            Interest::BOTH
        } else {
            Interest::READ
        };
        let source = Generic::new(fd, interest, Mode::Level);
        let registration = self
            .handle
            .insert_source(source, |_, _, _| Ok(PostAction::Continue))
            .ok()?;
        let token = WatchToken(self.next.get());
        self.next.set(token.0 + 1);
        self.tokens.borrow_mut().insert(token, registration);
        Some(token)
    }

    fn unwatch(&self, token: WatchToken) {
        if let Some(registration) = self.tokens.borrow_mut().remove(&token) {
            self.handle.remove(registration);
        }
    }
}
