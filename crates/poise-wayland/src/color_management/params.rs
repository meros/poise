//! Colours that an app describes value by value, and what it can get wrong in them.

use poise_math::{
    Chromaticity, ColorDescription, ColorPrimaries, ContentLightLevel, LuminanceRange,
    MasteringDisplayMetadata, NamedPrimaries, PrimariesSpec, TransferFunction,
    WP_MIN_LUMINANCE_SCALE,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_params_v1::Error;

/// A mistake that closes the app, and why.
pub(super) type Wrong = (Error, &'static str);

/// What an app said so far. Each can be said once.
#[derive(Debug, Default)]
pub(crate) struct Params {
    primaries: Option<PrimariesSpec>,
    transfer: Option<TransferFunction>,
    luminances: Option<LuminanceRange>,
    mastering_primaries: Option<ColorPrimaries>,
    mastering_luminance: Option<(f32, f32)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

/// That it was said twice goes before that it is wrong.
fn put<T>(
    slot: &mut Option<T>,
    twice: &'static str,
    value: impl FnOnce() -> Result<T, Wrong>,
) -> Result<(), Wrong> {
    if slot.is_some() {
        return Err((Error::AlreadySet, twice));
    }
    *slot = Some(value()?);
    Ok(())
}

/// x and y of red, green, blue and white, in millionths.
fn primaries_of(said: [i32; 8]) -> ColorPrimaries {
    let [rx, ry, gx, gy, bx, by, wx, wy] = said;
    ColorPrimaries {
        red: Chromaticity::from_wp_1m(rx, ry),
        green: Chromaticity::from_wp_1m(gx, gy),
        blue: Chromaticity::from_wp_1m(bx, by),
        white: Chromaticity::from_wp_1m(wx, wy),
    }
}

/// The darkest light comes in ten thousandths of a nit.
fn darkest(min: u32) -> f32 {
    (f64::from(min) / WP_MIN_LUMINANCE_SCALE) as f32
}

impl Params {
    /// `None`: a name that is not offered.
    pub(super) fn set_transfer(&mut self, named: Option<TransferFunction>) -> Result<(), Wrong> {
        put(&mut self.transfer, "the transfer function twice", || {
            named.ok_or((Error::InvalidTf, "this transfer function is not offered"))
        })
    }

    /// `exponent` in ten thousandths.
    pub(super) fn set_power(&mut self, exponent: u32) -> Result<(), Wrong> {
        put(&mut self.transfer, "the transfer function twice", || {
            if !(10_000..=100_000).contains(&exponent) {
                return Err((Error::InvalidTf, "the exponent is not between 1 and 10"));
            }
            let exponent = (f64::from(exponent) / 10_000.0) as f32;
            Ok(TransferFunction::Power(exponent))
        })
    }

    /// `None`: a name that is not offered.
    pub(super) fn set_named_primaries(
        &mut self,
        named: Option<NamedPrimaries>,
    ) -> Result<(), Wrong> {
        put(&mut self.primaries, "the primaries twice", || {
            let wrong = "these primaries are not offered";
            let named = named.ok_or((Error::InvalidPrimariesNamed, wrong))?;
            Ok(PrimariesSpec::Named(named))
        })
    }

    pub(super) fn set_primaries(&mut self, said: [i32; 8]) -> Result<(), Wrong> {
        put(&mut self.primaries, "the primaries twice", || {
            Ok(PrimariesSpec::Custom(primaries_of(said)))
        })
    }

    pub(super) fn set_luminances(
        &mut self,
        min: u32,
        max: u32,
        reference: u32,
    ) -> Result<(), Wrong> {
        put(&mut self.luminances, "the luminances twice", || {
            let range = LuminanceRange {
                min_nits: darkest(min),
                max_nits: max as f32,
                reference_white_nits: reference as f32,
            };
            if range.max_nits <= range.min_nits || range.reference_white_nits <= range.min_nits {
                let wrong = "the most and the reference are not above the least";
                return Err((Error::InvalidLuminance, wrong));
            }
            Ok(range)
        })
    }

    pub(super) fn set_mastering_primaries(&mut self, said: [i32; 8]) -> Result<(), Wrong> {
        let twice = "the primaries of the mastering display twice";
        put(&mut self.mastering_primaries, twice, || {
            Ok(primaries_of(said))
        })
    }

    pub(super) fn set_mastering_luminance(&mut self, min: u32, max: u32) -> Result<(), Wrong> {
        let twice = "the luminance of the mastering display twice";
        put(&mut self.mastering_luminance, twice, || {
            let (min, max) = (darkest(min), max as f32);
            if max <= min {
                let wrong = "the most of the mastering display is not above its least";
                return Err((Error::InvalidLuminance, wrong));
            }
            Ok((min, max))
        })
    }

    pub(super) fn set_max_cll(&mut self, nits: u32) -> Result<(), Wrong> {
        put(&mut self.max_cll, "max_cll twice", || Ok(nits))
    }

    pub(super) fn set_max_fall(&mut self, nits: u32) -> Result<(), Wrong> {
        put(&mut self.max_fall, "max_fall twice", || Ok(nits))
    }

    /// All is said, in `version` of the protocol. `None`: it is no mistake, but there are no such
    /// colours.
    pub(super) fn finish(self, version: u32) -> Result<Option<ColorDescription>, Wrong> {
        let (Some(primaries), Some(transfer)) = (self.primaries, self.transfer) else {
            let wrong = "the primaries or the transfer function are missing";
            return Err((Error::IncompleteSet, wrong));
        };
        if let (Some(cll), Some(fall)) = (self.max_cll, self.max_fall)
            && fall > cll
        {
            return Err((Error::InvalidLuminance, "max_fall is above max_cll"));
        }
        let mut luminances = self
            .luminances
            .unwrap_or_else(|| transfer.default_luminances());
        // PQ always reaches this far.
        if matches!(transfer, TransferFunction::St2084Pq) {
            luminances.max_nits = luminances.min_nits + 10_000.0;
        }
        let of_picture = (luminances.min_nits, luminances.max_nits);
        let (min, max) = self.mastering_luminance.unwrap_or(of_picture);
        let mastered = self.mastering_primaries.is_some() || self.mastering_luminance.is_some();
        let mastering_display = mastered.then(|| MasteringDisplayMetadata {
            primaries: self
                .mastering_primaries
                .unwrap_or_else(|| primaries.chromaticities()),
            min_luminance_nits: min,
            max_luminance_nits: max,
        });
        // Version 2 took this rule away.
        if version == 1 {
            for level in [self.max_cll, self.max_fall].into_iter().flatten() {
                let level = level as f32;
                if level <= min || level > max {
                    let wrong = "max_cll or max_fall is outside of the mastering display";
                    return Err((Error::InvalidLuminance, wrong));
                }
            }
        }
        if !primaries.chromaticities().is_valid()
            || mastering_display.is_some_and(|m| !m.primaries.is_valid())
        {
            return Ok(None);
        }
        Ok(Some(ColorDescription {
            primaries,
            transfer,
            luminances,
            mastering_display,
            content_light_level: ContentLightLevel {
                max_cll_nits: self.max_cll,
                max_fall_nits: self.max_fall,
            },
            windows_scrgb: false,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: (NamedPrimaries, TransferFunction) =
        (NamedPrimaries::Bt2020, TransferFunction::St2084Pq);

    fn said((primaries, transfer): (NamedPrimaries, TransferFunction)) -> Params {
        let mut params = Params::default();
        params.set_named_primaries(Some(primaries)).unwrap();
        params.set_transfer(Some(transfer)).unwrap();
        params
    }

    #[test]
    fn what_is_not_said_follows_from_the_rest() {
        let srgb = (NamedPrimaries::Srgb, TransferFunction::Gamma22);
        let plain = said(srgb).finish(2).unwrap().unwrap();
        assert_eq!(
            plain.luminances,
            TransferFunction::Gamma22.default_luminances()
        );
        assert_eq!(plain.mastering_display, None);

        // Half of the mastering display: the other half is that of the picture.
        let mut params = said(HDR);
        params.set_mastering_luminance(50, 1000).unwrap();
        let mastered = params.finish(2).unwrap().unwrap().mastering_display;
        let mastered = mastered.expect("a mastering display");
        assert_eq!(mastered.primaries, NamedPrimaries::Bt2020.chromaticities());
        assert_eq!(mastered.min_luminance_nits, 0.005);
        assert_eq!(mastered.max_luminance_nits, 1000.0);
    }

    #[test]
    fn pq_reaches_as_far_as_it_always_does() {
        let mut params = said(HDR);
        params.set_luminances(20_000, 500, 203).unwrap();
        let luminances = params.finish(2).unwrap().unwrap().luminances;
        assert_eq!((luminances.min_nits, luminances.max_nits), (2.0, 10_002.0));
        assert_eq!(luminances.reference_white_nits, 203.0);
    }

    #[test]
    fn only_version_1_binds_the_light_to_the_mastering_display() {
        for (level, ok) in [(5, false), (6, true), (1000, true), (1001, false)] {
            for version in [1, 2] {
                let mut params = said(HDR);
                params.set_mastering_luminance(50_000, 1000).unwrap();
                params.set_max_cll(level).unwrap();
                let taken = params.finish(version).is_ok();
                assert_eq!(taken, ok || version == 2, "{level} in {version}");
            }
        }
    }

    #[test]
    fn colors_that_are_a_line_are_no_mistake() {
        let mut params = Params::default();
        params.set_power(22_000).unwrap();
        params.set_primaries([1, 1, 2, 2, 3, 3, 4, 4]).unwrap();
        assert_eq!(params.finish(2), Ok(None));
    }
}
