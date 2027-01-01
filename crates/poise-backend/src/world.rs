//! The engine's side of contract 1: [`World`] changes in the protocol handlers, and each change
//! goes to the shell inline as a [`poise_shell::Event`] (see `docs/internals/ENGINE_AND_SHELL.md`, The loop).
//!
//! The shell is `poise_shell_i3::ShellI3`: it passes everything to
//! the WM, which the backend still holds. The AI bridge only forgets a closed window's captures.

use poise_math::Rect;
use poise_shell::{
    Decoration, DecorationWish, DeviceKind, Effects, Event, InputDevice, OutputInfo, Shell,
    WindowCommit, WindowInfo, WindowStates, X11Properties,
};
use poise_types::input::{Device, DeviceType};
use poise_types::{OutputId, SurfaceId, WindowId};
use poise_wayland::{TitleBar, ToplevelWish};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::input_method::InputMethodSeat as _;

use tracing::debug;

use crate::state::PoiseState;

/// Of its window geometry, when it sets one.
fn said_size(says: &ToplevelWish) -> Option<(i32, i32)> {
    says.geometry.map(|g| (g.w, g.h))
}

impl PoiseState {
    /// Give one event to the shell, after `World` shows it.
    pub(crate) fn deliver(&mut self, event: &Event) {
        self.call_shell(|shell, me, fx| {
            me.deliver_in_call(shell, event, fx);
        });
    }

    /// [`Self::deliver`] inside a call to the shell.
    pub(crate) fn deliver_in_call(
        &mut self,
        shell: &mut dyn Shell,
        event: &Event,
        fx: &mut Effects,
    ) {
        if matches!(event, Event::WindowOpened { .. }) && self.world.outputs().next().is_none() {
            // A window has somewhere to go also while there is no output: a stand-in output
            // keeps its place until one comes.
            let output = self.world.add_output(OutputInfo {
                name: "headless-0".to_string(),
                make: "Poise".to_string(),
                model: "Virtual".to_string(),
                serial: String::new(),
                rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
                usable: Rect::new(0.0, 0.0, 1280.0, 720.0),
                scale: 1.0,
                refresh_mhz: 60_000,
            });
            let _ = shell.event(self, &Event::OutputAdded { output }, fx);
        }
        let _ = shell.event(self, event, fx);
    }

    /// The look reads the focused output from `World`; it is the WM's after the last settle.
    pub(crate) fn sync_world_seat(&mut self) {
        self.world.set_now_ms(self.now_ms());
        self.world.set_pointer(self.pointer_pos);
        self.world.set_focused_output(self.focused_output());
        self.world
            .set_layer_focus(self.focused_layer_surface.is_some());
        let keys_to = self.input_protocols.keyboard_focus.as_ref();
        let layer_keys = keys_to.is_some_and(|s| self.layer_of(s).is_some());
        self.world.set_layer_keys(layer_keys);
        let grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || self.active_pointer_constraint().is_some();
        self.world.set_pointer_grabbed(grabbed);
        self.world
            .set_modifiers(poise_shell::KeyId::SEAT, self.current_modifiers);
        for (source, held) in self.keys.virtual_modifiers() {
            self.world.set_modifiers(source, held);
        }
    }

    pub(crate) fn sync_world_lock(&mut self) {
        let locked = self.is_session_locked();
        self.world.set_locked(locked);
        // An input method would read the password.
        self.seat.input_method().bypass(locked);
    }

    /// The size of what a client has drawn, which is that of its window when it sets no geometry.
    fn drawn_size(&self, sid: SurfaceId) -> Option<(i32, i32)> {
        let surface = self.scene.surfaces.get(sid)?;
        let drawn = surface.content_bounds(surface.live_buffer?);
        Some((drawn.w.round() as i32, drawn.h.round() as i32))
    }

    /// What `World` will know of a toplevel when it maps. The decoration wish is read, not taken,
    /// when `take` is false.
    fn toplevel_info(&mut self, surface: &WlSurface, sid: SurfaceId, take: bool) -> WindowInfo {
        let says = self.clients.toplevel_wish(sid).unwrap_or_default();
        let said_size = said_size(&says);
        let title = says.title.unwrap_or_else(|| "Untitled".to_string());
        let app_id = says.app_id.unwrap_or_else(|| "unknown".to_string());
        let pid = self.client_pid(surface);
        let parent = says.parent;
        let has_parent = parent.is_some();
        let parent = parent.and_then(|p| self.surface_to_window.get(&p).copied());
        let x11 = self.is_xwayland_surface(surface).then(|| X11Properties {
            class: app_id.clone(),
        });
        let drawn = self.drawn_size(sid);
        let decoration = if take {
            self.toplevel_policy.take_decoration_wish(sid)
        } else {
            self.toplevel_policy.decoration_wish(sid)
        };
        let started_at = self.started_at(surface, pid, take);
        WindowInfo {
            title,
            app_id,
            x11,
            pid,
            parent,
            has_parent,
            modal: false,
            min_size: says.min_size,
            max_size: says.max_size,
            decoration,
            urgent: false,
            size: said_size.or(drawn).unwrap_or_default(),
            has_content: drawn.is_some(),
            started_at,
            carried: self.app_drag_holds(surface),
        }
    }

    /// The initial configure of a toplevel that has not mapped: the content size and the states
    /// it will have when it maps, as the shell works them out on a copy of `World`
    /// (`Shell::preview_open`).
    pub(crate) fn configure_unmapped_toplevel(&mut self, surface: &WlSurface, sid: SurfaceId) {
        let info = self.toplevel_info(surface, sid, false);
        let asked = self.toplevel_policy.asked_early(sid);
        self.sync_world_seat();
        let mut world = self.world.clone();
        let window = world.open_window(info);
        let now = self.now_ms();
        let preview = self.with_shell(|shell, _| shell.preview_open(&world, window, asked, now));
        // The scale of where it opens, ahead of the size, also for its subsurfaces: its first
        // buffer is right for both.
        let opens_on = preview.as_ref().and_then(|p| p.output);
        self.toplevel_policy.set_opens_on(sid, opens_on);
        self.update_all_surface_scales();
        let (size, states) =
            preview.map_or(((0, 0), WindowStates::default()), |p| (p.size, p.states));
        Self::configure_toplevel(&mut self.clients, sid, size, &states);
    }

    /// A toplevel maps (its first commit with a buffer), or after a live switch makes its initial
    /// commit as a window the last Poise had (`returned`): it becomes a window of `World`, with
    /// a new id or the id it had.
    pub(crate) fn open_toplevel(
        &mut self,
        surface: &WlSurface,
        sid: SurfaceId,
        returned: Option<WindowId>,
    ) {
        let info = self.toplevel_info(surface, sid, true);
        let (title, app_id) = (info.title.clone(), info.app_id.clone());
        let carried = info.carried;
        // The window and the configures its arrival sends the others form one transaction: it
        // shows when the layout it maps into applies.
        self.transactions.begin();

        let window_id = match returned {
            Some(window) => {
                self.world.return_window(window, info);
                window
            }
            None => self.world.open_window(info),
        };
        let asked = self.toplevel_policy.take_asked_early(sid);
        let asked = if returned.is_none() {
            asked
        } else {
            poise_shell::AskedEarly::default()
        };

        let identifier = self.world.window_identifier(window_id);
        self.clients
            .list_window(window_id, identifier, &title, &app_id);

        self.surface_to_window.insert(sid, window_id);
        self.window_toplevels.insert(window_id, sid);
        self.toplevel_policy.set_opens_on(sid, None);
        if returned.is_some() {
            self.toplevel_policy.forget_surface(sid);
            self.suspension.returned(window_id, &mut self.clients, sid);
        }
        self.transactions.join(window_id);
        self.call_shell(|shell, me, fx| {
            if returned.is_some() {
                // The window the last Poise had goes back where its session put it.
                let event = Event::WindowReturned { window: window_id };
                let _ = shell.event(me, &event, fx);
                return;
            }
            me.deliver_in_call(shell, &Event::WindowOpened { window: window_id }, fx);
            if let Some(held) = carried {
                let event = me.carry_for_app(window_id, held);
                let _ = shell.event(me, &event, fx);
            }
            for request in asked.requests() {
                let _ = shell.event(
                    me,
                    &Event::Request {
                        window: window_id,
                        request,
                    },
                    fx,
                );
            }
        });
        if returned.is_some() && self.focused_window() == returned && !self.is_session_locked() {
            self.refresh_keyboard_focus();
        }

        if !self.clients.toplevel_started(sid) {
            self.configure_from_plan(window_id);
        }
        self.transactions.finish(self.now_ms());
        self.scene_sync_pending = true;
    }

    /// A later commit of a window: what changed in `World` goes to the shell, and the foreign
    /// toplevel handles hear of a new title or app id. True when anything changed that the
    /// look or the clients see, for step 7a's `world_changed`.
    pub(crate) fn toplevel_committed(&mut self, window_id: WindowId, sid: SurfaceId) -> bool {
        let says = self.clients.toplevel_wish(sid).unwrap_or_default();
        let said_size = said_size(&says);
        let mut world_changed =
            self.clients
                .name_window(window_id, says.title.as_deref(), says.app_id.as_deref());
        let drawn = self.drawn_size(sid);
        let before = self.committed_size(window_id);
        let mut changes = self.world.commit_window(
            window_id,
            WindowCommit {
                title: says.title,
                app_id: says.app_id,
                min_size: says.min_size,
                max_size: says.max_size,
                size: said_size.or(drawn).unwrap_or_default(),
                has_content: drawn.is_some(),
            },
        );
        if let Some(asked) = self.clients.answers(sid) {
            let (size, now) = (self.committed_size(window_id), self.now_ms());
            changes.resized_itself = (self.own_sizes).drew(window_id, asked, before, size, now);
        }
        if changes.any() {
            world_changed = true;
            self.deliver(&Event::WindowChanged {
                window: window_id,
                changes,
            });
        }
        if !self.clients.toplevel_started(sid)
            && self.window_plan(window_id).map(|p| p.frame).is_some()
        {
            self.configure_from_plan(window_id);
            world_changed = true;
        }
        world_changed
    }

    /// `xdg_toplevel.set_title` after the window opened. It does not wait for a commit: an app whose
    /// picture stays the same makes none.
    pub(crate) fn toplevel_renamed(&mut self, window: WindowId, surface: SurfaceId) {
        let says = self.clients.toplevel_wish(surface).unwrap_or_default();
        self.clients
            .name_window(window, says.title.as_deref(), says.app_id.as_deref());
        let changes = self.world.update_window(window, |w| {
            if let Some(title) = says.title {
                w.title = title;
            }
        });
        if changes.any() {
            self.deliver(&Event::WindowChanged { window, changes });
            self.scene_sync_pending = true;
        }
    }

    /// `xdg_toplevel.set_parent` after the window opened.
    pub(crate) fn toplevel_parent_changed(&mut self, window: WindowId, surface: SurfaceId) {
        let parent = self
            .clients
            .toplevel_wish(surface)
            .and_then(|says| says.parent);
        let has_parent = parent.is_some();
        let parent = parent.and_then(|p| self.surface_to_window.get(&p).copied());
        let mut changes = self.world.update_window(window, |w| {
            w.parent = parent;
            w.has_parent = has_parent;
        });
        // As before `World`: the client said it again, so the WM hears it again.
        changes.parent = true;
        self.deliver(&Event::WindowChanged { window, changes });
    }

    /// `xdg_dialog_v1.set_modal` and `unset_modal` after the window opened.
    pub(crate) fn toplevel_modal_changed(&mut self, window: WindowId, modal: bool) {
        debug!(%window, modal, "xdg_dialog modal changed");
        let changes = self.world.update_window(window, |w| w.modal = modal);
        if changes.any() {
            self.deliver(&Event::WindowChanged { window, changes });
        }
    }

    /// A window unmaps or its toplevel is destroyed: it leaves the layout, `World` and the
    /// foreign toplevel lists. The surface stays, and so does its toplevel, which is returned.
    pub(crate) fn unmap_toplevel(&mut self, window: WindowId) -> Option<SurfaceId> {
        self.keep_last_picture(window);
        let surface = self.window_toplevels.remove(&window);
        if let Some(surface) = surface {
            self.surface_to_window.remove(&surface);
            if let Some(object) = self.clients.surfaces.object(surface) {
                self.toplevel_drag.detach(&object.id());
            }
            crate::suspend::set_suspended(&mut self.clients, surface, false);
        }
        self.transactions.forget(window);
        self.clients.unlist_window(window);
        self.clients.hide_from_bars(window);
        self.close_toplevel(window);
        surface
    }

    /// The window is gone from `World`; the shell gets its last state.
    pub(crate) fn close_toplevel(&mut self, window: WindowId) {
        self.drop_carried_window(window);
        let last = self.world.close_window(window).unwrap_or_default();
        self.forget_closed_window(window);
        self.deliver(&Event::WindowClosed {
            window,
            last: Box::new(last),
        });
    }

    /// The window `surface` asked for a decoration: note it, and answer. The configure goes out
    /// here: the shell hears of it after.
    pub(crate) fn decoration_asked(&mut self, surface: SurfaceId, wish: DecorationWish) {
        let title_bar = Some(match wish.answer() {
            Decoration::Client => TitleBar::App,
            Decoration::Server => TitleBar::Host,
        });
        (self.clients).plan_toplevel(surface, |state| state.title_bar = title_bar);
        if self.clients.toplevel_started(surface) {
            self.clients.tell_toplevel(surface);
        }
        let Some(&window) = self.surface_to_window.get(&surface) else {
            self.toplevel_policy.wish_decoration(surface, wish);
            return;
        };
        let changes = self.world.update_window(window, |w| w.decoration = wish);
        if changes.any() {
            self.deliver(&Event::WindowChanged { window, changes });
        }
    }

    /// A new output of the backend: `World` names it, then the shell hears of it.
    /// The shell hears of it with [`Event::OutputAdded`] once the engine has it set up.
    pub(crate) fn world_output_added(&mut self, info: OutputInfo) -> OutputId {
        self.world.add_output(info)
    }

    /// The shell hears of it with [`Event::OutputChanged`]: the WM lays the output out again
    /// also when nothing changed, as it always did.
    pub(crate) fn world_output_changed(
        &mut self,
        output: OutputId,
        rect: Rect,
        scale: f32,
        refresh_mhz: i32,
    ) {
        self.world.update_output(output, |o| {
            o.rect = rect;
            // The layer surfaces are arranged again for it.
            o.usable = rect;
            o.scale = scale;
            o.refresh_mhz = refresh_mhz;
        });
    }

    /// The event that tells the shell an output is gone, once the engine let go of it.
    pub(crate) fn world_output_removed(&mut self, output: OutputId) -> Option<Event> {
        let last = self.world.remove_output(output)?;
        Some(Event::OutputRemoved {
            output,
            last: Box::new(last),
            disabled: self.disabling_output && !self.unplugging_output,
        })
    }

    /// A device appeared. The nested and headless backends have their seat's virtual keyboard and
    /// pointer instead ([`Self::add_virtual_devices`]).
    pub(crate) fn world_device_added(&mut self, device: &Device) {
        let mut kinds: Vec<DeviceKind> = Vec::new();
        for ty in &device.types {
            kinds.push(match ty {
                DeviceType::Keyboard => DeviceKind::Keyboard,
                DeviceType::Pointer | DeviceType::Touchpad => DeviceKind::Pointer,
                DeviceType::Touch => DeviceKind::Touch,
                DeviceType::TabletTool => DeviceKind::Tablet,
                DeviceType::Switch => DeviceKind::Switch,
                DeviceType::TabletPad => continue,
            });
        }
        if kinds.is_empty() {
            kinds.push(DeviceKind::Other);
        }
        self.world.add_device(InputDevice {
            name: device.name.clone(),
            kinds,
            virtual_device: false,
        });
    }

    pub(crate) fn world_device_removed(&mut self, device: &Device) {
        self.world.remove_device(&device.name);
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
