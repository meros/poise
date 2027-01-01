//! `wl_output` and `xdg_output`: which screens there are, and which of them each surface is on.

use std::collections::BTreeMap;

use poise_math::ColorDescription;
use poise_types::{OutputId, OutputTransform, SurfaceId};
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_output::{self, Mode, WlOutput};
use wayland_server::{Client, DataInit, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfScreen, Plain, wire};
use crate::{ClientEvent, Clients};

/// An app can ask for a screen that it has not heard the end of yet. For so long it is an object
/// that says nothing, and no error that closes the app. wlroots waits 5 s.
const LATE_MS: u64 = 10_000;

/// A screen, as Poise and the apps know it.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenInfo {
    pub id: OutputId,
    /// Of the port, as `DP-1`.
    pub name: String,
    pub make: String,
    pub model: String,
    pub size_mm: (i32, i32),
    /// What it shows, in pixels, before it is turned.
    pub size: (u32, u32),
    pub refresh_mhz: i32,
    /// Where it lies among the others, in logical pixels.
    pub place: (i32, i32),
    pub scale: f32,
    pub transform: OutputTransform,
    /// What the numbers of its picture mean.
    pub colors: ColorDescription,
}

impl ScreenInfo {
    /// How large it is for the apps, turned.
    #[must_use]
    pub fn logical_size(&self) -> (i32, i32) {
        let (w, h) = self.transform.transformed_size(self.size.0, self.size.1);
        let logical = |pixels: u32| (f64::from(pixels) / f64::from(self.scale)).round() as i32;
        (logical(w), logical(h))
    }

    /// For apps that know only whole scales: they draw too large, never too small.
    fn whole_scale(&self) -> i32 {
        self.scale.ceil() as i32
    }

    fn description(&self) -> String {
        format!("{} - {} - {}", self.make, self.model, self.name)
    }

    fn same_mode(&self, other: &Self) -> bool {
        (self.size, self.refresh_mhz) == (other.size, other.refresh_mhz)
    }
}

/// The screens, and what the apps have of them.
#[derive(Debug, Default)]
pub(crate) struct Screens {
    all: BTreeMap<OutputId, Screen>,
    /// The globals of screens that are gone, and since when.
    late: Vec<(GlobalId, u64)>,
}

#[derive(Debug)]
struct Screen {
    info: ScreenInfo,
    /// As it was first. Its mode then counts as the one it likes best.
    first: ScreenInfo,
    global: GlobalId,
    objects: Vec<WlOutput>,
    xdg: Vec<wire::ZxdgOutputV1>,
}

impl Screens {
    pub(crate) fn info(&self, screen: OutputId) -> Option<&ScreenInfo> {
        Some(&self.all.get(&screen)?.info)
    }

    fn of(&self, object: &WlOutput) -> Option<&Screen> {
        self.all.get(object.data::<OfScreen>()?)
    }
}

impl Screen {
    fn objects_of(&self, client: &Client) -> impl Iterator<Item = &WlOutput> {
        let client = client.id();
        let same = move |o: &&WlOutput| o.client().is_some_and(|c| c.id() == client);
        self.objects.iter().filter(same)
    }

    fn send_geometry(&self, to: &WlOutput) {
        let ScreenInfo {
            place: (x, y),
            size_mm: (w, h),
            make,
            model,
            ..
        } = &self.info;
        let subpixel = wl_output::Subpixel::Unknown;
        let transform = wire_transform(self.info.transform);
        to.geometry(
            *x,
            *y,
            *w,
            *h,
            subpixel,
            make.clone(),
            model.clone(),
            transform,
        );
    }

    fn send_mode(&self, to: &WlOutput) {
        let mut flags = Mode::Current;
        flags.set(Mode::Preferred, self.info.same_mode(&self.first));
        let (w, h) = self.info.size;
        to.mode(flags, w as i32, h as i32, self.info.refresh_mhz);
    }

    fn introduce(&self, to: &WlOutput) {
        self.send_geometry(to);
        self.send_mode(to);
        if to.version() >= wl_output::EVT_NAME_SINCE {
            to.name(self.info.name.clone());
            to.description(self.info.description());
        }
        if to.version() >= wl_output::EVT_SCALE_SINCE {
            to.scale(self.info.whole_scale());
            to.done();
        }
    }

    fn introduce_xdg(&self, to: &wire::ZxdgOutputV1, of: &WlOutput) {
        let ((x, y), (w, h)) = (self.info.place, self.info.logical_size());
        to.logical_position(x, y);
        to.logical_size(w, h);
        if to.version() >= wire::zxdg_output_v1::EVT_NAME_SINCE {
            to.name(self.info.name.clone());
            to.description(self.info.description());
        }
        xdg_done(to);
        if of.version() >= wl_output::EVT_DONE_SINCE {
            of.done();
        }
    }

    /// Say what is different from `old`. `xdg_output` goes first: `wl_output.done` ends it all.
    fn send_changes(&self, old: &ScreenInfo) {
        let new = &self.info;
        let size = (old.logical_size() != new.logical_size()).then(|| new.logical_size());
        let place = (old.place != new.place).then_some(new.place);
        if size.is_some() || place.is_some() {
            for to in &self.xdg {
                if let Some((w, h)) = size {
                    to.logical_size(w, h);
                }
                if let Some((x, y)) = place {
                    to.logical_position(x, y);
                }
                xdg_done(to);
            }
        }
        for to in &self.objects {
            if !old.same_mode(new) {
                self.send_mode(to);
            }
            if place.is_some() || old.transform != new.transform {
                self.send_geometry(to);
            }
            if to.version() >= wl_output::EVT_SCALE_SINCE {
                if old.whole_scale() != new.whole_scale() {
                    to.scale(new.whole_scale());
                }
                to.done();
            }
        }
    }
}

/// From version 3 on `wl_output.done` says it.
fn xdg_done(to: &wire::ZxdgOutputV1) {
    if to.version() < 3 {
        to.done();
    }
}

/// How a screen is turned, in the word of the protocols.
pub(crate) fn wire_transform(transform: OutputTransform) -> wl_output::Transform {
    match WEnum::from(transform.wl_value()) {
        WEnum::Value(transform) => transform,
        WEnum::Unknown(_) => wl_output::Transform::Normal,
    }
}

impl<H: Host> Clients<H> {
    /// These are the screens now. Apps hear what is new, what is different and what is gone, each
    /// screen in one piece.
    pub fn set_screens(&mut self, now: Vec<ScreenInfo>, now_ms: u64) {
        let gone: Vec<_> = {
            let stays = |id| now.iter().any(|s| s.id == id);
            let all = self.screens.all.keys().copied();
            all.filter(|id| !stays(*id)).collect()
        };
        for id in gone {
            self.remove_screen(id, now_ms);
        }
        let display = &self.display;
        self.screens.late.retain(|(global, since)| {
            let wait = now_ms < since.saturating_add(LATE_MS);
            if !wait {
                display.remove_global::<H>(global.clone());
            }
            wait
        });
        for info in now {
            if let Some(screen) = self.screens.all.get_mut(&info.id) {
                if screen.info != info {
                    let mut old = std::mem::replace(&mut screen.info, info);
                    if old.colors != screen.info.colors {
                        old.colors = screen.info.colors.clone();
                        self.colors.screen_changed(screen.info.id);
                    }
                    if old != screen.info {
                        screen.send_changes(&old);
                    }
                }
                continue;
            }
            let global = display.create_global::<H, WlOutput, OfScreen>(4, info.id);
            let screen = Screen {
                first: info.clone(),
                info,
                global,
                objects: Vec::new(),
                xdg: Vec::new(),
            };
            self.colors.add_screen(screen.info.id);
            self.screens.all.insert(screen.info.id, screen);
        }
    }

    fn remove_screen(&mut self, id: OutputId, now_ms: u64) {
        let Some(screen) = self.screens.all.get(&id) else {
            return;
        };
        self.display.disable_global::<H>(screen.global.clone());
        self.screens.late.push((screen.global.clone(), now_ms));
        for (surface, kept) in self.surfaces.all_kept() {
            if let Some(at) = kept.screens.iter().position(|s| *s == id) {
                kept.screens.remove(at);
                if let Some(client) = surface.client() {
                    screen.objects_of(&client).for_each(|o| surface.leave(o));
                }
            }
        }
        self.screens.all.remove(&id);
        self.gammas.fail(id);
        self.colors.remove_screen(id);
    }
}

impl<H> Clients<H> {
    /// `surface` is on `screens` and no others. It enters the new ones first, so that it is never on
    /// none in between.
    pub fn show_on(&mut self, surface: SurfaceId, screens: &[OutputId]) {
        let all = &self.screens.all;
        let Some((object, kept)) = self.surfaces.object_and_kept(surface) else {
            return;
        };
        let now = || screens.iter().filter(|id| all.contains_key(id));
        if now().eq(&kept.screens) {
            return;
        }
        let before = std::mem::replace(&mut kept.screens, now().copied().collect());
        let Some(client) = object.client() else {
            return;
        };
        for id in kept.screens.iter().filter(|id| !before.contains(id)) {
            all[id].objects_of(&client).for_each(|o| object.enter(o));
        }
        for id in before.iter().filter(|id| !kept.screens.contains(id)) {
            all[id].objects_of(&client).for_each(|o| object.leave(o));
        }
    }

    /// Which screen an app means. `None`: one that is gone, which the app may not know yet.
    #[must_use]
    pub fn screen(&self, object: &WlOutput) -> Option<OutputId> {
        Some(self.screens.of(object)?.info.id)
    }

    /// What `client` has of `screen`, for the protocols that are not here yet (#284, #285).
    pub fn screen_objects(
        &self,
        screen: OutputId,
        client: &Client,
    ) -> impl Iterator<Item = &WlOutput> {
        let screen = self.screens.all.get(&screen);
        screen.into_iter().flat_map(|s| s.objects_of(client))
    }
}

impl<H> GlobalDispatch<WlOutput, OfScreen, H> for Clients<H>
where
    H: Host,
{
    fn bind(
        host: &mut H,
        _: &DisplayHandle,
        client: &Client,
        object: New<WlOutput>,
        id: &OfScreen,
        new: &mut DataInit<'_, H>,
    ) {
        let object = new.init(object, *id);
        let clients = host.clients();
        let Some(screen) = clients.screens.all.get_mut(id) else {
            return;
        };
        screen.introduce(&object);
        for (surface, kept) in clients.surfaces.all_kept() {
            if kept.screens.contains(id) && surface.client().as_ref() == Some(client) {
                surface.enter(&object);
            }
        }
        screen.objects.push(object);
    }
}

/// Its one request ends it.
impl Interface for WlOutput {
    type Data = OfScreen;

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
        id: &OfScreen,
    ) -> Option<ClientEvent> {
        if let Some(screen) = clients.screens.all.get_mut(id) {
            screen.objects.retain(|o| o != object);
        }
        None
    }
}

impl Global for wire::ZxdgOutputManagerV1 {
    const VERSION: u32 = 3;
}

impl Interface for wire::ZxdgOutputManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zxdg_output_manager_v1::Request;
        if let Request::GetXdgOutput { id, output } = request {
            let screens = &mut call.clients.screens;
            let screen = *output.data::<OfScreen>().expect("made here");
            let object = new.init(id, screen);
            if let Some(screen) = screens.all.get_mut(&screen) {
                screen.introduce_xdg(&object, &output);
                screen.xdg.push(object);
            }
        }
        None
    }
}

/// Its one request ends it.
impl Interface for wire::ZxdgOutputV1 {
    type Data = OfScreen;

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
        id: &OfScreen,
    ) -> Option<ClientEvent> {
        if let Some(screen) = clients.screens.all.get_mut(id) {
            screen.xdg.retain(|o| o != object);
        }
        None
    }
}
