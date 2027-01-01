//! `zwlr_output_manager_v1`: display programs (`kanshi`, `wlr-randr`, `wdisplays`) see every monitor, lit
//! or not, and ask for another layout.

use std::collections::{BTreeMap, HashMap};

use poise_types::{OutputId, OutputModeInfo, OutputTransform};
use wayland_server::backend::ObjectId;
use wayland_server::{Client, DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::screens::wire_transform;
use crate::{ClientEvent, Clients, ScreenEvent};

use wire::zwlr_output_configuration_head_v1 as layout_head;
use wire::zwlr_output_configuration_v1 as layout;
use wire::zwlr_output_head_v1 as head;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_wlr::output_management::v1::server::{
        zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
        zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
        zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
        zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
        zwlr_output_mode_v1::ZwlrOutputModeV1,
    };
}

/// A monitor that is connected, for the programs that arrange them.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    /// Of the port, as `DP-1`.
    pub name: String,
    pub description: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub size_mm: (i32, i32),
    pub modes: Vec<OutputModeInfo>,
    /// The screen that it is. `None`: it is off.
    pub screen: Option<OutputId>,
    /// As it is now, or was before it went off.
    pub state: HeadState,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadState {
    pub mode: Option<OutputModeInfo>,
    pub place: (i32, i32),
    pub transform: OutputTransform,
    pub scale: f64,
    /// Whether its refresh rate may vary, and not whether it does now: a program that turns off
    /// what it sees as on must also turn off what counts only for full screen.
    pub adaptive_sync: bool,
}

/// A layout that an app asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayoutId(u64);

/// What an app wants of one head. `None`: it did not say.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HeadWish {
    pub mode: Option<ModeWish>,
    pub place: Option<(i32, i32)>,
    pub transform: Option<OutputTransform>,
    pub scale: Option<f64>,
    pub adaptive_sync: Option<bool>,
}

/// `refresh_mhz`: `None` when the host may choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeWish {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: Option<u32>,
}

/// What became of a layout that an app asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutResult {
    Done,
    Failed,
    /// It was made for screens that are different by now: the app may look again and ask once more.
    Stale,
}

#[derive(Debug)]
pub(crate) struct OutputManagement {
    heads: Vec<Head>,
    /// Counts what `heads` was. Never 0.
    serial: u32,
    managers: Vec<Manager>,
    drafts: HashMap<ObjectId, Draft>,
    /// Those that the host has not answered.
    asked: BTreeMap<LayoutId, wire::ZwlrOutputConfigurationV1>,
    last: u64,
}

impl Default for OutputManagement {
    fn default() -> Self {
        Self {
            heads: Vec::new(),
            serial: 1,
            managers: Vec::new(),
            drafts: HashMap::new(),
            asked: BTreeMap::new(),
            last: 0,
        }
    }
}

/// An app that looks on, and what it has of each head.
#[derive(Debug)]
struct Manager {
    object: wire::ZwlrOutputManagerV1,
    heads: BTreeMap<String, Shown>,
}

#[derive(Debug)]
struct Shown {
    object: wire::ZwlrOutputHeadV1,
    modes: Vec<(OutputModeInfo, wire::ZwlrOutputModeV1)>,
}

/// A layout that an app puts together. Once it is used, its object stays and can do no more.
#[derive(Debug)]
struct Draft {
    serial: u32,
    used: bool,
    /// `None`: it is to go off.
    heads: Vec<(String, Option<HeadWish>)>,
}

/// The data of a head's object.
#[derive(Debug)]
pub struct HeadName(String);

/// The data of a mode's object.
#[derive(Debug)]
pub struct HeadMode {
    head: String,
    mode: OutputModeInfo,
}

/// The data of the object that says what one head is to be in a layout.
#[derive(Debug)]
pub struct LayoutHead {
    layout: ObjectId,
    head: String,
}

impl<H: Host> Clients<H> {
    /// These are the heads now, in the order in which apps list them. What is different is said
    /// with one `done`.
    pub fn set_heads(&mut self, now: Vec<Head>) {
        let all = &mut self.output_management;
        if all.heads == now {
            return;
        }
        let before = std::mem::replace(&mut all.heads, now);
        all.serial = all.serial.wrapping_add(1).max(1);
        for manager in &mut all.managers {
            let stays = |name: &String| all.heads.iter().any(|h| h.name == *name);
            manager.heads.retain(|name, shown| {
                let stays = stays(name);
                if !stays {
                    shown.modes.iter().for_each(|(_, mode)| mode.finished());
                    shown.object.finished();
                }
                stays
            });
            for head in &all.heads {
                let before = before.iter().find(|h| h.name == head.name);
                manager.show::<H>(&self.display, head, before);
            }
            manager.object.done(all.serial);
        }
    }

    /// The layout `id` was tried. Nothing happens when the app gave it up meanwhile.
    pub fn finish_layout(&mut self, id: LayoutId, result: LayoutResult) {
        if let Some(object) = self.output_management.asked.remove(&id) {
            match result {
                LayoutResult::Done => object.succeeded(),
                LayoutResult::Failed => object.failed(),
                LayoutResult::Stale => object.cancelled(),
            }
        }
    }
}

impl<H> Clients<H> {
    /// Who asked for `layout`, until it is answered.
    #[must_use]
    pub fn who_asked(&self, layout: LayoutId) -> Option<Client> {
        self.output_management.asked.get(&layout)?.client()
    }

    /// What the last `done` counted. A layout that was made for another one is stale.
    #[must_use]
    pub fn heads_serial(&self) -> u32 {
        self.output_management.serial
    }
}

impl Manager {
    /// Say what is different from `before`; all of it when there was nothing.
    fn show<H: Host>(
        &mut self,
        display: &wayland_server::DisplayHandle,
        now: &Head,
        before: Option<&Head>,
    ) {
        let Some(client) = self.object.client() else {
            return;
        };
        let new_mode = |head: &wire::ZwlrOutputHeadV1, mode| {
            introduce_mode::<H>(display, &client, head, &now.name, mode)
        };
        let known = self.heads.contains_key(&now.name);
        let before = before.filter(|_| known);
        if !known {
            let Ok(object) = H::create::<wire::ZwlrOutputHeadV1>(
                &client,
                display,
                self.object.version(),
                HeadName(now.name.clone()),
            ) else {
                return;
            };
            self.object.head(&object);
            object.name(now.name.clone());
            object.description(now.description.clone());
            let (w, h) = now.size_mm;
            if w > 0 && h > 0 {
                object.physical_size(w, h);
            }
            let shown = Shown {
                object,
                modes: Vec::new(),
            };
            self.heads.insert(now.name.clone(), shown);
        }
        let Some(Shown { object, modes }) = self.heads.get_mut(&now.name) else {
            return;
        };
        // Another list of modes comes seldom: the monitor was read again.
        let other_modes = before.is_none_or(|b| b.modes != now.modes);
        if other_modes {
            modes.drain(..).for_each(|(_, mode)| mode.finished());
            let all = now.modes.iter().copied();
            modes.extend(all.filter_map(|mode| new_mode(object, mode)));
        }
        if !known && object.version() >= head::EVT_MAKE_SINCE {
            object.make(now.make.clone());
            object.model(now.model.clone());
            object.serial_number(now.serial.clone());
        }

        // Of a head that is off an app hears no more than that, and all of it when it is on again.
        let (on, was_on) = (now.screen.is_some(), before.map(|b| b.screen.is_some()));
        if was_on != Some(on) {
            object.enabled(i32::from(on));
        }
        let all = was_on != Some(true) || other_modes;
        let (is, was) = (&now.state, before.map(|b| &b.state));
        let differs = |what: fn(&HeadState, &HeadState) -> bool| was.is_none_or(|w| what(is, w));
        if on {
            if let Some(mode) = is.mode
                && (all || differs(|a, b| a.mode != b.mode))
            {
                let size = |m: &OutputModeInfo| (m.width, m.height, m.refresh_mhz);
                if !modes.iter().any(|(m, _)| size(m) == size(&mode)) {
                    // One that an app made up.
                    modes.extend(new_mode(object, mode));
                }
                let same = modes.iter().find(|(m, _)| *m == mode);
                let same = same.or_else(|| modes.iter().find(|(m, _)| size(m) == size(&mode)));
                if let Some((_, mode)) = same {
                    object.current_mode(mode);
                }
            }
            if all || differs(|a, b| a.place != b.place) {
                object.position(is.place.0, is.place.1);
            }
            if all || differs(|a, b| a.transform != b.transform) {
                object.transform(wire_transform(is.transform));
            }
            if all || differs(|a, b| (a.scale - b.scale).abs() > 1e-9) {
                object.scale(is.scale);
            }
        }
        if object.version() >= head::EVT_ADAPTIVE_SYNC_SINCE
            && differs(|a, b| a.adaptive_sync != b.adaptive_sync)
        {
            object.adaptive_sync(if is.adaptive_sync {
                head::AdaptiveSyncState::Enabled
            } else {
                head::AdaptiveSyncState::Disabled
            });
        }
    }
}

fn introduce_mode<H: Host>(
    display: &wayland_server::DisplayHandle,
    client: &Client,
    head: &wire::ZwlrOutputHeadV1,
    name: &str,
    mode: OutputModeInfo,
) -> Option<(OutputModeInfo, wire::ZwlrOutputModeV1)> {
    let data = HeadMode {
        head: name.to_owned(),
        mode,
    };
    let object = H::create::<wire::ZwlrOutputModeV1>(client, display, head.version(), data).ok()?;
    head.mode(&object);
    object.size(mode.width as i32, mode.height as i32);
    if mode.refresh_mhz > 0 {
        object.refresh(mode.refresh_mhz as i32);
    }
    if mode.preferred {
        object.preferred();
    }
    Some((mode, object))
}

impl Global for wire::ZwlrOutputManagerV1 {
    const VERSION: u32 = 4;
    /// The screens are the owner's, and not for an app in a sandbox to arrange.
    const AUDIENCE: Audience = Audience::Trusted;

    fn bound<H: Host>(clients: &mut Clients<H>, object: &Self) {
        let all = &mut clients.output_management;
        let mut manager = Manager {
            object: object.clone(),
            heads: BTreeMap::new(),
        };
        for head in &all.heads {
            manager.show::<H>(&clients.display, head, None);
        }
        manager.object.done(all.serial);
        all.managers.push(manager);
    }
}

impl Interface for wire::ZwlrOutputManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_output_manager_v1::Request;
        let all = &mut call.clients.output_management;
        match request {
            Request::CreateConfiguration { id, serial } => {
                let draft = Draft {
                    serial,
                    used: false,
                    heads: Vec::new(),
                };
                all.drafts.insert(H::init(new, id, ()).id(), draft);
            }
            Request::Stop => {
                all.managers.retain(|m| m.object != *call.object);
                call.object.finished();
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        let all = &mut clients.output_management;
        all.managers.retain(|m| m.object != *object);
        None
    }
}

/// Its one request ends it.
impl Interface for wire::ZwlrOutputHeadV1 {
    type Data = HeadName;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }
}

/// Its one request ends it.
impl Interface for wire::ZwlrOutputModeV1 {
    type Data = HeadMode;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }
}

impl Interface for wire::ZwlrOutputConfigurationV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use layout::{Error, Request};
        if matches!(request, Request::Destroy) {
            return None;
        }
        let all = &mut call.clients.output_management;
        let draft = all.drafts.get_mut(&call.object.id())?;
        if draft.used {
            let wrong = "the layout was applied or tested before";
            call.object.post_error(Error::AlreadyUsed, wrong);
            return None;
        }
        let (head, id) = match request {
            Request::EnableHead { id, head } => (head, Some(id)),
            Request::DisableHead { head } => (head, None),
            Request::Apply | Request::Test => {
                draft.used = true;
                all.last += 1;
                let id = LayoutId(all.last);
                all.asked.insert(id, call.object.clone());
                let asked = ScreenEvent::LayoutAsked {
                    layout: id,
                    serial: draft.serial,
                    test_only: matches!(request, Request::Test),
                    heads: std::mem::take(&mut draft.heads),
                };
                return Some(asked.into());
            }
            _ => return None,
        };
        let name = &head.own_data().expect("made here").0;
        if draft.heads.iter().any(|(n, _)| n == name) {
            let wrong = format!("the layout says twice what {name} is to be");
            call.object.post_error(Error::AlreadyConfiguredHead, wrong);
            return None;
        }
        let wish = id.map(|id| {
            let data = LayoutHead {
                layout: call.object.id(),
                head: name.clone(),
            };
            H::init(new, id, data);
            HeadWish::default()
        });
        draft.heads.push((name.clone(), wish));
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        let all = &mut clients.output_management;
        all.drafts.remove(&object.id());
        all.asked.retain(|_, o| o != object);
        None
    }
}

impl Interface for wire::ZwlrOutputConfigurationHeadV1 {
    type Data = LayoutHead;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use layout_head::{Error, Request};
        let LayoutHead { layout, head } = call.data;
        let all = &mut call.clients.output_management;
        // Of a layout that is used or gone nobody hears any more.
        let heads = &mut all.drafts.get_mut(layout)?.heads;
        let wish = heads.iter_mut().find(|(name, _)| name == head)?;
        let wish = wish.1.as_mut()?;
        let said = match request {
            Request::SetMode { mode } => {
                let of = mode.own_data().expect("made here");
                (of.head == *head)
                    .then(|| {
                        let refresh_mhz = Some(of.mode.refresh_mhz);
                        ModeWish {
                            width: of.mode.width,
                            height: of.mode.height,
                            refresh_mhz,
                        }
                    })
                    .ok_or((Error::InvalidMode, "the mode is of another head"))
                    .and_then(|mode| once(&mut wish.mode, mode))
            }
            Request::SetCustomMode {
                width,
                height,
                refresh,
            } => positive(width)
                .zip(positive(height))
                .filter(|_| refresh >= 0)
                .ok_or((Error::InvalidCustomMode, "there is no such mode"))
                .and_then(|(width, height)| {
                    let refresh_mhz = positive(refresh);
                    let mode = ModeWish {
                        width,
                        height,
                        refresh_mhz,
                    };
                    once(&mut wish.mode, mode)
                }),
            Request::SetPosition { x, y } => once(&mut wish.place, (x, y)),
            Request::SetTransform { transform } => transform
                .into_result()
                .ok()
                .and_then(|t| OutputTransform::from_wl_value(t.into()))
                .ok_or((Error::InvalidTransform, "there is no such transform"))
                .and_then(|transform| once(&mut wish.transform, transform)),
            Request::SetScale { scale } if scale > 0.0 && scale.is_finite() => {
                once(&mut wish.scale, scale)
            }
            Request::SetScale { .. } => Err((Error::InvalidScale, "a scale is more than 0")),
            Request::SetAdaptiveSync { state } => match state.into_result() {
                Ok(head::AdaptiveSyncState::Enabled) => once(&mut wish.adaptive_sync, true),
                Ok(head::AdaptiveSyncState::Disabled) => once(&mut wish.adaptive_sync, false),
                _ => Err((
                    Error::InvalidAdaptiveSyncState,
                    "there is no such adaptive sync state",
                )),
            },
            _ => Ok(()),
        };
        if let Err((error, wrong)) = said {
            call.object.post_error(error, wrong);
        }
        None
    }
}

fn positive(number: i32) -> Option<u32> {
    u32::try_from(number).ok().filter(|n| *n > 0)
}

/// Keep `what`, which an app may say once.
fn once<T>(place: &mut Option<T>, what: T) -> Result<(), (layout_head::Error, &'static str)> {
    if place.is_some() {
        return Err((layout_head::Error::AlreadySet, "that was said before"));
    }
    *place = Some(what);
    Ok(())
}
