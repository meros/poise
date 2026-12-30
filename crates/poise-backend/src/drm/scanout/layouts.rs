//! Which buffer layouts a screen is tried with, from the best to the plainest.
//!
//! A mode is tested with a plain buffer, and the first real frame has the layouts that the card and
//! the renderer like best. Those can need more bandwidth or display memory, so the card can refuse
//! the frame after it took the mode. The same mode is then tried with plainer ones.

use smithay::backend::allocator::Modifier;

/// The layouts to offer, best first: `best`, those of them without compression, linear, and what
/// the driver chooses (`driver_chooses`: the renderer can draw into that). Steps that would
/// be the same as the one before are left out.
pub(super) fn steps(best: &[Modifier], driver_chooses: bool) -> Vec<Vec<Modifier>> {
    let mut steps = vec![best.to_vec()];
    let mut add = |step: Vec<Modifier>| {
        if !step.is_empty() && steps.last() != Some(&step) {
            steps.push(step);
        }
    };
    let plain = |m: &&Modifier| **m != Modifier::Invalid && !is_compressed(**m);
    add(best.iter().filter(plain).copied().collect());
    if best.contains(&Modifier::Linear) {
        add(vec![Modifier::Linear]);
    }
    // Alone: GBM refuses it beside named layouts.
    if driver_chooses {
        add(vec![Modifier::Invalid]);
    }
    steps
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
    use super::*;

    const TILED_4: u64 = 0x0100_0000_0000_0009;
    const LNL_CCS: u64 = 0x0100_0000_0000_0010;

    #[test]
    fn from_the_best_layouts_to_what_the_driver_chooses() {
        let [tiled, ccs] = [TILED_4, LNL_CCS].map(Modifier::from);
        assert_eq!(
            steps(&[tiled, ccs, Modifier::Linear], true),
            [
                vec![tiled, ccs, Modifier::Linear],
                vec![tiled, Modifier::Linear],
                vec![Modifier::Linear],
                vec![Modifier::Invalid],
            ]
        );
        assert_eq!(steps(&[ccs], true), [vec![ccs], vec![Modifier::Invalid]]);
    }

    #[test]
    fn a_step_that_changes_nothing_is_left_out() {
        let linear = vec![Modifier::Linear];
        assert_eq!(steps(&linear, false), [linear]);
        let chosen = vec![Modifier::Invalid];
        assert_eq!(steps(&chosen, true), [chosen]);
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
}
