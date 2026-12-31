//! Which part of an output is drawn again: each node's place in this frame and in the last.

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
    additions: u64,
}

impl DamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            rects: Vec::new(),
            full_damage: true,
            additions: 0,
        }
    }

    /// Goes up with everything that is added, and never down: whether something came since a
    /// moment, also when the damage of before was taken away in between.
    #[must_use]
    pub const fn additions(&self) -> u64 {
        self.additions
    }

    pub fn mark_full(&mut self) {
        self.additions += 1;
        self.full_damage = true;
        self.rects.clear();
    }

    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.full_damage
    }

    pub fn add_rect(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        self.additions += 1;
        if self.full_damage {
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
                self.diff_node(Some(old), next, false, &mut subrect_damage, &mut emitted);
            }
            return emitted;
        }
        type Fast = BuildHasherDefault<Fingerprint>;
        let drawn: HashSet<SceneNodeId, Fast> = curr.iter().map(|s| s.id).collect();
        // A node keeps its place when the nodes drawn in both frames are in the same order
        // around it: one that comes or goes before it moves its index, not its place, and
        // damages its own rect. Compared by index, one ring that showed damaged every node
        // painted after it, the whole output once there were enough of them.
        let mut by_id: HashMap<SceneNodeId, (&NodeDamageState, u32), Fast> =
            HashMap::with_capacity_and_hasher(prev.len(), Fast::default());
        for old in prev.iter().filter(|s| drawn.contains(&s.id)) {
            let rank = by_id.len() as u32;
            by_id.insert(old.id, (old, rank));
        }
        let mut rank = 0;
        for next in curr {
            let old = by_id.get(&next.id).copied();
            let reordered = old.is_some_and(|(_, was)| was != rank);
            if old.is_some() {
                rank += 1;
            }
            self.diff_node(
                old.map(|(o, _)| o),
                next,
                reordered,
                &mut subrect_damage,
                &mut emitted,
            );
        }
        for old in prev {
            if !drawn.contains(&old.id) && !old.world_aabb.is_empty() {
                self.add_rect(old.world_aabb);
                emitted.push(old.world_aabb);
            }
        }
        emitted
    }

    /// The damage of one node drawn now, against how it was drawn last (`None`: it was not).
    /// `reordered`: it is drawn in another order with the nodes drawn both times.
    pub(crate) fn diff_node(
        &mut self,
        old: Option<&NodeDamageState>,
        next: &NodeDamageState,
        reordered: bool,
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
        } else if old.visual_fingerprint != next.visual_fingerprint || reordered {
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

    /// A node that starts or stops being drawn damages its own rect, not every node painted after
    /// it.
    #[test]
    fn a_node_that_comes_damages_only_its_own_rect() {
        let node = |id: u64, x: f32, order: u32| NodeDamageState {
            id: SceneNodeId(id),
            world_aabb: Rect::new(x, 0.0, 10.0, 10.0),
            visual_fingerprint: id,
            buffer: None,
            paint_order: order,
        };
        let prev: Vec<_> = (0..100)
            .map(|i| node(100 + i, i as f32 * 20.0, i as u32))
            .collect();
        let mut curr = vec![node(1, 5000.0, 0)];
        curr.extend((0..100).map(|i| node(100 + i, i as f32 * 20.0, i as u32 + 1)));
        let mut tracker = DamageTracker::new();
        tracker.clear();
        assert_eq!(
            tracker.diff_snapshots(&prev, &curr, |_, _| None),
            vec![curr[0].world_aabb]
        );
        assert!(!tracker.is_full());
        // And it goes again.
        let mut tracker = DamageTracker::new();
        tracker.clear();
        assert_eq!(
            tracker.diff_snapshots(&curr, &prev, |_, _| None),
            vec![curr[0].world_aabb]
        );

        // Two nodes that change places are damaged both, and the rest not.
        let mut swapped = prev.clone();
        swapped.swap(3, 4);
        let mut tracker = DamageTracker::new();
        tracker.clear();
        let both = tracker.diff_snapshots(&prev, &swapped, |_, _| None);
        assert_eq!(both, vec![prev[4].world_aabb, prev[3].world_aabb]);
    }
}
