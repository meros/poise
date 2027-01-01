//! Taking over the screens from the last Poise under `poise-host`, without a black moment.

use std::collections::HashSet;
use std::path::Path;

use poise_kms::Left;
use tracing::{info, warn};

use super::DrmRuntime;

/// What a Poise after the first under `poise-host` keeps from the last one.
#[derive(Debug, Default)]
pub(super) struct Takeover {
    /// Outputs that were powered off, by connector name: they stay off.
    pub(super) outputs_off: HashSet<String>,
}

/// Say what the last Poise had left on the card's shared file.
pub(super) fn tell(path: &Path, left: Left) {
    let Left {
        closed,
        removed,
        flips,
    } = left;
    if removed > 0 {
        warn!(
            path = %path.display(),
            closed,
            removed,
            "Linux is older than 6.8: the last Poise's frame left the screen before this Poise's first"
        );
    } else if closed + flips > 0 {
        info!(path = %path.display(), closed, flips, "took the last Poise's framebuffers off the shared file");
    }
}

impl DrmRuntime {
    /// After a takeover: switch off every CRTC still lit with the last Poise's frame that this
    /// Poise does not drive (a screen it leaves off, one it could not enable, a new config). Its
    /// frame would stay there with no end, also under a lock.
    pub(super) fn release_unused_crtcs(&mut self, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let driven: Vec<_> = gpu.outputs.keys().copied().collect();
        let screens = gpu.card.screens().filter(|c| !driven.contains(c));
        let crtcs = screens.filter(|c| gpu.card.is_lit(*c)).count();
        match gpu.card.clear_unknown(&driven) {
            Ok(()) if crtcs == 0 => {}
            Ok(()) => info!(
                crtcs,
                "switched off screens the last Poise lit and this one does not drive"
            ),
            Err(err) => warn!("cannot switch off the screens this Poise does not drive: {err}"),
        }
    }
}
