//! What `poisectl debug dump` says of a screen.

use poise_buffer::format::is_yuv;
use poise_kms::{Card, OutputState};
use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use smithay::reexports::drm::control::plane;

use super::KmsOutputPresenter;
use crate::drm::output::mode_refresh_mhz;

/// The kernel's names for how a plane reads YUV, for `poisectl debug dump`.
const fn coding_names(coding: YuvCoding) -> [&'static str; 2] {
    let matrix = match coding.matrix {
        YuvMatrix::Bt601 => "ITU-R BT.601 YCbCr",
        YuvMatrix::Bt709 => "ITU-R BT.709 YCbCr",
        YuvMatrix::Bt2020 => "ITU-R BT.2020 YCbCr",
    };
    let range = match coding.range {
        YuvRange::Narrow => "YCbCr limited range",
        YuvRange::Full => "YCbCr full range",
    };
    [matrix, range]
}

impl KmsOutputPresenter {
    /// JSON snapshot for `poisectl debug dump`.
    #[must_use]
    pub fn debug_json(&self, card: &Card) -> serde_json::Value {
        let lit = card.state(self.show.screen.crtc).and_then(OutputState::lit);
        let layer = |id: plane::Handle| lit?.layers.iter().find(|l| l.plane == id);
        let planes = &self.show.screen.planes;
        let coding = |id| {
            let video = layer(id).filter(|l| is_yuv(l.picture.format().code));
            video.map(|l| coding_names(l.coding))
        };
        let shown = std::iter::once(planes.primary).chain(planes.overlays.iter().copied());
        let (w, h) = self.show.screen.mode.size();
        let look = self.show.frames().look();
        serde_json::json!({
            "name": self.name,
            "output_id": self.output_id.0,
            "crtc": u32::from(self.show.screen.crtc),
            "connector": u32::from(self.show.screen.connector),
            "mode": format!("{w}x{h}@{:.3}", f64::from(mode_refresh_mhz(&self.show.screen.mode)) / 1000.0),
            "scale": self.scale,
            "powered": self.power.wanted(),
            "lit": self.power.lit(),
            "direct_scanout_enabled": self.direct_scanout_enabled,
            "hardware_cursor_enabled": self.hardware_cursor_enabled,
            "cursor_plane": planes.cursor.map(u32::from),
            "overlays_enabled": self.overlays_enabled,
            "overlay_planes": planes.overlays.iter().copied().map(u32::from).collect::<Vec<_>>(),
            "primary_plane": u32::from(planes.primary),
            "video_coding": shown.map(coding).collect::<Vec<_>>(),
            "async_flip_supported": self.async_flip_supported,
            "swapchain_fourcc": format!("{:?}", self.draw.swapchain.fourcc()),
            "swapchain_modifiers": self
                .draw
                .swapchain
                .modifiers()
                .iter()
                .map(|m| format!("{m:?}"))
                .collect::<Vec<_>>(),
            "vblank_pending": self.vblank_pending(),
            "modesets": self.show.screen.modesets(),
            "needs_redraw": self.needs_redraw,
            "cursor_dirty": self.cursor_dirty,
            "last_direct_scanout": look.direct,
            "primary_format": layer(planes.primary)
                .map(|l| l.picture.format().code.to_string()),
            "last_hardware_cursor": look.hardware_cursor,
            "last_overlay_count": look.overlays,
            "last_async_flip": look.async_flip,
            "hdr": self.hdr.debug_json(),
            "adaptive_sync": self.vrr.setting.name(),
            "vrr_active": self.vrr.active(),
            "vrr_refused": self.vrr.refused(),
            "stats": self.stats,
            "drag": self.late_draw.totals,
            "motion": self.evenness.totals,
            "gave_way": self.turns.gave_way(),
            "held_check": self.held_check,
        })
    }
}
