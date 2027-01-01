//! `wl_region`. The copy has them until #292.

use poise_math::Rect;
use poise_types::InputRegionOp;
use smithay::wayland::compositor::{RectangleKind, RegionAttributes, get_region_attributes};
use wayland_server::protocol::wl_region::WlRegion;

/// The steps of `region`, in their order.
#[must_use]
pub fn region_steps(region: &RegionAttributes) -> Vec<InputRegionOp> {
    let steps = region.rects.iter().map(|(kind, r)| {
        let (at, size) = (r.loc, r.size);
        let rect = Rect::new(at.x as f32, at.y as f32, size.w as f32, size.h as f32);
        match kind {
            RectangleKind::Add => InputRegionOp::Add(rect),
            RectangleKind::Subtract => InputRegionOp::Subtract(rect),
        }
    });
    steps.collect()
}

/// The steps of `region` as it is now. What the app does to it later changes nothing here.
pub(crate) fn region_of(region: &WlRegion) -> Vec<InputRegionOp> {
    region_steps(&get_region_attributes(region))
}
