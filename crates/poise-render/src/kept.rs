//! A render graph kept from frame to frame and patched where the paint order changed (the drag
//! shortcut). A window that moves changes its own entries of the paint order alone; the graph then
//! writes those entries again in place, redoes the culling only where they were and are (and where
//! that changes what is culled), and grows the frame's damage anew. Whatever it cannot patch
//! exactly it compiles in full, as [`RenderGraph::compile_for_output`] does, and debug builds
//! compare every patch with a full compile.

use std::collections::{BTreeMap, HashSet};

use poise_math::Rect;
use poise_scene::{ResolvedNode, SceneGraph, SurfaceId};
use poise_types::WindowBlur;

use crate::graph::{
    CullNode, Emitter, NodeRecord, Recorded, analyze_direct_scanout, clone_from_copy, cull_node,
    expand_damage_for_region, node_visible_on_output, part_of_window, plan_cursor_plane,
    plan_overlay_planes, shared_xray_blur, subtract_rect,
};
use crate::{
    CursorDescriptor, DrawOp, KmsCapabilities, KmsScanoutPlan, PassKind, PrimaryPlanePlan,
    RenderGraph,
};

/// Paint orders shorter than this are compiled every frame: two windows or so.
const SMALL: usize = 12;

/// The graph of one output, kept between frames. One per output, always given the same scene.
#[derive(Debug, Default)]
pub struct KeptGraph {
    graph: Option<RenderGraph>,
    kept: Option<Kept>,
    /// Frames patched rather than compiled (for telemetry and tests).
    patches: u64,
    changed: Vec<usize>,
    scratch: Scratch,
    /// The graph is lent out for the frame ([`Self::take`]).
    lent: bool,
}

/// Lists a patch reuses from frame to frame.
#[derive(Debug, Default)]
struct Scratch {
    occluders: Vec<Rect>,
    reads: Vec<Rect>,
    pieces: (Vec<Rect>, Vec<Rect>),
    redo: Vec<usize>,
}

/// [`rect_fully_covered_by`], with lists of its own: only occluders that meet `target` can take
/// anything from it, and taking them alone leaves the same pieces in the same order.
fn covered(target: Rect, occluders: &[Rect], pieces: &mut (Vec<Rect>, Vec<Rect>)) -> bool {
    let (remaining, next) = pieces;
    if target.is_empty() || occluders.is_empty() {
        return false;
    }
    remaining.clear();
    remaining.push(target);
    for &occ in occluders {
        if remaining.is_empty() {
            return true;
        }
        if occ.intersection(target).is_none() {
            continue;
        }
        next.clear();
        for r in remaining.iter() {
            subtract_rect(*r, occ, next);
            if next.len() > 64 {
                return false;
            }
        }
        std::mem::swap(remaining, next);
    }
    remaining.is_empty()
}

/// What the kept graph was made from, beside the graph.
#[derive(Debug)]
struct Kept {
    /// The scene's paint-order revision the graph is of.
    paint_rev: u64,
    output_rect: Rect,
    caps: KmsCapabilities,
    rec: Recorded,
    /// How many drawn entries draw each surface.
    sources: BTreeMap<SurfaceId, u32>,
}

impl KeptGraph {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Frames this graph patched rather than compiled.
    #[must_use]
    pub const fn patches(&self) -> u64 {
        self.patches
    }

    /// [`Self::compile`], for a caller that must own the graph: give it back with
    /// [`Self::give_back`] once it is drawn, unchanged, so that the next frame can patch it. One
    /// not given back is compiled in full next time.
    pub fn take(
        &mut self,
        scene: &SceneGraph,
        output_rect: Rect,
        damage: Vec<Rect>,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) -> RenderGraph {
        self.compile(scene, output_rect, damage, caps, cursor);
        self.lent = true;
        self.graph.take().expect("compiled")
    }

    /// The graph [`Self::take`] lent, unchanged.
    pub fn give_back(&mut self, graph: RenderGraph) {
        if std::mem::take(&mut self.lent) {
            self.graph = Some(graph);
        }
    }

    /// The graph of `scene` for this frame, as [`RenderGraph::compile_for_output`] makes it.
    pub fn compile(
        &mut self,
        scene: &SceneGraph,
        output_rect: Rect,
        damage: Vec<Rect>,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) -> &mut RenderGraph {
        self.lent = false;
        // A paint order this short compiles faster than it is patched (measured in the drag test's
        // scene: 1.65 µs against 1.92 µs with one window).
        if scene.collect_paint_order().len() < SMALL {
            self.kept = None;
            self.graph = Some(RenderGraph::compile_for_output(
                scene,
                output_rect,
                damage,
                caps,
                cursor,
            ));
            return self.graph.as_mut().expect("compiled");
        }
        let rev = self.kept.as_ref().map_or(0, |k| k.paint_rev);
        let mut changed = std::mem::take(&mut self.changed);
        let (paint, now, since) = scene.paint_order_changes_since(rev, &mut changed);
        let patched = since
            && self.kept.is_some()
            && self.patch(scene, &paint, &changed, output_rect, &damage, &caps, cursor);
        self.changed = changed;
        if patched {
            self.patches += 1;
            if let Some(kept) = &mut self.kept {
                kept.paint_rev = now;
            }
            #[cfg(debug_assertions)]
            {
                let full =
                    RenderGraph::compile_for_output(scene, output_rect, damage, caps, cursor);
                assert_eq!(
                    format!("{full:?}"),
                    format!("{:?}", self.graph.as_ref().expect("kept")),
                    "a patched render graph differs from a full compile"
                );
            }
        } else {
            self.compile_in_full(scene, &paint, now, output_rect, damage, caps, cursor);
        }
        self.graph.as_mut().expect("compiled")
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_in_full(
        &mut self,
        scene: &SceneGraph,
        paint: &[ResolvedNode],
        paint_rev: u64,
        output_rect: Rect,
        damage: Vec<Rect>,
        caps: KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) {
        let scale = caps.scale.clamp(0.25, 8.0);
        let cursor_plan = plan_cursor_plane(cursor, output_rect, &caps);
        if analyze_direct_scanout(paint, output_rect, &caps, cursor_plan).is_ok() {
            self.kept = None;
            self.graph = Some(RenderGraph::compile_for_output(
                scene,
                output_rect,
                damage,
                caps,
                cursor,
            ));
            return;
        }
        let reason = match analyze_direct_scanout(paint, output_rect, &caps, cursor_plan) {
            Err(reason) => reason,
            Ok(_) => unreachable!("checked above"),
        };
        let mut rec = Recorded::default();
        let output_color = caps.output_color.clone();
        let graph = RenderGraph::compile_composited_recorded(
            scene,
            paint,
            output_rect,
            damage,
            &caps,
            KmsScanoutPlan {
                primary: PrimaryPlanePlan::GpuComposite { reason },
                overlays: Vec::new(),
                cursor: cursor_plan,
                scale,
                async_flip: false,
            },
            output_color,
            Some(&mut rec),
        );
        self.graph = Some(graph);
        self.kept = rec.patchable.then(|| {
            let mut sources = BTreeMap::new();
            for source in rec.records.iter().filter_map(|r| r.source) {
                *sources.entry(source).or_insert(0) += 1;
            }
            Kept {
                paint_rev,
                output_rect,
                caps,
                rec,
                sources,
            }
        });
    }

    /// Patch the kept graph where the paint order changed (`changed`). `false` when it cannot be
    /// patched exactly: the caller compiles in full, which overwrites whatever this changed.
    #[allow(clippy::too_many_arguments)]
    fn patch(
        &mut self,
        scene: &SceneGraph,
        paint: &[ResolvedNode],
        changed: &[usize],
        output_rect: Rect,
        damage: &[Rect],
        caps: &KmsCapabilities,
        cursor: Option<CursorDescriptor>,
    ) -> bool {
        let (Some(kept), Some(graph)) = (self.kept.as_mut(), self.graph.as_mut()) else {
            return false;
        };
        let rec = &mut kept.rec;
        if kept.output_rect != output_rect
            || kept.caps != *caps
            || rec.records.len() != paint.len()
            || rec.cull.len() != paint.len()
            || rec.xray_seen.len() != paint.len()
        {
            return false;
        }
        let scale = caps.scale.clamp(0.25, 8.0);
        let cursor_plan = plan_cursor_plane(cursor, output_rect, caps);
        let Err(reason) = analyze_direct_scanout(paint, output_rect, caps, cursor_plan) else {
            return false;
        };

        self.scratch.redo.clear();
        self.scratch.redo.extend_from_slice(changed);
        let mut culled_count = graph.culled_nodes;
        cull_again(
            rec,
            paint,
            output_rect,
            scale,
            &mut self.scratch,
            &mut culled_count,
        );

        let (overlays, overlay) = plan_overlay_planes(paint, &rec.culled, output_rect, caps);
        if overlay != rec.overlay {
            return false;
        }
        // The x-ray pass stays with the entry that drew it, or the graph is compiled anew.
        let xray = shared_xray_blur(paint, &rec.culled, output_rect).map(|blur| {
            let at = (0..paint.len()).find(|&i| {
                !rec.culled[i]
                    && !rec.overlay.contains(&i)
                    && part_of_window(&paint[i].kind)
                    && node_visible_on_output(&paint[i], output_rect)
            });
            (blur, at)
        });
        if xray != rec.xray {
            return false;
        }
        let xray_at = xray.and_then(|(blur, at)| Some((blur, at?)));

        if !write_again(
            kept,
            graph,
            scene,
            paint,
            &mut self.scratch.redo,
            scale,
            xray_at,
        ) {
            return false;
        }

        let mut expanded = damage.to_vec();
        for &(_, region, radius) in &kept.rec.growths {
            expand_damage_for_region(&mut expanded, region, radius, output_rect);
        }
        graph.expanded_damage = expanded;
        graph.culled_nodes = culled_count;
        graph.unique_surface_sources = kept.sources.len();
        graph.kms_plan = KmsScanoutPlan {
            primary: PrimaryPlanePlan::GpuComposite { reason },
            overlays,
            cursor: cursor_plan,
            scale,
            async_flip: false,
        };
        true
    }
}

/// Decide again what is culled, front to back: a node that changed (`scratch.redo`), and one that
/// meets what changed in front of it (what a changed or newly culled node hides or reads). Nodes
/// whose culling changes join `scratch.redo`, which stays in order.
fn cull_again(
    rec: &mut Recorded,
    paint: &[ResolvedNode],
    output_rect: Rect,
    scale: f32,
    scratch: &mut Scratch,
    culled_count: &mut usize,
) {
    let inv_scale = 1.0 / scale;
    let mut moved: Vec<Rect> = Vec::new();
    let contribution = |c: &CullNode, out: &mut Vec<Rect>| {
        out.extend(c.occluder);
        out.extend_from_slice(&c.reads);
    };
    for &i in &scratch.redo {
        let new = cull_node(&paint[i], output_rect, inv_scale);
        contribution(&rec.cull[i], &mut moved);
        contribution(&new, &mut moved);
        rec.cull[i] = new;
    }
    let meets = |a: Rect, b: Rect| a.intersects(b) || a.intersection(b).is_some();
    // What the nodes drawn in front hide and read, front first, as the full culling has it.
    scratch.occluders.clear();
    scratch.reads.clear();
    // Whether an x-ray blur is drawn in front: what is not part of a window stays behind it.
    let mut xray_active = false;
    for j in (0..paint.len()).rev() {
        let c = &rec.cull[j];
        let xray_flipped = rec.xray_seen[j] != xray_active;
        rec.xray_seen[j] = xray_active;
        if !c.takes_part {
            // Culling passes over it, as the full culling does: it is never culled.
            if rec.culled[j] {
                rec.culled[j] = false;
                *culled_count -= 1;
                if let Err(at) = scratch.redo.binary_search(&j) {
                    scratch.redo.insert(at, j);
                }
            }
            continue;
        }
        let decide = scratch.redo.binary_search(&j).is_ok()
            || (xray_flipped && !c.is_window)
            || c.target.is_some_and(|t| moved.iter().any(|&m| meets(m, t)));
        if decide {
            let culled = c.target.is_some_and(|target| {
                !(xray_active && !c.is_window)
                    && !scratch.reads.iter().any(|r| r.intersects(target))
                    && covered(target, &scratch.occluders, &mut scratch.pieces)
            });
            if culled != rec.culled[j] {
                rec.culled[j] = culled;
                if culled {
                    *culled_count += 1;
                } else {
                    *culled_count -= 1;
                }
                contribution(c, &mut moved);
                if let Err(at) = scratch.redo.binary_search(&j) {
                    scratch.redo.insert(at, j);
                }
            }
        }
        if !rec.culled[j] {
            scratch.reads.extend_from_slice(&c.reads);
            scratch.occluders.extend(c.occluder);
            xray_active |= c.xray;
        }
    }
}

/// Write each entry of `queue` again, in paint order; `false` when one cannot be written alone. One
/// whose clip after it changed makes the next one start from another clip, which may write a clip
/// operation more or less: that one joins the queue.
fn write_again(
    kept: &mut Kept,
    graph: &mut RenderGraph,
    scene: &SceneGraph,
    paint: &[ResolvedNode],
    queue: &mut Vec<usize>,
    scale: f32,
    xray_at: Option<(WindowBlur, usize)>,
) -> bool {
    let rec = &mut kept.rec;
    let output_rect = kept.output_rect;
    let Some((main, others)) = graph.passes.split_last_mut() else {
        return false;
    };
    let PassKind::MainComposite { ops } = &mut main.kind else {
        return false;
    };
    let trailing = rec.records.last().is_some_and(|r| r.exit_clip.is_some());
    if trailing {
        ops.pop();
    }
    let mut next = 0;
    while let Some(&j) = queue.get(next) {
        next += 1;
        let node = &paint[j];
        let old = rec.records[j].clone();
        let entry = j.checked_sub(1).and_then(|p| rec.records[p].exit_clip);
        let drawn = !rec.culled[j]
            && !rec.overlay.contains(&j)
            && node_visible_on_output(node, output_rect);
        if drawn
            && (node.needs_offscreen_clip && node.clip.is_some() || clone_from_copy(node, scale))
        {
            return false;
        }
        let mut emit = Emitter {
            scene,
            paint_list: paint,
            culled: &rec.culled,
            overlay_node_indices: &rec.overlay,
            output_rect,
            scale,
            passes: Vec::new(),
            pass_base: old.passes.start,
            main_deps: Vec::new(),
            mipmap_passes: BTreeMap::new(),
            unique_sources: BTreeMap::new(),
            expanded_damage: Vec::new(),
            growths: Vec::new(),
            ops: Vec::new(),
            consumed_by_group: HashSet::new(),
            xray_blur: xray_at.and_then(|(blur, at)| (at == j).then_some(blur)),
            current_clip: entry,
        };
        if drawn {
            emit.emit(j);
        }
        if emit.passes.len() != old.passes.len() || !emit.consumed_by_group.is_empty() {
            return false;
        }
        for (k, pass) in emit.passes.into_iter().enumerate() {
            others[old.passes.start + k] = pass;
        }
        let new_ops = emit.ops.len();
        ops.splice(old.ops.clone(), emit.ops);
        if new_ops != old.ops.len() {
            for r in &mut rec.records[j + 1..] {
                r.ops = r.ops.start + new_ops - old.ops.len()..r.ops.end + new_ops - old.ops.len();
            }
        }
        // The growths of the damage, in paint order.
        let at = rec.growths.partition_point(|g| g.0 < j);
        let end = at + rec.growths[at..].iter().take_while(|g| g.0 == j).count();
        rec.growths.splice(at..end, emit.growths);
        let source = if drawn {
            crate::graph::drawn_source(node)
        } else {
            None
        };
        if old.source != source {
            count_source(&mut kept.sources, old.source, source);
        }
        let exit_clip = emit.current_clip;
        rec.records[j] = NodeRecord {
            ops: old.ops.start..old.ops.start + new_ops,
            passes: old.passes,
            exit_clip,
            source,
        };
        if exit_clip != old.exit_clip
            && j + 1 < paint.len()
            && let Err(at) = queue.binary_search(&(j + 1))
        {
            queue.insert(at, j + 1);
        }
    }
    if rec.records.last().is_some_and(|r| r.exit_clip.is_some()) {
        ops.push(DrawOp::Clip { rect: None });
    }
    true
}

/// An entry that drew the surface `old` draws `new` now.
fn count_source(
    sources: &mut BTreeMap<SurfaceId, u32>,
    old: Option<SurfaceId>,
    new: Option<SurfaceId>,
) {
    if let Some(s) = old
        && let Some(n) = sources.get_mut(&s)
    {
        *n -= 1;
        if *n == 0 {
            sources.remove(&s);
        }
    }
    if let Some(s) = new {
        *sources.entry(s).or_insert(0) += 1;
    }
}
