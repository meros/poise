//! The overview as the edge look draws it (docs/STEP_BACK.md): the wallpaper in each picture, one
//! plain surface behind all of them, and on it the labels and the mark.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Motion, Overview, Picture, PictureLabel, SearchField, SpaceId, View};
use poise_math::{LinearRgba, Rect};
use poise_scene::{NodeView, SceneGraph, SceneNodeId, SceneNodeKind, Transition};
use poise_types::{OutputId, TextFont};

use crate::edge::{Draw, GROUP};
use crate::reconciler::SceneReconciler;

/// The surface behind the pictures: over the wallpaper and the `bottom` layer (-100), below the
/// spaces that show moved.
const Z_BEHIND: i32 = -90;
/// Labels and the mark: over the pictures, below what is not in one.
const Z_LABELS: i32 = -10;
/// What lies behind the windows of a picture.
const Z_WALLPAPER: i32 = -1000;

/// The mark is a line this wide, this far around what it marks.
const MARK: f32 = 3.0;
const MARK_GAP: f32 = 2.0;
/// The key in a label.
const KEY: f32 = 24.0;
const KEY_RADIUS: f32 = 6.0;
const KEY_GAP: f32 = 10.0;
/// The edge of the empty last place, and the arms of the plus in it, from its middle.
const PLACE_LINE: f32 = 1.5;
const PLUS: f32 = 10.0;
const PLACE_INK: f32 = 0.4;
/// The bar after what was typed.
const CARET: f32 = 1.5;

/// What is drawn behind the windows of one picture.
#[derive(Debug, Clone, Default)]
struct Backing {
    wallpaper: Option<SceneNodeId>,
    /// For each surface of the `background` and `bottom` layers, its copy.
    layers: BTreeMap<SceneNodeId, SceneNodeId>,
}

#[derive(Debug, Clone, Default)]
struct LabelNodes {
    key: Option<SceneNodeId>,
    key_line: Option<SceneNodeId>,
    key_text: Option<SceneNodeId>,
    name: Option<SceneNodeId>,
    note: Option<SceneNodeId>,
}

impl LabelNodes {
    fn remove(self, scene: &mut SceneGraph) {
        let nodes = [self.key, self.key_line, self.key_text, self.name, self.note];
        for id in nodes.into_iter().flatten() {
            scene.remove_node(id);
        }
    }
}

/// One output's overview as drawn.
#[derive(Debug, Clone)]
struct Drawn {
    /// The groups of the surface behind the pictures, and of what stands on them.
    behind: SceneNodeId,
    plain: Option<SceneNodeId>,
    front: SceneNodeId,
    labels: BTreeMap<Option<SpaceId>, LabelNodes>,
    /// The edge of the empty last place, and its plus.
    new_place: [Option<SceneNodeId>; 3],
    /// The edge of the search field, its text, the bar after it, and what it found.
    search: [Option<SceneNodeId>; 4],
    mark: Option<SceneNodeId>,
}

/// What this look drew last of the overview.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverviewState {
    backings: BTreeMap<SpaceId, Backing>,
    outputs: BTreeMap<OutputId, Drawn>,
}

impl OverviewState {
    /// The nodes that are in no group of a space.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        self.outputs.values().flat_map(|d| [d.behind, d.front])
    }

    /// The group of `space` is about to go, with its windows given back.
    pub(crate) fn drop_backing(&mut self, space: SpaceId, scene: &mut SceneGraph) {
        let Some(backing) = self.backings.remove(&space) else {
            return;
        };
        for id in backing.layers.into_values().chain(backing.wallpaper) {
            scene.remove_node(id);
        }
    }

    /// Draw the wallpaper, and what lies on it, behind the windows of a picture in `group`:
    /// `output` is where the screen is that the picture is of.
    pub(crate) fn back(
        &mut self,
        space: SpaceId,
        picture: Picture,
        plain: LinearRgba,
        output: Rect,
        group: SceneNodeId,
        scene: &mut SceneGraph,
    ) {
        let backing = self.backings.entry(space).or_default();
        let wallpaper = SceneNodeKind::Wallpaper { plain };
        Draw::new(wallpaper, picture.part, Z_WALLPAPER).put(
            scene,
            group,
            &mut backing.wallpaper,
            true,
            None,
        );
        let (dx, dy) = (picture.part.x - output.x, picture.part.y - output.y);
        let shown: Vec<_> = scene
            .get(scene.root)
            .into_iter()
            .flat_map(|root| &root.children)
            .filter_map(|&id| {
                let n = scene.get(id)?;
                let SceneNodeKind::LayerSurface { surface, .. } = n.kind else {
                    return None;
                };
                let below = n.z_index < 0 && n.visible;
                let here = output.contains(n.local_rect.center());
                (below && here).then_some((id, surface, n.local_rect, n.z_index))
            })
            .collect();
        backing.layers.retain(|layer, copy| {
            let stays = shown.iter().any(|(id, ..)| id == layer);
            if !stays {
                scene.remove_node(*copy);
            }
            stays
        });
        for (id, source, at, z) in shown {
            let kind = SceneNodeKind::CloneNode {
                source,
                window: None,
                prefer_mipmapped: true,
            };
            let mut copy = backing.layers.get(&id).copied();
            let at = Rect::new(at.x + dx, at.y + dy, at.w, at.h);
            let copy = Draw::new(kind, at, z).put(scene, group, &mut copy, true, None);
            backing.layers.insert(id, copy);
        }
    }
}

fn node_view(view: View) -> NodeView {
    NodeView {
        offset: view.offset,
        scale: view.scale,
        opacity: view.opacity,
    }
}

impl SceneReconciler {
    /// Draw what stands around the pictures of every output that shows its workspaces so.
    pub(crate) fn draw_overviews(
        &mut self,
        desktop: &Desktop,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let mut state = std::mem::take(&mut self.overview);
        state.outputs.retain(|output, drawn| {
            let stays = desktop.overviews.iter().any(|o| o.output == *output);
            if !stays {
                scene.remove_node(drawn.behind);
                scene.remove_node(drawn.front);
            }
            stays
        });
        for overview in &desktop.overviews {
            self.draw_overview(&mut state, overview, scene, now_ms);
        }
        self.overview = state;
    }

    fn draw_overview(
        &self,
        state: &mut OverviewState,
        overview: &Overview,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let (rect, center) = (overview.rect, overview.rect.center());
        let drawn = state.outputs.entry(overview.output).or_insert_with(|| {
            let mut group = |z: i32, view: View| {
                let id = scene.add_node(scene.root, GROUP, rect);
                if let Some(n) = scene.get_mut(id) {
                    n.z_index = z;
                    n.only_output = Some(rect);
                    n.clip_rect = None;
                }
                scene.move_view(id, node_view(view), center, Transition::Jump, now_ms);
                id
            };
            let still = View {
                opacity: overview.enter_from.opacity,
                ..View::REST
            };
            Drawn {
                behind: group(Z_BEHIND, still),
                plain: None,
                front: group(Z_LABELS, overview.enter_from),
                labels: BTreeMap::new(),
                new_place: [None; 3],
                search: [None; 4],
                mark: None,
            }
        });
        for group in [drawn.behind, drawn.front] {
            if let Some(n) = scene.get_mut(group)
                && n.local_rect != rect
            {
                n.local_rect = rect;
                n.only_output = Some(rect);
            }
        }
        let how = self.spring_for(overview.view.motion);
        let still = View {
            opacity: overview.view.opacity,
            ..View::REST
        };
        scene.move_view(drawn.behind, node_view(still), center, how, now_ms);
        scene.move_view(drawn.front, node_view(overview.view), center, how, now_ms);
        // A little past the output: a renderer takes an opaque rectangle of just its size for the
        // desktop's own background, and leaves it out when there is a wallpaper.
        Draw::solid(self.plain_surface(), rect.expand(4.0), 0).put(
            scene,
            drawn.behind,
            &mut drawn.plain,
            true,
            None,
        );

        drawn.labels.retain(|space, nodes| {
            let stays = overview.labels.iter().any(|l| l.space == *space);
            if !stays {
                std::mem::take(nodes).remove(scene);
            }
            stays
        });
        for label in &overview.labels {
            let nodes = drawn.labels.entry(label.space).or_default();
            self.draw_label(label, nodes, drawn.front, scene);
        }

        let place = overview.new_place.unwrap_or(rect);
        let middle = place.center();
        let arms = |x: f32, y: f32| Rect::new(middle.x - x, middle.y - y, 2.0 * x, 2.0 * y);
        let ink = self.label_colors().0;
        let half = PLACE_LINE * 0.5;
        let lines = [
            Draw::outline(ink, PLACE_LINE, place, 0).round(self.config.corner_radius * 0.5),
            Draw::solid(ink, arms(PLUS, half), 0),
            Draw::solid(ink, arms(half, PLUS), 0),
        ];
        for (line, node) in lines.into_iter().zip(&mut drawn.new_place) {
            line.opacity(PLACE_INK).put(
                scene,
                drawn.front,
                node,
                overview.new_place.is_some(),
                None,
            );
        }

        self.draw_search(overview.search.as_ref(), drawn, scene);

        let mark = overview.mark.unwrap_or(rect).expand(MARK_GAP + MARK);
        let marked_before = (drawn.mark.and_then(|id| scene.get(id))).is_some_and(|n| n.visible);
        let spring = match self.spring_for(Motion::SettleFast) {
            // It glides from one to the next, but does not come from nowhere.
            Transition::Spring(spring) if marked_before => Some(spring),
            _ => None,
        };
        let radius = self.config.corner_radius * 0.5 + MARK_GAP + MARK;
        Draw::outline(self.ring_color(), MARK, mark, 1)
            .round(radius)
            .put(
                scene,
                drawn.front,
                &mut drawn.mark,
                overview.mark.is_some(),
                spring,
            );
    }

    /// What was typed, with a bar after it, and to the right how much that finds.
    fn draw_search(&self, search: Option<&SearchField>, drawn: &mut Drawn, scene: &mut SceneGraph) {
        let Some(SearchField { rect, text, note }) = search else {
            for id in drawn.search.iter_mut().filter_map(Option::take) {
                scene.remove_node(id);
            }
            return;
        };
        let (ink, soft, _) = self.label_colors();
        let regular = TextFont::default().with_weight(500);
        let bold = TextFont::default().with_weight(600);
        let y = rect.y + (rect.h - KEY) * 0.5;
        let right = self.label_width(note, &regular) + 1.0;
        let room = (rect.w - 3.0 * KEY_GAP - right).max(1.0);
        let left = (self.label_width(text, &bold) + 1.0).min(room);
        let x = rect.x + KEY_GAP;
        let pieces = [
            Draw::outline(ink, 1.0, *rect, 1)
                .round(KEY_RADIUS)
                .opacity(0.45),
            self.words(text, ink, &bold, Rect::new(x, y, left, KEY)),
            Draw::solid(ink, Rect::new(x + left, y + 4.0, CARET, KEY - 8.0), 2),
            self.words(
                note,
                soft,
                &regular,
                Rect::new(rect.right() - KEY_GAP - right, y, right, KEY),
            ),
        ];
        for (piece, slot) in pieces.into_iter().zip(&mut drawn.search) {
            piece.put(scene, drawn.front, slot, true, None);
        }
    }

    /// The key, the name, and to the right the title or the number of windows. The name has the
    /// room it needs, and the rest is the note's.
    fn draw_label(
        &self,
        label: &PictureLabel,
        nodes: &mut LabelNodes,
        parent: SceneNodeId,
        scene: &mut SceneGraph,
    ) {
        let (ink, soft, paper) = self.label_colors();
        let row = label.rect;
        let regular = TextFont::default().with_weight(500);
        let bold = TextFont::default().with_weight(600);
        let mut x = row.x;
        let y = row.y + (row.h - KEY) * 0.5;
        if let Some(key) = &label.key {
            let text = self.label_width(key, &bold);
            let cap = Rect::new(x, y, (text + 12.0).max(KEY), KEY);
            let (fill, on) = if label.current {
                (1.0, paper)
            } else {
                (0.0, ink)
            };
            Draw::solid(ink, cap, 0)
                .round(KEY_RADIUS)
                .opacity(fill)
                .put(scene, parent, &mut nodes.key, true, None);
            Draw::outline(ink, 1.0, cap, 1)
                .round(KEY_RADIUS)
                .opacity(0.45)
                .put(scene, parent, &mut nodes.key_line, true, None);
            let at = Rect::new(cap.x + (cap.w - text) * 0.5, y, text + 1.0, KEY);
            self.words(key, on, &bold, at)
                .put(scene, parent, &mut nodes.key_text, true, None);
            x = cap.right() + KEY_GAP;
        } else {
            for slot in [&mut nodes.key, &mut nodes.key_line, &mut nodes.key_text] {
                if let Some(id) = slot.take() {
                    scene.remove_node(id);
                }
            }
        }
        let room = (row.right() - x).max(0.0);
        let parts = [
            (&label.name, None, ink, &bold, &mut nodes.name),
            (
                &label.note,
                label.note_names,
                soft,
                &regular,
                &mut nodes.note,
            ),
        ];
        let mut left = room;
        for (text, names, color, font, slot) in parts {
            let whole = self.label_width(text, font) + 1.0;
            let width = whole.min(left);
            // Cut to less than this it says nothing. A short one, such as `1`, is whole.
            let shown = !text.is_empty() && width >= whole.min(12.0);
            let at = Rect::new(x, y, width.max(1.0), KEY);
            self.words(text, color, font, at)
                .naming(names)
                .put(scene, parent, slot, shown, None);
            if shown {
                x += width + KEY_GAP;
                left = (left - width - KEY_GAP).max(0.0);
            }
        }
    }
}
