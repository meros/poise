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
use poise_wm::{OutputId, WindowId, WmEvent};
use smithay::backend::input::{Device, DeviceCapability};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};

use crate::state::PoiseState;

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
        let events = self.shell.event(&mut self.wm, &self.world, event);
        self.adopt_stand_in_outputs(&events);
        events
    }

    /// The WM makes an output of its own when a window opens while there is none. The engine
    /// keeps it in `World` too, and never gives its id out again.
    fn adopt_stand_in_outputs(&mut self, events: &[WmEvent]) {
        for event in events {
            if let WmEvent::OutputAdded(id) = event
                && self.world.output(*id).is_none()
                && let Some(o) = self.wm.outputs.get(id)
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
        self.world.set_focused_output(self.wm.focused_output);
    }

    pub(crate) fn sync_world_lock(&mut self) {
        self.world.set_locked(self.session_lock.is_locked());
    }

    /// A pending `xdg_toplevel` makes its initial commit: it becomes a window of `World`, with a
    /// new id or, after a live switch, the id it had in the last Poise.
    pub(crate) fn open_toplevel(
        &mut self,
        surface: &WlSurface,
        toplevel: ToplevelSurface,
        sid: SurfaceId,
    ) {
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
        let info = WindowInfo {
            title: title.clone(),
            app_id: app_id.clone(),
            x11,
            pid,
            parent,
            has_parent: toplevel.parent().is_some(),
            modal: false,
            min_size: says.min_size,
            max_size: says.max_size,
            wished_decoration: self.toplevel_policy.take_decoration_wish(&surface.id()),
            urgent: false,
            size: says.size,
            has_content,
        };

        let returned = self.take_returning_window(surface);
        let (window_id, mut events) = match returned {
            Some(window) => {
                self.world.return_window(window, info);
                let events = self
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
        self.process_wm_events(std::mem::take(&mut events));
        if returned.is_some() && self.wm.focused_window() == returned && !self.is_session_locked() {
            self.refresh_keyboard_focus();
        }

        if self
            .window_toplevels
            .get(&window_id)
            .is_some_and(|t| !t.is_initial_configure_sent())
            && let Some(rect) = self.wm.window_rect(window_id)
        {
            self.send_toplevel_configure(window_id, rect);
        }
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
            && let Some(rect) = self.wm.window_rect(window_id)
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
            None => self.wm.remove_output(output),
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
