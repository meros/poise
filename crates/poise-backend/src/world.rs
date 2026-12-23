//! The engine's side of contract 1: [`World`] changes in the protocol handlers, and each change
//! goes to the shell inline as a [`poise_shell::Event`] (see `docs/ENGINE_AND_SHELL.md`, The loop).
//!
//! The shell is `poise_shell_i3::ShellI3`: it runs the semantic rules and passes everything to
//! the WM, which the backend still holds. The AI bridge only forgets a closed window's captures.

use poise_math::Rect;
use poise_scene::SurfaceId;
use poise_shell::{
    Decoration, DeviceKind, Event, InputDevice, OutputInfo, Request, WindowCommit, WindowInfo,
    X11Properties,
};
use poise_types::{OutputId, WindowId};
use poise_wm::WmEvent;
use smithay::backend::input::{Device, DeviceCapability};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};

use crate::state::PoiseState;

/// How a toplevel is shown, for the states of its configure.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ShownAs {
    pub focused: bool,
    pub fullscreen: bool,
    pub floating: bool,
}

/// What a toplevel's client has said about it so far.
struct ClientSays {
    title: Option<String>,
    app_id: Option<String>,
    initial_configure_sent: bool,
    min_size: (i32, i32),
    max_size: (i32, i32),
    size: (i32, i32),
}

fn client_says(surface: &WlSurface) -> ClientSays {
    with_states(surface, |states| {
        let (title, app_id, initial_configure_sent) = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().ok())
            .map_or((None, None, true), |g| {
                (g.title.clone(), g.app_id.clone(), g.initial_configure_sent)
            });
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        ClientSays {
            title,
            app_id,
            initial_configure_sent,
            min_size: (current.min_size.w, current.min_size.h),
            max_size: (current.max_size.w, current.max_size.h),
            size: current.geometry.map_or((0, 0), |g| (g.size.w, g.size.h)),
        }
    })
}

impl PoiseState {
    /// Give one event to the shell, after `World` shows it.
    pub(crate) fn deliver(&mut self, event: &Event) -> Vec<WmEvent> {
        self.sync_world_seat();
        if let Event::WindowClosed { window, .. } = event {
            self.shell.ai.on_window_closed(*window);
        }
        let events = self.shell.deliver(&self.world, event);
        self.adopt_stand_in_outputs(&events);
        events
    }

    /// The WM makes an output of its own when a window opens while there is none. The engine
    /// keeps it in `World` too, and never gives its id out again.
    fn adopt_stand_in_outputs(&mut self, events: &[WmEvent]) {
        for event in events {
            if let WmEvent::OutputAdded(id) = event
                && self.world.output(*id).is_none()
                && let Some(o) = self.shell.wm.outputs.get(id)
            {
                self.world.adopt_output(
                    *id,
                    OutputInfo {
                        name: o.name.clone(),
                        make: o.make.clone(),
                        model: o.model.clone(),
                        serial: o.serial.clone(),
                        rect: o.rect,
                        scale: o.scale,
                        refresh_mhz: o.refresh_mhz,
                    },
                );
            }
        }
    }

    /// The look reads the focused output from `World`; it is the WM's after the last settle.
    pub(crate) fn sync_world_seat(&mut self) {
        self.world.set_now_ms(self.now_ms());
        self.world.set_pointer(self.pointer_pos);
        self.world.set_focused_output(self.shell.wm.focused_output);
    }

    pub(crate) fn sync_world_lock(&mut self) {
        self.world.set_locked(self.session_lock.is_locked());
    }

    /// What `World` will know of a toplevel when it maps. The decoration wish is read, not taken,
    /// when `take` is false.
    fn toplevel_info(
        &mut self,
        surface: &WlSurface,
        toplevel: &ToplevelSurface,
        sid: SurfaceId,
        take: bool,
    ) -> WindowInfo {
        let says = client_says(surface);
        let title = says.title.unwrap_or_else(|| "Untitled".to_string());
        let app_id = says.app_id.unwrap_or_else(|| "unknown".to_string());
        let pid = self.client_pid(surface);
        let parent = toplevel
            .parent()
            .and_then(|p| self.surface_to_window.get(&p.id()).copied());
        let x11 = self.is_xwayland_surface(surface).then(|| X11Properties {
            class: app_id.clone(),
        });
        let has_content = self
            .scene
            .surfaces
            .get(sid)
            .and_then(|s| s.live_buffer)
            .is_some();
        let wished_decoration = if take {
            self.toplevel_policy.take_decoration_wish(&surface.id())
        } else {
            self.toplevel_policy.decoration_wish(&surface.id())
        };
        WindowInfo {
            title,
            app_id,
            x11,
            pid,
            parent,
            has_parent: toplevel.parent().is_some(),
            modal: false,
            min_size: says.min_size,
            max_size: says.max_size,
            wished_decoration,
            urgent: false,
            size: says.size,
            has_content,
        }
    }

    /// The initial configure of a toplevel that has not mapped: the rect, the states and the
    /// content size it will have when it maps, worked out on a copy of the WM and `World`. Until
    /// it maps, the windows already there keep their place, their size and the focus (as in
    /// sway, only a mapped toplevel is in the layout).
    pub(crate) fn configure_unmapped_toplevel(
        &mut self,
        surface: &WlSurface,
        toplevel: &ToplevelSurface,
        sid: SurfaceId,
    ) {
        let info = self.toplevel_info(surface, toplevel, sid, false);
        let early_fullscreen = self.toplevel_policy.early_fullscreen(&surface.id());
        self.sync_world_seat();
        let mut world = self.world.clone();
        let mut wm = self.shell.wm.clone();
        let window = world.open_window(info);
        self.shell
            .preview_open(&mut wm, &world, window, early_fullscreen);
        let Some(rect) = wm.window_rect(window) else {
            Self::configure_toplevel(toplevel, (0, 0), ShownAs::default());
            return;
        };
        let shown = ShownAs {
            focused: wm.focused_window() == Some(window),
            fullscreen: wm.is_window_fullscreen(window),
            floating: wm
                .window_to_node
                .get(&window)
                .is_some_and(|&nid| wm.is_floating(nid)),
        };
        // The content size comes from the look's frame of the window in that layout: measure it
        // on the copy, with a cache of its own, and put the real ones back.
        let real_wm = std::mem::replace(&mut self.shell.wm, wm);
        let real_cache = std::mem::take(&mut self.shell.desktop_cache);
        let size = self.configure_size(window, rect);
        self.shell.wm = real_wm;
        self.shell.desktop_cache = real_cache;
        Self::configure_toplevel(toplevel, size, shown);
    }

    /// A toplevel maps (its first commit with a buffer), or after a live switch makes its initial
    /// commit as a window the last Poise had (`returned`): it becomes a window of `World`, with
    /// a new id or the id it had.
    pub(crate) fn open_toplevel(
        &mut self,
        surface: &WlSurface,
        toplevel: ToplevelSurface,
        sid: SurfaceId,
        returned: Option<WindowId>,
    ) {
        let info = self.toplevel_info(surface, &toplevel, sid, true);
        let (title, app_id, pid) = (info.title.clone(), info.app_id.clone(), info.pid);
        // The window and the configures its arrival sends the others form one transaction: it
        // shows when the layout it maps into applies (step 7c).
        self.transactions.begin();

        let (window_id, mut events) = match returned {
            Some(window) => {
                self.world.return_window(window, info);
                let events =
                    self.shell
                        .wm
                        .return_window(window, title.clone(), app_id.clone(), pid);
                (window, events)
            }
            None => {
                let window = self.world.open_window(info);
                let mut events = self.deliver(&Event::WindowOpened { window });
                if let Some(output) = self.toplevel_policy.take_early_fullscreen(&surface.id()) {
                    let request = Request::Fullscreen {
                        output,
                        before_open: true,
                    };
                    events.extend(self.deliver(&Event::Request { window, request }));
                }
                (window, events)
            }
        };

        let foreign = self
            .foreign_toplevel_list
            .new_toplevel::<Self>(&title, &app_id);
        self.window_foreign_handles.insert(window_id, foreign);

        self.shell.look.bind_surface(window_id, sid);
        self.surface_to_window.insert(surface.id(), window_id);
        self.window_toplevels.insert(window_id, toplevel);
        if returned.is_some() {
            self.toplevel_policy.forget_surface(&surface.id());
        }
        self.transactions.join(window_id);
        self.process_wm_events(std::mem::take(&mut events));
        if returned.is_some()
            && self.shell.wm.focused_window() == returned
            && !self.is_session_locked()
        {
            self.refresh_keyboard_focus();
        }

        if self
            .window_toplevels
            .get(&window_id)
            .is_some_and(|t| !t.is_initial_configure_sent())
            && let Some(rect) = self.shell.wm.window_rect(window_id)
        {
            self.send_toplevel_configure(window_id, rect);
        }
        self.transactions.finish(self.now_ms());
        self.scene_sync_pending = true;
    }

    /// A later commit of a window: what changed in `World` goes to the shell, and the foreign
    /// toplevel handles hear of a new title or app id. True when anything changed that the
    /// look or the clients see, for step 7a's `world_changed`.
    pub(crate) fn toplevel_committed(
        &mut self,
        window_id: WindowId,
        surface: &WlSurface,
        sid: SurfaceId,
    ) -> bool {
        let says = client_says(surface);
        let mut world_changed = false;
        if let Some(handle) = self.window_foreign_handles.get(&window_id) {
            let mut changed = false;
            if let Some(ref t) = says.title
                && handle.title() != *t
            {
                handle.send_title(t);
                changed = true;
            }
            if let Some(ref a) = says.app_id
                && handle.app_id() != *a
            {
                handle.send_app_id(a);
                changed = true;
            }
            if changed {
                handle.send_done();
                world_changed = true;
            }
        }
        let has_content = self
            .scene
            .surfaces
            .get(sid)
            .and_then(|s| s.live_buffer)
            .is_some();
        let changes = self.world.commit_window(
            window_id,
            WindowCommit {
                title: says.title,
                app_id: says.app_id,
                min_size: says.min_size,
                max_size: says.max_size,
                size: says.size,
                has_content,
            },
        );
        if changes.any() {
            world_changed = true;
            let events = self.deliver(&Event::WindowChanged {
                window: window_id,
                changes,
            });
            if !events.is_empty() {
                self.process_wm_events(events);
            }
        }
        if !says.initial_configure_sent
            && let Some(rect) = self.shell.wm.window_rect(window_id)
        {
            self.send_toplevel_configure(window_id, rect);
            world_changed = true;
        }
        world_changed
    }

    /// `xdg_toplevel.set_parent` after the window opened.
    pub(crate) fn toplevel_parent_changed(&mut self, window: WindowId, toplevel: &ToplevelSurface) {
        let parent = toplevel
            .parent()
            .and_then(|p| self.surface_to_window.get(&p.id()).copied());
        let has_parent = toplevel.parent().is_some();
        let mut changes = self.world.update_window(window, |w| {
            w.parent = parent;
            w.has_parent = has_parent;
        });
        // As before `World`: the client said it again, so the WM hears it again.
        changes.parent = true;
        let events = self.deliver(&Event::WindowChanged { window, changes });
        if !events.is_empty() {
            self.process_wm_events(events);
        }
    }

    /// A window unmaps or its toplevel is destroyed: it leaves the layout, `World` and the
    /// foreign toplevel lists. The surface stays, and so does its toplevel, which is returned.
    pub(crate) fn unmap_toplevel(
        &mut self,
        window: WindowId,
        surface: &WlSurface,
    ) -> Option<ToplevelSurface> {
        self.surface_to_window.remove(&surface.id());
        self.transactions.forget(window);
        if self.floating_drag.is_some_and(|drag| drag.window == window) {
            self.floating_drag = None;
        }
        let toplevel = self.window_toplevels.remove(&window);
        if let Some(handle) = self.window_foreign_handles.remove(&window) {
            handle.send_closed();
        }
        self.remove_wlr_foreign_toplevel(window);
        self.close_toplevel(window);
        toplevel
    }

    /// The window is gone from `World`; the shell gets its last state.
    pub(crate) fn close_toplevel(&mut self, window: WindowId) {
        let last = self.world.close_window(window).unwrap_or_default();
        let events = self.deliver(&Event::WindowClosed {
            window,
            last: Box::new(last),
        });
        self.process_wm_events(events);
    }

    pub(crate) fn wished_decoration(
        &mut self,
        toplevel: &ToplevelSurface,
        wish: Option<Decoration>,
    ) {
        let key = toplevel.wl_surface().id();
        let Some(&window) = self.surface_to_window.get(&key) else {
            self.toplevel_policy.wish_decoration(key, wish);
            return;
        };
        let changes = self
            .world
            .update_window(window, |w| w.wished_decoration = wish);
        if changes.any() {
            let events = self.deliver(&Event::WindowChanged { window, changes });
            if !events.is_empty() {
                self.process_wm_events(events);
            }
        }
    }

    /// A new output of the backend: `World` names it, then the shell hears of it.
    pub(crate) fn world_output_added(&mut self, info: OutputInfo) -> (OutputId, Vec<WmEvent>) {
        let output = self.world.add_output(info);
        (output, self.deliver(&Event::OutputAdded { output }))
    }

    pub(crate) fn world_output_changed(
        &mut self,
        output: OutputId,
        rect: Rect,
        scale: f32,
    ) -> Vec<WmEvent> {
        self.world.update_output(output, |o| {
            o.rect = rect;
            o.scale = scale;
        });
        // The WM lays the output out again also when nothing changed, as it always did.
        self.deliver(&Event::OutputChanged { output })
    }

    pub(crate) fn world_output_removed(&mut self, output: OutputId) -> Vec<WmEvent> {
        match self.world.remove_output(output) {
            Some(last) => self.deliver(&Event::OutputRemoved {
                output,
                last: Box::new(last),
            }),
            None => self.shell.wm.remove_output(output),
        }
    }

    /// A libinput device appeared (DRM). The nested and headless backends have their seat's
    /// virtual keyboard and pointer instead ([`Self::add_virtual_devices`]).
    pub fn world_device_added(&mut self, device: &impl Device) {
        let caps = [
            (DeviceCapability::Keyboard, DeviceKind::Keyboard),
            (DeviceCapability::Pointer, DeviceKind::Pointer),
            (DeviceCapability::Touch, DeviceKind::Touch),
            (DeviceCapability::TabletTool, DeviceKind::Tablet),
            (DeviceCapability::Switch, DeviceKind::Switch),
        ];
        let mut kinds: Vec<DeviceKind> = caps
            .into_iter()
            .filter(|(cap, _)| device.has_capability(*cap))
            .map(|(_, kind)| kind)
            .collect();
        if kinds.is_empty() {
            kinds.push(DeviceKind::Other);
        }
        self.world.add_device(InputDevice {
            name: device.name(),
            kinds,
            virtual_device: false,
        });
    }

    pub fn world_device_removed(&mut self, device: &impl Device) {
        self.world.remove_device(&device.name());
    }

    /// The seat of a backend without libinput: one keyboard and one pointer.
    pub(crate) fn add_virtual_devices(&mut self) {
        for (name, kind) in [
            ("poise virtual keyboard", DeviceKind::Keyboard),
            ("poise virtual pointer", DeviceKind::Pointer),
        ] {
            self.world.add_device(InputDevice {
                name: name.to_string(),
                kinds: vec![kind],
                virtual_device: true,
            });
        }
    }
}
