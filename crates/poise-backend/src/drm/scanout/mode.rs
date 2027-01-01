//! What a screen is set to: its mode, its rotation, its colours, and the format of its buffers.

use std::time::Instant;

use poise_buffer::{Allocator, Fourcc, GbmAllocator, GbmBufferFlags};
use poise_kms::{Card, Gamma, HdrMetadata, Refusal, Signal, SignalColors};
use poise_types::OutputTransform;
use smithay::reexports::drm::control::Mode;
use tracing::warn;

use super::{KmsOutputPresenter, NightRamp, PresentOutcome};
use crate::desktop_compat::monotonic_now;
use crate::drm::connectors::{mode_info, object_property};
use crate::drm::hdr::HdrOutputMetadata;
use crate::drm::health::{FrameError, is_away_error};
use crate::state::PoiseState;

pub(super) const fn is_10bit(code: Fourcc) -> bool {
    matches!(
        code,
        Fourcc::Xrgb2101010 | Fourcc::Xbgr2101010 | Fourcc::Argb2101010 | Fourcc::Abgr2101010
    )
}

/// What `hdr.rs` put on the connector, so that a frame says the same.
fn signal(applied: Option<HdrOutputMetadata>) -> Signal {
    applied.map_or_else(Signal::default, |all| {
        let of = all.hdmi_metadata_type1;
        Signal {
            hdr: Some(HdrMetadata {
                eotf: of.eotf,
                primaries: of.display_primaries,
                white: of.white_point,
                max_luminance: of.max_display_mastering_luminance,
                min_luminance: of.min_display_mastering_luminance,
                max_cll: of.max_cll,
                max_fall: of.max_fall,
            }),
            colors: SignalColors::Bt2020Rgb,
            max_bpc: None,
        }
    })
}

impl KmsOutputPresenter {
    /// The night light of this output changed.
    pub fn set_ramp(&mut self, card: &Card, ramp: NightRamp) {
        self.ramp = ramp;
        self.place_ramp(card);
    }

    /// The card applies the ramp, or Poise does.
    fn place_ramp(&mut self, card: &Card) {
        let hdr = self.hdr.on();
        let steps = card.gamma_steps(self.screen.crtc);
        self.screen.set_gamma(match &self.ramp {
            NightRamp::Left if !hdr => Gamma::Left,
            NightRamp::Set(table) if !hdr => Gamma::of_table(table, steps),
            _ => Gamma::Off,
        });
        self.set_hdr_ramp(match &self.ramp {
            NightRamp::Set(table) if hdr => Some(table.clone()),
            _ => None,
        });
    }

    /// Whether the card refused the night light's ramp, which is over then.
    pub fn ramp_refused(&mut self) -> bool {
        let refused = self.screen.take_gamma_refusal();
        if refused {
            self.ramp = NightRamp::None;
        }
        refused
    }

    /// A new ramp for a picture that stays. `None`: it needs a frame.
    pub(super) fn try_ramp_only_update(
        &mut self,
        card: &mut Card,
    ) -> Result<Option<PresentOutcome>, FrameError> {
        match self.screen.recolor(card) {
            Ok(commit) => self.flip = Some(commit),
            Err(refusal @ (Refusal::Busy | Refusal::Away)) => {
                return Err(FrameError::Refused {
                    refusal,
                    sets_mode: false,
                });
            }
            Err(_) => return Ok(None),
        }
        self.pending_was_direct_scanout = self.last_direct_scanout;
        self.ready_fence = None;
        self.stats
            .record_cursor_only_submit(Instant::now(), monotonic_now());
        Ok(Some(PresentOutcome::CursorOnly))
    }

    /// The ramp Poise applies itself; a new one needs the whole picture drawn again.
    fn set_hdr_ramp(&mut self, ramp: Option<std::sync::Arc<[u16]>>) {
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
    pub(super) fn sync_color(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
    ) -> Result<(), FrameError> {
        if !self.hdr.take_dirty() {
            return Ok(());
        }
        let mut target = self.hdr.target();
        if self.hdr.must_switch(target.as_ref()) {
            if target.is_some()
                && let Err(err) = self
                    .hdr
                    .test(&self.file, self.screen.connector, target.as_ref())
            {
                if is_away_error(&err) {
                    self.hdr.mark_dirty();
                    return Err(FrameError::of_hdr(err));
                }
                self.refuse_hdr(&err);
                target = None;
            }
            if self.hdr.must_switch(target.as_ref()) {
                self.switch_connector(card, &mut target).inspect_err(|_| {
                    // The caller tries again.
                    self.hdr.mark_dirty();
                })?;
            }
        }
        let _ = self.hdr.take_dirty();
        self.screen.signal = signal(self.hdr.applied());
        let ten_bit = target.is_some();
        let hdr_layouts = self.hdr_layouts.as_ref().filter(|_| ten_bit);
        self.swapchain
            .set_layouts(hdr_layouts.unwrap_or(&self.sdr_layouts));
        state.set_output_color_description(
            self.output_id,
            target.unwrap_or_else(poise_math::ColorDescription::srgb),
        );
        // The cursor image and the ramp depend on the encoding.
        self.cursor_signature = None;
        self.place_ramp(card);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
        Ok(())
    }

    /// The card refused a frame that sets a mode, although it took the mode with a plain buffer.
    /// Returns whether the same frame is worth another try, with plainer layouts. If not, the next
    /// mode starts with the best ones again.
    pub fn try_plainer_layouts(&mut self, reason: &str) -> bool {
        let refused = self.swapchain.modifiers().to_vec();
        let more = self.swapchain.plainer();
        if more {
            warn!(
                output = %self.name,
                ?refused,
                next = ?self.swapchain.modifiers(),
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
        card: &mut Card,
        target: &mut Option<poise_math::ColorDescription>,
    ) -> Result<(), FrameError> {
        // Read before the screen goes dark: after a black picture, the kernel's word on its link.
        let link = object_property(&self.file, self.screen.connector, "link-status");
        let link_was = match link {
            Some(0) => "good",
            Some(_) => "bad",
            None => "unknown",
        };
        if self.power.lit() {
            self.screen
                .turn_off(card)
                .map_err(|refusal| FrameError::Refused {
                    refusal,
                    sets_mode: false,
                })?;
            self.went_dark();
        }
        if let Err(err) = self
            .hdr
            .switch(&self.file, self.screen.connector, target.as_ref())
        {
            if target.is_none() || is_away_error(&err) {
                return Err(FrameError::of_hdr(err));
            }
            self.refuse_hdr(&err);
            *target = None;
            return self
                .hdr
                .switch(&self.file, self.screen.connector, None)
                .map_err(FrameError::of_hdr);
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

    /// Back to SDR: the next frame switches the connector.
    pub fn refuse_hdr(&mut self, reason: &str) {
        warn!(output = %self.name, "HDR refused, the output stays SDR: {reason}");
        self.hdr.refuse(reason.to_string());
        self.swapchain.start_with_the_best();
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Switch the output transform (call [`Self::test_transform`] first).
    pub fn set_transform(&mut self, transform: OutputTransform) {
        if self.transform == transform {
            return;
        }
        self.transform = transform;
        self.swapchain.resize(self.framebuffer_size());
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Whether the primary plane can turn the picture by `transform`.
    pub fn test_transform(
        &self,
        card: &mut Card,
        transform: OutputTransform,
    ) -> Result<(), String> {
        if transform == OutputTransform::Normal {
            return Ok(());
        }
        self.ask(card, self.screen.mode, transform)
            .map_err(|e| format!("KMS rejected transform {}: {e}", transform.sway_name()))
    }

    /// Asks the kernel with buffers as the frames will have: with the best layout, and where it
    /// refuses that, with the plainest. Nothing changes on the screen.
    fn ask(&self, card: &mut Card, mode: Mode, transform: OutputTransform) -> Result<(), String> {
        let (width, height) = mode.size();
        let size = transform.transformed_size(u32::from(width).max(1), u32::from(height).max(1));
        let hdr = self.hdr_layouts.as_ref().filter(|_| self.hdr.on());
        let layouts = hdr.unwrap_or(&self.sdr_layouts);
        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
        let mut allocator = GbmAllocator::new(self.gbm.clone(), flags);
        let mut ask = |modifiers: &[_]| {
            let buffer = allocator
                .create_buffer(size, layouts.fourcc(), modifiers)
                .and_then(|buffer| buffer.export())
                .map_err(|e| format!("test buffer: {e}"))?;
            let picture = card
                .framebuffer(&buffer, true)
                .map_err(|e| format!("test framebuffer: {e}"))?;
            self.screen
                .test(card, mode, transform, picture, size)
                .map_err(|e| e.to_string())
        };
        let steps = layouts.steps();
        ask(&steps[0]).or_else(|refused| match steps {
            [_, .., plainest] => ask(plainest),
            _ => Err(refused),
        })
    }

    /// Asks the kernel for `mode`, and has the next frame set it. A mode that is refused changes
    /// nothing.
    pub fn update_mode(&mut self, card: &mut Card, mode: Mode, scale: f32) -> Result<(), String> {
        if let Some(refusal) = self.test_refusal
            && !refusal.late
            && refusal.refuses(&mode_info(&mode))
        {
            return Err("poise_test_refuse_modes".to_string());
        }
        // What the last Poise left may be this very mode. The first frame finds out.
        if card.state(self.screen.crtc).is_some() || !card.is_lit(self.screen.crtc) {
            self.ask(card, mode, self.transform)
                .map_err(|e| format!("the card refuses the mode: {e}"))?;
        }
        self.take_mode(mode, scale);
        Ok(())
    }

    /// Has the next frame set `mode`, whatever the kernel says.
    pub fn take_mode(&mut self, mode: Mode, scale: f32) {
        self.screen.mode = mode;
        self.swapchain.start_with_the_best();
        self.scale = scale.clamp(0.25, 8.0);
        self.power.try_now();
        self.vrr.configure(self.vrr.setting);
        self.swapchain.resize(self.framebuffer_size());
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// `poise_test_refuse_modes ... late` and `... layouts`, for a frame that sets a mode.
    pub(super) fn pretend_late_refusal(&self) -> bool {
        self.test_refusal.is_some_and(|r| {
            r.late
                && r.refuses(&mode_info(&self.screen.mode))
                && !(r.takes_plain && self.swapchain.is_plainer())
        })
    }
}
