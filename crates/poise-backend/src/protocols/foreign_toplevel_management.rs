//! Server implementation of `zwlr_foreign_toplevel_management_v1` (version 3).
//!
//! Taskbars (waybar `wlr/taskbar`, sfwbar) and window switchers (rofi, fuzzel `--dmenu` window
//! scripts) bind this to list toplevels and to activate, close or fullscreen them. The module is
//! independent of Poise's window manager: toplevels are keyed by an opaque `u64`, and requests are
//! forwarded to the compositor through [`WlrForeignToplevelHandler`].

use std::collections::HashMap;

use poise_types::OutputId;
use poise_wayland::Clients;
use wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::{
    self as handle_proto, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::{
    self as manager_proto, ZwlrForeignToplevelManagerV1,
};
use wayland_server::backend::{ClientId, GlobalId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_seat::WlSeat;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

const MANAGER_VERSION: u32 = 3;

/// Snapshot of one toplevel as advertised to taskbars.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToplevelInfo {
    pub title: String,
    pub app_id: String,
    pub activated: bool,
    pub maximized: bool,
    pub minimized: bool,
    pub fullscreen: bool,
}

impl ToplevelInfo {
    fn state_bytes(&self) -> Vec<u8> {
        let mut states = Vec::new();
        if self.maximized {
            states.push(handle_proto::State::Maximized as u32);
        }
        if self.minimized {
            states.push(handle_proto::State::Minimized as u32);
        }
        if self.activated {
            states.push(handle_proto::State::Activated as u32);
        }
        if self.fullscreen {
            states.push(handle_proto::State::Fullscreen as u32);
        }
        states.iter().flat_map(|s| s.to_ne_bytes()).collect()
    }
}

struct Entry {
    info: ToplevelInfo,
    output: Option<OutputId>,
    handles: Vec<Told>,
}

struct Told {
    handle: ZwlrForeignToplevelHandleV1,
    /// What it was told that the window is on. The screen can be gone when it is told the end.
    on: Vec<WlOutput>,
}

impl Told {
    fn show_on<H>(&mut self, clients: &Clients<H>, output: Option<OutputId>) {
        for left in self.on.drain(..).filter(Resource::is_alive) {
            self.handle.output_leave(&left);
        }
        if let (Some(output), Some(client)) = (output, self.handle.client()) {
            self.on
                .extend(clients.screen_objects(output, &client).cloned());
        }
        for entered in &self.on {
            self.handle.output_enter(entered);
        }
    }
}

/// Compositor callbacks for toplevel requests made by taskbars.
pub trait WlrForeignToplevelHandler: Sized {
    fn wlr_foreign_toplevels_and_clients(
        &mut self,
    ) -> (&mut WlrForeignToplevelState, &Clients<Self>);
    fn wlr_foreign_toplevel_state(&mut self) -> &mut WlrForeignToplevelState;
    fn foreign_activate(&mut self, key: u64);
    fn foreign_close(&mut self, key: u64);
    fn foreign_set_fullscreen(&mut self, key: u64, fullscreen: bool);
    fn foreign_set_minimized(&mut self, _key: u64, _minimized: bool) {}
    fn foreign_set_maximized(&mut self, _key: u64, _maximized: bool) {}
}

/// Global data: lets the compositor hide the global from sandboxed clients.
pub struct WlrForeignToplevelGlobalData {
    filter: Box<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
}

/// User data of a `zwlr_foreign_toplevel_handle_v1`.
#[derive(Debug, Clone, Copy)]
pub struct WlrForeignToplevelHandleData {
    pub key: u64,
}

pub struct WlrForeignToplevelState {
    _global: GlobalId,
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    entries: HashMap<u64, Entry>,
    order: Vec<u64>,
}

impl WlrForeignToplevelState {
    pub fn new<D, F>(display: &DisplayHandle, filter: F) -> Self
    where
        D: GlobalDispatch<ZwlrForeignToplevelManagerV1, WlrForeignToplevelGlobalData>
            + Dispatch<ZwlrForeignToplevelManagerV1, ()>
            + Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData>
            + 'static,
        F: for<'c> Fn(&'c Client) -> bool + Send + Sync + 'static,
    {
        let global = display.create_global::<D, ZwlrForeignToplevelManagerV1, _>(
            MANAGER_VERSION,
            WlrForeignToplevelGlobalData {
                filter: Box::new(filter),
            },
        );
        Self {
            _global: global,
            managers: Vec::new(),
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    #[must_use]
    pub fn info(&self, key: u64) -> Option<&ToplevelInfo> {
        self.entries.get(&key).map(|e| &e.info)
    }

    /// Advertise a new toplevel to every bound manager.
    pub fn add<D>(
        &mut self,
        dh: &DisplayHandle,
        clients: &Clients<D>,
        key: u64,
        info: ToplevelInfo,
        output: Option<OutputId>,
    ) where
        D: Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData> + 'static,
    {
        if self.entries.contains_key(&key) {
            self.update(clients, key, info, output);
            return;
        }
        let mut entry = Entry {
            info,
            output,
            handles: Vec::new(),
        };
        self.managers.retain(Resource::is_alive);
        for manager in &self.managers {
            if let Some(told) = create_handle(dh, clients, manager, key, &entry) {
                entry.handles.push(told);
            }
        }
        self.entries.insert(key, entry);
        self.order.push(key);
    }

    /// Send the changed parts of `info` (and an output change) to every handle, then `done`.
    pub fn update<H>(
        &mut self,
        clients: &Clients<H>,
        key: u64,
        info: ToplevelInfo,
        output: Option<OutputId>,
    ) {
        let Some(entry) = self.entries.get_mut(&key) else {
            return;
        };
        let old = std::mem::replace(&mut entry.info, info);
        let output_changed = entry.output != output;
        if old == entry.info && !output_changed {
            return;
        }
        entry.output = output;
        entry.handles.retain(|t| t.handle.is_alive());
        for told in &mut entry.handles {
            let handle = &told.handle;
            if old.title != entry.info.title {
                handle.title(entry.info.title.clone());
            }
            if old.app_id != entry.info.app_id {
                handle.app_id(entry.info.app_id.clone());
            }
            if old.state_bytes() != entry.info.state_bytes() {
                handle.state(entry.info.state_bytes());
            }
            if output_changed {
                told.show_on(clients, output);
            }
            told.handle.done();
        }
    }

    /// Tell every handle the toplevel is gone.
    pub fn remove(&mut self, key: u64) {
        if let Some(entry) = self.entries.remove(&key) {
            for told in entry.handles.iter().filter(|t| t.handle.is_alive()) {
                told.handle.closed();
            }
        }
        self.order.retain(|k| *k != key);
    }

    fn bind_manager<D>(
        &mut self,
        dh: &DisplayHandle,
        clients: &Clients<D>,
        manager: ZwlrForeignToplevelManagerV1,
    ) where
        D: Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData> + 'static,
    {
        for key in &self.order {
            if let Some(entry) = self.entries.get_mut(key)
                && let Some(told) = create_handle(dh, clients, &manager, *key, entry)
            {
                entry.handles.push(told);
            }
        }
        self.managers.push(manager);
    }

    fn handle_destroyed(&mut self, key: u64, handle: &ZwlrForeignToplevelHandleV1) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.handles.retain(|t| t.handle != *handle);
        }
    }
}

fn create_handle<D>(
    dh: &DisplayHandle,
    clients: &Clients<D>,
    manager: &ZwlrForeignToplevelManagerV1,
    key: u64,
    entry: &Entry,
) -> Option<Told>
where
    D: Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData> + 'static,
{
    let client = manager.client()?;
    let handle = client
        .create_resource::<ZwlrForeignToplevelHandleV1, _, D>(
            dh,
            manager.version(),
            WlrForeignToplevelHandleData { key },
        )
        .ok()?;
    manager.toplevel(&handle);
    handle.title(entry.info.title.clone());
    handle.app_id(entry.info.app_id.clone());
    handle.state(entry.info.state_bytes());
    let mut told = Told {
        handle,
        on: Vec::new(),
    };
    told.show_on(clients, entry.output);
    told.handle.done();
    Some(told)
}

impl<D> GlobalDispatch<ZwlrForeignToplevelManagerV1, WlrForeignToplevelGlobalData, D>
    for WlrForeignToplevelState
where
    D: GlobalDispatch<ZwlrForeignToplevelManagerV1, WlrForeignToplevelGlobalData>
        + Dispatch<ZwlrForeignToplevelManagerV1, ()>
        + Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData>
        + WlrForeignToplevelHandler
        + 'static,
{
    fn bind(
        state: &mut D,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &WlrForeignToplevelGlobalData,
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager = data_init.init(resource, ());
        let (toplevels, clients) = state.wlr_foreign_toplevels_and_clients();
        toplevels.bind_manager(dh, clients, manager);
    }

    fn can_view(client: Client, global_data: &WlrForeignToplevelGlobalData) -> bool {
        (global_data.filter)(&client)
    }
}

impl<D> Dispatch<ZwlrForeignToplevelManagerV1, (), D> for WlrForeignToplevelState
where
    D: Dispatch<ZwlrForeignToplevelManagerV1, ()> + WlrForeignToplevelHandler + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: manager_proto::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        if let manager_proto::Request::Stop = request {
            state
                .wlr_foreign_toplevel_state()
                .managers
                .retain(|m| m != resource);
            resource.finished();
        }
    }

    fn destroyed(
        state: &mut D,
        _client: ClientId,
        resource: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state
            .wlr_foreign_toplevel_state()
            .managers
            .retain(|m| m != resource);
    }
}

impl<D> Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData, D>
    for WlrForeignToplevelState
where
    D: Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData>
        + WlrForeignToplevelHandler
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        _resource: &ZwlrForeignToplevelHandleV1,
        request: handle_proto::Request,
        data: &WlrForeignToplevelHandleData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        let key = data.key;
        if !state
            .wlr_foreign_toplevel_state()
            .entries
            .contains_key(&key)
        {
            // Inert handle of a closed toplevel: ignore everything but destroy.
            return;
        }
        match request {
            handle_proto::Request::Activate { seat } => {
                let _: WlSeat = seat;
                state.foreign_activate(key);
            }
            handle_proto::Request::Close => state.foreign_close(key),
            handle_proto::Request::SetFullscreen { .. } => state.foreign_set_fullscreen(key, true),
            handle_proto::Request::UnsetFullscreen => state.foreign_set_fullscreen(key, false),
            handle_proto::Request::SetMinimized => state.foreign_set_minimized(key, true),
            handle_proto::Request::UnsetMinimized => state.foreign_set_minimized(key, false),
            handle_proto::Request::SetMaximized => state.foreign_set_maximized(key, true),
            handle_proto::Request::UnsetMaximized => state.foreign_set_maximized(key, false),
            // set_rectangle is a minimize-animation hint; destroy needs no work here.
            _ => {}
        }
    }

    fn destroyed(
        state: &mut D,
        _client: ClientId,
        resource: &ZwlrForeignToplevelHandleV1,
        data: &WlrForeignToplevelHandleData,
    ) {
        state
            .wlr_foreign_toplevel_state()
            .handle_destroyed(data.key, resource);
    }
}

/// Delegate `zwlr_foreign_toplevel_management_v1` dispatch to [`WlrForeignToplevelState`].
#[macro_export]
macro_rules! delegate_wlr_foreign_toplevel {
    ($ty:ty) => {
        wayland_server::delegate_global_dispatch!($ty: [
            wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1:
                $crate::protocols::foreign_toplevel_management::WlrForeignToplevelGlobalData
        ] => $crate::protocols::foreign_toplevel_management::WlrForeignToplevelState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1: ()
        ] => $crate::protocols::foreign_toplevel_management::WlrForeignToplevelState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1:
                $crate::protocols::foreign_toplevel_management::WlrForeignToplevelHandleData
        ] => $crate::protocols::foreign_toplevel_management::WlrForeignToplevelState);
    };
}
