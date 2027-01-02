//! `wl_output` and `xdg_output`: which screens there are, and which of them each surface is on.

use std::collections::BTreeMap;

use poise_math::ColorDescription;
use poise_types::{OutputId, OutputTransform, SurfaceId};
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_output::{self, Mode, WlOutput};
use wayland_server::{Client, DataInit, DisplayHandle, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfScreen, Plain};
use crate::{ClientEvent, Clients, Surfaces};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::xdg::xdg_output::zv1::server::{
        zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
        zxdg_output_v1::{self, ZxdgOutputV1},
    };
}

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
    /// Entries in each of its three gamma ramps. 0: it has none.
    pub gamma_size: u32,
    /// It is on. A screen that is off is still there, and apps keep their place on it.
    pub lit: bool,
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
    /// What `client` has of `screen`.
    pub(crate) fn objects_of(
        &self,
        screen: OutputId,
        client: &Client,
    ) -> impl Iterator<Item = &WlOutput> {
        let screen = self.all.get(&screen);
        screen.into_iter().flat_map(|s| s.objects_of(client))
    }

    pub(crate) fn info(&self, screen: OutputId) -> Option<&ScreenInfo> {
        Some(&self.all.get(&screen)?.info)
    }

    fn of(&self, object: &WlOutput) -> Option<&Screen> {
        self.all.get(object.own_data()?)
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

/// What is new of a screen.
pub(crate) enum News {
    /// Nothing.
    Same,
    /// It is there now.
    Came,
    /// It is not as it was, which is this. The apps have not heard of it yet: [`Screens::say_changes`].
    Changed(Box<ScreenInfo>),
}

impl Screens {
    /// The screens that are not in `now`.
    pub(crate) fn not_in(&self, now: &[ScreenInfo]) -> Vec<OutputId> {
        let stays = |id| now.iter().any(|s| s.id == id);
        let all = self.all.keys().copied();
        all.filter(|id| !stays(*id)).collect()
    }

    /// A screen as it is now.
    pub(crate) fn put<H: Host>(&mut self, display: &DisplayHandle, info: ScreenInfo) -> News {
        if let Some(screen) = self.all.get_mut(&info.id) {
            if screen.info == info {
                return News::Same;
            }
            return News::Changed(Box::new(std::mem::replace(&mut screen.info, info)));
        }
        let screen = Screen {
            global: H::announce_screen(display, 4, info.id),
            first: info.clone(),
            info,
            objects: Vec::new(),
            xdg: Vec::new(),
        };
        self.all.insert(screen.info.id, screen);
        News::Came
    }

    /// The apps hear how the screen differs from `old`, if it is something that is said here.
    pub(crate) fn say_changes(&self, mut old: Box<ScreenInfo>) {
        let Some(screen) = self.all.get(&old.id) else {
            return;
        };
        old.colors.clone_from(&screen.info.colors);
        old.gamma_size = screen.info.gamma_size;
        old.lit = screen.info.lit;
        if *old != screen.info {
            screen.send_changes(&old);
        }
    }

    /// A screen is gone, and each surface leaves it.
    pub(crate) fn remove<H: Host>(
        &mut self,
        display: &DisplayHandle,
        surfaces: &mut Surfaces,
        id: OutputId,
        now_ms: u64,
    ) {
        let Some(screen) = self.all.remove(&id) else {
            return;
        };
        display.disable_global::<H>(screen.global.clone());
        for (surface, kept) in surfaces.all_kept() {
            if let Some(at) = kept.screens.iter().position(|s| *s == id) {
                kept.screens.remove(at);
                if let Some(client) = surface.client() {
                    screen.objects_of(&client).for_each(|o| surface.leave(o));
                }
            }
        }
        self.late.push((screen.global, now_ms));
    }

    /// No app asks any more for screens that are gone for long.
    pub(crate) fn end_late<H: Host>(&mut self, display: &DisplayHandle, now_ms: u64) {
        self.late.retain(|(global, since)| {
            let wait = now_ms < since.saturating_add(LATE_MS);
            if !wait {
                display.remove_global::<H>(global.clone());
            }
            wait
        });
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

    /// An app has the global of screen `id` now, as `object`.
    pub(crate) fn bound_screen(&mut self, client: &Client, object: WlOutput, id: OutputId) {
        let Some(screen) = self.screens.all.get_mut(&id) else {
            return;
        };
        screen.introduce(&object);
        for (surface, kept) in self.surfaces.all_kept() {
            if kept.screens.contains(&id) && surface.client().as_ref() == Some(client) {
                surface.enter(&object);
            }
        }
        screen.objects.push(object);
    }

    /// Which screen an app means. `None`: one that is gone, which the app may not know yet.
    #[must_use]
    pub fn screen(&self, object: &WlOutput) -> Option<OutputId> {
        Some(self.screens.of(object)?.info.id)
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
            let screen = *output.own_data().expect("made here");
            let object = H::init(new, id, screen);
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
