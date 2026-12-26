//! The protocol's names for primaries, transfer functions and intents, and Poise's.

use poise_math::{
    ColorDescription, NamedPrimaries, RenderingIntent, TransferFunction, WP_MIN_LUMINANCE_SCALE,
};
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::{
    Feature, Primaries as WpPrimaries, RenderIntent as WpRenderIntent, TransferFunction as WpTf,
    WpColorManagerV1,
};
use wayland_server::Resource;

use wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::WpImageDescriptionInfoV1;

pub(super) fn advertise_manager_capabilities(manager: &WpColorManagerV1) {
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

pub(super) fn wp_intent_to_domain(intent: WpRenderIntent, version: u32) -> Option<RenderingIntent> {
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

pub(super) fn wp_primaries_to_domain(prim: WpPrimaries) -> Option<NamedPrimaries> {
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

pub(super) fn wp_tf_to_domain(tf: WpTf, version: u32) -> Option<TransferFunction> {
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

pub(super) fn emit_description_info(info: &WpImageDescriptionInfoV1, desc: &ColorDescription) {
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
