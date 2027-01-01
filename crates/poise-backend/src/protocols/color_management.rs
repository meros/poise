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

mod params;
mod words;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use poise_math::{ColorDescription, RenderingIntent};
use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::color_management::v1::server::wp_color_management_output_v1::{
    self as cm_output, WpColorManagementOutputV1,
};
use wayland_protocols::wp::color_management::v1::server::wp_color_management_surface_v1::{
    self as cm_surface, WpColorManagementSurfaceV1,
};
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::{
    self as cm_manager, WpColorManagerV1,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_icc_v1::{
    self as icc_creator, WpImageDescriptionCreatorIccV1,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_reference_v1::{
    self as desc_ref, WpImageDescriptionReferenceV1,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_v1::{
    self as img_desc, WpImageDescriptionV1,
};
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_surface_feedback_v1::{
        self as cm_feedback, WpColorManagementSurfaceFeedbackV1,
    },
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_info_v1::WpImageDescriptionInfoV1,
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

use words::{advertise_manager_capabilities, emit_description_info, wp_intent_to_domain};

pub use params::ParamsCreatorData;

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
    /// Of the screen that an app means. `None`: it is gone.
    fn output_name(&self, output: &WlOutput) -> Option<String>;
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
                let output_name = state.output_name(&output);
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
