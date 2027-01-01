//! The protocol's names for primaries, transfer functions and intents, and Poise's.

use poise_math::{NamedPrimaries, RenderingIntent, TransferFunction};
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::{
    Feature, Primaries, RenderIntent, TransferFunction as Transfer,
};

/// All that can be said value by value, and the two kinds of scRGB.
pub(super) const FEATURES: [Feature; 7] = [
    Feature::Parametric,
    Feature::SetPrimaries,
    Feature::SetTfPower,
    Feature::SetLuminances,
    Feature::SetMasteringDisplayPrimaries,
    Feature::ExtendedTargetVolume,
    Feature::WindowsScrgb,
];

pub(super) const PRIMARIES: [NamedPrimaries; 10] = [
    NamedPrimaries::Srgb,
    NamedPrimaries::PalM,
    NamedPrimaries::Pal,
    NamedPrimaries::Ntsc,
    NamedPrimaries::GenericFilm,
    NamedPrimaries::Bt2020,
    NamedPrimaries::Cie1931Xyz,
    NamedPrimaries::DciP3,
    NamedPrimaries::DisplayP3,
    NamedPrimaries::AdobeRgb,
];

/// The intents of a version, in the order in which they are told.
pub(super) fn intents(version: u32) -> impl Iterator<Item = RenderIntent> {
    let all = [
        RenderIntent::Perceptual,
        RenderIntent::Relative,
        RenderIntent::Saturation,
        RenderIntent::Absolute,
        RenderIntent::RelativeBpc,
        RenderIntent::AbsoluteNoAdaptation,
    ];
    let known = move |i: &RenderIntent| intent(*i, version).is_some();
    all.into_iter().filter(known)
}

/// The same for the transfer functions. Version 2 has another name for the one of sRGB.
pub(super) fn transfers(version: u32) -> impl Iterator<Item = Transfer> {
    let all = [
        Transfer::Bt1886,
        Transfer::Gamma22,
        Transfer::Gamma28,
        Transfer::ExtLinear,
        Transfer::St2084Pq,
        Transfer::Hlg,
        Transfer::CompoundPower24,
        Transfer::Srgb,
        Transfer::ExtSrgb,
    ];
    let known = move |t: &Transfer| transfer(*t, version).is_some();
    all.into_iter().filter(known)
}

pub(super) fn intent(intent: RenderIntent, version: u32) -> Option<RenderingIntent> {
    match intent {
        RenderIntent::Perceptual => Some(RenderingIntent::Perceptual),
        RenderIntent::Relative => Some(RenderingIntent::Relative),
        RenderIntent::Saturation => Some(RenderingIntent::Saturation),
        RenderIntent::Absolute => Some(RenderingIntent::Absolute),
        RenderIntent::RelativeBpc => Some(RenderingIntent::RelativeBpc),
        RenderIntent::AbsoluteNoAdaptation if version >= 2 => {
            Some(RenderingIntent::AbsoluteNoAdaptation)
        }
        _ => None,
    }
}

pub(super) fn primaries(name: Primaries) -> Option<NamedPrimaries> {
    PRIMARIES.into_iter().find(|ours| name_of(*ours) == name)
}

pub(super) const fn name_of(primaries: NamedPrimaries) -> Primaries {
    match primaries {
        NamedPrimaries::Srgb => Primaries::Srgb,
        NamedPrimaries::PalM => Primaries::PalM,
        NamedPrimaries::Pal => Primaries::Pal,
        NamedPrimaries::Ntsc => Primaries::Ntsc,
        NamedPrimaries::GenericFilm => Primaries::GenericFilm,
        NamedPrimaries::Bt2020 => Primaries::Bt2020,
        NamedPrimaries::Cie1931Xyz => Primaries::Cie1931Xyz,
        NamedPrimaries::DciP3 => Primaries::DciP3,
        NamedPrimaries::DisplayP3 => Primaries::DisplayP3,
        NamedPrimaries::AdobeRgb => Primaries::AdobeRgb,
    }
}

pub(super) fn transfer(name: Transfer, version: u32) -> Option<TransferFunction> {
    match name {
        Transfer::Bt1886 => Some(TransferFunction::Bt1886),
        Transfer::Gamma22 => Some(TransferFunction::Gamma22),
        Transfer::Gamma28 => Some(TransferFunction::Gamma28),
        Transfer::ExtLinear => Some(TransferFunction::ExtendedLinear),
        Transfer::St2084Pq => Some(TransferFunction::St2084Pq),
        Transfer::Hlg => Some(TransferFunction::Hlg),
        Transfer::Srgb | Transfer::ExtSrgb if version < 2 => Some(TransferFunction::Srgb),
        Transfer::CompoundPower24 if version >= 2 => Some(TransferFunction::Srgb),
        _ => None,
    }
}

/// How an app hears of a transfer function.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TransferInfo {
    Named(Transfer),
    /// The exponent, in ten thousandths.
    Power(u32),
}

pub(super) fn transfer_info(transfer: TransferFunction, version: u32) -> TransferInfo {
    TransferInfo::Named(match transfer {
        TransferFunction::Srgb if version >= 2 => Transfer::CompoundPower24,
        TransferFunction::Srgb => Transfer::Srgb,
        TransferFunction::Gamma22 => Transfer::Gamma22,
        TransferFunction::Gamma28 => Transfer::Gamma28,
        TransferFunction::Bt1886 => Transfer::Bt1886,
        TransferFunction::St2084Pq => Transfer::St2084Pq,
        TransferFunction::Hlg => Transfer::Hlg,
        TransferFunction::ExtendedLinear => Transfer::ExtLinear,
        TransferFunction::Power(exponent) => {
            let exponent = f64::from(exponent.clamp(1.0, 10.0)) * 10_000.0;
            return TransferInfo::Power(exponent.round() as u32);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_is_offered_comes_back_as_itself() {
        for ours in PRIMARIES {
            assert_eq!(primaries(name_of(ours)), Some(ours));
        }
        for version in [1, 2] {
            for name in transfers(version).filter(|t| *t != Transfer::ExtSrgb) {
                let ours = transfer(name, version).expect("offered");
                let told = transfer_info(ours, version);
                assert_eq!(told, TransferInfo::Named(name), "{version}");
            }
        }
    }

    #[test]
    fn a_power_is_told_in_ten_thousandths() {
        let told = |exponent| transfer_info(TransferFunction::Power(exponent), 2);
        assert_eq!(told(2.4), TransferInfo::Power(24_000));
        assert_eq!(told(0.1), TransferInfo::Power(10_000));
    }
}
