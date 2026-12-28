//! Views of windows inside a client's surface (`poise_window_view_v1`) or in something the shell
//! draws ([`Shell::window_views`]): the client or the shell says where a window shows, and the scene
//! draws the window's own buffers there. No copy is made for it, and neither the client nor the
//! window does anything for a new picture.
//!
//! Each view is a group under the node of its surface or of the shell, so it moves, fades and leaves with that. The
//! group has the coordinates of the window's content, and in it is a clone of the window's main
//! surface and one of each subsurface, cut by the view.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::{Mat4, Rect, SpringConfig, SpringUnit};
use poise_scene::{
    Covers, HitTag, RoundedRect, SceneNodeId, SceneNodeKind, SurfaceId, SurfaceSet, ViewCut,
};
use poise_shell::{Shell, ShellView, World};
use poise_types::{OutputId, WindowId};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use super::PoiseState;
use crate::protocols::window_view::ViewRequest;

/// The views that clients asked for, and what the scene draws for them.
#[derive(Debug, Default)]
pub(crate) struct WindowViews {
    /// What each surface asked for with its last commit, from the bottom up.
    asked: BTreeMap<SurfaceId, Vec<ViewRequest>>,
    /// What is drawn on each, in the same order.
    drawn: BTreeMap<On, Vec<DrawnView>>,
    /// The windows that `drawn` shows.
    shown: BTreeSet<WindowId>,
    /// Windows that changed size, whose old picture fades out in their views.
    fades: BTreeMap<WindowId, Fade>,
}

/// What views are drawn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum On {
    Surface(SurfaceId),
    /// A node of the shell.
    Shell(SceneNodeId),
}

/// One view, whoever wants it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Wanted {
    id: u64,
    window: WindowId,
    to: Rect,
    from: Option<Rect>,
    radii: [f32; 4],
}

impl Wanted {
    /// `None` without a place, or when the window is gone.
    fn of(view: &ViewRequest, world: &World) -> Option<Self> {
        Some(Self {
            id: view.id,
            window: world.window_by_identifier(&view.window)?,
            to: view.destination?,
            from: view.source,
            radii: view.radii,
        })
    }
}

impl From<&ShellView> for Wanted {
    fn from(view: &ShellView) -> Self {
        Self {
            id: view.id,
            window: view.window,
            to: view.to,
            from: view.source,
            radii: view.radii,
        }
    }
}

/// The picture of a window before it changed size.
#[derive(Debug)]
struct Fade {
    /// An id of its own, not the one of the client's surface.
    picture: SurfaceId,
    /// The views that show the window have it. One that comes later does without.
    started: bool,
}

#[derive(Debug)]
struct DrawnView {
    id: u64,
    window: WindowId,
    group: SceneNodeId,
    /// One node for each surface of the window that shows, from the bottom up.
    parts: Vec<(SurfaceId, SceneNodeId)>,
    /// The old picture that fades out, in a group with the opacity.
    fade: Option<DrawnFade>,
}

#[derive(Debug)]
struct DrawnFade {
    picture: SurfaceId,
    group: SceneNodeId,
    node: SceneNodeId,
}

/// Where the views of a surface, or of a node of the shell, go.
struct Host {
    node: SceneNodeId,
    /// The surface in the coordinates of its node.
    rect: Rect,
    z_index: i32,
    alpha: f32,
}

/// How a view maps its window onto its surface.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    /// From the window's content to the node of the surface.
    transform: Mat4,
    /// The part of the content that shows.
    visible: Rect,
    rounded: Option<RoundedRect>,
}

impl Placement {
    /// `view` of a window with `content` pixels, on a surface at `host`. `None` when nothing shows.
    ///
    /// The window is scaled evenly to cover the destination: a window that is about to follow a new
    /// shape is cut, and not stretched.
    fn new(view: &Wanted, content: (f32, f32), host: Rect) -> Option<Self> {
        let to = view.to;
        let from = view
            .from
            .unwrap_or_else(|| Rect::new(0.0, 0.0, content.0, content.1));
        if from.is_empty() || to.is_empty() {
            return None;
        }
        let scale = (to.w / from.w).max(to.h / from.h);
        let cut = Rect::new(from.x, from.y, to.w / scale, to.h / scale);
        let surface = Rect::new(
            from.x - to.x / scale,
            from.y - to.y / scale,
            host.w / scale,
            host.h / scale,
        );
        let visible = cut
            .intersection(surface)?
            .intersection(Rect::new(0.0, 0.0, content.0, content.1))?;
        let at = Mat4::translation(host.x + to.x, host.y + to.y, 0.0);
        let transform = if (scale - 1.0).abs() < 1e-4 {
            at * Mat4::translation(-from.x, -from.y, 0.0)
        } else {
            at * Mat4::scale(scale, scale, 1.0) * Mat4::translation(-from.x, -from.y, 0.0)
        };
        let rounded = view.radii.iter().any(|r| *r > 0.0).then(|| RoundedRect {
            rect: cut,
            radii: view.radii.map(|r| r / scale),
        });
        (!visible.is_empty()).then_some(Self {
            transform,
            visible,
            rounded,
        })
    }

    /// The node of a surface that lies at `full` in the window.
    fn part(
        &self,
        surface: SurfaceId,
        window: Option<WindowId>,
        full: Rect,
    ) -> (SceneNodeKind, Rect) {
        let cut = ViewCut {
            full,
            rounded: self.rounded,
        };
        let kind = SceneNodeKind::CloneNode {
            source: surface,
            window,
            prefer_mipmapped: true,
            cut: Some(Box::new(cut)),
        };
        (kind, full.intersection(self.visible).unwrap_or(Rect::ZERO))
    }
}

impl WindowViews {
    fn views(&self) -> impl Iterator<Item = &DrawnView> {
        self.drawn.values().flatten()
    }

    /// The surfaces that hold the pictures which fade out.
    pub(super) fn pictures(&self) -> impl Iterator<Item = &SurfaceId> {
        self.fades.values().map(|f| &f.picture)
    }
}

impl PoiseState {
    /// The views of `sid` as of the commit it just made.
    pub(super) fn set_views(&mut self, sid: SurfaceId, views: Vec<ViewRequest>) {
        let same = match self.window_views.asked.get(&sid) {
            Some(before) => *before == views,
            None => views.is_empty(),
        };
        if same {
            return;
        }
        if views.is_empty() {
            self.window_views.asked.remove(&sid);
        } else {
            self.window_views.asked.insert(sid, views);
        }
        self.scene_sync_pending = true;
    }

    /// The surface `sid` is gone, and its views with it.
    pub(super) fn forget_views(&mut self, sid: SurfaceId) {
        if self.window_views.asked.remove(&sid).is_some() {
            self.scene_sync_pending = true;
        }
    }

    /// Put the views where their surfaces, their windows and their clients have them now. Compared
    /// first: views that stay as they are cost no change of the scene.
    pub(super) fn sync_window_views(&mut self, shell: &dyn Shell) {
        let of_shell = shell.window_views();
        let views = &self.window_views;
        if views.asked.is_empty() && views.drawn.is_empty() && of_shell.is_empty() {
            return;
        }
        let mut views = std::mem::take(&mut self.window_views);
        // The views on one node of the shell follow each other in its list.
        let by_node = of_shell.chunk_by(|a, b| a.host == b.host);
        let shell_nodes: BTreeSet<SceneNodeId> = of_shell.iter().map(|v| v.host).collect();
        let hosts: Vec<On> = views.drawn.keys().copied().collect();
        for on in hosts {
            let asked = match on {
                On::Surface(sid) => views.asked.contains_key(&sid),
                On::Shell(node) => shell_nodes.contains(&node),
            };
            if !asked {
                self.remove_views(views.drawn.remove(&on).unwrap_or_default());
            }
        }
        for (&sid, asked) in &views.asked {
            let drawn = views.drawn.entry(On::Surface(sid)).or_default();
            let Some(host) = self.view_host(sid) else {
                self.remove_views(std::mem::take(drawn));
                continue;
            };
            let world = &self.world;
            let wanted: Vec<Wanted> = (asked.iter())
                .filter_map(|v| Wanted::of(v, world))
                .collect();
            self.sync_views_of(&host, &wanted, drawn, &views.fades);
        }
        for asked in by_node {
            let node = asked[0].host;
            let drawn = views.drawn.entry(On::Shell(node)).or_default();
            let Some(rect) = self.scene.get(node).map(|n| n.local_rect) else {
                self.remove_views(std::mem::take(drawn));
                continue;
            };
            let host = Host {
                node,
                rect,
                z_index: 0,
                alpha: 1.0,
            };
            let wanted: Vec<Wanted> = asked.iter().map(Wanted::from).collect();
            self.sync_views_of(&host, &wanted, drawn, &views.fades);
        }
        views.drawn.retain(|_, drawn| !drawn.is_empty());
        views.shown = views.views().map(|v| v.window).collect();
        let ended = self.end_view_fades(&mut views);
        self.window_views = views;
        if ended {
            self.prune_unused_textures_with(shell);
        }
    }

    fn remove_views(&mut self, views: Vec<DrawnView>) {
        for view in views {
            self.scene.remove_node(view.group);
        }
    }

    /// Where the views of `sid` go; `None` while it shows nothing itself, or may show no windows
    /// (a lock surface).
    fn view_host(&self, sid: SurfaceId) -> Option<Host> {
        let key = self.surface_id_to_wl.get(&sid)?.id();
        let node = if let Some(layer) = self.layer_surfaces.get(&key) {
            Some(layer.scene_node)
        } else if let Some(&window) = self.surface_to_window.get(&key) {
            self.window_anchor(window)
        } else if let Some(sub) = self.subsurfaces.get(&sid) {
            Some(sub.scene_node)
        } else {
            self.popups.scene_node_for(&key)
        }?;
        let source = self.scene.surfaces.get(sid)?;
        let (w, h) = source.placement().logical_size(source.live_buffer?);
        let origin = super::surfaces::surface_origin(&self.scene, node)?;
        Some(Host {
            node,
            rect: Rect::new(origin.x, origin.y, w, h),
            z_index: self.scene.get(node)?.z_index,
            alpha: source.alpha_multiplier,
        })
    }

    fn sync_views_of(
        &mut self,
        host: &Host,
        asked: &[Wanted],
        drawn: &mut Vec<DrawnView>,
        fades: &BTreeMap<WindowId, Fade>,
    ) {
        let mut at = 0;
        for view in asked {
            let window = view.window;
            let surfaces = self.window_surfaces(window);
            let Some(&(_, content)) = surfaces.first() else {
                continue;
            };
            let Some(place) = Placement::new(view, (content.w, content.h), host.rect) else {
                continue;
            };
            // Views lie in the order of their nodes. What is no longer in that order, or went with
            // another node of its surface, is made anew.
            let kept = drawn.get(at).is_some_and(|d| {
                d.id == view.id
                    && d.window == window
                    && (self.scene.get(d.group)).is_some_and(|n| n.parent == Some(host.node))
            });
            if !kept {
                self.remove_views(drawn.split_off(at));
                let group = SceneNodeKind::Group {
                    offscreen_required: false,
                };
                let group = self.scene.add_node(host.node, group, place.visible);
                if let Some(node) = self.scene.get_mut(group) {
                    node.hit = HitTag::Inert;
                }
                drawn.push(DrawnView {
                    id: view.id,
                    window,
                    group,
                    parts: Vec::new(),
                    fade: None,
                });
            }
            let view_drawn = &mut drawn[at];
            at += 1;
            self.place_view(host, &place, &surfaces, view_drawn);
            if let Some(fade) = fades.get(&window) {
                self.place_fade(host, view, fade, view_drawn);
            }
        }
        self.remove_views(drawn.split_off(at));
    }

    /// Draw `surfaces`, the parts of a window, in `view`.
    fn place_view(
        &mut self,
        host: &Host,
        place: &Placement,
        surfaces: &[(SurfaceId, Rect)],
        view: &mut DrawnView,
    ) {
        let group = self.scene.get(view.group);
        if group.is_some_and(|n| {
            n.transform != place.transform
                || n.local_rect != place.visible
                || n.opacity != host.alpha
                || n.z_index != host.z_index
        }) && let Some(node) = self.scene.get_mut(view.group)
        {
            node.transform = place.transform;
            node.local_rect = place.visible;
            node.opacity = host.alpha;
            node.z_index = host.z_index;
        }

        let same = view.parts.len() == surfaces.len()
            && (view.parts.iter().zip(surfaces)).all(|(part, (sid, _))| part.0 == *sid)
            && view.parts.iter().all(|&(_, n)| self.scene.get(n).is_some());
        if !same {
            for (_, node) in view.parts.drain(..) {
                self.scene.remove_node(node);
            }
        }
        for (i, &(sid, full)) in surfaces.iter().enumerate() {
            let (kind, rect) = place.part(sid, Some(view.window), full);
            // Between the main surface and its subsurfaces there is room for the old picture.
            let z_index = if i == 0 { 0 } else { 2 };
            if let Some(&(_, node)) = view.parts.get(i) {
                self.write_part(node, kind, rect);
            } else {
                let node = self.add_part(view.group, kind, rect, z_index);
                view.parts.push((sid, node));
            }
        }
    }

    fn add_part(
        &mut self,
        parent: SceneNodeId,
        kind: SceneNodeKind,
        rect: Rect,
        z_index: i32,
    ) -> SceneNodeId {
        let id = self.scene.add_node(parent, kind, rect);
        if let Some(node) = self.scene.get_mut(id) {
            node.hit = HitTag::Inert;
            node.z_index = z_index;
            node.visible = !rect.is_empty();
        }
        id
    }

    fn write_part(&mut self, id: SceneNodeId, kind: SceneNodeKind, rect: Rect) {
        let changed = (self.scene.get(id)).is_some_and(|n| n.local_rect != rect || n.kind != kind);
        if changed && let Some(node) = self.scene.get_mut(id) {
            node.kind = kind;
            node.local_rect = rect;
            node.visible = !rect.is_empty();
        }
    }

    /// Lay the old picture of a window that changed size over the new one, at a size of its own:
    /// neither is stretched to the shape of the other.
    fn place_fade(&mut self, host: &Host, view: &Wanted, fade: &Fade, drawn: &mut DrawnView) {
        let old = self.scene.surfaces.get(fade.picture).and_then(|s| {
            let (buffer, placement) = s.shown(false)?;
            Some(placement.content_bounds(buffer))
        });
        let place = old.and_then(|c| Placement::new(view, (c.w, c.h), host.rect));
        let inner = self
            .scene
            .get(drawn.group)
            .and_then(|n| n.transform.inverse());
        let (Some(old), Some(place), Some(inner)) = (old, place, inner) else {
            return;
        };
        let full = Rect::new(0.0, 0.0, old.w, old.h);
        let (kind, rect) = place.part(fade.picture, None, full);
        let transform = inner * place.transform;
        if let Some(d) = drawn.fade.as_ref().filter(|d| d.picture == fade.picture) {
            let (group, node) = (d.group, d.node);
            if (self.scene.get(group)).is_some_and(|n| n.transform != transform)
                && let Some(n) = self.scene.get_mut(group)
            {
                n.transform = transform;
            }
            self.write_part(node, kind, rect);
            return;
        }
        if fade.started {
            return;
        }
        if let Some(before) = drawn.fade.take() {
            self.scene.remove_node(before.group);
        }
        let group = SceneNodeKind::Group {
            offscreen_required: false,
        };
        let group = self.scene.add_node(drawn.group, group, rect);
        let ms = self.engine_config.crossfade_ms.unwrap_or(0.0);
        let config =
            SpringConfig::critically_damped_in(f64::from(ms)).with_unit(SpringUnit::Normalized);
        if let Some(node) = self.scene.get_mut(group) {
            node.hit = HitTag::Inert;
            node.z_index = 1;
            node.transform = transform;
        }
        self.scene.fade_node(group, 0.0, config);
        let node = self.add_part(group, kind, rect, 0);
        drawn.fade = Some(DrawnFade {
            picture: fade.picture,
            group,
            node,
        });
    }

    /// Let go of the old pictures that no view draws any more.
    /// Returns whether one went.
    fn end_view_fades(&mut self, views: &mut WindowViews) -> bool {
        if views.fades.is_empty() {
            return false;
        }
        let mut running = BTreeSet::new();
        for view in views.drawn.values_mut().flatten() {
            let Some(fade) = &view.fade else {
                continue;
            };
            if self.scene.node_fades(fade.group) {
                running.insert(fade.picture);
            } else {
                self.scene.remove_node(fade.group);
                view.fade = None;
            }
        }
        let mut ended = Vec::new();
        views.fades.retain(|_, fade| {
            fade.started = true;
            let keep = running.contains(&fade.picture);
            if !keep {
                ended.push(fade.picture);
            }
            keep
        });
        for picture in &ended {
            self.scene.surfaces.remove(*picture);
        }
        !ended.is_empty()
    }

    /// Before `surface` takes its new buffer of `size`: if a view shows its window at another size, keep the old picture, to fade it out over the new one. Returns the window, for
    /// [`Self::drop_picture_of_same_size`].
    pub(super) fn picture_before_resize(
        &mut self,
        surface: &WlSurface,
        sid: SurfaceId,
        size: (i32, i32),
    ) -> Option<WindowId> {
        let window = *self.surface_to_window.get(&surface.id())?;
        if !self.window_views.shown.contains(&window)
            || self.window_views.fades.contains_key(&window)
            || self.engine_config.crossfade_ms.is_none()
            || self.lock_covers_screens()
        {
            return None;
        }
        let before = self.scene.surfaces.get(sid)?.live_buffer?;
        if size == (before.width as i32, before.height as i32) {
            return None;
        }
        // Nobody sees it fade.
        let seen = (self.window_views.views())
            .filter(|v| v.window == window)
            .any(|v| self.scene.is_effectively_visible(v.group));
        if !seen {
            return None;
        }
        let picture = self.scene.surfaces.copy_picture(sid)?;
        // Its last commit may not be on the GPU yet.
        for upload in &mut self.pending_shm_uploads {
            upload.move_to(sid, picture);
        }
        for import in &mut self.pending_dmabuf_imports {
            if import.surface_id == sid {
                import.surface_id = picture;
            }
        }
        let fade = Fade {
            picture,
            started: false,
        };
        self.window_views.fades.insert(window, fade);
        Some(window)
    }

    /// After the commit: a window that only has more pixels for the same size needs no fade.
    pub(super) fn drop_picture_of_same_size(&mut self, window: WindowId, sid: SurfaceId) {
        let size = |sid: SurfaceId| {
            let (buffer, placement) = self.scene.surfaces.get(sid)?.shown(false)?;
            let content = placement.content_bounds(buffer);
            Some((content.w, content.h))
        };
        let Some(fade) = self.window_views.fades.get(&window) else {
            return;
        };
        if size(fade.picture) != size(sid) {
            return;
        }
        let picture = fade.picture;
        self.window_views.fades.remove(&window);
        self.scene.surfaces.remove(picture);
        self.prune_unused_textures();
    }

    /// The old pictures of private windows that still fade out in a view.
    pub(crate) fn cover_view_fades(&self, private: &[WindowId], covers: &mut Covers) {
        for window in private {
            if let Some(fade) = self.window_views.fades.get(window) {
                covers.left_out.insert(fade.picture);
            }
        }
    }

    /// Take out of `surfaces`, those on `output`, the windows that only a view shows there and that
    /// another output paces: a window draws at the pace of one output, not of two together.
    pub(crate) fn leave_views_to_their_pace(&self, output: OutputId, surfaces: &mut SurfaceSet) {
        if self.outputs.len() < 2 || self.window_views.shown.is_empty() {
            return;
        }
        let paint = self.scene.collect_paint_order();
        for &window in &self.window_views.shown {
            let Some(root) = self.window_surface_id(window) else {
                continue;
            };
            if !surfaces.contains(&root) {
                continue;
            }
            // Where the window itself is on the screen, and where a view of it.
            let (mut own, mut viewed) = (BTreeSet::new(), BTreeSet::new());
            for node in paint.iter().filter(|n| n.surface_id() == Some(root)) {
                for &id in self.outputs.keys().filter(|id| !self.output_off(**id)) {
                    let on = self.output_rect_for(id).is_some_and(|rect| {
                        node.world_bounds.intersects(rect)
                            && node.only_output.is_none_or(|o| o.approx_eq(rect, 1.0))
                    });
                    if on && node.is_clone() {
                        viewed.insert(id);
                    } else if on {
                        own.insert(id);
                    }
                }
            }
            let paced_here = if own.is_empty() {
                let refresh = |id: &OutputId| self.world.output(*id).map(|o| o.refresh_mhz);
                viewed.iter().max_by_key(|id| refresh(id)) == Some(&output)
            } else {
                own.contains(&output)
            };
            if !paced_here {
                let mut parts = SurfaceSet::default();
                self.collect_surface_with_subsurfaces(root, &mut parts);
                for part in parts {
                    surfaces.remove(&part);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(to: Rect, from: Option<Rect>) -> Wanted {
        Wanted {
            id: 1,
            window: WindowId(1),
            to,
            from,
            radii: [8.0, 0.0, 0.0, 8.0],
        }
    }

    const HOST: Rect = Rect::new(10.0, 20.0, 400.0, 300.0);

    #[test]
    fn a_window_covers_its_view_without_being_stretched() {
        // Twice as wide as high, in a square: cut at the right.
        let place = Placement::new(
            &view(Rect::new(30.0, 40.0, 100.0, 100.0), None),
            (800.0, 400.0),
            HOST,
        )
        .unwrap();
        assert_eq!(place.visible, Rect::new(0.0, 0.0, 400.0, 400.0));
        let on_screen = place.transform.transform_rect_aabb(place.visible);
        assert!(on_screen.approx_eq(Rect::new(40.0, 60.0, 100.0, 100.0), 0.01));
        let rounded = place.rounded.unwrap();
        assert_eq!(rounded.radii, [32.0, 0.0, 0.0, 32.0]);
    }

    #[test]
    fn a_view_is_cut_by_its_surface() {
        let place = Placement::new(
            &view(Rect::new(-50.0, 250.0, 200.0, 100.0), None),
            (400.0, 200.0),
            HOST,
        )
        .unwrap();
        let on_screen = place.transform.transform_rect_aabb(place.visible);
        assert!(on_screen.approx_eq(Rect::new(10.0, 270.0, 150.0, 50.0), 0.01));
        // The corners stay those of the whole view.
        assert_eq!(
            place.rounded.unwrap().rect,
            Rect::new(0.0, 0.0, 400.0, 200.0)
        );
    }

    #[test]
    fn a_part_of_a_window_shows_at_its_own_size() {
        let from = Rect::new(120.0, 60.0, 100.0, 50.0);
        let to = Rect::new(0.0, 0.0, 100.0, 50.0);
        let place = Placement::new(&view(to, Some(from)), (800.0, 400.0), HOST).unwrap();
        assert!(place.transform.is_pure_2d_translation());
        assert_eq!(place.visible, from);
        // Nothing of the window is there.
        let outside = view(to, Some(Rect::new(900.0, 0.0, 10.0, 10.0)));
        assert_eq!(Placement::new(&outside, (800.0, 400.0), HOST), None);
    }
}
