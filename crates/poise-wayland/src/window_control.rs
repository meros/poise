//! `zwlr_foreign_toplevel_management_v1`: a task bar sees the windows, and asks something of them.

use poise_types::{OutputId, WindowId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{DataInit, DisplayHandle, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfWindow, Plain};
use crate::screens::Screens;
use crate::{ClientEvent, Clients, ShellEvent};

use wire::zwlr_foreign_toplevel_handle_v1::State;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_wlr::foreign_toplevel::v1::server::{
        zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
        zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
    };
}

/// A window as a task bar shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShownWindow {
    pub title: String,
    pub app_id: String,
    /// It has the focus.
    pub activated: bool,
    pub maximized: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub screen: Option<OutputId>,
}

/// What a task bar asks of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowWish {
    Activate,
    Close,
    Fullscreen(bool),
    Minimize(bool),
    Maximize(bool),
}

impl ShownWindow {
    fn states(&self) -> Vec<u8> {
        let all = [
            (self.maximized, State::Maximized),
            (self.minimized, State::Minimized),
            (self.activated, State::Activated),
            (self.fullscreen, State::Fullscreen),
        ];
        let on = all.into_iter().filter(|(on, _)| *on);
        on.flat_map(|(_, s)| (s as u32).to_ne_bytes()).collect()
    }
}

/// The windows that task bars see, in the order in which they came.
#[derive(Debug, Default)]
pub(crate) struct WindowControl {
    bars: Vec<wire::ZwlrForeignToplevelManagerV1>,
    windows: Vec<Window>,
}

#[derive(Debug)]
struct Window {
    id: WindowId,
    shown: ShownWindow,
    handles: Vec<Handle>,
}

#[derive(Debug)]
struct Handle {
    object: wire::ZwlrForeignToplevelHandleV1,
    /// What it was told that the window is on. The screen can be gone when it is told the end.
    on: Vec<WlOutput>,
}

impl Handle {
    fn show_on(&mut self, screens: &Screens, screen: Option<OutputId>) {
        for left in self.on.drain(..).filter(Resource::is_alive) {
            self.object.output_leave(&left);
        }
        if let (Some(screen), Some(client)) = (screen, self.object.client()) {
            self.on = screens.objects_of(screen, &client).cloned().collect();
        }
        for entered in &self.on {
            self.object.output_enter(entered);
        }
    }
}

impl Window {
    /// `bar` hears of this window.
    fn announce<H: Host>(
        &mut self,
        display: &DisplayHandle,
        screens: &Screens,
        bar: &wire::ZwlrForeignToplevelManagerV1,
    ) {
        let Some(client) = bar.client() else {
            return;
        };
        let version = bar.version();
        let made =
            H::create::<wire::ZwlrForeignToplevelHandleV1>(&client, display, version, self.id);
        let Ok(object) = made else {
            return;
        };
        bar.toplevel(&object);
        object.title(self.shown.title.clone());
        object.app_id(self.shown.app_id.clone());
        object.state(self.shown.states());
        let on = Vec::new();
        let mut handle = Handle { object, on };
        handle.show_on(screens, self.shown.screen);
        handle.object.done();
        self.handles.push(handle);
    }

    fn change(&mut self, screens: &Screens, now: ShownWindow) {
        let old = std::mem::replace(&mut self.shown, now);
        let now = &self.shown;
        if old == *now {
            return;
        }
        for handle in &mut self.handles {
            if old.title != now.title {
                handle.object.title(now.title.clone());
            }
            if old.app_id != now.app_id {
                handle.object.app_id(now.app_id.clone());
            }
            if old.states() != now.states() {
                handle.object.state(now.states());
            }
            if old.screen != now.screen {
                handle.show_on(screens, now.screen);
            }
            handle.object.done();
        }
    }
}

impl<H: Host> Clients<H> {
    /// `window` is like this now. A task bar that has not seen it yet hears of a new one.
    pub fn show_in_bars(&mut self, window: WindowId, now: ShownWindow) {
        let Self {
            window_control: WindowControl { bars, windows },
            screens,
            display,
            ..
        } = self;
        if let Some(known) = windows.iter_mut().find(|w| w.id == window) {
            known.change(screens, now);
            return;
        }
        let mut new = Window {
            id: window,
            shown: now,
            handles: Vec::new(),
        };
        for bar in bars {
            new.announce::<H>(display, screens, bar);
        }
        windows.push(new);
    }

    /// `window` closed, or shows nothing. Nothing happens when no task bar would know it.
    pub fn hide_from_bars(&mut self, window: WindowId) {
        let windows = &mut self.window_control.windows;
        if let Some(at) = windows.iter().position(|w| w.id == window) {
            for handle in windows.remove(at).handles {
                handle.object.closed();
            }
        }
    }
}

impl Global for wire::ZwlrForeignToplevelManagerV1 {
    const VERSION: u32 = 3;
    /// What others have open is not for an app in a sandbox.
    const AUDIENCE: Audience = Audience::Trusted;

    fn bound<H: Host>(clients: &mut Clients<H>, bar: &Self) {
        let WindowControl { bars, windows } = &mut clients.window_control;
        for window in windows {
            window.announce::<H>(&clients.display, &clients.screens, bar);
        }
        bars.push(bar.clone());
    }
}

impl Interface for wire::ZwlrForeignToplevelManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_foreign_toplevel_manager_v1::Request;
        if let Request::Stop = request {
            let bars = &mut call.clients.window_control.bars;
            bars.retain(|b| b != call.object);
            call.object.finished();
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, bar: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.window_control.bars.retain(|b| b != bar);
        None
    }
}

impl Interface for wire::ZwlrForeignToplevelHandleV1 {
    type Data = OfWindow;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_foreign_toplevel_handle_v1::Request;
        let window = *call.data;
        let windows = &call.clients.window_control.windows;
        if !windows.iter().any(|w| w.id == window) {
            return None;
        }
        let wish = match request {
            Request::Activate { .. } => WindowWish::Activate,
            Request::Close => WindowWish::Close,
            Request::SetFullscreen { .. } => WindowWish::Fullscreen(true),
            Request::UnsetFullscreen => WindowWish::Fullscreen(false),
            Request::SetMinimized => WindowWish::Minimize(true),
            Request::UnsetMinimized => WindowWish::Minimize(false),
            Request::SetMaximized => WindowWish::Maximize(true),
            Request::UnsetMaximized => WindowWish::Maximize(false),
            // `set_rectangle`: where a minimised window should seem to go.
            _ => return None,
        };
        Some(ShellEvent::WindowWished { window, wish }.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        handle: &Self,
        window: &OfWindow,
    ) -> Option<ClientEvent> {
        let mut windows = clients.window_control.windows.iter_mut();
        if let Some(window) = windows.find(|w| w.id == *window) {
            window.handles.retain(|h| h.object != *handle);
        }
        None
    }
}
