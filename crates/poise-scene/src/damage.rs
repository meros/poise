use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

use poise_math::Rect;

use crate::fingerprint::Fingerprint;
use crate::graph::SceneNodeId;
use crate::surface::BufferHandle;

/// Per-node visual snapshot in world space used to diff consecutive frames and emit tight
/// `old_world_aabb ∪ new_world_aabb` damage rects without falling back to full-screen redraws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeDamageState {
    pub id: SceneNodeId,
    /// Full world-space bounding box painted by this node (`world_bounds ∪ surface_bounds`).
    pub world_aabb: Rect,
    /// Deterministic 64-bit fingerprint of visual state (kind, transform, opacity, desaturation,
    /// clip, src_rect, glass, fill_key, only_output, colorimetry). Excludes buffer handle so
    /// same-size client buffer commits can use tight sub-rect surface damage.
    pub visual_fingerprint: u64,
    /// Effective surface buffer attached to this node, if any.
    pub buffer: Option<BufferHandle>,
    /// Paint-order z-rank (back-to-front index).
    pub paint_order: u32,
}

/// Per-output damage accumulator with world-space diffing and blur-radius expansion.
#[derive(Debug, Default, Clone)]
pub struct DamageTracker {
    rects: Vec<Rect>,
    full_damage: bool,
}

impl DamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            rects: Vec::new(),
            full_damage: true,
        }
    }

    pub fn mark_full(&mut self) {
        self.full_damage = true;
        self.rects.clear();
    }

    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.full_damage
    }

    pub fn add_rect(&mut self, rect: Rect) {
        if self.full_damage || rect.is_empty() {
            return;
        }
        self.rects.push(rect);
        if self.rects.len() > 64 {
            let merged = self.rects.drain(..).fold(Rect::ZERO, |acc, r| acc.union(r));
            self.rects.push(merged);
        }
    }

    pub fn add_rects(&mut self, rects: impl IntoIterator<Item = Rect>) {
        for r in rects {
            self.add_rect(r);
        }
    }

    /// Record damage for a node that moved or resized from `old_world` to `new_world`.
    ///
    /// Overlapping or nearby rects (within 16px) are merged into a single tight `old ∪ new` AABB;
    /// distant rects (e.g. a window teleporting between two monitors) are emitted individually so
    /// the empty space between outputs is never damaged while still covering `old ∪ new`.
    pub fn add_moved_rect(&mut self, old_world: Rect, new_world: Rect) -> [Option<Rect>; 2] {
        let emitted = if old_world.is_empty() || new_world.is_empty() {
            [old_world, new_world].map(|r| (!r.is_empty()).then_some(r))
        } else if old_world.expand(16.0).intersects(new_world) {
            [Some(old_world.union(new_world)), None]
        } else {
            [Some(old_world), Some(new_world)]
        };
        self.add_rects(emitted.into_iter().flatten());
        emitted
    }

    /// Diff two world-space frame snapshots and record exact damage rects for every added,
    /// removed, moved/resized, visually modified, or reordered node.
    ///
    /// For nodes whose ONLY change is a same-size `BufferHandle` commit, `subrect_damage` is
    /// consulted so clients sending tight `wl_surface.damage_buffer` rects avoid damaging the
    /// entire window. Returns all newly emitted world-space rects.
    pub fn diff_snapshots(
        &mut self,
        prev: &[NodeDamageState],
        curr: &[NodeDamageState],
        mut subrect_damage: impl FnMut(SceneNodeId, &NodeDamageState) -> Option<Vec<Rect>>,
    ) -> Vec<Rect> {
        let mut emitted = Vec::new();
        // Snapshots are in paint order. When the same nodes are drawn in the same order (a
        // buffer commit, a node that moved without changing places) the nodes pair up by
        // position: no lookup by id (step 7b part 2, item C).
        if prev.len() == curr.len() && prev.iter().zip(curr).all(|(a, b)| a.id == b.id) {
            for (old, next) in prev.iter().zip(curr) {
                self.diff_node(Some(old), next, &mut subrect_damage, &mut emitted);
            }
            return emitted;
        }
        type Fast = BuildHasherDefault<Fingerprint>;
        let by_id: HashMap<SceneNodeId, &NodeDamageState, Fast> =
            prev.iter().map(|s| (s.id, s)).collect();
        for next in curr {
            self.diff_node(
                by_id.get(&next.id).copied(),
                next,
                &mut subrect_damage,
                &mut emitted,
            );
        }
        let drawn: HashSet<SceneNodeId, Fast> = curr.iter().map(|s| s.id).collect();
        for old in prev {
            if !drawn.contains(&old.id) && !old.world_aabb.is_empty() {
                self.add_rect(old.world_aabb);
                emitted.push(old.world_aabb);
            }
        }
        emitted
    }

    /// The damage of one node drawn now, against how it was drawn last (`None`: it was not).
    fn diff_node(
        &mut self,
        old: Option<&NodeDamageState>,
        next: &NodeDamageState,
        subrect_damage: &mut impl FnMut(SceneNodeId, &NodeDamageState) -> Option<Vec<Rect>>,
        emitted: &mut Vec<Rect>,
    ) {
        let Some(old) = old else {
            if !next.world_aabb.is_empty() {
                self.add_rect(next.world_aabb);
                emitted.push(next.world_aabb);
            }
            return;
        };
        if !old.world_aabb.approx_eq(next.world_aabb, 0.01) {
            emitted.extend(
                self.add_moved_rect(old.world_aabb, next.world_aabb)
                    .into_iter()
                    .flatten(),
            );
        } else if old.visual_fingerprint != next.visual_fingerprint
            || old.paint_order != next.paint_order
        {
            if !next.world_aabb.is_empty() {
                self.add_rect(next.world_aabb);
                emitted.push(next.world_aabb);
            }
        } else if old.buffer != next.buffer {
            let same_buffer_shape = matches!(
                (old.buffer, next.buffer),
                (Some(a), Some(b))
                    if a.width == b.width
                        && a.height == b.height
                        && a.opaque == b.opaque
            );
            // Known sub-rect damage, possibly none at all when every damaged
            // rect lies where the node is not seen (outside its bounds or clip).
            if same_buffer_shape && let Some(subrects) = subrect_damage(next.id, next) {
                for r in subrects {
                    if !r.is_empty() {
                        self.add_rect(r);
                        emitted.push(r);
                    }
                }
            } else if !next.world_aabb.is_empty() {
                self.add_rect(next.world_aabb);
                emitted.push(next.world_aabb);
            }
        }
    }

    /// Expand any damage rect intersecting a blurred region by `blur_radius`
    /// so Dual-Kawase blur halos never leave stale edges.
    pub fn expand_for_blur(&mut self, blur_region: Rect, blur_radius: f32) {
        if self.full_damage || blur_radius <= 0.0 || blur_region.is_empty() {
            return;
        }
        let mut expanded = Vec::new();
        for r in &self.rects {
            if let Some(hit) = r.intersection(blur_region) {
                expanded.push(hit.expand(blur_radius));
            }
        }
        self.rects.extend(expanded);
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.full_damage || !self.rects.is_empty()
    }

    /// Non-destructively resolve damage rects clipped to `output_bounds` (for multi-output frames).
    #[must_use]
    pub fn clipped(&self, output_bounds: Rect) -> Vec<Rect> {
        if self.full_damage {
            return if output_bounds.is_empty() {
                Vec::new()
            } else {
                vec![output_bounds]
            };
        }
        let mut out = Vec::with_capacity(self.rects.len());
        for r in self
            .rects
            .iter()
            .filter_map(|r| r.intersection(output_bounds))
        {
            // One rectangle that holds the whole output is all the damage there is: the others
            // would only be compared with every blur and glass region of the frame.
            if r == output_bounds {
                return vec![output_bounds];
            }
            out.push(r);
        }
        out
    }

    /// Clear all accumulated damage after every output has consumed it.
    pub fn clear(&mut self) {
        self.full_damage = false;
        self.rects.clear();
    }

    /// Resolve damage rects clipped to `output_bounds` and reset tracker for the next frame.
    pub fn take_clipped(&mut self, output_bounds: Rect) -> Vec<Rect> {
        let out = self.clipped(output_bounds);
        self.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rectangle over the whole output makes the rest of the damage needless.
    #[test]
    fn damage_over_the_whole_output_is_one_rectangle() {
        let mut tracker = DamageTracker::new();
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let _ = tracker.take_clipped(output);
        tracker.add_rect(Rect::new(10.0, 10.0, 50.0, 50.0));
        tracker.add_rect(Rect::new(-20.0, -20.0, 2000.0, 1000.0));
        tracker.add_rect(Rect::new(100.0, 100.0, 50.0, 50.0));
        assert_eq!(tracker.take_clipped(output), vec![output]);

        tracker.add_rect(Rect::new(10.0, 10.0, 50.0, 50.0));
        tracker.add_rect(Rect::new(100.0, 100.0, 50.0, 50.0));
        assert_eq!(tracker.take_clipped(output).len(), 2);
    }

    #[test]
    fn blur_damage_expands_intersecting_damage() {
        let mut tracker = DamageTracker::new();
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let _ = tracker.take_clipped(output);

        tracker.add_rect(Rect::new(100.0, 100.0, 50.0, 50.0));
        tracker.expand_for_blur(Rect::new(80.0, 80.0, 200.0, 200.0), 16.0);
        let taken = tracker.take_clipped(output);
        assert!(
            taken
                .iter()
                .any(|r| r.approx_eq(Rect::new(84.0, 84.0, 82.0, 82.0), 0.1))
        );
    }

    #[test]
    fn diff_snapshots_emits_tight_union_for_moved_and_zero_for_unchanged() {
        let mut tracker = DamageTracker::new();
        tracker.clear();

        let n1 = SceneNodeId(10);
        let n2 = SceneNodeId(11);
        let prev = vec![
            NodeDamageState {
                id: n1,
                world_aabb: Rect::new(10.0, 20.0, 100.0, 80.0),
                visual_fingerprint: 1,
                buffer: None,
                paint_order: 0,
            },
            NodeDamageState {
                id: n2,
                world_aabb: Rect::new(500.0, 50.0, 200.0, 150.0),
                visual_fingerprint: 2,
                buffer: None,
                paint_order: 1,
            },
        ];

        // Identical snapshot -> zero damage.
        let same = tracker.diff_snapshots(&prev, &prev, |_, _| None);
        assert!(same.is_empty());
        assert!(!tracker.is_dirty());

        // Move n1 by +10px horizontally, leave n2 untouched.
        let mut curr = prev.clone();
        curr[0].world_aabb = Rect::new(20.0, 20.0, 100.0, 80.0);
        let moved = tracker.diff_snapshots(&prev, &curr, |_, _| None);
        assert_eq!(moved.len(), 1);
        assert!(moved[0].approx_eq(Rect::new(10.0, 20.0, 110.0, 80.0), 0.01));
        assert!(!tracker.is_full());
    }
}
