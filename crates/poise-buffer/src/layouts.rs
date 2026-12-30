//! Which format a screen's buffers get, and which layouts they are tried with, from the best to the
//! plainest.
//!
//! A mode is tested with a plain buffer, and the first real frame has the layouts that the card and
//! the renderer like best. Those can need more bandwidth or display memory, so the card can refuse
//! the frame after it took the mode. The same mode is then tried with plainer ones.

use crate::{Format, FormatSet, Fourcc, Modifier};

const EIGHT_BITS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];
const TEN_BITS: [Fourcc; 4] = [
    Fourcc::Xrgb2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr2101010,
];

/// A format, and the layouts to offer the allocator, best first: all that both sides know, those
/// without compression, linear, and what the driver chooses.
///
/// [`Modifier::Invalid`] (the driver chooses) stands alone in its step: GBM refuses it beside named
/// layouts. A step that would be the same as the one before is left out, so there is at least one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layouts {
    fourcc: Fourcc,
    steps: Vec<Vec<Modifier>>,
}

impl Layouts {
    /// For a screen in SDR. `shown`: what the screen can show; `drawn`: what the renderer can draw
    /// into, which is less than what it can read.
    #[must_use]
    pub fn for_screen(shown: &FormatSet, drawn: &FormatSet) -> Self {
        Self::choose(&EIGHT_BITS, shown, drawn).unwrap_or_else(|| Self {
            fourcc: Fourcc::Xrgb8888,
            steps: vec![vec![Modifier::Invalid]],
        })
    }

    /// For a screen in HDR: ten bits a colour, if both sides have that.
    #[must_use]
    pub fn for_hdr(shown: &FormatSet, drawn: &FormatSet) -> Option<Self> {
        let all = [TEN_BITS, EIGHT_BITS].concat();
        Self::choose(&all, shown, drawn).filter(|l| TEN_BITS.contains(&l.fourcc))
    }

    /// For one format, if there is a layout of it that one side can show or read and the other draw.
    #[must_use]
    pub fn for_format(code: Fourcc, shown: &FormatSet, drawn: &FormatSet) -> Option<Self> {
        Self::choose(&[code], shown, drawn)
    }

    /// The first of `codes` with a layout that both sides name. Without one, the first that can go
    /// from one to the other when the driver chooses the layout: a plane that names none, or a
    /// driver that has none to name.
    fn choose(codes: &[Fourcc], shown: &FormatSet, drawn: &FormatSet) -> Option<Self> {
        let both = shown.intersection(drawn);
        let named = codes.iter().find_map(|&code| {
            let named = both.iter().filter(|f| f.code == code);
            Self::of_named(code, named.map(|f| f.modifier), drawn)
        });
        named.or_else(|| {
            let fourcc = *codes.iter().find(|&&code| {
                shown.iter().any(|f| f.code == code) && drawn.contains(&chosen_by_driver(code))
            })?;
            let steps = vec![vec![Modifier::Invalid]];
            Some(Self { fourcc, steps })
        })
    }

    fn of_named(
        fourcc: Fourcc,
        modifiers: impl Iterator<Item = Modifier>,
        drawn: &FormatSet,
    ) -> Option<Self> {
        let mut best: Vec<_> = modifiers.filter(|m| *m != Modifier::Invalid).collect();
        if best.is_empty() {
            return None;
        }
        // Linear last, so that GBM prefers the others.
        best.sort_by_key(|m| (*m == Modifier::Linear, u64::from(*m)));
        let plain = best.iter().filter(|m| !is_compressed(**m));
        let plain: Vec<_> = plain.copied().collect();
        let linear = best.contains(&Modifier::Linear);
        let chosen = drawn.contains(&chosen_by_driver(fourcc));
        let mut steps = vec![best, plain];
        steps.extend(linear.then(|| vec![Modifier::Linear]));
        steps.extend(chosen.then(|| vec![Modifier::Invalid]));
        steps.retain(|step| !step.is_empty());
        steps.dedup();
        Some(Self { fourcc, steps })
    }

    #[must_use]
    pub const fn fourcc(&self) -> Fourcc {
        self.fourcc
    }

    /// What to offer the allocator, best first. Never empty, and no step is empty.
    #[must_use]
    pub fn steps(&self) -> &[Vec<Modifier>] {
        &self.steps
    }
}

const fn chosen_by_driver(code: Fourcc) -> Format {
    Format {
        code,
        modifier: Modifier::Invalid,
    }
}

/// Whether a layout has compression data beside the picture, by the vendors' rules in the kernel's
/// `drm_fourcc.h`.
fn is_compressed(modifier: Modifier) -> bool {
    let code = u64::from(modifier);
    let value = code & 0x00ff_ffff_ffff_ffff;
    match code >> 56 {
        // Intel: X, Y, Yf and 4 tiles are the plain ones; every later one so far is a CCS.
        0x01 => !matches!(value, 1 | 2 | 3 | 9),
        // AMD: DCC.
        0x02 => value >> 13 & 1 != 0,
        // NVIDIA: the compression field of a block linear layout.
        0x03 => value >> 23 & 0b111 != 0,
        // Qualcomm: UBWC.
        0x05 => value == 1,
        // Arm: AFBC and AFRC.
        0x08 => matches!(value >> 52 & 0xf, 0 | 2),
        // MediaTek.
        0x0b => value >> 8 & 0xf != 0,
        // Apple.
        0x0c => value == 2,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::format::tests::some_formats;

    const TILED_4: u64 = 0x0100_0000_0000_0009;
    // As the primary planes of Xe2 (Lunar Lake) offer it.
    const LNL_CCS: u64 = 0x0100_0000_0000_0010;

    fn set(formats: &[(Fourcc, u64)]) -> FormatSet {
        let format = |&(code, modifier): &(Fourcc, u64)| Format {
            code,
            modifier: modifier.into(),
        };
        formats.iter().map(format).collect()
    }

    /// Every layout with every code.
    fn all(codes: &[Fourcc], modifiers: &[u64]) -> FormatSet {
        let formats: Vec<_> = (codes.iter())
            .flat_map(|&code| modifiers.iter().map(move |&m| (code, m)))
            .collect();
        set(&formats)
    }

    const LINEAR: u64 = 0;
    const CHOSEN: u64 = 0x00ff_ffff_ffff_ffff;

    #[test]
    fn from_the_best_layouts_to_what_the_driver_chooses() {
        let [tiled, ccs] = [TILED_4, LNL_CCS].map(Modifier::from);
        let shown = all(&[Fourcc::Xrgb8888], &[LINEAR, LNL_CCS, TILED_4]);
        let drawn = all(&[Fourcc::Xrgb8888], &[TILED_4, LINEAR, LNL_CCS, CHOSEN]);
        let layouts = Layouts::for_screen(&shown, &drawn);
        assert_eq!(layouts.fourcc(), Fourcc::Xrgb8888);
        assert_eq!(
            layouts.steps(),
            [
                vec![tiled, ccs, Modifier::Linear],
                vec![tiled, Modifier::Linear],
                vec![Modifier::Linear],
                vec![Modifier::Invalid],
            ]
        );
        // Without the driver's choice where the renderer cannot draw into that, and without steps
        // that change nothing.
        let named = all(&[Fourcc::Xrgb8888], &[LINEAR]);
        let layouts = Layouts::for_screen(&shown, &named);
        assert_eq!(layouts.steps(), [vec![Modifier::Linear]]);
        let compressed = all(&[Fourcc::Xrgb8888], &[LNL_CCS, CHOSEN]);
        let layouts = Layouts::for_screen(&shown, &compressed);
        assert_eq!(layouts.steps(), [vec![ccs], vec![Modifier::Invalid]]);
    }

    #[test]
    fn a_plane_that_names_no_layout_gets_what_the_driver_chooses() {
        let shown = set(&[(Fourcc::Argb8888, CHOSEN)]);
        let drawn = all(&[Fourcc::Argb8888], &[LINEAR, CHOSEN]);
        let layouts = Layouts::for_screen(&shown, &drawn);
        assert_eq!(layouts.fourcc(), Fourcc::Argb8888);
        assert_eq!(layouts.steps(), [vec![Modifier::Invalid]]);
    }

    #[test]
    fn a_named_layout_goes_before_the_order_of_the_formats() {
        let shown = set(&[(Fourcc::Xrgb8888, CHOSEN), (Fourcc::Argb8888, LINEAR)]);
        let drawn = all(&[Fourcc::Xrgb8888, Fourcc::Argb8888], &[LINEAR, CHOSEN]);
        let layouts = Layouts::for_screen(&shown, &drawn);
        assert_eq!(layouts.fourcc(), Fourcc::Argb8888);
        let both = all(&[Fourcc::Argb8888, Fourcc::Xrgb8888], &[LINEAR]);
        assert_eq!(Layouts::for_screen(&both, &both).fourcc(), Fourcc::Xrgb8888);
    }

    #[test]
    fn hdr_takes_ten_bits_or_nothing() {
        let eight = all(&[Fourcc::Xrgb8888], &[LINEAR, CHOSEN]);
        assert_eq!(Layouts::for_hdr(&eight, &eight), None);
        let ten = all(&[Fourcc::Xrgb8888, Fourcc::Xrgb2101010], &[LINEAR]);
        let layouts = Layouts::for_hdr(&ten, &ten).expect("ten bits");
        assert_eq!(layouts.fourcc(), Fourcc::Xrgb2101010);
        assert_eq!(Layouts::for_screen(&ten, &ten).fourcc(), Fourcc::Xrgb8888);
    }

    #[test]
    fn compression_by_vendor() {
        let compressed = |code| is_compressed(Modifier::from(code));
        assert!(!compressed(0) && !compressed(TILED_4) && !compressed(0x0100_0000_0000_0001));
        assert!(compressed(LNL_CCS) && compressed(0x0100_0000_0000_0004));
        // AMD, GFX11 with 64K_R_X: without DCC and with it.
        assert!(!compressed(0x0200_0000_0000_1b04) && compressed(0x0200_0000_0000_3b04));
        // NVIDIA, sixteen GOBs of page kind 6: without compression and with it.
        assert!(!compressed(0x0300_0000_0060_6014) && compressed(0x0300_0000_00e0_6014));
        // Arm: AFBC, and the uninterleaved 16x16 blocks.
        assert!(compressed(0x0800_0000_0000_0001) && !compressed(0x0810_0000_0000_0001));
    }

    proptest! {
        /// Whatever a card and a renderer have.
        #[test]
        fn no_step_is_one_that_gbm_or_the_renderer_refuses(
            shown in some_formats(),
            drawn in some_formats(),
        ) {
            let shown: FormatSet = shown.into_iter().collect();
            let drawn: FormatSet = drawn.into_iter().collect();
            let found = Layouts::for_hdr(&shown, &drawn);
            for layouts in found.into_iter().chain([Layouts::for_screen(&shown, &drawn)]) {
                let code = layouts.fourcc();
                let steps = layouts.steps();
                prop_assert!(!steps.is_empty());
                prop_assert!(steps.windows(2).all(|w| w[0] != w[1]), "{:?}", steps);
                let last_resort = steps == [[Modifier::Invalid]] && code == Fourcc::Xrgb8888;
                for step in steps {
                    prop_assert!(!step.is_empty());
                    prop_assert!(!step.contains(&Modifier::Invalid) || step.len() == 1);
                    for &modifier in step {
                        let format = Format { code, modifier };
                        prop_assert!(drawn.contains(&format) || last_resort);
                        prop_assert!(modifier == Modifier::Invalid || shown.contains(&format));
                    }
                }
            }
        }
    }
}
