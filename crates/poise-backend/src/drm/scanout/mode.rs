//! What a screen is set to: its mode, its rotation, its colours, and the format of its buffers.

use poise_buffer::{Fourcc, Layouts};
use poise_types::OutputTransform;
use smithay::backend::allocator::Swapchain;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags};
use smithay::backend::drm::exporter::ExportBuffer;
use smithay::backend::drm::exporter::ExportFramebuffer;
use smithay::backend::drm::{DrmDeviceFd, DrmSurface, PlaneConfig, PlaneState};
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, Mode, plane, property,
};
use smithay::utils::Rectangle;
use tracing::warn;

use super::KmsOutputPresenter;
use crate::drm::health::is_away_error;
use crate::drm::{connectors, link};
use crate::outputs::TestRefusal;
use crate::state::PoiseState;

pub(super) const fn is_10bit(code: Fourcc) -> bool {
    matches!(
        code,
        Fourcc::Xrgb2101010 | Fourcc::Xbgr2101010 | Fourcc::Argb2101010 | Fourcc::Abgr2101010
    )
}

/// Whether the kernel has a connector on the surface's CRTC (as of its last `reset_state`).
pub(super) fn crtc_is_lit(surface: &DrmSurface) -> bool {
    surface.current_connectors().into_iter().next().is_some()
}

/// Ask KMS whether `surface` can show `mode`, and have the next frame set it. The screen may
/// already show it, after a takeover: then there is nothing to ask.
pub fn test_mode(
    surface: &DrmSurface,
    mode: Mode,
    pretend: Option<TestRefusal>,
) -> Result<(), String> {
    if pretend.is_some_and(|r| !r.late && r.refuses(&crate::drm::connectors::mode_info(&mode))) {
        return Err("poise_test_refuse_modes".to_string());
    }
    if crtc_is_lit(surface) && surface.current_mode() == mode && surface.pending_mode() == mode {
        return Ok(());
    }
    surface
        .use_mode(mode)
        .map_err(|e| format!("drm use_mode failed: {e}"))
}

impl KmsOutputPresenter {
    /// The gamma ramp Poise applies itself; a new one needs the whole picture drawn again.
    pub fn set_hdr_ramp(&mut self, ramp: Option<std::sync::Arc<[u16]>>) {
        if self.hdr_ramp != ramp {
            self.hdr_ramp = ramp;
            self.cursor_signature = None;
            self.pending_damage.mark_full();
            self.needs_redraw = true;
            self.cursor_dirty = true;
        }
    }

    /// Whether the primary plane and the renderer share a 10-bit format.
    #[must_use]
    pub const fn has_10bit_format(&self) -> bool {
        self.hdr_layouts.is_some()
    }

    /// Bring the connector, the swapchain format and the output's colours to what `self.hdr`
    /// wants. Called with no flip in flight, before a frame is drawn.
    ///
    /// The connector is only switched while the CRTC is dark, and the kernel is asked before the
    /// screen goes dark: a screen that cannot do it never blinks. If the switch or the first frame
    /// fails, the output goes on in SDR. While the session is away nothing is known: it asks again.
    pub(super) fn sync_color(&mut self, state: &mut PoiseState) -> Result<(), String> {
        if !self.hdr.take_dirty() {
            return Ok(());
        }
        let mut target = self.hdr.target();
        if self.hdr.must_switch(target.as_ref()) {
            if target.is_some()
                && let Err(err) =
                    self.hdr
                        .test(self.surface.device_fd(), self.connector, target.as_ref())
            {
                if is_away_error(&err) {
                    self.hdr.mark_dirty();
                    return Err(err);
                }
                self.refuse_hdr(&err);
                target = None;
            }
            if self.hdr.must_switch(target.as_ref()) {
                self.switch_connector(&mut target).inspect_err(|_| {
                    // The caller tries again.
                    self.hdr.mark_dirty();
                })?;
            }
        }
        let _ = self.hdr.take_dirty();
        let ten_bit = target.is_some();
        let was_hdr = state.output_color_description_for(self.output_id).is_hdr();
        self.renew_swapchain(ten_bit);
        state.set_output_color_description(
            self.output_id,
            target.unwrap_or_else(poise_math::ColorDescription::srgb),
        );
        // The cursor image and the gamma ramp depend on the encoding.
        self.cursor_signature = None;
        self.gamma_stale |= was_hdr != ten_bit;
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
        Ok(())
    }

    /// The layouts to try for HDR (`ten_bit`) or SDR, best first.
    fn layouts(&self, ten_bit: bool) -> &Layouts {
        let hdr = self.hdr_layouts.as_ref().filter(|_| ten_bit);
        hdr.unwrap_or(&self.sdr_layouts)
    }

    /// New buffers if the format or the layouts for the next frame are others than now.
    fn renew_swapchain(&mut self, ten_bit: bool) {
        let layouts = self.layouts(ten_bit);
        let step = self.layout_step.min(layouts.steps().len() - 1);
        let format = (layouts.fourcc(), layouts.steps()[step].clone());
        if format == self.swapchain_format {
            return;
        }
        let (w, h) = self.framebuffer_size();
        self.swapchain = Swapchain::new(
            GbmAllocator::new(
                self.gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            ),
            w,
            h,
            format.0,
            format.1.clone(),
        );
        self.swapchain_format = format;
    }

    /// The card refused a frame that sets a mode, although it took the mode with a plain buffer.
    /// Returns whether the same frame is worth another try, with plainer layouts. If not, the next
    /// mode starts with the best ones again.
    pub fn try_plainer_layouts(&mut self, reason: &str) -> bool {
        let ten_bit = is_10bit(self.swapchain_format.0);
        let more = self.layout_step + 1 < self.layouts(ten_bit).steps().len();
        self.layout_step = if more { self.layout_step + 1 } else { 0 };
        let refused = std::mem::take(&mut self.swapchain_format.1);
        self.renew_swapchain(ten_bit);
        if more {
            warn!(
                output = %self.name,
                ?refused,
                next = ?self.swapchain_format.1,
                "the card refused the first frame, the same mode with a plainer buffer follows: {reason}"
            );
        } else {
            warn!(output = %self.name, ?refused, "the card refused the plainest buffer too: {reason}");
        }
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        more
    }

    fn switch_connector(
        &mut self,
        target: &mut Option<poise_math::ColorDescription>,
    ) -> Result<(), String> {
        // Read before the screen goes dark: after a black picture, the kernel's word on its link.
        let link = crate::drm::connectors::object_property(
            self.surface.device_fd(),
            self.connector,
            "link-status",
        );
        let link_was = match link {
            Some(0) => "good",
            Some(_) => "bad",
            None => "unknown",
        };
        if self.power.lit() {
            self.surface
                .clear()
                .map_err(|err| format!("dark for the HDR switch: {err}"))?;
            self.went_dark();
        }
        if let Err(err) = self
            .hdr
            .switch(self.surface.device_fd(), self.connector, target.as_ref())
        {
            if target.is_none() || is_away_error(&err) {
                return Err(err);
            }
            self.refuse_hdr(&err);
            *target = None;
            return self
                .hdr
                .switch(self.surface.device_fd(), self.connector, None);
        }
        tracing::info!(
            output = %self.name,
            hdr = target.is_some(),
            peak_nits = target.as_ref().map(poise_math::ColorDescription::effective_peak_nits),
            sdr_white_nits = target.as_ref().map(|t| t.luminances.reference_white_nits),
            link_was,
            "connector switched"
        );
        Ok(())
    }

    /// After a bad link: turn this screen off and tell the kernel that the link counts as good again.
    /// The frame that is drawn next then sets the mode, for which the driver trains the link anew.
    /// Called with no flip in flight.
    pub(super) fn renew_link(&mut self) -> Result<(), String> {
        if self.power.lit() {
            self.surface
                .clear()
                .map_err(|err| format!("dark for a bad link: {err}"))?;
            self.went_dark();
        }
        self.link.mode_set(std::time::Instant::now());
        let fd = self.surface.device_fd();
        let status = connectors::object_property_handle(fd, self.connector, "link-status");
        if let Some((status, _)) = status {
            let mut request = AtomicModeReq::new();
            request.add_property(self.connector, status, property::Value::Unknown(link::GOOD));
            // The screen is off, so this changes no picture. If it fails, a mode set may still help.
            if let Err(err) = fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request) {
                warn!(output = %self.name, "the link status cannot be set: {err}");
            }
        }
        Ok(())
    }

    /// Back to SDR: the next frame switches the connector.
    pub fn refuse_hdr(&mut self, reason: &str) {
        warn!(output = %self.name, "HDR refused, the output stays SDR: {reason}");
        self.hdr.refuse(reason.to_string());
        self.layout_step = 0;
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Switch the output transform (call [`Self::test_transform`] first).
    pub fn set_transform(&mut self, transform: OutputTransform) {
        if self.transform == transform {
            return;
        }
        self.transform = transform;
        let (w, h) = self.framebuffer_size();
        self.swapchain.resize(w, h);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Ask KMS (atomic test-only commit) whether the primary plane can scan out with `transform`.
    pub fn test_transform(&mut self, transform: OutputTransform) -> Result<(), String> {
        if transform == OutputTransform::Normal {
            return Ok(());
        }
        if self.surface.is_legacy() {
            return Err("legacy KMS cannot rotate planes".to_string());
        }
        let (mw, mh) = self.mode.size();
        let (fw, fh) = transform.transformed_size(u32::from(mw).max(1), u32::from(mh).max(1));
        let allocator = GbmAllocator::new(
            self.gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let mut probe = Swapchain::new(
            allocator,
            fw,
            fh,
            self.swapchain_format.0,
            self.swapchain_format.1.clone(),
        );
        let slot = probe
            .acquire()
            .map_err(|e| format!("probe buffer: {e}"))?
            .ok_or_else(|| "probe buffer unavailable".to_string())?;
        let fb = self
            .exporter
            .add_framebuffer(
                self.surface.device_fd(),
                ExportBuffer::Allocator(&*slot),
                true,
            )
            .map_err(|e| format!("probe fb: {e}"))?
            .ok_or_else(|| "probe fb export returned None".to_string())?;
        let plane = PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: Rectangle::from_size((f64::from(fw), f64::from(fh)).into()),
                dst: Rectangle::from_size((i32::from(mw), i32::from(mh)).into()),
                transform: crate::outputs::to_smithay_transform(transform),
                alpha: 1.0,
                damage_clips: None,
                fb: *fb.as_ref(),
                fence: None,
            }),
        };
        self.surface
            .test_state([plane], true)
            .map_err(|e| format!("KMS rejected transform {}: {e}", transform.sway_name()))
    }

    /// Resize the primary swapchain when switching DRM modes. A mode that is refused changes
    /// nothing.
    pub fn update_mode(&mut self, mode: Mode, scale: f32) -> Result<(), String> {
        test_mode(&self.surface, mode, self.test_refusal)?;
        self.mode = mode;
        self.layout_step = 0;
        self.renew_swapchain(is_10bit(self.swapchain_format.0));
        self.scale = scale.clamp(0.25, 8.0);
        self.power.try_now();
        self.vrr.configure(self.vrr.setting);
        let (w, h) = self.framebuffer_size();
        self.swapchain.resize(w, h);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        Ok(())
    }

    /// `poise_test_refuse_modes ... late` and `... layouts`.
    pub(super) fn pretend_late_refusal(&self) -> bool {
        self.test_refusal.is_some_and(|r| {
            r.late
                && r.refuses(&crate::drm::connectors::mode_info(&self.mode))
                && !(r.takes_plain && self.layout_step > 0)
        }) && self.surface.commit_pending()
    }
}

/// Look up `"FB_ID"`, `"IN_FENCE_FD"`, and `"FB_DAMAGE_CLIPS"` on `plane` once so per-frame
/// submission incurs zero property-lookup ioctls.
pub(super) fn probe_primary_plane_props(
    fd: &DrmDeviceFd,
    handle: plane::Handle,
) -> (Option<property::Handle>, Option<property::Handle>, bool) {
    let Ok(props) = fd.get_properties(handle) else {
        return (None, None, false);
    };
    let mut fb_id = None;
    let mut in_fence = None;
    let mut has_damage_clips = false;
    for &prop in props.as_props_and_values().0 {
        let Ok(info) = fd.get_property(prop) else {
            continue;
        };
        match info.name().to_string_lossy().as_ref() {
            "FB_ID" => fb_id = Some(prop),
            "IN_FENCE_FD" => in_fence = Some(prop),
            "FB_DAMAGE_CLIPS" => has_damage_clips = true,
            _ => {}
        }
    }
    (fb_id, in_fence, has_damage_clips)
}
