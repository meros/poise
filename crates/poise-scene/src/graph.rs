//! The scene graph: a tree of nodes with springs, and what of it changed since the last frame.

mod changes;
mod node;
mod order;
mod resolve;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use poise_math::{Mat4, Rect};
use poise_types::{LayerEffects, WindowId};

use crate::damage::{DamageTracker, NodeDamageState};
use crate::surface::{SurfaceId, SurfaceStore};

pub use node::{
    About, CrossfadeParams, HeavySides, HitTag, RoundedRect, SceneNode, SceneNodeId, SceneNodeKind,
    SceneOverride, ViewCut,
};
use order::{FastMap, JOURNAL_LIMIT, PaintCacheKey, PaintOrderCache, Touched, children_key};
pub use resolve::{ResolvedClip, ResolvedGlass, ResolvedNode};

/// Retained, transformable, multi-instanced scene graph.
#[derive(Debug)]
pub struct SceneGraph {
    next_id: u64,
    generation: u64,
    pub root: SceneNodeId,
    pub nodes: BTreeMap<SceneNodeId, SceneNode>,
    pub surfaces: SurfaceStore,
    pub damage: DamageTracker,
    pub overrides: Vec<SceneOverride>,
    /// Per-layer-shell-namespace glass/blur effects synced from `poise-wm`.
    pub layer_effects: BTreeMap<String, LayerEffects>,
    paint_cache: Mutex<PaintOrderCache>,
    /// The generation at which each node last changed (itself, or the list of its children).
    node_revs: FastMap<SceneNodeId, u64>,
    /// The nodes changed since the paint order was made, which a frame that moved a window
    /// patches into it ([`Self::patch_paint_order`]).
    journal: Vec<Touched>,
    /// The generation of the last change the journal does not describe (nodes added, removed or
    /// moved to another parent, overrides, layer effects): a paint order older than it is built anew.
    structure_gen: u64,
    last_damage_snapshot: Option<Vec<NodeDamageState>>,
    last_damage_key: Option<PaintCacheKey>,
    pub(crate) motion: crate::motion::Motions,
    /// Where nodes take hits that are drawn elsewhere ([`Self::set_hit_place`]).
    hit_places: BTreeMap<SceneNodeId, Rect>,
    /// The largest scale of the outputs ([`Self::set_rest_scale`]): a node's place and size come
    /// to rest within a share of a physical pixel of it.
    pub(crate) rest_scale: f64,
}

impl Clone for SceneGraph {
    fn clone(&self) -> Self {
        let paint_cache = self.paint_cache.lock().ok().map_or_else(
            || Mutex::new(PaintOrderCache::default()),
            |c| {
                Mutex::new(PaintOrderCache {
                    key: c.key,
                    nodes: Arc::clone(&c.nodes),
                    damage: Arc::clone(&c.damage),
                    rebuilds: c.rebuilds,
                    resolved: c.resolved.clone(),
                    resolved_global: c.resolved_global,
                    build_seq: c.build_seq,
                    patchable: c.patchable,
                    tiles: c.tiles,
                    shares: Vec::new(),
                    since: c.since,
                    patched: c.patched.clone(),
                    patches: c.patches,
                    built: c.built,
                    entry_revs: c.entry_revs.clone(),
                })
            },
        );
        Self {
            next_id: self.next_id,
            generation: self.generation,
            root: self.root,
            nodes: self.nodes.clone(),
            surfaces: self.surfaces.clone(),
            damage: self.damage.clone(),
            overrides: self.overrides.clone(),
            layer_effects: self.layer_effects.clone(),
            paint_cache,
            node_revs: self.node_revs.clone(),
            journal: self.journal.clone(),
            structure_gen: self.structure_gen,
            last_damage_snapshot: self.last_damage_snapshot.clone(),
            last_damage_key: self.last_damage_key,
            motion: self.motion.clone(),
            hit_places: self.hit_places.clone(),
            rest_scale: self.rest_scale,
        }
    }
}

impl Default for SceneGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneGraph {
    /// Monotonic generation counter bumped on every structural, transform, clip, opacity,
    /// surface, or override mutation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Node `id` changed: bump the generation and record it as the node's revision.
    #[inline]
    fn touch(&mut self, id: SceneNodeId) {
        self.bump_generation();
        self.node_revs.insert(id, self.generation);
        self.record_touch(id);
    }

    /// Note in the journal that node `id` changes now, with its place in the paint order as it
    /// is before the change (the caller changes it after this).
    fn record_touch(&mut self, id: SceneNodeId) {
        let made = (self.paint_cache.get_mut())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .key
            .map_or(0, |k| k.graph_gen);
        // What the paint order already has needs no patch.
        if self.journal.first().is_some_and(|t| t.generation <= made) {
            self.journal.retain(|t| t.generation > made);
        }
        if self.journal.iter().any(|t| t.id == id) {
            return;
        }
        let Some(node) = self.nodes.get(&id) else {
            self.structure_changed();
            return;
        };
        if self.journal.len() >= JOURNAL_LIMIT {
            self.structure_changed();
            return;
        }
        self.journal.push(Touched {
            id,
            generation: self.generation,
            parent: node.parent,
            z_index: node.z_index,
            below_parent: node.below_parent,
            shows: node.shows(),
            children: children_key(&node.children),
        });
    }

    /// A change the journal does not describe: the next paint order is built anew.
    pub(crate) fn structure_changed(&mut self) {
        self.structure_gen = self.generation;
        self.journal.clear();
    }

    fn node_rev(&self, id: SceneNodeId) -> u64 {
        self.node_revs.get(&id).copied().unwrap_or(0)
    }

    /// Walk up the ancestor chain of `id` to compute its accumulated world transform `Mat4`.
    #[must_use]
    pub fn world_transform(&self, id: SceneNodeId) -> Option<Mat4> {
        let mut chain = Vec::with_capacity(8);
        let mut cur = Some(id);
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            chain.push(node.transform);
            cur = node.parent;
            if chain.len() > 64 {
                break;
            }
        }
        let mut acc = Mat4::IDENTITY;
        for m in chain.into_iter().rev() {
            acc = acc * m;
        }
        Some(acc)
    }

    /// Compute the world-space axis-aligned bounding box of `id` through its ancestor transforms.
    #[must_use]
    pub fn world_bounds(&self, id: SceneNodeId) -> Option<Rect> {
        let node = self.nodes.get(&id)?;
        let wt = self.world_transform(id)?;
        Some(wt.transform_rect_aabb(node.local_rect))
    }

    /// Compute the effective accumulated opacity of `id` through its ancestor chain.
    #[must_use]
    pub fn world_opacity(&self, id: SceneNodeId) -> Option<f32> {
        let mut opacity = 1.0_f32;
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            opacity = (opacity * node.opacity).clamp(0.0, 1.0);
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        Some(opacity)
    }

    /// Compute the effective `only_output` constraint of `id` (nearest ancestor or self).
    #[must_use]
    pub fn effective_only_output(&self, id: SceneNodeId) -> Option<Rect> {
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            if node.only_output.is_some() {
                return node.only_output;
            }
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        None
    }

    /// What `id` tells about: what it says itself, or the nearest group around it that says so.
    #[must_use]
    pub fn about(&self, id: SceneNodeId) -> Option<About> {
        let first = self.nodes.get(&id)?;
        let up = |node: &&SceneNode| node.parent.and_then(|p| self.nodes.get(&p));
        std::iter::successors(Some(first), up)
            .take(64)
            .find_map(|node| node.about)
    }

    /// Say what `id` tells about.
    pub fn set_about(&mut self, id: SceneNodeId, about: Option<About>) {
        if self.get(id).is_some_and(|n| n.about != about)
            && let Some(node) = self.get_mut(id)
        {
            node.about = about;
        }
    }

    /// Whether something shows of what the user types.
    #[must_use]
    pub fn tells_typed(&self) -> bool {
        (self.nodes.values()).any(|n| n.about == Some(About::Typed) && n.shows())
    }

    /// Surfaces that are left out of the paint order only because their own client set their
    /// alpha to zero (`wp_alpha_modifier_v1`), with their world bounds and `only_output`.
    ///
    /// They still take frame callbacks. A client that fades a surface in from zero, or out to
    /// zero, draws each step on a `wl_surface.frame` callback (GTK's frame clock does), so
    /// without one the fade never moves: a surface that maps at alpha 0 would stay invisible,
    /// and with `keyboard_interactivity` it would keep the keyboard from every window.
    #[must_use]
    pub fn surfaces_hidden_by_own_alpha(&self) -> Vec<(SurfaceId, Rect, Option<Rect>)> {
        let transparent: std::collections::HashSet<SurfaceId> =
            self.surfaces.transparent_ids().collect();
        if transparent.is_empty()
            || self
                .overrides
                .iter()
                .any(|ov| matches!(ov, SceneOverride::HideBaseLayer { .. }))
        {
            return Vec::new();
        }
        self.nodes
            .values()
            .filter_map(|node| match node.kind {
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::CrossfadeSurface { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. }
                | SceneNodeKind::CloneNode {
                    source: surface, ..
                } if transparent.contains(&surface) => Some((node.id, surface)),
                _ => None,
            })
            .filter(|&(id, _)| self.is_drawn_but_for_alpha(id))
            .filter_map(|(id, surface)| {
                Some((
                    surface,
                    self.world_bounds(id)?,
                    self.effective_only_output(id),
                ))
            })
            .collect()
    }

    /// `id` and every ancestor up to the root are visible and not faded out by Poise.
    fn is_drawn_but_for_alpha(&self, id: SceneNodeId) -> bool {
        let mut cur = id;
        for _ in 0..64 {
            let Some(node) = self.nodes.get(&cur) else {
                return false;
            };
            if !node.visible || node.opacity <= 0.001 {
                return false;
            }
            match node.parent {
                Some(parent) => cur = parent,
                None => return cur == self.root,
            }
        }
        false
    }

    /// True if `id` and all of its ancestors are visible.
    #[must_use]
    pub fn is_effectively_visible(&self, id: SceneNodeId) -> bool {
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let Some(node) = self.nodes.get(&nid) else {
                return false;
            };
            if !node.visible || node.opacity <= 0.001 {
                return false;
            }
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        true
    }

    #[must_use]
    pub fn new() -> Self {
        let root = SceneNodeId(1);
        let mut nodes = BTreeMap::new();
        nodes.insert(
            root,
            SceneNode {
                id: root,
                parent: None,
                children: Vec::new(),
                kind: SceneNodeKind::Root,
                local_rect: Rect::ZERO,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                clip_rect: None,
                z_index: 0,
                below_parent: false,
                visible: true,
                only_output: None,
                hit: HitTag::Auto,
                about: None,
            },
        );
        Self {
            next_id: 2,
            generation: 1,
            root,
            nodes,
            surfaces: SurfaceStore::new(),
            damage: DamageTracker::new(),
            overrides: Vec::new(),
            layer_effects: BTreeMap::new(),
            paint_cache: Mutex::new(PaintOrderCache::default()),
            node_revs: FastMap::default(),
            journal: Vec::new(),
            structure_gen: 0,
            last_damage_snapshot: None,
            last_damage_key: None,
            motion: crate::motion::Motions::default(),
            hit_places: BTreeMap::new(),
            rest_scale: 1.0,
        }
    }

    pub fn add_node(
        &mut self,
        parent: SceneNodeId,
        kind: SceneNodeKind,
        local_rect: Rect,
    ) -> SceneNodeId {
        let id = SceneNodeId(self.next_id);
        self.next_id += 1;
        let parent_wt = self.world_transform(parent).unwrap_or(Mat4::IDENTITY);
        let node = SceneNode {
            id,
            parent: Some(parent),
            children: Vec::new(),
            kind,
            local_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            desaturation: 0.0,
            clip: None,
            clip_rect: None,
            z_index: 0,
            below_parent: false,
            visible: true,
            only_output: None,
            hit: HitTag::Auto,
            about: None,
        };
        self.nodes.insert(id, node);
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(id);
        }
        self.touch(parent);
        self.touch(id);
        self.structure_changed();
        self.damage
            .add_rect(parent_wt.transform_rect_aabb(local_rect));
        id
    }

    /// Move node `id`, with everything below it, under `parent`, as its last child. Rects stay
    /// as they are; only the transforms, opacity and output of the ancestors change. Nothing
    /// happens when `id` is the root, either node is missing, or `parent` lies below `id`.
    pub fn reparent(&mut self, id: SceneNodeId, parent: SceneNodeId) {
        if id == self.root || !self.nodes.contains_key(&parent) {
            return;
        }
        let Some(old) = self.nodes.get(&id).map(|n| n.parent) else {
            return;
        };
        if old == Some(parent) {
            return;
        }
        let mut up = Some(parent);
        while let Some(at) = up {
            if at == id {
                return;
            }
            up = self.nodes.get(&at).and_then(|n| n.parent);
        }
        let before = self.world_bounds(id);
        if let Some(old) = old.and_then(|o| self.nodes.get_mut(&o)) {
            old.children.retain(|c| *c != id);
        }
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(id);
        }
        if let Some(n) = self.nodes.get_mut(&id) {
            n.parent = Some(parent);
        }
        if let Some(old) = old {
            self.touch(old);
        }
        self.touch(parent);
        self.touch(id);
        self.structure_changed();
        for rect in [before, self.world_bounds(id)].into_iter().flatten() {
            self.damage.add_rect(rect);
        }
    }

    /// Create a zero-copy `CloneNode` pointing to an existing `SurfaceSource`.
    pub fn add_clone(
        &mut self,
        parent: SceneNodeId,
        source: SurfaceId,
        window: Option<WindowId>,
        local_rect: Rect,
        prefer_mipmapped: bool,
    ) -> SceneNodeId {
        self.add_node(
            parent,
            SceneNodeKind::CloneNode {
                source,
                window,
                prefer_mipmapped,
                cut: None,
            },
            local_rect,
        )
    }

    pub fn remove_node(&mut self, id: SceneNodeId) {
        if id == self.root {
            return;
        }
        let removed_world_aabb = self.world_bounds(id);
        let parent = self.nodes.get(&id).and_then(|n| n.parent);
        self.motion.forget(id, parent);
        self.hit_places.remove(&id);
        if let Some(node) = self.nodes.remove(&id) {
            self.bump_generation();
            self.structure_changed();
            self.node_revs.remove(&id);
            if let Some(aabb) = removed_world_aabb {
                self.damage.add_rect(aabb);
            }
            if let Some(parent_id) = node.parent
                && let Some(parent) = self.nodes.get_mut(&parent_id)
            {
                parent.children.retain(|&c| c != id);
                self.touch(parent_id);
                self.structure_changed();
            }
            for child in node.children {
                self.remove_node(child);
            }
        }
    }

    /// Let every node that draws or blurs behind surface `from` do that for `to`, of no window.
    /// Returns the nodes that draw it.
    pub fn redirect_surface(&mut self, from: SurfaceId, to: SurfaceId) -> Vec<SceneNodeId> {
        let uses = |n: &SceneNode| {
            n.kind.surface_id() == Some(from)
                || matches!(n.kind, SceneNodeKind::BackdropBlur { surface, .. } if surface == from)
        };
        let users = self.nodes.values().filter(|n| uses(n)).map(|n| n.id);
        let mut users: Vec<SceneNodeId> = users.collect();
        for &id in &users {
            let Some(node) = self.get_mut(id) else {
                continue;
            };
            match &mut node.kind {
                SceneNodeKind::SurfaceInstance {
                    surface, window, ..
                }
                | SceneNodeKind::CrossfadeSurface {
                    surface, window, ..
                }
                | SceneNodeKind::CloneNode {
                    source: surface,
                    window,
                    ..
                } => {
                    *surface = to;
                    *window = None;
                }
                SceneNodeKind::LayerSurface { surface, .. }
                | SceneNodeKind::BackdropBlur { surface, .. } => *surface = to,
                _ => {}
            }
        }
        users.retain(|id| self.get(*id).is_some_and(|n| n.kind.surface_id().is_some()));
        users
    }

    /// Let node `id` and what is below it take hits as if the node were at `place` (in the
    /// coordinates of its rect), wherever it is drawn: a window on its way to its place has its
    /// input there at once. An empty `place` takes no hits, `None` those where it is drawn.
    pub fn set_hit_place(&mut self, id: SceneNodeId, place: Option<Rect>) {
        if self.hit_places.get(&id).copied() == place {
            return;
        }
        match place {
            Some(place) if self.nodes.contains_key(&id) => {
                self.hit_places.insert(id, place);
            }
            _ => {
                self.hit_places.remove(&id);
            }
        }
        self.bump_generation();
    }

    /// The place set for `id` or the nearest node above it that has one, with that node.
    #[must_use]
    pub fn hit_place(&self, id: SceneNodeId) -> Option<(SceneNodeId, Rect)> {
        if self.hit_places.is_empty() {
            return None;
        }
        let up = |id: &SceneNodeId| self.nodes.get(id).and_then(|n| n.parent);
        std::iter::successors(Some(id), up)
            .take(64)
            .find_map(|id| Some((id, *self.hit_places.get(&id)?)))
    }

    #[must_use]
    pub fn get(&self, id: SceneNodeId) -> Option<&SceneNode> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: SceneNodeId) -> Option<&mut SceneNode> {
        if self.nodes.contains_key(&id) {
            self.touch(id);
            self.nodes.get_mut(&id)
        } else {
            None
        }
    }

    /// Replace `layer_effects` if changed, bumping the graph generation without forcing a coarse
    /// full-screen damage mark (world-space diffing damages only affected glass nodes).
    pub fn set_layer_effects(&mut self, effects: BTreeMap<String, LayerEffects>) -> bool {
        if self.layer_effects != effects {
            self.layer_effects = effects;
            self.bump_generation();
            self.structure_changed();
            true
        } else {
            false
        }
    }

    /// The largest scale of the outputs: places and sizes rest within a quarter of a pixel of that
    /// output, which is less in logical units where pixels are smaller.
    pub fn set_rest_scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            self.rest_scale = scale;
        }
    }

    /// Set non-destructive composition overrides (e.g. active OverviewMode) without coarse
    /// full-screen invalidation: `commit_damage_diff` diffs exact world-space AABBs.
    pub fn set_overrides(&mut self, overrides: Vec<SceneOverride>) {
        if self.overrides != overrides {
            self.overrides = overrides;
            self.bump_generation();
            self.structure_changed();
        }
    }

    /// Temporarily swap composition overrides (e.g. for screencopy capture), bumping generation.
    pub fn replace_overrides(&mut self, overrides: Vec<SceneOverride>) -> Vec<SceneOverride> {
        let prev = std::mem::replace(&mut self.overrides, overrides);
        if prev != self.overrides {
            self.bump_generation();
            self.structure_changed();
        }
        prev
    }
}

#[must_use]
pub fn transform_rect_aabb(m: Mat4, r: Rect) -> Rect {
    m.transform_rect_aabb(r)
}

#[cfg(test)]
mod tests;
