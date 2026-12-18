//! Pointer-constraint geometry (`zwp_pointer_constraints_v1`): region hit-testing and
//! confinement clamping in global logical coordinates.

use poise_math::{Point, Rect};

/// One `wl_region` operation, already translated to global coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RegionOp {
    Add(Rect),
    Subtract(Rect),
}

/// Whether `p` lies in the constraint region. `ops` empty means "the whole surface" (`bounds`).
/// The effective region is always intersected with the surface bounds.
#[must_use]
pub fn region_contains(ops: &[RegionOp], bounds: Rect, p: Point) -> bool {
    if !bounds.contains(p) {
        return false;
    }
    if ops.is_empty() {
        return true;
    }
    let mut inside = false;
    for op in ops {
        match *op {
            RegionOp::Add(r) if r.contains(p) => inside = true,
            RegionOp::Subtract(r) if r.contains(p) => inside = false,
            _ => {}
        }
    }
    inside
}

fn clamp_into(r: Rect, p: Point) -> Point {
    Point::new(
        p.x.clamp(r.x, (r.right() - 1.0).max(r.x)),
        p.y.clamp(r.y, (r.bottom() - 1.0).max(r.y)),
    )
}

/// Confine a pointer move from `prev` to `next` to the region: returns `next` when it is inside,
/// otherwise the closest in-region point found by clamping into each added rectangle, and `prev`
/// as a last resort (e.g. a region made only of subtractions).
#[must_use]
pub fn confine_point(ops: &[RegionOp], bounds: Rect, prev: Point, next: Point) -> Point {
    if region_contains(ops, bounds, next) {
        return next;
    }
    let candidates: Vec<Rect> = if ops.is_empty() {
        vec![bounds]
    } else {
        ops.iter()
            .filter_map(|op| match *op {
                RegionOp::Add(r) => r.intersection(bounds),
                RegionOp::Subtract(_) => None,
            })
            .collect()
    };
    let dist2 = |a: Point| {
        let dx = a.x - next.x;
        let dy = a.y - next.y;
        dx * dx + dy * dy
    };
    candidates
        .into_iter()
        .map(|r| clamp_into(r, next))
        .filter(|&c| region_contains(ops, bounds, c))
        .min_by(|a, b| dist2(*a).total_cmp(&dist2(*b)))
        .unwrap_or(prev)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SURFACE: Rect = Rect::new(100.0, 100.0, 400.0, 300.0);

    #[test]
    fn whole_surface_confinement_clamps_to_edges() {
        let prev = Point::new(200.0, 200.0);
        assert_eq!(
            confine_point(&[], SURFACE, prev, Point::new(250.0, 260.0)),
            Point::new(250.0, 260.0)
        );
        assert_eq!(
            confine_point(&[], SURFACE, prev, Point::new(900.0, 50.0)),
            Point::new(499.0, 100.0)
        );
        assert_eq!(
            confine_point(&[], SURFACE, prev, Point::new(-5.0, 380.0)),
            Point::new(100.0, 380.0)
        );
    }

    #[test]
    fn region_ops_apply_in_order() {
        let ops = [
            RegionOp::Add(Rect::new(100.0, 100.0, 200.0, 200.0)),
            RegionOp::Subtract(Rect::new(150.0, 150.0, 50.0, 50.0)),
            RegionOp::Add(Rect::new(400.0, 100.0, 50.0, 50.0)),
        ];
        assert!(region_contains(&ops, SURFACE, Point::new(110.0, 110.0)));
        assert!(!region_contains(&ops, SURFACE, Point::new(160.0, 160.0)));
        assert!(region_contains(&ops, SURFACE, Point::new(410.0, 110.0)));
        assert!(!region_contains(&ops, SURFACE, Point::new(350.0, 110.0)));
        // Region parts outside the surface never count.
        let outside = [RegionOp::Add(Rect::new(0.0, 0.0, 1000.0, 1000.0))];
        assert!(!region_contains(&outside, SURFACE, Point::new(50.0, 50.0)));
    }

    #[test]
    fn confinement_snaps_to_nearest_added_rect() {
        let ops = [
            RegionOp::Add(Rect::new(100.0, 100.0, 100.0, 100.0)),
            RegionOp::Add(Rect::new(400.0, 100.0, 100.0, 100.0)),
        ];
        let prev = Point::new(150.0, 150.0);
        assert_eq!(
            confine_point(&ops, SURFACE, prev, Point::new(380.0, 150.0)),
            Point::new(400.0, 150.0)
        );
        assert_eq!(
            confine_point(&ops, SURFACE, prev, Point::new(230.0, 150.0)),
            Point::new(199.0, 150.0)
        );
        // Only subtractions: nothing to snap to, pointer stays put.
        let none = [RegionOp::Subtract(SURFACE)];
        assert_eq!(
            confine_point(&none, SURFACE, prev, Point::new(300.0, 300.0)),
            prev
        );
    }
}
