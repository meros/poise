//! An image description that a client puts together value by value.

use std::sync::Mutex;

use poise_math::{
    Chromaticity, ColorDescription, ColorPrimaries, ContentLightLevel, LuminanceRange,
    MasteringDisplayMetadata, PrimariesSpec, TransferFunction, WP_MIN_LUMINANCE_SCALE,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_v1::{
    self as img_desc, WpImageDescriptionV1,
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};

use wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_params_v1::{
    self as params_creator, WpImageDescriptionCreatorParamsV1,
};

use super::words::{wp_primaries_to_domain, wp_tf_to_domain};
use super::{ImageDescriptionData, alloc_image_desc_id, send_ready};

pub(super) use crate::protocols::color_management::ColorManagementState;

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
