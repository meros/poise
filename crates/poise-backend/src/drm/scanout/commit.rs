//! Hands a frame to the kernel: which picture goes on which plane.

use poise_buffer::Fence;
use poise_kms::{Card, CommitId, Crop, Framebuffer, Place};
use poise_math::{Rect, YuvCoding};
use poise_render::{FramePlan, OverlayPlanePlan};
use poise_types::OutputTransform;
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use tracing::info;

use super::KmsOutputPresenter;
use crate::drm::health::FrameError;
use crate::drm::screen::{Picture, Pointer};
use crate::state::PoiseState;

pub(super) struct PreparedOverlay {
    picture: Framebuffer,
    crop: Crop,
    place: Place,
    alpha: u16,
    coding: YuvCoding,
    ready: Option<Fence>,
    pub(super) buffer: RendererBuffer,
}

impl PreparedOverlay {
    fn picture(&self) -> Picture<'_> {
        Picture {
            picture: self.picture.clone(),
            crop: self.crop,
            place: self.place,
            transform: OutputTransform::Normal,
            alpha: self.alpha,
            coding: self.coding,
            ready: self.ready.as_ref(),
            damage: &[],
        }
    }
}

pub(super) fn crop_of(rect: Rect) -> Crop {
    Crop::new(rect.x.into(), rect.y.into(), rect.w.into(), rect.h.into())
}

pub(super) fn place_of(rect: Rect) -> Place {
    Place {
        x: rect.x.round() as i32,
        y: rect.y.round() as i32,
        width: rect.w.round().max(1.0) as u32,
        height: rect.h.round().max(1.0) as u32,
    }
}

/// Which pixels of a picture changed, when `crop` of it is shown at `place` on an output of `scale`.
/// Empty: all of them, or it is not worth telling.
pub(super) fn damage_in_picture(
    damage: &[Rect],
    output: Rect,
    scale: f32,
    crop: Crop,
    place: Place,
) -> Vec<[i32; 4]> {
    let scale = f64::from(scale.clamp(0.25, 8.0));
    // From where it changed on one axis to the picture's pixels, with all that it touches.
    let axis = |from: f32, to: f32, origin: f32, at: i32, length: u32, start: u32, crop: u32| {
        let on_screen = |v: f32| f64::from(v - origin) * scale - f64::from(at);
        let from = on_screen(from).floor().clamp(0.0, length.into());
        let to = on_screen(to).ceil().clamp(0.0, length.into());
        let whole = from <= 0.0 && to >= f64::from(length);
        let pixel =
            |v: f64| (f64::from(start) + v * f64::from(crop) / f64::from(length.max(1))) / 65536.0;
        // What 1/65536 of a pixel is off by is no pixel of its own.
        let first = (pixel(from) + 1e-3).floor() as i32;
        let end = (pixel(to) - 1e-3).ceil() as i32;
        (to > from).then_some((first, end, whole))
    };
    let mut pixels = Vec::with_capacity(damage.len());
    for d in damage.iter().filter_map(|d| d.intersection(output)) {
        let across = axis(
            d.x,
            d.right(),
            output.x,
            place.x,
            place.width,
            crop.x,
            crop.width,
        );
        let down = axis(
            d.y,
            d.bottom(),
            output.y,
            place.y,
            place.height,
            crop.y,
            crop.height,
        );
        let (Some((left, right, wide)), Some((top, bottom, tall))) = (across, down) else {
            continue;
        };
        if wide && tall {
            return Vec::new();
        }
        pixels.push([left, top, right, bottom]);
    }
    pixels
}

impl KmsOutputPresenter {
    /// What of the main picture changed, for `FB_DAMAGE_CLIPS`.
    pub(super) fn damage_clips(&self, plan: &FramePlan, crop: Crop, place: Place) -> Vec<[i32; 4]> {
        // The plan's damage does not say where a drawn pointer is, and was.
        let pointer = plan.draws_cursor() || self.frames.look().drawn_cursor;
        if self.transform != OutputTransform::Normal || pointer {
            return Vec::new();
        }
        let damage = &plan.graph().expanded_damage;
        damage_in_picture(damage, plan.output_rect(), self.scale, crop, place)
    }

    /// The windows that the planner gave a plane of their own, as the card shows them. `None` if one
    /// cannot be shown like that.
    pub(super) fn prepare_overlay_planes(
        &self,
        card: &mut Card,
        state: &PoiseState,
        plans: &[OverlayPlanePlan],
    ) -> Option<Vec<PreparedOverlay>> {
        let planes = &self.screen.planes.overlays;
        if plans.len() > planes.len() {
            return None;
        }
        let prepare = |(plan, plane): (&OverlayPlanePlan, _)| {
            let record = state.committed_buffers.get(&plan.buffer.id)?;
            let dmabuf = record.dmabuf.as_ref()?;
            if !Self::plane_reads(card, plane, record) {
                return None;
            }
            let ready = record.acquire_point.as_ref();
            Some(PreparedOverlay {
                picture: card.framebuffer(dmabuf, plan.buffer.opaque).ok()?,
                crop: crop_of(plan.src_rect),
                place: place_of(plan.dst_rect),
                alpha: (plan.alpha.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
                coding: record.coding,
                ready: ready.and_then(|point| point.fence().ok()),
                buffer: record.renderer_buffer.clone(),
            })
        };
        plans
            .iter()
            .zip(planes.iter().copied())
            .map(prepare)
            .collect()
    }

    /// The pointer's own plane with its picture at `at`.
    pub(super) fn pointer_at(&self, at: Option<(i32, i32)>) -> Option<Pointer> {
        let (picture, size) = self.cursor_fb.clone()?;
        at.map(|at| Pointer { picture, size, at })
    }

    /// Asks the kernel once. What it refuses, the screen does not show; it goes on with the frame
    /// before.
    pub(super) fn submit(
        &mut self,
        card: &mut Card,
        main: &Picture<'_>,
        overlays: &[PreparedOverlay],
        cursor_at: Option<(i32, i32)>,
    ) -> Result<CommitId, FrameError> {
        let sets_mode = self.screen.sets_mode(card);
        let refused = |refusal| FrameError::Refused { refusal, sets_mode };
        let overlays: Vec<_> = overlays.iter().map(PreparedOverlay::picture).collect();
        let pointer = self.pointer_at(cursor_at);
        let link_was = self.link_before_switch(card);
        let shown = self.screen.show(card, main, &overlays, pointer.as_ref());
        if shown.is_err() && self.power.lit() && !card.is_lit(self.screen.crtc) {
            self.went_dark();
        }
        let commit = shown.map_err(refused)?;
        if let Some(link_was) = link_was {
            let hdr = self.screen.signal.hdr;
            info!(
                output = %self.name,
                hdr = hdr.is_some(),
                peak_nits = hdr.map(|hdr| hdr.max_luminance),
                max_bpc = self.screen.signal.max_bpc,
                direct = self.screen.direct,
                link_was,
                "connector switched"
            );
        }
        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: Rect = Rect::new(100.0, 0.0, 1000.0, 500.0);
    const PLACE: Place = Place {
        x: 0,
        y: 0,
        width: 2000,
        height: 1000,
    };

    #[test]
    fn damage_goes_to_the_pixels_it_touches() {
        let same = Crop::whole((2000, 1000));
        let small = Rect::new(110.2, 20.0, 10.0, 5.0);
        let at = |crop, place| damage_in_picture(&[small], OUTPUT, 2.0, crop, place);
        assert_eq!(at(same, PLACE), [[20, 40, 41, 50]]);
        // A video of half the size, drawn larger by the plane.
        let half = Crop::whole((1000, 500));
        assert_eq!(at(half, PLACE), [[10, 20, 21, 25]]);
        // A part of a picture, below a black bar.
        let part = Crop::new(8.0, 4.0, 2000.0, 900.0);
        let below = Place {
            y: 30,
            height: 900,
            ..PLACE
        };
        assert_eq!(at(part, below), [[28, 14, 49, 24]]);
    }

    #[test]
    fn a_picture_that_changed_everywhere_needs_no_list() {
        let same = Crop::whole((2000, 1000));
        let of = |damage: &[Rect]| damage_in_picture(damage, OUTPUT, 2.0, same, PLACE);
        let small = Rect::new(110.0, 20.0, 10.0, 5.0);
        assert!(of(&[small, OUTPUT]).is_empty());
        assert!(of(&[]).is_empty());
        assert!(
            of(&[Rect::new(0.0, 0.0, 50.0, 50.0)]).is_empty(),
            "beside it"
        );
        assert_eq!(of(&[small, small]).len(), 2);
    }
}
