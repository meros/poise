//! The paint order: every node that draws something, from bottom to top. It is kept between frames,
//! and patched where only a few nodes changed.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::BuildHasherDefault;
use std::hash::Hash;
use std::hash::Hasher;
use std::sync::Arc;

use poise_math::{ColorDescription, Mat4, Rect, RenderingIntent};

use super::SceneGraph;
use super::changes::{damage_key, hash_f32, hash_layer_effects, hash_overrides};
use super::node::{HitTag, SceneNode, SceneNodeId, SceneNodeKind, SceneOverride, kind_surface};
use super::resolve::{ResolvedClip, ResolvedNode, scale_kind_geometry, scale_squircle};
use crate::fingerprint::Fingerprint;
use crate::surface::InputRegion;
use poise_types::SurfaceId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PaintCacheKey {
    pub(super) graph_gen: u64,
    surface_gen: u64,
    layer_effects_hash: u64,
    overrides_hash: u64,
}

pub(super) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<Fingerprint>>;

/// A paint order, and for each of its nodes its world AABB and visual fingerprint.
type PaintAndDamage = (Arc<[ResolvedNode]>, Arc<[(Rect, u64)]>);

#[derive(Debug)]
pub(super) struct PaintOrderCache {
    pub(super) key: Option<PaintCacheKey>,
    pub(super) nodes: Arc<[ResolvedNode]>,
    /// For each entry of `nodes`: what the damage diff compares (world AABB and fingerprint).
    pub(super) damage: Arc<[(Rect, u64)]>,
    pub(super) rebuilds: u64,
    /// What each node resolved to last time, reused while nothing it depends on changed.
    pub(super) resolved: FastMap<SceneNodeId, ResolvedCache>,
    /// The layer effects and overrides `resolved` was made with: a change clears it.
    pub(super) resolved_global: Option<(u64, u64)>,
    /// Counts the builds, to drop the entries of nodes that are no longer drawn.
    pub(super) build_seq: u64,
    /// Whether `nodes` may be patched where nodes changed ([`SceneGraph::patch_paint_order`]):
    /// no override hides the walk.
    pub(super) patchable: bool,
    /// Whether `nodes` has x-ray backdrops, whose content below follows the other windows: a
    /// patch redoes it for all of them.
    pub(super) tiles: bool,
    /// Room for the shares of a patch, kept between frames.
    pub(super) shares: Vec<(usize, f32)>,
    /// The key at the last damage diff, while only patches changed `nodes` since: `patched`
    /// then names every entry that may differ from that diff's snapshot.
    pub(super) since: Option<PaintCacheKey>,
    pub(super) patched: Vec<usize>,
    /// Times `nodes` was patched rather than built (for telemetry and tests).
    pub(super) patches: u64,
    /// `rebuilds` when `nodes` was last built by the whole walk, and for each entry when it was
    /// last written: what changed since a revision ([`SceneGraph::paint_order_changes_since`]).
    pub(super) built: u64,
    pub(super) entry_revs: Vec<u64>,
}

impl Default for PaintOrderCache {
    fn default() -> Self {
        Self {
            key: None,
            nodes: Arc::from([]),
            damage: Arc::from([]),
            rebuilds: 0,
            resolved: FastMap::default(),
            resolved_global: None,
            build_seq: 0,
            patchable: false,
            tiles: false,
            shares: Vec::new(),
            since: None,
            patched: Vec::new(),
            patches: 0,
            built: 0,
            entry_revs: Vec::new(),
        }
    }
}

/// A node changed since the paint order was made, and what decided its place in that order then.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Touched {
    pub(super) id: SceneNodeId,
    /// The generation of its first change since.
    pub(super) generation: u64,
    pub(super) parent: Option<SceneNodeId>,
    pub(super) z_index: i32,
    pub(super) below_parent: bool,
    pub(super) shows: bool,
    pub(super) children: u64,
}

/// At most this many changed nodes are patched into a paint order; more build it anew.
pub(super) const JOURNAL_LIMIT: usize = 64;

/// What identifies the list of `children` (their ids, in order).
pub(super) fn children_key(children: &[SceneNodeId]) -> u64 {
    let mut h = Fingerprint::default();
    children.hash(&mut h);
    h.finish()
}

/// What a node resolved to in the last paint-order build, and everything that went into it
/// besides the node itself and its surface (which `node_rev` and `surface_rev` stand for).
#[derive(Debug, Clone)]
pub(super) struct ResolvedCache {
    node_rev: u64,
    surface_rev: u64,
    world_transform: Mat4,
    opacity: f32,
    desaturation: f32,
    only_output: Option<Rect>,
    offscreen_clip: bool,
    clip_rect: Option<Rect>,
    ancestor_clips: Arc<[ResolvedClip]>,
    drawn: Drawn,
    seen: u64,
}

/// What a walk over the nodes reads and writes.
struct Walk<'a, 'w> {
    cache: Option<(&'w mut FastMap<SceneNodeId, ResolvedCache>, u64)>,
    out: &'w mut Vec<ResolvedNode>,
    /// What the damage diff compares, for each node of `out`.
    damage: &'w mut Vec<(Rect, u64)>,
    /// The children still to walk with their heights, those of the deepest group last.
    level: Vec<(i32, &'a SceneNode)>,
}

/// What a node came to when it was last resolved.
#[derive(Debug, Clone)]
enum Drawn {
    /// Nothing: it is faded out completely.
    Nothing,
    /// Something, but it had just changed. A node that moves changes in every frame, and a copy
    /// of it would never be used: it is kept once two frames in a row want the same.
    Changed,
    /// The node, and what the damage diff compares.
    Kept(Box<(ResolvedNode, Rect, u64)>),
}

/// What a node inherits from its ancestors in the paint-order walk.
#[derive(Clone, Copy)]
struct Inherited {
    transform: Mat4,
    opacity: f32,
    desaturation: f32,
    only_output: Option<Rect>,
    offscreen_clip: bool,
    clip_rect: Option<Rect>,
}

impl SceneGraph {
    /// Number of times the flattened paint-order cache has been rebuilt (for telemetry and tests).
    #[must_use]
    pub fn paint_order_cache_rebuilds(&self) -> u64 {
        self.paint_cache.lock().map_or(0, |c| c.rebuilds)
    }

    /// The paint order as it is now, its revision (the count of builds and patches), and whether
    /// `changed` holds the entries written after revision `rev`: a renderer that kept what it made
    /// of the paint order at `rev` makes those again (`poise_render::KeptGraph`). `false` when the
    /// whole list was built anew after `rev`.
    pub fn paint_order_changes_since(
        &self,
        rev: u64,
        changed: &mut Vec<usize>,
    ) -> (Arc<[ResolvedNode]>, u64, bool) {
        let nodes = self.collect_paint_order();
        let cache = (self.paint_cache.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        changed.clear();
        if cache.built > rev || cache.entry_revs.len() != nodes.len() {
            return (nodes, cache.rebuilds, false);
        }
        changed.extend(
            (cache.entry_revs.iter().enumerate())
                .filter(|&(_, &r)| r > rev)
                .map(|(i, _)| i),
        );
        (nodes, cache.rebuilds, true)
    }

    /// Make the next paint order by the walk over the whole scene, not by a patch: for tests that
    /// compare the two.
    #[doc(hidden)]
    pub fn walk_paint_order_in_full(&mut self) {
        self.structure_changed();
    }

    /// How many of those were patches of the list where nodes changed, not walks of the whole
    /// scene (for telemetry and tests).
    #[must_use]
    pub fn paint_order_patches(&self) -> u64 {
        self.paint_cache.lock().map_or(0, |c| c.patches)
    }

    /// Compute or return the generation-cached flattened back-to-front paint list
    /// (shared across `poise-render`, `poise-input`, and `poise-backend` with zero redundant
    /// tree traversals or `Vec` allocations when the graph hasn't changed).
    #[must_use]
    pub fn collect_paint_order(&self) -> Arc<[ResolvedNode]> {
        self.paint_order_and_damage().0
    }

    pub(super) fn cache_key(&self) -> PaintCacheKey {
        PaintCacheKey {
            graph_gen: self.generation,
            surface_gen: self.surfaces.generation(),
            layer_effects_hash: hash_layer_effects(&self.layer_effects),
            overrides_hash: hash_overrides(&self.overrides),
        }
    }

    /// The paint order, and for each of its nodes what the damage diff compares. Built again only
    /// when the graph changed, and then each node's resolved entry is reused while the node, its
    /// surface and what it inherits stay the same: a frame that moves one window resolves that
    /// window's nodes, not the desktop's.
    pub(super) fn paint_order_and_damage(&self) -> PaintAndDamage {
        let key = self.cache_key();
        let mut cache = self
            .paint_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.key == Some(key) {
            return (Arc::clone(&cache.nodes), Arc::clone(&cache.damage));
        }
        if let Some(made) = cache.key
            && made.surface_gen == key.surface_gen
            && made.layer_effects_hash == key.layer_effects_hash
            && made.overrides_hash == key.overrides_hash
            && self.structure_gen <= made.graph_gen
            && cache.patchable
            && self.patch_paint_order(&mut cache, made.graph_gen)
        {
            #[cfg(debug_assertions)]
            {
                let (full, full_damage) = self.build_paint_order(None);
                assert!(
                    *full == *cache.nodes && *full_damage == *cache.damage,
                    "a patched paint order differs from the full walk"
                );
            }
            cache.key = Some(key);
            cache.rebuilds = cache.rebuilds.wrapping_add(1);
            cache.patches = cache.patches.wrapping_add(1);
            return (Arc::clone(&cache.nodes), Arc::clone(&cache.damage));
        }
        let global = (key.layer_effects_hash, key.overrides_hash);
        if cache.resolved_global != Some(global) {
            cache.resolved.clear();
            cache.resolved_global = Some(global);
        }
        cache.build_seq = cache.build_seq.wrapping_add(1);
        let seq = cache.build_seq;
        let mut resolved = std::mem::take(&mut cache.resolved);
        let (nodes, damage) = self.build_paint_order(Some((&mut resolved, seq)));
        resolved.retain(|_, c| c.seen == seq);
        #[cfg(debug_assertions)]
        {
            let (full, full_damage) = self.build_paint_order(None);
            assert!(
                full == nodes && full_damage == damage,
                "the paint order reused a node that changed: a mutation did not touch its node"
            );
        }
        cache.resolved = resolved;
        cache.key = Some(key);
        cache.patchable =
            !(self.overrides.iter()).any(|ov| matches!(ov, SceneOverride::HideBaseLayer { .. }));
        cache.tiles = nodes.iter().any(|n| follows_content(&n.kind));
        cache.since = None;
        cache.patched.clear();
        cache.nodes = nodes.into();
        cache.damage = damage.into();
        cache.rebuilds = cache.rebuilds.wrapping_add(1);
        cache.built = cache.rebuilds;
        let (built, len) = (cache.built, cache.nodes.len());
        cache.entry_revs.clear();
        cache.entry_revs.resize(len, built);
        (Arc::clone(&cache.nodes), Arc::clone(&cache.damage))
    }

    /// Patch the paint order of `cache`, made at generation `made`, with the nodes changed since,
    /// which the journal lists: each changed subtree is resolved again and written over its
    /// entries, when it is drawn as as many entries as before, in the same order. A window that
    /// moves changes its own nodes alone, and a frame of it costs those, not the desktop (the drag
    /// shortcut). `false` when the paint order must be built anew: a node changed its height, its
    /// children or whether it shows, or more changed than the journal holds.
    fn patch_paint_order(&self, cache: &mut PaintOrderCache, made: u64) -> bool {
        let touched = self.journal.iter().filter(|t| t.generation > made);
        let mut roots: Vec<SceneNodeId> = Vec::new();
        for t in touched.clone() {
            let Some(node) = self.nodes.get(&t.id) else {
                return false;
            };
            if node.parent != t.parent
                || node.z_index != t.z_index
                || node.below_parent != t.below_parent
                || node.shows() != t.shows
                || children_key(&node.children) != t.children
                || t.id == self.root
            {
                return false;
            }
            // Under another changed node: that one's walk resolves it.
            let up = |id: &SceneNodeId| self.nodes.get(id).and_then(|n| n.parent);
            let under_changed = std::iter::successors(node.parent, up)
                .take(64)
                .any(|a| touched.clone().any(|o| o.id == a));
            if !under_changed {
                roots.push(t.id);
            }
        }
        let ancestor_none: Arc<[ResolvedClip]> = Arc::from([]);
        let mut chain: Vec<&SceneNode> = Vec::new();
        let mut out = Vec::new();
        let mut damage = Vec::new();
        let mut members: Vec<SceneNodeId> = Vec::new();
        for root in roots {
            // What the root inherits, from the scene's root down, as the walk gives it.
            chain.clear();
            let mut at = self.nodes.get(&root).and_then(|n| n.parent);
            while let Some(id) = at {
                let Some(node) = self.nodes.get(&id) else {
                    return false;
                };
                chain.push(node);
                at = node.parent;
                if chain.len() > 64 {
                    return false;
                }
            }
            if chain.last().is_none_or(|n| n.id != self.root) {
                return false;
            }
            let mut inherited = Some((
                Inherited {
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    desaturation: 0.0,
                    only_output: None,
                    offscreen_clip: false,
                    clip_rect: None,
                },
                Arc::clone(&ancestor_none),
            ));
            for node in chain.iter().rev() {
                inherited = inherited.and_then(|(parent, clips)| {
                    if !node.shows() {
                        return None;
                    }
                    let (next, own) = self.inherit(node, parent, &clips)?;
                    Some((next, own.unwrap_or(clips)))
                });
            }
            out.clear();
            damage.clear();
            let node = self
                .nodes
                .get(&root)
                .expect("a root of the patch is in the scene");
            if let Some((parent, clips)) = inherited
                && node.shows()
            {
                let mut walk = Walk {
                    cache: None,
                    out: &mut out,
                    damage: &mut damage,
                    level: Vec::new(),
                };
                self.walk_node(node, parent, &clips, &mut walk);
            }
            // Its entries before: they follow each other, as the walk goes depth first.
            members.clear();
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                if members.len() >= JOURNAL_LIMIT {
                    return false;
                }
                members.push(id);
                if let Some(n) = self.nodes.get(&id) {
                    stack.extend(n.children.iter().copied());
                }
            }
            let mut first = None;
            let mut count = 0;
            for (i, entry) in cache.nodes.iter().enumerate() {
                if members.contains(&entry.id) {
                    if first.is_some_and(|f| f + count != i) {
                        return false;
                    }
                    first.get_or_insert(i);
                    count += 1;
                }
            }
            if count != out.len() {
                return false;
            }
            let Some(first) = first else {
                continue;
            };
            let same_order = (cache.nodes[first..first + count].iter())
                .zip(&out)
                .all(|(a, b)| a.id == b.id);
            if !same_order {
                return false;
            }
            // Written in place when nothing else holds the list, as is usual between frames.
            if Arc::get_mut(&mut cache.nodes).is_none() {
                cache.nodes = Arc::from(&cache.nodes[..]);
            }
            if Arc::get_mut(&mut cache.damage).is_none() {
                cache.damage = Arc::from(&cache.damage[..]);
            }
            let nodes = Arc::get_mut(&mut cache.nodes).expect("the list is not shared");
            let keys = Arc::get_mut(&mut cache.damage).expect("the list is not shared");
            let rev = cache.rebuilds.wrapping_add(1);
            for (k, (node, key)) in out.drain(..).zip(damage.drain(..)).enumerate() {
                nodes[first + k] = node;
                keys[first + k] = key;
                cache.patched.push(first + k);
                cache.entry_revs[first + k] = rev;
            }
        }
        if cache.tiles {
            self.patch_content_below(cache);
        }
        true
    }

    /// After a patch, the x-ray backdrops whose content below changed (another window moved
    /// over or away from them, or they moved) are written with it, as the full walk would.
    /// Re-walked entries come out of the walk without it.
    fn patch_content_below(&self, cache: &mut PaintOrderCache) {
        let rev = cache.rebuilds.wrapping_add(1);
        let mut shares = std::mem::take(&mut cache.shares);
        content_below_shares(&cache.nodes, &mut shares);
        for &(i, share) in &shares {
            let rewalked = cache.entry_revs[i] == rev;
            if !rewalked && cache.nodes[i].content_below.to_bits() == share.to_bits() {
                continue;
            }
            if rewalked && share <= 0.0 {
                continue;
            }
            if Arc::get_mut(&mut cache.nodes).is_none() {
                cache.nodes = Arc::from(&cache.nodes[..]);
            }
            if Arc::get_mut(&mut cache.damage).is_none() {
                cache.damage = Arc::from(&cache.damage[..]);
            }
            let nodes = Arc::get_mut(&mut cache.nodes).expect("the list is not shared");
            let keys = Arc::get_mut(&mut cache.damage).expect("the list is not shared");
            let own = if rewalked {
                keys[i].1
            } else {
                damage_key(&nodes[i]).1
            };
            nodes[i].content_below = share;
            keys[i].1 = keyed_with_share(own, share);
            if !rewalked {
                cache.patched.push(i);
                cache.entry_revs[i] = rev;
            }
        }
        cache.shares = shares;
    }

    /// Resolve the paint order, reusing what `cache` holds (with the build's number) when given.
    fn build_paint_order(
        &self,
        cache: Option<(&mut FastMap<SceneNodeId, ResolvedCache>, u64)>,
    ) -> (Vec<ResolvedNode>, Vec<(Rect, u64)>) {
        // As many as last time, and some more: a node is most of a kilobyte, so a list that grows
        // step by step copies the desktop several times over.
        let expected = cache.as_ref().map_or(0, |(c, _)| c.len());
        let mut out = Vec::with_capacity(expected + 8);
        // What the damage diff compares, for each node of `out`.
        let mut damage: Vec<(Rect, u64)> = Vec::with_capacity(expected + 8);
        let hide_base = self.overrides.iter().find_map(|ov| match ov {
            SceneOverride::HideBaseLayer { backdrop_color } => Some(*backdrop_color),
            SceneOverride::InjectNode { .. } => None,
        });

        if let Some(backdrop_color) = hide_base {
            let root_rect = self
                .nodes
                .get(&self.root)
                .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |n| n.local_rect);
            out.push(ResolvedNode {
                id: SceneNodeId(u64::MAX - 1),
                kind: SceneNodeKind::SolidRect {
                    color: backdrop_color,
                },
                local_rect: root_rect,
                world_transform: Mat4::IDENTITY,
                world_bounds: root_rect,
                surface_bounds: root_rect,
                draw_rect: root_rect,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                local_clip: None,
                ancestor_clips: Arc::from([]),
                clip_rect: None,
                buffer: None,
                opaque: false,
                src_rect: None,
                input_region: InputRegion::Infinite,
                needs_offscreen_clip: false,
                hit: HitTag::Auto,
                content_below: 0.0,
                glass: None,
                fill_key: None,
                only_output: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            });
            damage.push(damage_key(&out[0]));
        } else {
            let ancestor_clips: Arc<[ResolvedClip]> = Arc::from([]);
            let mut walk = Walk {
                cache,
                out: &mut out,
                damage: &mut damage,
                level: Vec::with_capacity(64),
            };
            if let Some(root) = self.nodes.get(&self.root).filter(|n| n.shows()) {
                let inherited = Inherited {
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    desaturation: 0.0,
                    only_output: None,
                    offscreen_clip: false,
                    clip_rect: None,
                };
                self.walk_node(root, inherited, &ancestor_clips, &mut walk);
            }
        }

        // Append non-destructive injected override nodes sorted by z_index.
        let mut injected: Vec<&SceneOverride> = self
            .overrides
            .iter()
            .filter(|ov| matches!(ov, SceneOverride::InjectNode { .. }))
            .collect();
        injected.sort_by_key(|ov| match ov {
            SceneOverride::InjectNode { z_index, .. } => *z_index,
            SceneOverride::HideBaseLayer { .. } => i32::MIN,
        });

        for ov in injected {
            if let SceneOverride::InjectNode {
                id,
                kind,
                local_rect,
                transform,
                opacity,
                clip,
                ..
            } = ov
            {
                let resolved = self.resolve_kind_media(kind, *clip, *local_rect, *opacity);
                let world_bounds = transform.transform_rect_aabb(*local_rect);
                let surface_bounds = transform.transform_rect_aabb(resolved.draw_rect);
                let (sx, sy) = transform.approx_2d_scale();
                let world_scale = sx.min(sy).max(1e-4);
                let world_clip = scale_squircle(*clip, world_scale);
                let world_kind = scale_kind_geometry(kind, sx, sy);
                out.push(ResolvedNode {
                    id: *id,
                    kind: world_kind,
                    local_rect: *local_rect,
                    world_transform: *transform,
                    world_bounds,
                    surface_bounds,
                    draw_rect: resolved.draw_rect,
                    opacity: (*opacity * resolved.surf_alpha).clamp(0.0, 1.0),
                    desaturation: 0.0,
                    clip: world_clip,
                    local_clip: *clip,
                    ancestor_clips: Arc::from([]),
                    clip_rect: None,
                    buffer: resolved.buffer,
                    opaque: self.is_opaque(kind, resolved.buffer),
                    src_rect: resolved.src_rect,
                    input_region: resolved.input_region,
                    needs_offscreen_clip: resolved.needs_offscreen,
                    hit: HitTag::Auto,
                    content_below: 0.0,
                    glass: resolved.glass.map(|g| g.scaled(sx, sy)),
                    fill_key: self.fill_key_for(kind),
                    only_output: None,
                    color_description: resolved.color_description,
                    rendering_intent: resolved.rendering_intent,
                });
                damage.push(damage_key(out.last().expect("pushed")));
            }
        }

        mark_content_below(&mut out, &mut damage);
        (out, damage)
    }

    /// What `node` passes to what is under it, given what it inherits, and the clip stack of its
    /// own when it is a group with a clip. `None` when neither it nor anything under it is drawn
    /// (a blur behind an opaque surface, or a clip that leaves nothing).
    fn inherit(
        &self,
        node: &SceneNode,
        parent: Inherited,
        parent_clips: &Arc<[ResolvedClip]>,
    ) -> Option<(Inherited, Option<Arc<[ResolvedClip]>>)> {
        if let SceneNodeKind::BackdropBlur { surface, .. } = node.kind
            && !self
                .surfaces
                .get(surface)
                .is_some_and(crate::surface::SurfaceSource::is_translucent)
        {
            return None;
        }
        let world_transform = parent.transform * node.transform;
        let opacity = (parent.opacity * node.opacity).clamp(0.0, 1.0);
        let desaturation = (parent.desaturation + node.desaturation).clamp(0.0, 1.0);
        let only_output = node.only_output.or(parent.only_output);
        let clip_rect = match node.clip_rect {
            None => parent.clip_rect,
            Some(local) => {
                let world = world_transform.transform_rect_aabb(local);
                match parent.clip_rect {
                    None => Some(world),
                    Some(parent) => Some(parent.intersection(world).unwrap_or(Rect::ZERO)),
                }
            }
        };
        // Clipped away entirely: neither this node nor anything under it shows or is hit.
        if clip_rect.is_some_and(|c| c.w <= 0.0 || c.h <= 0.0) {
            return None;
        }

        // A group's clip bounds what is under it: one shared stack for all of its nodes.
        let group_clips: Option<Arc<[ResolvedClip]>> = if let SceneNodeKind::Group { .. } =
            node.kind
            && let Some(clip) = node.clip
        {
            let own = ResolvedClip {
                world_transform,
                local_rect: node.local_rect,
                clip,
            };
            Some(parent_clips.iter().copied().chain([own]).collect())
        } else {
            None
        };
        let child_offscreen_clip = match node.kind {
            SceneNodeKind::Group { offscreen_required } => {
                parent.offscreen_clip || offscreen_required
            }
            _ => parent.offscreen_clip,
        };
        let inherited = Inherited {
            transform: world_transform,
            opacity,
            desaturation,
            only_output,
            offscreen_clip: child_offscreen_clip,
            clip_rect,
        };
        Some((inherited, group_clips))
    }

    fn walk_node<'a>(
        &'a self,
        node: &'a SceneNode,
        parent: Inherited,
        parent_clips: &Arc<[ResolvedClip]>,
        walk: &mut Walk<'a, '_>,
    ) {
        let id = node.id;
        let Some((inherited, group_clips)) = self.inherit(node, parent, parent_clips) else {
            return;
        };
        let Inherited {
            transform: world_transform,
            opacity,
            desaturation,
            only_output,
            offscreen_clip: child_offscreen_clip,
            clip_rect,
        } = inherited;
        let ancestor_clips = group_clips.as_ref().unwrap_or(parent_clips);

        // Children paint by height, in the order they were added within one height: first those that
        // lie below this node, then itself, then the others.
        let first = walk.level.len();
        let children = node.children.iter().filter_map(|c| self.nodes.get(c));
        let shown = children.filter(|c| c.shows());
        walk.level.extend(shown.map(|c| (c.z_index, c)));
        let level = &mut walk.level[first..];
        let height = |(z, c): &(i32, &SceneNode)| (!c.below_parent, *z);
        if !level.is_sorted_by_key(height) {
            level.sort_by_key(height);
        }
        let below = first + level.partition_point(|(_, c)| c.below_parent);
        for at in first..below {
            let (_, child) = walk.level[at];
            self.walk_node(child, inherited, ancestor_clips, walk);
        }

        if !matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. }) {
            let node_rev = self.node_rev(id);
            let surface_rev = kind_surface(&node.kind).map_or(0, |s| self.surfaces.rev(s));
            let resolve = || {
                self.resolve_node(
                    node,
                    world_transform,
                    opacity,
                    desaturation,
                    only_output,
                    child_offscreen_clip,
                    clip_rect,
                    ancestor_clips,
                )
            };
            let mut push = |node: ResolvedNode, key: (Rect, u64)| {
                walk.out.push(node);
                walk.damage.push(key);
            };
            let entry = (walk.cache.as_mut()).map(|(c, seq)| (c.entry(id), *seq));
            match entry {
                None => {
                    if let Some(drawn) = resolve() {
                        let key = damage_key(&drawn);
                        push(drawn, key);
                    }
                }
                Some((Entry::Occupied(entry), seq))
                    if {
                        let entry = entry.get();
                        entry.node_rev == node_rev
                            && entry.surface_rev == surface_rev
                            && entry.world_transform == world_transform
                            && entry.opacity == opacity
                            && entry.desaturation == desaturation
                            && entry.only_output == only_output
                            && entry.offscreen_clip == child_offscreen_clip
                            && entry.clip_rect == clip_rect
                            && entry.ancestor_clips == *ancestor_clips
                    } =>
                {
                    let entry = entry.into_mut();
                    entry.seen = seq;
                    match &entry.drawn {
                        Drawn::Nothing => {}
                        Drawn::Kept(kept) => push(kept.0.clone(), (kept.1, kept.2)),
                        Drawn::Changed => {
                            if let Some(drawn) = resolve() {
                                let key = damage_key(&drawn);
                                entry.drawn = Drawn::Kept(Box::new((drawn.clone(), key.0, key.1)));
                                push(drawn, key);
                            }
                        }
                    }
                }
                Some((entry, seq)) => {
                    let drawn = resolve();
                    let now = ResolvedCache {
                        node_rev,
                        surface_rev,
                        world_transform,
                        opacity,
                        desaturation,
                        only_output,
                        offscreen_clip: child_offscreen_clip,
                        clip_rect,
                        ancestor_clips: Arc::clone(ancestor_clips),
                        drawn: if drawn.is_some() {
                            Drawn::Changed
                        } else {
                            Drawn::Nothing
                        },
                        seen: seq,
                    };
                    match entry {
                        Entry::Occupied(mut entry) => *entry.get_mut() = now,
                        Entry::Vacant(entry) => {
                            entry.insert(now);
                        }
                    }
                    if let Some(drawn) = drawn {
                        let key = damage_key(&drawn);
                        push(drawn, key);
                    }
                }
            }
        }

        for at in below..walk.level.len() {
            let (_, child) = walk.level[at];
            self.walk_node(child, inherited, ancestor_clips, walk);
        }
        walk.level.truncate(first);
    }
}

/// What the damage diff compares of `node`: its world AABB and visual fingerprint.
/// How far another window's content reaches under an x-ray tile, in logical pixels, before the
/// tile's backdrop is all real. Over that way it goes from one to the other, so that nothing
/// jumps when windows start or stop to overlap: the real blur also shows the neighbour's colours
/// beyond the neighbour's edge.
const CONTENT_BELOW_FADE: f32 = 48.0;

/// Whether `kind` shows the x-ray blur only while no other window's content lies under it.
fn follows_content(kind: &SceneNodeKind) -> bool {
    matches!(kind, SceneNodeKind::BackdropBlur { blur, xray: true, .. } if !blur.xray)
}

/// Set [`ResolvedNode::content_below`] on the x-ray backdrops of a paint order, and make the
/// damage diff see it: the whole backdrop changes with it, also when only the other window moved.
fn mark_content_below(nodes: &mut [ResolvedNode], damage: &mut [(Rect, u64)]) {
    let mut shares = Vec::new();
    content_below_shares(nodes, &mut shares);
    for (i, share) in shares {
        if share > 0.0 {
            nodes[i].content_below = share;
            damage[i].1 = keyed_with_share(damage[i].1, share);
        }
    }
}

/// The damage key of an x-ray backdrop whose own key is `own` and whose content below is
/// `share`: the key itself when there is none.
fn keyed_with_share(own: u64, share: f32) -> u64 {
    if share <= 0.0 {
        return own;
    }
    let mut h = Fingerprint::default();
    own.hash(&mut h);
    hash_f32(&mut h, share);
    h.finish()
}

/// For each x-ray backdrop of `nodes`, its index and the share of other windows' content below
/// it (0 for none), into `shares`.
fn content_below_shares(nodes: &[ResolvedNode], shares: &mut Vec<(usize, f32)>) {
    shares.clear();
    let tiles = nodes.iter().filter(|n| follows_content(&n.kind)).count();
    if tiles == 0 {
        return;
    }
    // The windows' content met so far, back to front.
    let mut below: Vec<(SurfaceId, Rect, f32, Option<Rect>)> = Vec::with_capacity(tiles);
    for (i, node) in nodes.iter().enumerate() {
        let tile = follows_content(&node.kind);
        let visible = match node.clip_rect {
            Some(clip) => node.world_bounds.intersection(clip),
            None => Some(node.world_bounds),
        };
        let Some(rect) = visible else {
            if tile {
                shares.push((i, 0.0));
            }
            continue;
        };
        match node.kind {
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. }
            | SceneNodeKind::CloneNode {
                source: surface, ..
            } => below.push((surface, rect, node.opacity, node.only_output)),
            SceneNodeKind::BackdropBlur { surface, .. } if tile => {
                let share = below
                    .iter()
                    .filter(|(s, _, _, output)| {
                        let same_output = output.is_none()
                            || node.only_output.is_none()
                            || *output == node.only_output;
                        *s != surface && same_output
                    })
                    .filter_map(|(_, r, opacity, _)| {
                        let hit = r.intersection(rect)?;
                        // Edges that touch at rest may overlap by a rounding error.
                        let depth = hit.w.min(hit.h) - 1.0;
                        let smallest = r.w.min(r.h).min(rect.w).min(rect.h);
                        let fade = CONTENT_BELOW_FADE.min(smallest * 0.5).max(1.0);
                        let t = (depth / fade).clamp(0.0, 1.0);
                        Some(t * t * (3.0 - 2.0 * t) * opacity)
                    })
                    .fold(0.0, f32::max);
                // Less than a step of 8 bits is nothing, and nearly all is all: one blur, not two.
                let share = match share {
                    s if s < 1.0 / 255.0 => 0.0,
                    s if s > 254.0 / 255.0 => 1.0,
                    s => s,
                };
                shares.push((i, share));
            }
            _ => {}
        }
    }
}
