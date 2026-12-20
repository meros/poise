//! Server implementation of `wp-color-management-v1` (version 2).
//!
//! Enables Wayland clients (browsers, video players, games, Vulkan/EGL apps) to:
//! - Inspect each output's colorimetric & HDR10 capabilities (`wp_color_management_output_v1`),
//! - Observe the compositor's preferred color encoding per surface
//!   (`wp_color_management_surface_feedback_v1`),
//! - Construct parametric HDR10 / Display-P3 / BT.2020 / Windows-scRGB image descriptions
//!   (`wp_image_description_creator_params_v1`, `create_windows_scrgb`),
//! - Attach double-buffered `ColorDescription` + `RenderingIntent` to `wl_surface`s so Plane 4
//!   (Vulkan 1.3 and GLES3) composites mixed SDR/HDR/wide-gamut content in linear `F16` light.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use poise_math::{
    Chromaticity, ColorDescription, ColorPrimaries, ContentLightLevel, LuminanceRange,
    MasteringDisplayMetadata, NamedPrimaries, PrimariesSpec, RenderingIntent, TransferFunction,
    WP_MIN_LUMINANCE_SCALE,
};
use smithay::output::Output as SmithayOutput;
use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self as cm_output, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{
        self as cm_feedback, WpColorManagementSurfaceFeedbackV1,
    },
    wp_color_management_surface_v1::{self as cm_surface, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{
        self as cm_manager, Feature, Primaries as WpPrimaries, RenderIntent as WpRenderIntent,
        TransferFunction as WpTf, WpColorManagerV1,
    },
    wp_image_description_creator_icc_v1::{self as icc_creator, WpImageDescriptionCreatorIccV1},
    wp_image_description_creator_params_v1::{
        self as params_creator, WpImageDescriptionCreatorParamsV1,
    },
    wp_image_description_info_v1::WpImageDescriptionInfoV1,
    wp_image_description_reference_v1::{self as desc_ref, WpImageDescriptionReferenceV1},
    wp_image_description_v1::{self as img_desc, WpImageDescriptionV1},
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

/// Protocol version advertised on `wp_color_manager_v1`.
pub const COLOR_MANAGEMENT_VERSION: u32 = 2;

/// Global monotonic non-zero image description identity counter (never recycled).
static NEXT_IMAGE_DESC_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_image_desc_id() -> u64 {
    NEXT_IMAGE_DESC_ID.fetch_add(1, Ordering::Relaxed)
}

/// Callback trait implemented by `PoiseState` so `ColorManagementState` can query output and
/// surface color descriptions without coupling the protocol module to compositor internals.
pub trait ColorManagementHandler: Sized {
    fn color_management_state(&mut self) -> &mut ColorManagementState;

    /// Current colorimetric description of a Wayland output (`None` if output was removed).
    fn output_color_description(&self, output_name: &str) -> Option<ColorDescription>;

    /// Compositor's preferred color description for `surface` (typically the active output's).
    fn preferred_surface_color_description(&self, surface: &WlSurface) -> ColorDescription;
}

/// Double-buffered per-surface color management state stored in Smithay's surface `data_map`.
#[derive(Debug, Default)]
pub struct SurfaceColorSlot(Mutex<SurfaceColorInner>);

#[derive(Debug)]
struct SurfaceColorInner {
    has_object: bool,
    pending: Option<(Option<ColorDescription>, RenderingIntent)>,
    committed: (Option<ColorDescription>, RenderingIntent),
}

impl Default for SurfaceColorInner {
    fn default() -> Self {
        Self {
            has_object: false,
            pending: None,
            committed: (None, RenderingIntent::Perceptual),
        }
    }
}

fn with_surface_slot<R>(surface: &WlSurface, f: impl FnOnce(&mut SurfaceColorInner) -> R) -> R {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(SurfaceColorSlot::default);
        let slot = states
            .data_map
            .get::<SurfaceColorSlot>()
            .expect("just inserted");
        let mut guard = slot.0.lock().expect("surface color lock");
        f(&mut guard)
    })
}

/// Apply pending `wp_color_management_surface_v1` state on `wl_surface.commit`.
///
/// Returns `Some((description, intent))` when a surface has color-management state attached or
/// updated, so `PoiseState` can forward it into `poise-scene`'s `SurfaceStore`.
#[must_use]
pub fn commit_surface_color_description(
    surface: &WlSurface,
) -> Option<(Option<ColorDescription>, RenderingIntent)> {
    with_states(surface, |states| {
        let slot = states.data_map.get::<SurfaceColorSlot>()?;
        let mut guard = slot.0.lock().ok()?;
        if let Some(pending) = guard.pending.take() {
            guard.committed = pending;
        }
        Some(guard.committed.clone())
    })
}

/// Immutable user data backing a `wp_image_description_v1` resource.
#[derive(Debug, Clone)]
pub struct ImageDescriptionData {
    pub id: u64,
    pub ready: bool,
    pub allow_get_information: bool,
    pub description: Option<ColorDescription>,
}

/// User data backing a `wp_image_description_reference_v1` resource.
#[derive(Debug, Clone)]
pub struct ImageDescriptionRefData {
    pub id: u64,
    pub allow_get_information: bool,
    pub description: ColorDescription,
}

/// Mutable builder state backing a `wp_image_description_creator_params_v1` resource.
#[derive(Debug, Default)]
pub struct ParamsCreatorData {
    inner: Mutex<ParamsBuilder>,
}

#[derive(Debug, Default)]
struct ParamsBuilder {
    primaries: Option<PrimariesSpec>,
    transfer: Option<TransferFunction>,
    luminances: Option<LuminanceRange>,
    mastering_primaries: Option<ColorPrimaries>,
    mastering_luminance: Option<(f32, f32)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

/// User data backing `wp_color_management_output_v1`.
#[derive(Debug, Clone)]
pub struct ColorOutputData {
    pub output_name: Option<String>,
    pub wl_output: Weak<WlOutput>,
}

/// User data backing `wp_color_management_surface_v1`.
#[derive(Debug, Clone)]
pub struct ColorSurfaceData {
    pub surface: Weak<WlSurface>,
}

/// User data backing `wp_color_management_surface_feedback_v1`.
#[derive(Debug, Clone)]
pub struct ColorFeedbackData {
    pub surface: Weak<WlSurface>,
    pub last_identity: Arc<Mutex<u64>>,
}

/// Server global state for `wp_color_manager_v1`.
pub struct ColorManagementState {
    _global: GlobalId,
    /// Active `wp_color_management_output_v1` handles keyed by Wayland output name.
    output_handles: HashMap<String, Vec<Weak<WpColorManagementOutputV1>>>,
    /// Active `wp_color_management_surface_feedback_v1` handles keyed by `WlSurface` `ObjectId`.
    feedback_handles: HashMap<ObjectId, Vec<Weak<WpColorManagementSurfaceFeedbackV1>>>,
    /// Stable monotonic image description identity per output name (bumped when output changes).
    output_identities: HashMap<String, u64>,
    /// Deferred `wp_image_description_info_v1` objects awaiting emission + destructor `done`.
    ///
    /// Deferred past the creating `get_information` dispatch callback because `done` is a
    /// destructor event and `wayland-backend` attaches the child object's user data right after
    /// the request callback returns.
    pending_infos: Vec<(WpImageDescriptionInfoV1, Option<ColorDescription>)>,
}

impl ColorManagementState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: ColorManagementHandler
            + GlobalDispatch<WpColorManagerV1, ()>
            + Dispatch<WpColorManagerV1, ()>
            + Dispatch<WpColorManagementOutputV1, ColorOutputData>
            + Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData>
            + Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData>
            + Dispatch<WpImageDescriptionCreatorIccV1, ()>
            + Dispatch<WpImageDescriptionCreatorParamsV1, ParamsCreatorData>
            + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
            + Dispatch<WpImageDescriptionInfoV1, ()>
            + Dispatch<WpImageDescriptionReferenceV1, ImageDescriptionRefData>
            + 'static,
    {
        let global = display.create_global::<D, WpColorManagerV1, _>(COLOR_MANAGEMENT_VERSION, ());
        Self {
            _global: global,
            output_handles: HashMap::new(),
            feedback_handles: HashMap::new(),
            output_identities: HashMap::new(),
            pending_infos: Vec::new(),
        }
    }

    /// Emit all queued `wp_image_description_info_v1` payloads + destructor `done` events.
    ///
    /// Call once after `display.dispatch_clients(...)` (before `flush_clients`).
    pub fn flush_pending_infos(&mut self) {
        if self.pending_infos.is_empty() {
            return;
        }
        let queued = std::mem::take(&mut self.pending_infos);
        for (info, desc) in queued {
            if !info.is_alive() {
                continue;
            }
            if let Some(color_desc) = desc {
                emit_description_info(&info, &color_desc);
            } else {
                info.done();
            }
        }
    }

    /// Return (or allocate) the current monotonic identity for `output_name`.
    pub fn identity_for_output(&mut self, output_name: &str) -> u64 {
        *self
            .output_identities
            .entry(output_name.to_string())
            .or_insert_with(alloc_image_desc_id)
    }

    /// Notify bound `wp_color_management_output_v1` and surface feedback clients that an output's
    /// color description changed (e.g., SDR <-> HDR10 toggle).
    pub fn notify_output_color_changed(&mut self, output_name: &str) -> u64 {
        let new_id = alloc_image_desc_id();
        self.output_identities
            .insert(output_name.to_string(), new_id);

        if let Some(list) = self.output_handles.get_mut(output_name) {
            list.retain(|weak| {
                if let Ok(res) = weak.upgrade() {
                    res.image_description_changed();
                    true
                } else {
                    false
                }
            });
        }

        for list in self.feedback_handles.values_mut() {
            list.retain(|weak| {
                if let Ok(res) = weak.upgrade() {
                    send_preferred_changed(&res, new_id);
                    true
                } else {
                    false
                }
            });
        }
        new_id
    }

    /// Notify feedback objects on one specific `wl_surface` that its preferred image description
    /// changed (e.g., when a window moves from an SDR monitor to an HDR10 monitor).
    pub fn notify_surface_preferred_changed(&mut self, surface_id: &ObjectId, identity: u64) {
        if let Some(list) = self.feedback_handles.get_mut(surface_id) {
            list.retain(|weak| {
                if let Ok(res) = weak.upgrade() {
                    send_preferred_changed(&res, identity);
                    true
                } else {
                    false
                }
            });
        }
    }

    /// Mark an output as removed so future `get_image_description` requests fail with `no_output`.
    pub fn remove_output(&mut self, output_name: &str) {
        self.output_handles.remove(output_name);
        self.output_identities.remove(output_name);
    }
}

fn send_ready(desc: &WpImageDescriptionV1, id: u64) {
    if desc.version() >= 2 {
        desc.ready2((id >> 32) as u32, (id & 0xFFFF_FFFF) as u32);
    } else {
        desc.ready((id & 0xFFFF_FFFF).max(1) as u32);
    }
}

fn send_preferred_changed(fb: &WpColorManagementSurfaceFeedbackV1, id: u64) {
    if fb.version() >= 2 {
        fb.preferred_changed2((id >> 32) as u32, (id & 0xFFFF_FFFF) as u32);
    } else {
        fb.preferred_changed((id & 0xFFFF_FFFF).max(1) as u32);
    }
}

fn advertise_manager_capabilities(manager: &WpColorManagerV1) {
    let ver = manager.version();

    // Rendering intents.
    for intent in [
        WpRenderIntent::Perceptual,
        WpRenderIntent::Relative,
        WpRenderIntent::Saturation,
        WpRenderIntent::Absolute,
        WpRenderIntent::RelativeBpc,
    ] {
        manager.supported_intent(intent);
    }
    if ver >= 2 {
        manager.supported_intent(WpRenderIntent::AbsoluteNoAdaptation);
    }

    // Supported features (full parametric + HDR metadata + Windows-scRGB).
    for feat in [
        Feature::Parametric,
        Feature::SetPrimaries,
        Feature::SetTfPower,
        Feature::SetLuminances,
        Feature::SetMasteringDisplayPrimaries,
        Feature::ExtendedTargetVolume,
        Feature::WindowsScrgb,
    ] {
        manager.supported_feature(feat);
    }

    // Supported named transfer functions (strictly avoiding deprecated enums on v2+).
    for tf in [
        WpTf::Bt1886,
        WpTf::Gamma22,
        WpTf::Gamma28,
        WpTf::ExtLinear,
        WpTf::St2084Pq,
        WpTf::Hlg,
    ] {
        manager.supported_tf_named(tf);
    }
    if ver >= 2 {
        manager.supported_tf_named(WpTf::CompoundPower24);
    } else {
        manager.supported_tf_named(WpTf::Srgb);
        manager.supported_tf_named(WpTf::ExtSrgb);
    }

    // Supported named primaries.
    for prim in [
        WpPrimaries::Srgb,
        WpPrimaries::PalM,
        WpPrimaries::Pal,
        WpPrimaries::Ntsc,
        WpPrimaries::GenericFilm,
        WpPrimaries::Bt2020,
        WpPrimaries::Cie1931Xyz,
        WpPrimaries::DciP3,
        WpPrimaries::DisplayP3,
        WpPrimaries::AdobeRgb,
    ] {
        manager.supported_primaries_named(prim);
    }

    manager.done();
}

fn wp_intent_to_domain(intent: WpRenderIntent, version: u32) -> Option<RenderingIntent> {
    match intent {
        WpRenderIntent::Perceptual => Some(RenderingIntent::Perceptual),
        WpRenderIntent::Relative => Some(RenderingIntent::Relative),
        WpRenderIntent::Saturation => Some(RenderingIntent::Saturation),
        WpRenderIntent::Absolute => Some(RenderingIntent::Absolute),
        WpRenderIntent::RelativeBpc => Some(RenderingIntent::RelativeBpc),
        WpRenderIntent::AbsoluteNoAdaptation if version >= 2 => {
            Some(RenderingIntent::AbsoluteNoAdaptation)
        }
        _ => None,
    }
}

fn wp_primaries_to_domain(prim: WpPrimaries) -> Option<NamedPrimaries> {
    match prim {
        WpPrimaries::Srgb => Some(NamedPrimaries::Srgb),
        WpPrimaries::PalM => Some(NamedPrimaries::PalM),
        WpPrimaries::Pal => Some(NamedPrimaries::Pal),
        WpPrimaries::Ntsc => Some(NamedPrimaries::Ntsc),
        WpPrimaries::GenericFilm => Some(NamedPrimaries::GenericFilm),
        WpPrimaries::Bt2020 => Some(NamedPrimaries::Bt2020),
        WpPrimaries::Cie1931Xyz => Some(NamedPrimaries::Cie1931Xyz),
        WpPrimaries::DciP3 => Some(NamedPrimaries::DciP3),
        WpPrimaries::DisplayP3 => Some(NamedPrimaries::DisplayP3),
        WpPrimaries::AdobeRgb => Some(NamedPrimaries::AdobeRgb),
        _ => None,
    }
}

fn domain_primaries_to_wp(prim: NamedPrimaries) -> WpPrimaries {
    match prim {
        NamedPrimaries::Srgb => WpPrimaries::Srgb,
        NamedPrimaries::PalM => WpPrimaries::PalM,
        NamedPrimaries::Pal => WpPrimaries::Pal,
        NamedPrimaries::Ntsc => WpPrimaries::Ntsc,
        NamedPrimaries::GenericFilm => WpPrimaries::GenericFilm,
        NamedPrimaries::Bt2020 => WpPrimaries::Bt2020,
        NamedPrimaries::Cie1931Xyz => WpPrimaries::Cie1931Xyz,
        NamedPrimaries::DciP3 => WpPrimaries::DciP3,
        NamedPrimaries::DisplayP3 => WpPrimaries::DisplayP3,
        NamedPrimaries::AdobeRgb => WpPrimaries::AdobeRgb,
    }
}

fn wp_tf_to_domain(tf: WpTf, version: u32) -> Option<TransferFunction> {
    match tf {
        WpTf::Bt1886 => Some(TransferFunction::Bt1886),
        WpTf::Gamma22 => Some(TransferFunction::Gamma22),
        WpTf::Gamma28 => Some(TransferFunction::Gamma28),
        WpTf::ExtLinear => Some(TransferFunction::ExtendedLinear),
        WpTf::St2084Pq => Some(TransferFunction::St2084Pq),
        WpTf::Hlg => Some(TransferFunction::Hlg),
        WpTf::Srgb | WpTf::ExtSrgb if version < 2 => Some(TransferFunction::Srgb),
        WpTf::CompoundPower24 if version >= 2 => Some(TransferFunction::Srgb),
        _ => None,
    }
}

fn emit_description_info(info: &WpImageDescriptionInfoV1, desc: &ColorDescription) {
    let prim = desc.primaries.chromaticities();
    let (rx, ry) = prim.red.to_wp_1m();
    let (gx, gy) = prim.green.to_wp_1m();
    let (bx, by) = prim.blue.to_wp_1m();
    let (wx, wy) = prim.white.to_wp_1m();
    info.primaries(rx, ry, gx, gy, bx, by, wx, wy);

    if let Some(named) = desc.primaries.named() {
        info.primaries_named(domain_primaries_to_wp(named));
    }

    match desc.transfer {
        TransferFunction::Srgb => {
            if info.version() >= 2 {
                info.tf_named(WpTf::CompoundPower24);
            } else {
                info.tf_named(WpTf::Srgb);
            }
        }
        TransferFunction::Gamma22 => info.tf_named(WpTf::Gamma22),
        TransferFunction::Gamma28 => info.tf_named(WpTf::Gamma28),
        TransferFunction::Bt1886 => info.tf_named(WpTf::Bt1886),
        TransferFunction::St2084Pq => info.tf_named(WpTf::St2084Pq),
        TransferFunction::Hlg => info.tf_named(WpTf::Hlg),
        TransferFunction::ExtendedLinear => info.tf_named(WpTf::ExtLinear),
        TransferFunction::Power(exp) => {
            info.tf_power((f64::from(exp.clamp(1.0, 10.0)) * 10_000.0).round() as u32);
        }
    }

    let min_lum_u32 =
        (f64::from(desc.luminances.min_nits.max(0.0)) * WP_MIN_LUMINANCE_SCALE).round() as u32;
    let max_lum_u32 = desc.luminances.max_nits.round().max(1.0) as u32;
    let ref_lum_u32 = desc.luminances.reference_white_nits.round().max(1.0) as u32;
    info.luminances(min_lum_u32, max_lum_u32, ref_lum_u32);

    let tp = desc.target_primaries();
    let (trx, try_) = tp.red.to_wp_1m();
    let (tgx, tgy) = tp.green.to_wp_1m();
    let (tbx, tby) = tp.blue.to_wp_1m();
    let (twx, twy) = tp.white.to_wp_1m();
    info.target_primaries(trx, try_, tgx, tgy, tbx, tby, twx, twy);

    let (tmin, tmax) = desc.target_luminance_range();
    info.target_luminance(
        (f64::from(tmin.max(0.0)) * WP_MIN_LUMINANCE_SCALE).round() as u32,
        tmax.round().max(1.0) as u32,
    );

    if let Some(cll) = desc.content_light_level.max_cll_nits {
        info.target_max_cll(cll);
    }
    if let Some(fall) = desc.content_light_level.max_fall_nits {
        info.target_max_fall(fall);
    }

    info.done();
}

// ---------------------------------------------------------------------------
// GlobalDispatch & Dispatch implementations
// ---------------------------------------------------------------------------

impl<D> GlobalDispatch<WpColorManagerV1, (), D> for ColorManagementState
where
    D: ColorManagementHandler
        + GlobalDispatch<WpColorManagerV1, ()>
        + Dispatch<WpColorManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager = data_init.init(resource, ());
        advertise_manager_capabilities(&manager);
    }
}

impl<D> Dispatch<WpColorManagerV1, (), D> for ColorManagementState
where
    D: ColorManagementHandler
        + Dispatch<WpColorManagerV1, ()>
        + Dispatch<WpColorManagementOutputV1, ColorOutputData>
        + Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData>
        + Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData>
        + Dispatch<WpImageDescriptionCreatorIccV1, ()>
        + Dispatch<WpImageDescriptionCreatorParamsV1, ParamsCreatorData>
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + Dispatch<WpImageDescriptionReferenceV1, ImageDescriptionRefData>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        resource: &WpColorManagerV1,
        request: cm_manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            cm_manager::Request::Destroy => {}
            cm_manager::Request::GetOutput { id, output } => {
                let output_name = SmithayOutput::from_resource(&output).map(|o| o.name());
                let cm_out = data_init.init(
                    id,
                    ColorOutputData {
                        output_name: output_name.clone(),
                        wl_output: output.downgrade(),
                    },
                );
                if let Some(name) = output_name {
                    state
                        .color_management_state()
                        .output_handles
                        .entry(name)
                        .or_default()
                        .push(cm_out.downgrade());
                }
            }
            cm_manager::Request::GetSurface { id, surface } => {
                let already_exists =
                    with_surface_slot(&surface, |s| std::mem::replace(&mut s.has_object, true));
                if already_exists {
                    resource.post_error(
                        cm_manager::Error::SurfaceExists,
                        "wl_surface already has a wp_color_management_surface_v1",
                    );
                    return;
                }
                data_init.init(
                    id,
                    ColorSurfaceData {
                        surface: surface.downgrade(),
                    },
                );
            }
            cm_manager::Request::GetSurfaceFeedback { id, surface } => {
                let surf_obj = surface.id();
                let fb = data_init.init(
                    id,
                    ColorFeedbackData {
                        surface: surface.downgrade(),
                        last_identity: Arc::new(Mutex::new(0)),
                    },
                );
                state
                    .color_management_state()
                    .feedback_handles
                    .entry(surf_obj)
                    .or_default()
                    .push(fb.downgrade());
            }
            cm_manager::Request::CreateIccCreator { obj } => {
                let _ = data_init.init(obj, ());
                resource.post_error(
                    cm_manager::Error::UnsupportedFeature,
                    "ICC v2/v4 image description creator is not advertised",
                );
            }
            cm_manager::Request::CreateParametricCreator { obj } => {
                data_init.init(obj, ParamsCreatorData::default());
            }
            cm_manager::Request::CreateWindowsScrgb { image_description } => {
                let desc_id = alloc_image_desc_id();
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        id: desc_id,
                        ready: true,
                        allow_get_information: false,
                        description: Some(ColorDescription::windows_scrgb()),
                    },
                );
                send_ready(&desc, desc_id);
            }
            cm_manager::Request::GetImageDescription {
                image_description,
                reference,
            } => {
                let Some(ref_data) = reference.data::<ImageDescriptionRefData>().cloned() else {
                    let desc = data_init.init(
                        image_description,
                        ImageDescriptionData {
                            id: 0,
                            ready: false,
                            allow_get_information: false,
                            description: None,
                        },
                    );
                    desc.failed(
                        img_desc::Cause::Unsupported,
                        "invalid image description reference".to_string(),
                    );
                    return;
                };
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        id: ref_data.id,
                        ready: true,
                        allow_get_information: ref_data.allow_get_information,
                        description: Some(ref_data.description),
                    },
                );
                send_ready(&desc, ref_data.id);
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<WpColorManagementOutputV1, ColorOutputData, D> for ColorManagementState
where
    D: ColorManagementHandler
        + Dispatch<WpColorManagementOutputV1, ColorOutputData>
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        _resource: &WpColorManagementOutputV1,
        request: cm_output::Request,
        data: &ColorOutputData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            cm_output::Request::Destroy => {}
            cm_output::Request::GetImageDescription { image_description } => {
                let active_desc = data
                    .output_name
                    .as_deref()
                    .and_then(|name| state.output_color_description(name));
                match (data.output_name.as_deref(), active_desc) {
                    (Some(name), Some(color_desc)) => {
                        let id = state.color_management_state().identity_for_output(name);
                        let desc = data_init.init(
                            image_description,
                            ImageDescriptionData {
                                id,
                                ready: true,
                                allow_get_information: true,
                                description: Some(color_desc),
                            },
                        );
                        send_ready(&desc, id);
                    }
                    _ => {
                        let desc = data_init.init(
                            image_description,
                            ImageDescriptionData {
                                id: 0,
                                ready: false,
                                allow_get_information: false,
                                description: None,
                            },
                        );
                        desc.failed(
                            img_desc::Cause::NoOutput,
                            "wl_output no longer exists".to_string(),
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData, D> for ColorManagementState
where
    D: ColorManagementHandler + Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData> + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: cm_surface::Request,
        data: &ColorSurfaceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            cm_surface::Request::Destroy => {
                if let Ok(surface) = data.surface.upgrade() {
                    with_surface_slot(&surface, |s| {
                        s.has_object = false;
                        s.pending = Some((None, RenderingIntent::Perceptual));
                    });
                }
            }
            cm_surface::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Ok(surface) = data.surface.upgrade() else {
                    resource.post_error(
                        cm_surface::Error::Inert,
                        "wp_color_management_surface_v1 is inert (wl_surface destroyed)",
                    );
                    return;
                };
                let Some(desc_data) = image_description.data::<ImageDescriptionData>() else {
                    resource.post_error(
                        cm_surface::Error::ImageDescription,
                        "invalid image description",
                    );
                    return;
                };
                if !desc_data.ready || desc_data.description.is_none() {
                    resource.post_error(
                        cm_surface::Error::ImageDescription,
                        "wp_image_description_v1 is not ready",
                    );
                    return;
                }
                let Some(intent) = render_intent
                    .into_result()
                    .ok()
                    .and_then(|i| wp_intent_to_domain(i, resource.version()))
                else {
                    resource.post_error(
                        cm_surface::Error::RenderIntent,
                        "unsupported rendering intent",
                    );
                    return;
                };
                let color_desc = desc_data.description.clone();
                with_surface_slot(&surface, |s| {
                    s.pending = Some((color_desc, intent));
                });
            }
            cm_surface::Request::UnsetImageDescription => {
                let Ok(surface) = data.surface.upgrade() else {
                    resource.post_error(
                        cm_surface::Error::Inert,
                        "wp_color_management_surface_v1 is inert (wl_surface destroyed)",
                    );
                    return;
                };
                with_surface_slot(&surface, |s| {
                    s.pending = Some((None, RenderingIntent::Perceptual));
                });
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut D,
        _client: ClientId,
        _resource: &WpColorManagementSurfaceV1,
        data: &ColorSurfaceData,
    ) {
        if let Ok(surface) = data.surface.upgrade() {
            with_surface_slot(&surface, |s| {
                s.has_object = false;
                s.pending = Some((None, RenderingIntent::Perceptual));
            });
        }
    }
}

impl<D> Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData, D> for ColorManagementState
where
    D: ColorManagementHandler
        + Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData>
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        resource: &WpColorManagementSurfaceFeedbackV1,
        request: cm_feedback::Request,
        data: &ColorFeedbackData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            cm_feedback::Request::Destroy => {}
            cm_feedback::Request::GetPreferred { image_description }
            | cm_feedback::Request::GetPreferredParametric { image_description } => {
                let Ok(surface) = data.surface.upgrade() else {
                    let _ = data_init.init(
                        image_description,
                        ImageDescriptionData {
                            id: 0,
                            ready: false,
                            allow_get_information: false,
                            description: None,
                        },
                    );
                    resource.post_error(
                        cm_feedback::Error::Inert,
                        "wp_color_management_surface_feedback_v1 is inert",
                    );
                    return;
                };
                let preferred = state.preferred_surface_color_description(&surface);
                let id = alloc_image_desc_id();
                if let Ok(mut last) = data.last_identity.lock() {
                    *last = id;
                }
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        id,
                        ready: true,
                        allow_get_information: true,
                        description: Some(preferred),
                    },
                );
                send_ready(&desc, id);
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<WpImageDescriptionCreatorIccV1, (), D> for ColorManagementState
where
    D: Dispatch<WpImageDescriptionCreatorIccV1, ()>
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _resource: &WpImageDescriptionCreatorIccV1,
        request: icc_creator::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        if let icc_creator::Request::Create { image_description } = request {
            let desc = data_init.init(
                image_description,
                ImageDescriptionData {
                    id: 0,
                    ready: false,
                    allow_get_information: false,
                    description: None,
                },
            );
            desc.failed(
                img_desc::Cause::Unsupported,
                "ICC profiles are not supported".to_string(),
            );
        }
    }
}

impl<D> Dispatch<WpImageDescriptionCreatorParamsV1, ParamsCreatorData, D> for ColorManagementState
where
    D: Dispatch<WpImageDescriptionCreatorParamsV1, ParamsCreatorData>
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: params_creator::Request,
        data: &ParamsCreatorData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let mut builder = data.inner.lock().expect("params creator lock");
        let ver = resource.version();
        match request {
            params_creator::Request::SetTfNamed { tf } => {
                if builder.transfer.is_some() {
                    resource.post_error(
                        params_creator::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                let Some(parsed) = tf.into_result().ok().and_then(|t| wp_tf_to_domain(t, ver))
                else {
                    resource.post_error(
                        params_creator::Error::InvalidTf,
                        "unsupported or invalid named transfer function",
                    );
                    return;
                };
                builder.transfer = Some(parsed);
            }
            params_creator::Request::SetTfPower { eexp } => {
                if builder.transfer.is_some() {
                    resource.post_error(
                        params_creator::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                if !(10_000..=100_000).contains(&eexp) {
                    resource.post_error(
                        params_creator::Error::InvalidTf,
                        "power transfer exponent must be in [1.0, 10.0]",
                    );
                    return;
                }
                builder.transfer =
                    Some(TransferFunction::Power((f64::from(eexp) / 10_000.0) as f32));
            }
            params_creator::Request::SetPrimariesNamed { primaries } => {
                if builder.primaries.is_some() {
                    resource.post_error(params_creator::Error::AlreadySet, "primaries already set");
                    return;
                }
                let Some(named) = primaries
                    .into_result()
                    .ok()
                    .and_then(wp_primaries_to_domain)
                else {
                    resource.post_error(
                        params_creator::Error::InvalidPrimariesNamed,
                        "unsupported or invalid named primaries",
                    );
                    return;
                };
                builder.primaries = Some(PrimariesSpec::Named(named));
            }
            params_creator::Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if builder.primaries.is_some() {
                    resource.post_error(params_creator::Error::AlreadySet, "primaries already set");
                    return;
                }
                let custom = ColorPrimaries {
                    red: Chromaticity::from_wp_1m(r_x, r_y),
                    green: Chromaticity::from_wp_1m(g_x, g_y),
                    blue: Chromaticity::from_wp_1m(b_x, b_y),
                    white: Chromaticity::from_wp_1m(w_x, w_y),
                };
                builder.primaries = Some(PrimariesSpec::Custom(custom));
            }
            params_creator::Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                if builder.luminances.is_some() {
                    resource
                        .post_error(params_creator::Error::AlreadySet, "luminances already set");
                    return;
                }
                let min_nits = (f64::from(min_lum) / WP_MIN_LUMINANCE_SCALE) as f32;
                let max_nits = max_lum as f32;
                let ref_nits = reference_lum as f32;
                if max_nits <= min_nits || ref_nits <= min_nits {
                    resource.post_error(
                        params_creator::Error::InvalidLuminance,
                        "max_lum and reference_lum must be > min_lum",
                    );
                    return;
                }
                builder.luminances = Some(LuminanceRange {
                    min_nits,
                    max_nits,
                    reference_white_nits: ref_nits,
                });
            }
            params_creator::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if builder.mastering_primaries.is_some() {
                    resource.post_error(
                        params_creator::Error::AlreadySet,
                        "mastering display primaries already set",
                    );
                    return;
                }
                builder.mastering_primaries = Some(ColorPrimaries {
                    red: Chromaticity::from_wp_1m(r_x, r_y),
                    green: Chromaticity::from_wp_1m(g_x, g_y),
                    blue: Chromaticity::from_wp_1m(b_x, b_y),
                    white: Chromaticity::from_wp_1m(w_x, w_y),
                });
            }
            params_creator::Request::SetMasteringLuminance { min_lum, max_lum } => {
                if builder.mastering_luminance.is_some() {
                    resource.post_error(
                        params_creator::Error::AlreadySet,
                        "mastering luminance already set",
                    );
                    return;
                }
                let min_nits = (f64::from(min_lum) / WP_MIN_LUMINANCE_SCALE) as f32;
                let max_nits = max_lum as f32;
                if max_nits <= min_nits {
                    resource.post_error(
                        params_creator::Error::InvalidLuminance,
                        "mastering max_lum must be > min_lum",
                    );
                    return;
                }
                builder.mastering_luminance = Some((min_nits, max_nits));
            }
            params_creator::Request::SetMaxCll { max_cll } => {
                if builder.max_cll.is_some() {
                    resource.post_error(params_creator::Error::AlreadySet, "max_cll already set");
                    return;
                }
                builder.max_cll = Some(max_cll);
            }
            params_creator::Request::SetMaxFall { max_fall } => {
                if builder.max_fall.is_some() {
                    resource.post_error(params_creator::Error::AlreadySet, "max_fall already set");
                    return;
                }
                builder.max_fall = Some(max_fall);
            }
            params_creator::Request::Create { image_description } => {
                let (Some(primaries), Some(transfer)) = (builder.primaries, builder.transfer)
                else {
                    let _ = data_init.init(
                        image_description,
                        ImageDescriptionData {
                            id: 0,
                            ready: false,
                            allow_get_information: false,
                            description: None,
                        },
                    );
                    resource.post_error(
                        params_creator::Error::IncompleteSet,
                        "parametric image description requires primaries and transfer function",
                    );
                    return;
                };

                // Spec: max_fall <= max_cll whenever both are set.
                if let (Some(cll), Some(fall)) = (builder.max_cll, builder.max_fall)
                    && fall > cll
                {
                    let _ = data_init.init(
                        image_description,
                        ImageDescriptionData {
                            id: 0,
                            ready: false,
                            allow_get_information: false,
                            description: None,
                        },
                    );
                    resource.post_error(
                        params_creator::Error::InvalidLuminance,
                        "max_fall must be <= max_cll",
                    );
                    return;
                }

                // Resolve luminances with ST 2084 PQ swing rule (`max = min + 10000`).
                let mut luminances = builder
                    .luminances
                    .unwrap_or_else(|| transfer.default_luminances());
                if matches!(transfer, TransferFunction::St2084Pq) {
                    luminances.max_nits = luminances.min_nits + 10_000.0;
                }

                let mastering_display = if builder.mastering_primaries.is_some()
                    || builder.mastering_luminance.is_some()
                {
                    let (min_l, max_l) = builder
                        .mastering_luminance
                        .unwrap_or((luminances.min_nits, luminances.max_nits));
                    Some(MasteringDisplayMetadata {
                        primaries: builder
                            .mastering_primaries
                            .unwrap_or_else(|| primaries.chromaticities()),
                        min_luminance_nits: min_l,
                        max_luminance_nits: max_l,
                    })
                } else {
                    None
                };

                // Spec v1 check: max_cll / max_fall within mastering luminance range.
                if ver == 1 {
                    let (min_l, max_l) = mastering_display
                        .map_or((luminances.min_nits, luminances.max_nits), |m| {
                            (m.min_luminance_nits, m.max_luminance_nits)
                        });
                    for level in [builder.max_cll, builder.max_fall].into_iter().flatten() {
                        let lvl = level as f32;
                        if lvl <= min_l || lvl > max_l {
                            let _ = data_init.init(
                                image_description,
                                ImageDescriptionData {
                                    id: 0,
                                    ready: false,
                                    allow_get_information: false,
                                    description: None,
                                },
                            );
                            resource.post_error(
                                params_creator::Error::InvalidLuminance,
                                "v1 max_cll/max_fall outside mastering luminance range",
                            );
                            return;
                        }
                    }
                }

                // Graceful failure if custom primaries are degenerate.
                if !primaries.chromaticities().is_valid()
                    || mastering_display.is_some_and(|m| !m.primaries.is_valid())
                {
                    let desc = data_init.init(
                        image_description,
                        ImageDescriptionData {
                            id: 0,
                            ready: false,
                            allow_get_information: false,
                            description: None,
                        },
                    );
                    desc.failed(
                        img_desc::Cause::Unsupported,
                        "degenerate chromaticity primaries".to_string(),
                    );
                    return;
                }

                let color_desc = ColorDescription {
                    primaries,
                    transfer,
                    luminances,
                    mastering_display,
                    content_light_level: ContentLightLevel {
                        max_cll_nits: builder.max_cll,
                        max_fall_nits: builder.max_fall,
                    },
                    windows_scrgb: false,
                };
                let id = alloc_image_desc_id();
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        id,
                        ready: true,
                        allow_get_information: false,
                        description: Some(color_desc),
                    },
                );
                send_ready(&desc, id);
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<WpImageDescriptionV1, ImageDescriptionData, D> for ColorManagementState
where
    D: ColorManagementHandler
        + Dispatch<WpImageDescriptionV1, ImageDescriptionData>
        + Dispatch<WpImageDescriptionInfoV1, ()>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: img_desc::Request,
        data: &ImageDescriptionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            img_desc::Request::Destroy => {}
            img_desc::Request::GetInformation { information } => {
                if !data.ready {
                    let _ = data_init.init(information, ());
                    resource.post_error(
                        img_desc::Error::NotReady,
                        "get_information called on non-ready image description",
                    );
                    return;
                }
                if !data.allow_get_information {
                    let _ = data_init.init(information, ());
                    resource.post_error(
                        img_desc::Error::NoInformation,
                        "get_information is not allowed on client-created image descriptions",
                    );
                    return;
                }
                let info = data_init.init(information, ());
                state
                    .color_management_state()
                    .pending_infos
                    .push((info, data.description.clone()));
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<WpImageDescriptionInfoV1, (), D> for ColorManagementState
where
    D: Dispatch<WpImageDescriptionInfoV1, ()> + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
    }
}

impl<D> Dispatch<WpImageDescriptionReferenceV1, ImageDescriptionRefData, D> for ColorManagementState
where
    D: Dispatch<WpImageDescriptionReferenceV1, ImageDescriptionRefData> + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _resource: &WpImageDescriptionReferenceV1,
        request: desc_ref::Request,
        _data: &ImageDescriptionRefData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        let _ = request;
    }
}

/// Delegate `wp-color-management-v1` dispatch to [`ColorManagementState`].
#[macro_export]
macro_rules! delegate_color_management {
    ($ty:ty) => {
        wayland_server::delegate_global_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::WpColorManagerV1: ()
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::WpColorManagerV1: ()
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_color_management_output_v1::WpColorManagementOutputV1:
                $crate::protocols::color_management::ColorOutputData
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_color_management_surface_v1::WpColorManagementSurfaceV1:
                $crate::protocols::color_management::ColorSurfaceData
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1:
                $crate::protocols::color_management::ColorFeedbackData
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1: ()
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1:
                $crate::protocols::color_management::ParamsCreatorData
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_image_description_v1::WpImageDescriptionV1:
                $crate::protocols::color_management::ImageDescriptionData
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::WpImageDescriptionInfoV1: ()
        ] => $crate::protocols::color_management::ColorManagementState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::color_management::v1::server::wp_image_description_reference_v1::WpImageDescriptionReferenceV1:
                $crate::protocols::color_management::ImageDescriptionRefData
        ] => $crate::protocols::color_management::ColorManagementState);
    };
}
