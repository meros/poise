//! `wp_color_manager_v1`: an app says what the colours of its surfaces mean, and hears what those of a
//! screen are.
//!
//! An image description is an [`ImageId`]. It is ready at once, but for the one of what a surface would
//! best be drawn in: that asks the host ([`SurfaceEvent::ColorsAsked`]).

mod params;
mod words;

use std::collections::{BTreeMap, HashMap};

use poise_math::{ColorDescription, WP_MIN_LUMINANCE_SCALE};
use poise_types::OutputId;
use wayland_server::backend::ObjectId;
use wayland_server::{DataInit, New, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfScreen, OfSurface, Plain};
use crate::protocols::ForEachScreen;
use crate::surfaces::Only;
use crate::{ClientEvent, Clients, ScreenInfo, SurfaceEvent};

use params::Params;
use wire::wp_image_description_v1::Cause;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::color_management::v1::server::{
        wp_color_management_output_v1::{self, WpColorManagementOutputV1},
        wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
        wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
        wp_color_manager_v1::{self, WpColorManagerV1},
        wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
        wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
        wp_image_description_info_v1::WpImageDescriptionInfoV1,
        wp_image_description_v1::{self, WpImageDescriptionV1},
    };
}

/// An image description of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageId(u64);

#[derive(Debug, Default)]
pub(crate) struct Colors {
    screens: BTreeMap<OutputId, OfOneScreen>,
    feedbacks: Vec<wire::WpColorManagementSurfaceFeedbackV1>,
    /// Those that are ready. Any other has failed, or waits in `asked`.
    images: BTreeMap<ImageId, Image>,
    /// The host has not said yet what they are.
    asked: BTreeMap<ImageId, wire::WpImageDescriptionV1>,
    params: HashMap<ObjectId, Params>,
    /// What apps want to know, to be told when no request is read.
    infos: Vec<(wire::WpImageDescriptionInfoV1, ColorDescription)>,
    /// Also counts the names under which apps know which descriptions are the same. Never 0.
    last: u64,
}

#[derive(Debug)]
struct OfOneScreen {
    /// Changes with the colours.
    identity: u64,
    objects: Vec<wire::WpColorManagementOutputV1>,
}

#[derive(Debug)]
struct Image {
    description: ColorDescription,
    /// The app may ask what it is: it is not from an app.
    open: bool,
}

impl Colors {
    const fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn make<H: Host>(
        &mut self,
        object: New<wire::WpImageDescriptionV1>,
        new: &mut DataInit<'_, H>,
    ) -> (wire::WpImageDescriptionV1, ImageId) {
        let id = ImageId(self.next());
        (H::init(new, object, id), id)
    }

    /// `object` is ready. The app takes two with the same `identity` for the same.
    fn ready(
        &mut self,
        (object, id): (&wire::WpImageDescriptionV1, ImageId),
        identity: u64,
        image: Image,
    ) {
        self.images.insert(id, image);
        if object.version() >= 2 {
            object.ready2((identity >> 32) as u32, identity as u32);
        } else {
            object.ready((identity as u32).max(1));
        }
    }
}

impl ForEachScreen for Colors {
    fn screen_came(&mut self, screen: OutputId) {
        let identity = self.next();
        let objects = Vec::new();
        let new = OfOneScreen { identity, objects };
        self.screens.insert(screen, new);
    }

    fn screen_changed(&mut self, now: &ScreenInfo, old: &ScreenInfo) {
        if now.colors == old.colors {
            return;
        }
        let identity = self.next();
        if let Some(screen) = self.screens.get_mut(&now.id) {
            screen.identity = identity;
            for object in &screen.objects {
                object.image_description_changed();
            }
        }
        for feedback in &self.feedbacks {
            if feedback.version() >= 2 {
                feedback.preferred_changed2((identity >> 32) as u32, identity as u32);
            } else {
                feedback.preferred_changed((identity as u32).max(1));
            }
        }
    }

    fn screen_gone(&mut self, screen: OutputId) {
        self.screens.remove(&screen);
    }
}

impl<H> Clients<H> {
    /// The answer to [`SurfaceEvent::ColorsAsked`]. Nothing happens when the app gave it up.
    pub fn prefer_colors(&mut self, image: ImageId, description: ColorDescription) {
        if let Some(object) = self.colors.asked.remove(&image) {
            let known = Image {
                description,
                open: true,
            };
            self.colors.ready((&object, image), image.0, known);
        }
    }

    /// What cannot be sent while a request is read, because it ends an object that the request made.
    /// The host calls it after each dispatch, before it flushes.
    pub fn finish_requests(&mut self) {
        for (info, description) in std::mem::take(&mut self.colors.infos) {
            describe(&info, &description);
        }
    }
}

impl Global for wire::WpColorManagerV1 {
    const VERSION: u32 = 2;

    fn bound<H: Host>(_: &mut Clients<H>, manager: &Self) {
        let version = manager.version();
        for intent in words::intents(version) {
            manager.supported_intent(intent);
        }
        for feature in words::FEATURES {
            manager.supported_feature(feature);
        }
        for transfer in words::transfers(version) {
            manager.supported_tf_named(transfer);
        }
        for primaries in words::PRIMARIES {
            manager.supported_primaries_named(words::name_of(primaries));
        }
        manager.done();
    }
}

impl Interface for wire::WpColorManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_manager_v1::{Error, Request};
        let (manager, clients) = (call.object, call.clients);
        let colors = &mut clients.colors;
        match request {
            Request::GetOutput { id, output } => {
                let screen = *output.own_data().expect("made here");
                let object = H::init(new, id, screen);
                if let Some(screen) = colors.screens.get_mut(&screen) {
                    screen.objects.push(object);
                }
            }
            Request::GetSurface { id, surface } => {
                let (surface, kept) = clients.surfaces.entry(&surface);
                if !kept.claim(Only::Colors) {
                    let wrong = "the surface has a wp_color_management_surface_v1 already";
                    manager.post_error(Error::SurfaceExists, wrong);
                    return None;
                }
                H::init(new, id, surface);
            }
            Request::GetSurfaceFeedback { id, surface } => {
                let surface = clients.surfaces.name(&surface);
                colors.feedbacks.push(H::init(new, id, surface));
            }
            Request::CreateIccCreator { obj } => {
                H::init(new, obj, ());
                let wrong = "descriptions from ICC files are not offered";
                manager.post_error(Error::UnsupportedFeature, wrong);
            }
            Request::CreateParametricCreator { obj } => {
                let object = H::init(new, obj, ());
                colors.params.insert(object.id(), Params::default());
            }
            Request::CreateWindowsScrgb { image_description } => {
                let (object, id) = colors.make(image_description, new);
                let image = Image {
                    description: ColorDescription::windows_scrgb(),
                    open: false,
                };
                colors.ready((&object, id), id.0, image);
            }
            Request::GetImageDescription {
                image_description, ..
            } => {
                // No protocol of Poise gives out the references that this is for.
                let (object, _) = colors.make(image_description, new);
                object.failed(Cause::Unsupported, "no such description".into());
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::WpColorManagementOutputV1 {
    type Data = OfScreen;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_management_output_v1::Request;
        if let Request::GetImageDescription { image_description } = request {
            let Clients {
                colors, screens, ..
            } = call.clients;
            let (object, id) = colors.make(image_description, new);
            let identity = colors.screens.get(call.data).map(|s| s.identity);
            let (Some(identity), Some(info)) = (identity, screens.info(*call.data)) else {
                object.failed(Cause::NoOutput, "the screen is gone".into());
                return None;
            };
            let description = info.colors.clone();
            let image = Image {
                description,
                open: true,
            };
            colors.ready((&object, id), identity, image);
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        screen: &OfScreen,
    ) -> Option<ClientEvent> {
        if let Some(screen) = clients.colors.screens.get_mut(screen) {
            screen.objects.retain(|o| o != object);
        }
        None
    }
}

impl Interface for wire::WpColorManagementSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_management_surface_v1::{Error, Request};
        if let Request::Destroy = request {
            return None;
        }
        let object = call.object;
        let Clients {
            colors, surfaces, ..
        } = call.clients;
        if surfaces.object(*call.data).is_none() {
            object.post_error(Error::Inert, "the surface is gone");
            return None;
        }
        match request {
            Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let image = image_description.own_data();
                let Some(image) = image.and_then(|id| colors.images.get(id)) else {
                    object.post_error(Error::ImageDescription, "the description is not ready");
                    return None;
                };
                let intent = match render_intent {
                    WEnum::Value(intent) => words::intent(intent, object.version()),
                    WEnum::Unknown(_) => None,
                };
                let Some(intent) = intent else {
                    object.post_error(Error::RenderIntent, "this intent is not offered");
                    return None;
                };
                let colors = Some((image.description.clone(), intent));
                surfaces.say(*call.data, |said| said.colors = colors);
            }
            Request::UnsetImageDescription => {
                surfaces.say(*call.data, |said| said.colors = None);
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::Colors, |said| said.colors = None);
        None
    }
}

impl Interface for wire::WpColorManagementSurfaceFeedbackV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_management_surface_feedback_v1::{Error, Request};
        let (Request::GetPreferred { image_description }
        | Request::GetPreferredParametric { image_description }) = request
        else {
            return None;
        };
        let surface = *call.data;
        let (object, image) = call.clients.colors.make(image_description, new);
        if call.clients.surfaces.object(surface).is_none() {
            call.object.post_error(Error::Inert, "the surface is gone");
            return None;
        }
        call.clients.colors.asked.insert(image, object);
        Some(SurfaceEvent::ColorsAsked { surface, image }.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        _: &OfSurface,
    ) -> Option<ClientEvent> {
        clients.colors.feedbacks.retain(|o| o != object);
        None
    }
}

/// Nothing is done with it: who makes one is refused.
impl Interface for wire::WpImageDescriptionCreatorIccV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_image_description_creator_icc_v1::Request;
        if let Request::Create { image_description } = request {
            let (object, _) = call.clients.colors.make(image_description, new);
            object.failed(Cause::Unsupported, "ICC files are not offered".into());
        }
        None
    }
}

impl Interface for wire::WpImageDescriptionCreatorParamsV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_image_description_creator_params_v1::Request;
        let version = call.object.version();
        let colors = &mut call.clients.colors;
        let params = colors.params.get_mut(&call.object.id())?;
        let taken = match request {
            Request::SetTfNamed { tf } => {
                let named = tf.into_result().ok();
                params.set_transfer(named.and_then(|t| words::transfer(t, version)))
            }
            Request::SetTfPower { eexp } => params.set_power(eexp),
            Request::SetPrimariesNamed { primaries } => {
                let named = primaries.into_result().ok();
                params.set_named_primaries(named.and_then(words::primaries))
            }
            Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => params.set_primaries([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => params.set_luminances(min_lum, max_lum, reference_lum),
            Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => params.set_mastering_primaries([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            Request::SetMasteringLuminance { min_lum, max_lum } => {
                params.set_mastering_luminance(min_lum, max_lum)
            }
            Request::SetMaxCll { max_cll } => params.set_max_cll(max_cll),
            Request::SetMaxFall { max_fall } => params.set_max_fall(max_fall),
            Request::Create { image_description } => {
                let params = std::mem::take(params);
                let (object, id) = colors.make(image_description, new);
                params.finish(version).map(|description| {
                    if let Some(description) = description {
                        let image = Image {
                            description,
                            open: false,
                        };
                        colors.ready((&object, id), id.0, image);
                    } else {
                        object.failed(Cause::Unsupported, "there are no such colours".into());
                    }
                })
            }
            _ => Ok(()),
        };
        if let Err((error, why)) = taken {
            call.object.post_error(error, why);
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.colors.params.remove(&object.id());
        None
    }
}

impl Interface for wire::WpImageDescriptionV1 {
    type Data = ImageId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_image_description_v1::{Error, Request};
        if let Request::GetInformation { information } = request {
            let info = H::init(new, information, ());
            let colors = &mut call.clients.colors;
            match colors.images.get(call.data) {
                None => call
                    .object
                    .post_error(Error::NotReady, "the description is not ready"),
                Some(Image { open: false, .. }) => call.object.post_error(
                    Error::NoInformation,
                    "the description was made by an app, which knows what it is",
                ),
                Some(image) => colors.infos.push((info, image.description.clone())),
            }
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, id: &ImageId) -> Option<ClientEvent> {
        clients.colors.images.remove(id);
        clients.colors.asked.remove(id);
        None
    }
}

/// It has no requests.
impl Interface for wire::WpImageDescriptionInfoV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }
}

/// Say all of `description`, which ends `info`.
fn describe(info: &wire::WpImageDescriptionInfoV1, description: &ColorDescription) {
    let millionths =
        |p: poise_math::ColorPrimaries| [p.red, p.green, p.blue, p.white].map(|c| c.to_wp_1m());
    let darkest = |nits: f32| (f64::from(nits.max(0.0)) * WP_MIN_LUMINANCE_SCALE).round() as u32;
    let nits = |nits: f32| nits.round().max(1.0) as u32;

    let [r, g, b, w] = millionths(description.primaries.chromaticities());
    info.primaries(r.0, r.1, g.0, g.1, b.0, b.1, w.0, w.1);
    if let Some(named) = description.primaries.named() {
        info.primaries_named(words::name_of(named));
    }
    match words::transfer_info(description.transfer, info.version()) {
        words::TransferInfo::Named(name) => info.tf_named(name),
        words::TransferInfo::Power(exponent) => info.tf_power(exponent),
    }
    let light = &description.luminances;
    info.luminances(
        darkest(light.min_nits),
        nits(light.max_nits),
        nits(light.reference_white_nits),
    );
    let [r, g, b, w] = millionths(description.target_primaries());
    info.target_primaries(r.0, r.1, g.0, g.1, b.0, b.1, w.0, w.1);
    let (min, max) = description.target_luminance_range();
    info.target_luminance(darkest(min), nits(max));
    if let Some(cll) = description.content_light_level.max_cll_nits {
        info.target_max_cll(cll);
    }
    if let Some(fall) = description.content_light_level.max_fall_nits {
        info.target_max_fall(fall);
    }
    info.done();
}
