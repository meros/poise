//! `ext_workspace_manager_v1`: a bar sees the workspaces of each screen, and switches between them.
//!
//! Each screen has a group of its own. A workspace that waits for a screen is in no group, and hidden.

use std::collections::BTreeMap;

use poise_types::{OutputId, WorkspaceInfo, WorkspaceKey};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{DataInit, DisplayHandle, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, OfWorkspace, Plain};
use crate::protocols::ForEachScreen;
use crate::screens::Screens;
use crate::{ClientEvent, Clients, ShellEvent};

use wire::ext_workspace_group_handle_v1::GroupCapabilities;
use wire::ext_workspace_handle_v1::{State, WorkspaceCapabilities};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::workspace::v1::server::{
        ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
        ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
        ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
    };
}

/// The workspaces in the order in which bars show them, and the bars.
#[derive(Debug, Default)]
pub(crate) struct Workspaces {
    all: Vec<Workspace>,
    bars: Vec<Bar>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Workspace {
    info: WorkspaceInfo,
    /// Which one of its screen it is, from 0.
    place: u32,
}

#[derive(Debug)]
struct Bar {
    manager: wire::ExtWorkspaceManagerV1,
    /// The screens that it heard of. `None`: it wants to hear no more of that one.
    groups: BTreeMap<OutputId, Option<wire::ExtWorkspaceGroupHandleV1>>,
    /// Without those that it wants to hear no more of.
    handles: BTreeMap<WorkspaceKey, wire::ExtWorkspaceHandleV1>,
    /// What it wants to be shown, until it says that this is all.
    asked: Vec<WorkspaceKey>,
}

impl Workspace {
    fn state(&self) -> State {
        let all = [
            (self.info.shown, State::Active),
            (self.info.urgent, State::Urgent),
            (self.info.output.is_none(), State::Hidden),
        ];
        let on = all.into_iter().filter(|(on, _)| *on);
        on.fold(State::empty(), |state, (_, s)| state | s)
    }

    fn coordinates(&self) -> Vec<u8> {
        self.place.to_ne_bytes().to_vec()
    }
}

/// As bars show them: by screen, number and age.
fn in_order(all: &[WorkspaceInfo], screens: &Screens) -> Vec<Workspace> {
    let mut all = all.to_vec();
    for info in &mut all {
        // One that the apps do not know is none to them.
        info.output = info.output.filter(|o| screens.info(*o).is_some());
    }
    all.sort_by_key(|w| (w.output, w.num.unwrap_or(i32::MAX), w.id));
    let mut last = None;
    let mut next = 0;
    let place = |info: WorkspaceInfo| {
        if last.replace(info.output) != Some(info.output) {
            next = 0;
        }
        next += 1;
        Workspace {
            info,
            place: next - 1,
        }
    };
    all.into_iter().map(place).collect()
}

impl Bar {
    fn group(&self, screen: Option<OutputId>) -> Option<&wire::ExtWorkspaceGroupHandleV1> {
        self.groups.get(&screen?)?.as_ref()
    }

    fn leave(&self, of: &Workspace) {
        if let (Some(group), Some(handle)) =
            (self.group(of.info.output), self.handles.get(&of.info.id))
        {
            group.workspace_leave(handle);
        }
    }

    fn enter(&self, of: &Workspace) {
        if let (Some(group), Some(handle)) =
            (self.group(of.info.output), self.handles.get(&of.info.id))
        {
            group.workspace_enter(handle);
        }
    }

    /// Make what is there in `now` and was not before, and say of all of them what is new. An error
    /// is that the app is gone.
    fn tell<H: Host>(
        &mut self,
        display: &DisplayHandle,
        screens: &Screens,
        old: &[Workspace],
        now: &[Workspace],
    ) -> Option<()> {
        let client = self.manager.client()?;
        let version = self.manager.version();
        let before = |id| old.iter().find(|w| w.info.id == id);
        for was in old {
            let is = now.iter().find(|w| w.info.id == was.info.id);
            if is.is_none_or(|is| is.info.output != was.info.output) {
                self.leave(was);
            }
            if is.is_none()
                && let Some(handle) = self.handles.remove(&was.info.id)
            {
                handle.removed();
            }
        }
        for screen in now.iter().filter_map(|w| w.info.output) {
            if self.groups.contains_key(&screen) {
                continue;
            }
            let group =
                H::create::<wire::ExtWorkspaceGroupHandleV1>(&client, display, version, screen);
            let group = group.ok()?;
            self.manager.workspace_group(&group);
            group.capabilities(GroupCapabilities::empty());
            for object in screens.objects_of(screen, &client) {
                group.output_enter(object);
            }
            self.groups.insert(screen, Some(group));
        }
        for is in now {
            let id = is.info.id;
            let was = before(id);
            if was.is_none() {
                let handle = H::create::<wire::ExtWorkspaceHandleV1>(&client, display, version, id);
                let handle = handle.ok()?;
                self.manager.workspace(&handle);
                handle.capabilities(WorkspaceCapabilities::Activate);
                self.handles.insert(id, handle);
            }
            let Some(handle) = self.handles.get(&id) else {
                continue;
            };
            if was.is_none_or(|was| was.info.name != is.info.name) {
                handle.name(is.info.name.clone());
            }
            if was.is_none_or(|was| was.place != is.place) {
                handle.coordinates(is.coordinates());
            }
            if was.is_none_or(|was| was.state() != is.state()) {
                handle.state(is.state());
            }
            if was.is_none_or(|was| was.info.output != is.info.output) {
                self.enter(is);
            }
        }
        self.manager.done();
        Some(())
    }
}

impl<H: Host> Clients<H> {
    /// These are the workspaces now, in any order. Their screens are known already
    /// ([`Clients::set_screens`]).
    pub fn show_workspaces(&mut self, now: &[WorkspaceInfo]) {
        let Workspaces { all, bars } = &mut self.workspaces;
        let now = in_order(now, &self.screens);
        if *all == now {
            return;
        }
        let old = std::mem::replace(all, now);
        for bar in bars {
            bar.tell::<H>(&self.display, &self.screens, &old, all);
        }
    }
}

impl ForEachScreen for Workspaces {
    /// Its workspaces wait, until the host says where they go.
    fn screen_gone(&mut self, screen: OutputId) {
        for bar in &mut self.bars {
            let Some(group) = bar.groups.get(&screen).cloned() else {
                continue;
            };
            for workspace in self.all.iter().filter(|w| w.info.output == Some(screen)) {
                bar.leave(workspace);
            }
            if let Some(group) = group {
                group.removed();
            }
            bar.groups.remove(&screen);
        }
        for workspace in &mut self.all {
            if workspace.info.output != Some(screen) {
                continue;
            }
            workspace.info.output = None;
            workspace.info.shown = false;
            for bar in &self.bars {
                if let Some(handle) = bar.handles.get(&workspace.info.id) {
                    handle.state(workspace.state());
                }
            }
        }
        for bar in &self.bars {
            bar.manager.done();
        }
    }

    fn screen_bound(&mut self, screen: OutputId, object: &WlOutput) {
        for bar in &self.bars {
            if bar.manager.client() == object.client()
                && let Some(group) = bar.group(Some(screen))
            {
                group.output_enter(object);
                bar.manager.done();
            }
        }
    }
}

impl Global for wire::ExtWorkspaceManagerV1 {
    const VERSION: u32 = 1;
    /// What the user has open is not for an app in a sandbox.
    const AUDIENCE: Audience = Audience::Trusted;

    fn bound<H: Host>(clients: &mut Clients<H>, manager: &Self) {
        let mut bar = Bar {
            manager: manager.clone(),
            groups: BTreeMap::new(),
            handles: BTreeMap::new(),
            asked: Vec::new(),
        };
        let Workspaces { all, bars } = &mut clients.workspaces;
        bar.tell::<H>(&clients.display, &clients.screens, &[], all);
        bars.push(bar);
    }
}

impl Interface for wire::ExtWorkspaceManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_workspace_manager_v1::Request;
        let Workspaces { all, bars } = &mut call.clients.workspaces;
        let at = bars.iter().position(|b| b.manager == *call.object)?;
        match request {
            Request::Commit => {
                let mut asked = std::mem::take(&mut bars[at].asked);
                asked.retain(|id| all.iter().any(|w| w.info.id == *id));
                let any = !asked.is_empty();
                any.then(|| ShellEvent::WorkspacesAsked(asked).into())
            }
            Request::Stop => {
                bars.remove(at);
                call.object.finished();
                None
            }
            _ => None,
        }
    }

    fn gone<H: Host>(clients: &mut Clients<H>, manager: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.workspaces.bars.retain(|b| b.manager != *manager);
        None
    }
}

impl Interface for wire::ExtWorkspaceGroupHandleV1 {
    type Data = OfScreen;

    /// Poise makes workspaces by itself, and says so: there is nothing to ask.
    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        screen: &OfScreen,
    ) -> Option<ClientEvent> {
        for bar in &mut clients.workspaces.bars {
            if let Some(group) = bar.groups.get_mut(screen) {
                group.take_if(|g| g == object);
            }
        }
        None
    }
}

impl Interface for wire::ExtWorkspaceHandleV1 {
    type Data = OfWorkspace;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_workspace_handle_v1::Request;
        let Request::Activate = request else {
            return None;
        };
        let id = *call.data;
        let mut bars = call.clients.workspaces.bars.iter_mut();
        let bar = bars.find(|b| b.handles.get(&id) == Some(call.object))?;
        bar.asked.retain(|asked| *asked != id);
        bar.asked.push(id);
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        workspace: &OfWorkspace,
    ) -> Option<ClientEvent> {
        for bar in &mut clients.workspaces.bars {
            if bar.handles.get(workspace) == Some(object) {
                bar.handles.remove(workspace);
            }
        }
        None
    }
}
