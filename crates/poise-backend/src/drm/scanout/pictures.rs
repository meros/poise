//! From the plan's rectangles and the apps' buffers to pictures that the card can show.

use poise_kms::{Card, Crop, Place};
use poise_math::Rect;
use poise_render::{FramePlan, ScanoutDemotionReason};
use poise_scene::BufferHandle;
use poise_types::OutputTransform;
use smithay::reexports::drm::control::plane;
use tracing::debug;

use super::{FrameBuffer, KmsOutputPresenter};
use crate::state::PoiseState;
use poise_kms::showing::{Layered, NotShown, Window};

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
        let pointer = plan.draws_cursor() || self.show.frames().look().drawn_cursor;
        if self.transform != OutputTransform::Normal || pointer {
            return Vec::new();
        }
        let damage = &plan.graph().expanded_damage;
        damage_in_picture(damage, plan.output_rect(), self.scale, crop, place)
    }

    /// A client's own buffer for `plane`, or why it has to be drawn.
    pub(super) fn client_picture(
        &self,
        card: &mut Card,
        state: &PoiseState,
        plane: plane::Handle,
        buffer: BufferHandle,
        layout: (Crop, Place, u16),
    ) -> Result<Layered<FrameBuffer>, ScanoutDemotionReason> {
        let record = state.committed_buffers.get(&buffer.id);
        let Some((record, picture)) = record.and_then(|r| Some((r, r.dmabuf.as_ref()?))) else {
            return Err(ScanoutDemotionReason::NotADmabuf);
        };
        let ready = record.acquire_point.as_ref();
        let window = Window {
            picture,
            opaque: buffer.opaque,
            coding: record.coding,
            ready: ready.and_then(|point| point.fence().ok()),
            buffer: FrameBuffer::Client(buffer.id, record.renderer_buffer.clone()),
        };
        self.show
            .window(card, plane, window, layout)
            .map_err(|why| match why {
                NotShown::Coding => ScanoutDemotionReason::VideoCoding,
                NotShown::Buffer(err) => {
                    debug!(output = %self.name, "the card does not show a window's buffer: {err}");
                    ScanoutDemotionReason::FramebufferRefused
                }
            })
    }

    /// The windows that the plan gives a plane of their own. `None` if one cannot be shown like that.
    pub(super) fn overlay_pictures(
        &self,
        card: &mut Card,
        state: &PoiseState,
        plan: &FramePlan,
    ) -> Option<Vec<Layered<FrameBuffer>>> {
        let (windows, planes) = (plan.overlays(), &self.show.screen.planes.overlays);
        if windows.len() > planes.len() {
            return None;
        }
        let on_plane = windows.iter().zip(planes.iter().copied());
        on_plane
            .map(|(window, plane)| {
                let alpha = (window.alpha.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
                let layout = (crop_of(window.src_rect), place_of(window.dst_rect), alpha);
                self.client_picture(card, state, plane, window.buffer, layout)
                    .ok()
            })
            .collect()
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
