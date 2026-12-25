//! Server implementation of `ext_foreign_toplevel_list_v1` (version 1).
//!
//! Smithay has one too, but it makes up its own identifiers and takes no other. Here a window's
//! identifier is [`poise_shell::World::window_identifier`], the same string that `get_tree` gives
//! as `foreign_toplevel_identifier`: a client finds a window in the tree and captures it through
//! the handle with that identifier.

use std::collections::BTreeMap;

use poise_types::WindowId;
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self as handle_proto, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self as list_proto, ExtForeignToplevelListV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};

use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

const VERSION: u32 = 1;

struct Entry {
    identifier: String,
    title: String,
    app_id: String,
    handles: Vec<ExtForeignToplevelHandleV1>,
}

/// The mapped windows, as clients of the list see them.
pub struct ForeignToplevelList {
    _global: GlobalId,
    display: DisplayHandle,
    lists: Vec<ExtForeignToplevelListV1>,
    /// In id order, which is the order they opened in.
    windows: BTreeMap<WindowId, Entry>,
}

impl ForeignToplevelList {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<PoiseState, ExtForeignToplevelListV1, _>(VERSION, ()),
            display: display.clone(),
            lists: Vec::new(),
            windows: BTreeMap::new(),
        }
    }

    /// A window mapped, or came back after a live switch.
    pub(crate) fn add(&mut self, window: WindowId, identifier: String, title: &str, app_id: &str) {
        let mut entry = Entry {
            identifier,
            title: title.to_owned(),
            app_id: app_id.to_owned(),
            handles: Vec::new(),
        };
        for list in &self.lists {
            announce(&self.display, list, window, &mut entry);
        }
        self.windows.insert(window, entry);
    }

    /// The window's title or app id may have changed; whether it had. `None` is no change.
    pub(crate) fn update(
        &mut self,
        window: WindowId,
        title: Option<&str>,
        app_id: Option<&str>,
    ) -> bool {
        let Some(entry) = self.windows.get_mut(&window) else {
            return false;
        };
        let title = title.filter(|t| *t != entry.title);
        let app_id = app_id.filter(|a| *a != entry.app_id);
        if title.is_none() && app_id.is_none() {
            return false;
        }
        for handle in &entry.handles {
            if let Some(title) = title {
                handle.title(title.to_owned());
            }
            if let Some(app_id) = app_id {
                handle.app_id(app_id.to_owned());
            }
            handle.done();
        }
        if let Some(title) = title {
            title.clone_into(&mut entry.title);
        }
        if let Some(app_id) = app_id {
            app_id.clone_into(&mut entry.app_id);
        }
        true
    }

    /// The window is gone.
    pub(crate) fn remove(&mut self, window: WindowId) {
        for handle in self.windows.remove(&window).iter().flat_map(|e| &e.handles) {
            handle.closed();
        }
    }

    /// The window of `handle`, while it is mapped.
    pub(crate) fn window_of(&self, handle: &ExtForeignToplevelHandleV1) -> Option<WindowId> {
        let window = *handle.data::<WindowId>()?;
        self.windows.contains_key(&window).then_some(window)
    }
}

fn announce(
    display: &DisplayHandle,
    list: &ExtForeignToplevelListV1,
    window: WindowId,
    entry: &mut Entry,
) {
    let Some(client) = list.client() else {
        return;
    };
    let Ok(handle) = client.create_resource::<ExtForeignToplevelHandleV1, _, PoiseState>(
        display,
        list.version(),
        window,
    ) else {
        return;
    };
    list.toplevel(&handle);
    handle.identifier(entry.identifier.clone());
    handle.title(entry.title.clone());
    handle.app_id(entry.app_id.clone());
    handle.done();
    entry.handles.push(handle);
}

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for PoiseState {
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelListV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let list = data_init.init(resource, ());
        let toplevels = &mut state.foreign_toplevel_list;
        for (window, entry) in &mut toplevels.windows {
            announce(display, &list, *window, entry);
        }
        toplevels.lists.push(list);
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        list: &ExtForeignToplevelListV1,
        request: list_proto::Request,
        _data: &(),
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let list_proto::Request::Stop = request {
            let lists = &mut state.foreign_toplevel_list.lists;
            let before = lists.len();
            lists.retain(|l| l != list);
            if lists.len() != before {
                list.finished();
            }
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, list: &ExtForeignToplevelListV1, _data: &()) {
        state.foreign_toplevel_list.lists.retain(|l| l != list);
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, WindowId> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _handle: &ExtForeignToplevelHandleV1,
        _request: handle_proto::Request,
        _window: &WindowId,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Only `destroy`.
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        handle: &ExtForeignToplevelHandleV1,
        window: &WindowId,
    ) {
        if let Some(entry) = state.foreign_toplevel_list.windows.get_mut(window) {
            entry.handles.retain(|h| h != handle);
        }
    }
}
