//! `ext_foreign_toplevel_list_v1`: the windows by name, for a panel, or to choose one to capture.

use std::collections::BTreeMap;

use poise_types::WindowId;
use wayland_server::{DataInit, DisplayHandle, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfWindow, Plain};
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
        ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
    };
}

/// The windows that are open, and who hears of them.
#[derive(Debug, Default)]
pub(crate) struct WindowList {
    lists: Vec<wire::ExtForeignToplevelListV1>,
    /// By number, which is the order they opened in.
    windows: BTreeMap<WindowId, Window>,
}

#[derive(Debug)]
struct Window {
    identifier: String,
    title: String,
    app_id: String,
    handles: Vec<wire::ExtForeignToplevelHandleV1>,
}

impl Window {
    /// `list` hears of this window, which is `id`.
    fn announce<H: Host>(
        &mut self,
        display: &DisplayHandle,
        list: &wire::ExtForeignToplevelListV1,
        id: WindowId,
    ) {
        let Some(client) = list.client() else {
            return;
        };
        let version = list.version();
        let Ok(handle) =
            H::create::<wire::ExtForeignToplevelHandleV1>(&client, display, version, id)
        else {
            return;
        };
        list.toplevel(&handle);
        handle.identifier(self.identifier.clone());
        handle.title(self.title.clone());
        handle.app_id(self.app_id.clone());
        handle.done();
        self.handles.push(handle);
    }
}

impl<H: Host> Clients<H> {
    /// `window` opened. Programs find it by `identifier`: no other window ever has the same, and it
    /// has at most 32 bytes.
    pub fn list_window(&mut self, window: WindowId, identifier: String, title: &str, app_id: &str) {
        let mut new = Window {
            identifier,
            title: title.to_owned(),
            app_id: app_id.to_owned(),
            handles: Vec::new(),
        };
        for list in &self.window_list.lists {
            new.announce::<H>(&self.display, list, window);
        }
        self.window_list.windows.insert(window, new);
    }

    /// What `window` is called now; `None` is as before. Returns whether that is different.
    pub fn name_window(
        &mut self,
        window: WindowId,
        title: Option<&str>,
        app_id: Option<&str>,
    ) -> bool {
        let Some(known) = self.window_list.windows.get_mut(&window) else {
            return false;
        };
        let title = title.filter(|t| *t != known.title);
        let app_id = app_id.filter(|a| *a != known.app_id);
        if title.is_none() && app_id.is_none() {
            return false;
        }
        for handle in &known.handles {
            if let Some(title) = title {
                handle.title(title.to_owned());
            }
            if let Some(app_id) = app_id {
                handle.app_id(app_id.to_owned());
            }
            handle.done();
        }
        if let Some(title) = title {
            title.clone_into(&mut known.title);
        }
        if let Some(app_id) = app_id {
            app_id.clone_into(&mut known.app_id);
        }
        true
    }

    /// `window` closed.
    pub fn unlist_window(&mut self, window: WindowId) {
        if let Some(gone) = self.window_list.windows.remove(&window) {
            for handle in gone.handles {
                handle.closed();
            }
        }
    }
}

impl Global for wire::ExtForeignToplevelListV1 {
    const VERSION: u32 = 1;
    /// What others have open is not for an app in a sandbox.
    const AUDIENCE: Audience = Audience::Trusted;

    fn bound<H: Host>(clients: &mut Clients<H>, list: &Self) {
        for (id, window) in &mut clients.window_list.windows {
            window.announce::<H>(&clients.display, list, *id);
        }
        clients.window_list.lists.push(list.clone());
    }
}

impl Interface for wire::ExtForeignToplevelListV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_foreign_toplevel_list_v1::Request;
        if let Request::Stop = request {
            let lists = &mut call.clients.window_list.lists;
            if let Some(at) = lists.iter().position(|l| l == call.object) {
                lists.remove(at);
                call.object.finished();
            }
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, list: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.window_list.lists.retain(|l| l != list);
        None
    }
}

impl Interface for wire::ExtForeignToplevelHandleV1 {
    type Data = OfWindow;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        handle: &Self,
        window: &OfWindow,
    ) -> Option<ClientEvent> {
        if let Some(window) = clients.window_list.windows.get_mut(window) {
            window.handles.retain(|h| h != handle);
        }
        None
    }
}
