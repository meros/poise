//! What a screen is set to: its mode, its rotation, its colours, and the format of its buffers.

use std::time::Instant;

use poise_kms::{Card, Gamma, Refusal, Signal};
use poise_math::ColorDescription;
use poise_types::OutputTransform;
use smithay::reexports::drm::control::Mode;
use tracing::warn;

use super::{KmsOutputPresenter, NightRamp, PresentOutcome};
use crate::desktop_compat::monotonic_now;
use crate::drm::hdr::signal;
use crate::drm::health::FrameError;

impl KmsOutputPresenter {
    /// The night light of this output changed.
    pub fn set_ramp(&mut self, card: &Card, ramp: NightRamp) {
        self.ramp = ramp;
        self.place_ramp(card);
    }

    /// The card applies the ramp, or Poise does.
    fn place_ramp(&mut self, card: &Card) {
        let hdr = self.hdr.on();
        let steps = card.gamma_steps(self.show.screen.crtc);
        self.show.screen.set_gamma(match &self.ramp {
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
        let refused = self.show.screen.take_gamma_refusal();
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
        match self.show.recolor(card) {
            Ok(()) => {}
            Err(refusal @ (Refusal::Busy | Refusal::Away)) => {
                return Err(FrameError::Refused {
                    refusal,
                    sets_mode: false,
                });
            }
            Err(_) => return Ok(None),
        }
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
        self.draw.has_10bit_format()
    }

    /// Brings the signal, the format of the buffers and the output's colours to what `self.hdr` wants.
    /// Called with no flip in flight, before a frame is planned: that frame changes all of it at once.
    /// Gives the output's colours if they change. `direct`: with no dark moment in between.
    pub(super) fn sync_color(&mut self, card: &Card, direct: bool) -> Option<ColorDescription> {
        if !self.hdr.take_dirty() {
            return None;
        }
        let target = self.hdr.target();
        let ten_bit = target.is_some();
        self.hdr.draw_for(ten_bit);
        self.show.screen.set_signal(card, signal(target.as_ref()));
        self.show.screen.direct = direct;
        self.draw.set_hdr(ten_bit);
        // The cursor image and the ramp depend on the encoding.
        self.cursor_signature = None;
        self.place_ramp(card);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
        Some(target.unwrap_or_else(ColorDescription::srgb))
    }

    /// The card refused a frame that sets a mode, although it took the mode with a plain buffer.
    /// Returns whether the same frame is worth another try, with plainer layouts. If not, the next
    /// mode starts with the best ones again.
    pub fn try_plainer_layouts(&mut self, reason: &str) -> bool {
        let refused = self.draw.swapchain.modifiers().to_vec();
        let more = self.draw.swapchain.plainer();
        if more {
            warn!(
                output = %self.name,
                ?refused,
                next = ?self.draw.swapchain.modifiers(),
                "the card refused the first frame, the same mode with a plainer buffer follows: {reason}"
            );
        } else {
            warn!(output = %self.name, ?refused, "the card refused the plainest buffer too: {reason}");
        }
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        more
    }

    /// For the log, as some screens stay black after such a change: what the kernel says of the link before
    /// it. `None`: the next frame does not change the signal.
    pub(super) fn link_before_switch(&self, card: &Card) -> Option<&'static str> {
        self.show.screen.changes_signal(card).then(|| {
            let port = card.port(self.show.screen.connector, false);
            match port.ok().and_then(|port| port.link_good) {
                Some(true) => "good",
                Some(false) => "bad",
                None => "unknown",
            }
        })
    }

    /// Before a VT switch: whoever draws next gets an SDR screen. One in HDR goes dark for that.
    pub fn leave_hdr(&mut self, card: &mut Card) {
        let carried = card.carries(self.show.screen.connector);
        let sdr = carried.is_some_and(|carried| !carried.becomes(&Signal::default()));
        if sdr && !self.hdr.comes_back() {
            return;
        }
        self.hdr.leave();
        if sdr {
            return;
        }
        if let Err(err) = self.show.screen.hand_over(card) {
            warn!(output = %self.name, "could not turn HDR off before the VT switch: {err}");
            return;
        }
        card.give_up(self.show.screen.crtc);
        self.stats.clear_pending_flip(false);
        self.went_dark();
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
    }

    /// Back to SDR with the next frame.
    pub fn refuse_hdr(&mut self, reason: &str) {
        warn!(output = %self.name, "HDR refused, the output stays SDR: {reason}");
        self.hdr.refuse(reason.to_string());
        self.draw.swapchain.start_with_the_best();
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Switch the output transform (call [`Self::test_transform`] first).
    pub fn set_transform(&mut self, transform: OutputTransform) {
        if self.transform == transform {
            return;
        }
        self.transform = transform;
        self.draw.swapchain.resize(self.framebuffer_size());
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
        self.ask(card, self.show.screen.mode, transform)
            .map_err(|e| format!("KMS rejected transform {}: {e}", transform.sway_name()))
    }

    /// Asks the kernel with buffers as the frames will have. Nothing changes on the screen.
    fn ask(&self, card: &mut Card, mode: Mode, transform: OutputTransform) -> Result<(), String> {
        let (width, height) = mode.size();
        let size = transform.transformed_size(u32::from(width).max(1), u32::from(height).max(1));
        self.draw.ask(size, self.hdr.on(), |buffer| {
            let picture = card
                .framebuffer(buffer, true)
                .map_err(|e| format!("test framebuffer: {e}"))?;
            self.show
                .screen
                .test(card, mode, transform, picture, size)
                .map_err(|e| e.to_string())
        })
    }

    /// Asks the kernel for `mode`, and has the next frame set it. A mode that is refused changes
    /// nothing.
    pub fn update_mode(&mut self, card: &mut Card, mode: Mode, scale: f32) -> Result<(), String> {
        // What the last Poise left may be this very mode. The first frame finds out.
        if card.state(self.show.screen.crtc).is_some() || !card.is_lit(self.show.screen.crtc) {
            self.ask(card, mode, self.transform)
                .map_err(|e| format!("the card refuses the mode: {e}"))?;
        }
        self.take_mode(mode, scale);
        Ok(())
    }

    /// Has the next frame set `mode`, whatever the kernel says.
    pub fn take_mode(&mut self, mode: Mode, scale: f32) {
        self.show.screen.mode = mode;
        self.planner.start_anew();
        self.draw.swapchain.start_with_the_best();
        self.scale = scale.clamp(0.25, 8.0);
        self.power.try_now();
        self.vrr.configure(self.vrr.setting);
        self.draw.swapchain.resize(self.framebuffer_size());
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }
}
