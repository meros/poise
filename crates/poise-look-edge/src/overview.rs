//! The overview as the edge look draws it (docs/STEP_BACK.md): the wallpaper in each picture, one
//! plain surface behind all of them, and on it the labels and the mark.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Overview, PictureLabel, SearchField, SpaceId, View};
use poise_math::{Point, Rect, SpringConfig};
use poise_scene::{NodeView, SceneGraph, SceneNodeId, Transition};
use poise_types::{OutputId, TextFont};

use crate::edge::{Draw, GROUP, pin_sign};
use crate::reconciler::SceneReconciler;

/// Labels and the mark: over the pictures, below what is not in one.
const Z_LABELS: i32 = -10;
/// The mark is a line this wide, this far around what it marks.
const MARK: f32 = 3.0;
const MARK_GAP: f32 = 2.0;
/// The key in a label.
const KEY: f32 = 24.0;
const KEY_RADIUS: f32 = 6.0;
const KEY_GAP: f32 = 10.0;
/// The sign of a pin.
const PIN: f32 = 10.0;
/// The edge of the empty last place, and the arms of the plus in it, from its middle.
const PLACE_LINE: f32 = 1.5;
const PLUS: f32 = 10.0;
const PLACE_INK: f32 = 0.6;
/// What a label and the search field stand on, so that they are read on any wallpaper.
const PILL: f32 = 0.85;
const PILL_PAD: f32 = 4.0;
/// The bar after what was typed.
const CARET: f32 = 1.5;

#[derive(Debug, Clone)]
struct LabelNodes {
    /// All of it hangs under this, which glides as the pictures do.
    group: SceneNodeId,
    row: Rect,
    pill: Option<SceneNodeId>,
    key: Option<SceneNodeId>,
    key_line: Option<SceneNodeId>,
    key_text: Option<SceneNodeId>,
    name: Option<SceneNodeId>,
    note: Option<SceneNodeId>,
    pin: [Option<SceneNodeId>; 4],
}

/// One output's overview as drawn.
#[derive(Debug, Clone)]
struct Drawn {
    /// The group of all of it.
    front: SceneNodeId,
    labels: BTreeMap<Option<SpaceId>, LabelNodes>,
    /// The lines around pictures without windows, and (`None`) around the empty last place, with
    /// its plus.
    outlines: BTreeMap<Option<SpaceId>, [Option<SceneNodeId>; 6]>,
    /// What the search field stands on, its edge, its text, the bar after it, and what it found.
    search: [Option<SceneNodeId>; 5],
    mark: Option<SceneNodeId>,
    /// Where the mark goes, and whether the user sent it there: then it is quicker.
    mark_to: Option<(Rect, bool)>,
}

/// What this look drew last of the overview.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverviewState {
    outputs: BTreeMap<OutputId, Drawn>,
}

impl OverviewState {
    /// The nodes that are in no group of a space.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        self.outputs.values().map(|d| d.front)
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
        let fresh = !state.outputs.contains_key(&overview.output);
        let drawn = state.outputs.entry(overview.output).or_insert_with(|| {
            let front = scene.add_node(scene.root, GROUP, rect);
            if let Some(n) = scene.get_mut(front) {
                n.z_index = Z_LABELS;
                n.only_output = Some(rect);
                n.clip_rect = None;
            }
            let from = node_view(overview.enter_from);
            scene.move_view(front, from, center, Transition::Jump, now_ms);
            Drawn {
                front,
                labels: BTreeMap::new(),
                outlines: BTreeMap::new(),
                search: [None; 5],
                mark: None,
                mark_to: None,
            }
        });
        if let Some(n) = scene.get_mut(drawn.front)
            && n.local_rect != rect
        {
            n.local_rect = rect;
            n.only_output = Some(rect);
        }
        let how = self.spring_for(overview.view.motion);
        scene.move_view(drawn.front, node_view(overview.view), center, how, now_ms);

        drawn.labels.retain(|space, nodes| {
            let stays = overview.labels.iter().any(|l| l.space == *space);
            if !stays {
                scene.remove_node(nodes.group);
            }
            stays
        });
        for label in &overview.labels {
            let row = label.rect;
            let nodes = drawn.labels.entry(label.space).or_insert_with(|| {
                let group = scene.add_node(drawn.front, GROUP, row);
                // One that comes later fades in, as the others make room for it.
                let from = NodeView {
                    opacity: if fresh { 1.0 } else { 0.0 },
                    ..NodeView::REST
                };
                scene.move_view(group, from, row.center(), Transition::Jump, now_ms);
                LabelNodes {
                    group,
                    row,
                    pill: None,
                    key: None,
                    key_line: None,
                    key_text: None,
                    name: None,
                    note: None,
                    pin: [None; 4],
                }
            });
            if nodes.row != row {
                // Written at its new place, it is drawn from where it was.
                let by = Point::new(nodes.row.x - row.x, nodes.row.y - row.y);
                scene.shift_view(nodes.group, by, how);
                if let Some(n) = scene.get_mut(nodes.group) {
                    n.local_rect = row;
                }
                nodes.row = row;
            }
            scene.move_view(nodes.group, NodeView::REST, row.center(), how, now_ms);
            self.draw_label(label, nodes, scene);
        }

        let glide = match how {
            Transition::Spring(spring) => Some(spring),
            _ => None,
        };
        self.draw_outlines(overview, drawn, glide, scene);

        self.draw_search(overview.search.as_ref(), drawn, scene);

        let mark = overview.mark.unwrap_or(rect).expand(MARK_GAP + MARK);
        let marked_before = (drawn.mark.and_then(|id| scene.get(id))).is_some_and(|n| n.visible);
        // It goes along with what it is on, and is quicker when the user picks something else.
        let picked = match drawn.mark_to {
            Some((to, picked)) if to == mark => picked,
            _ => !overview.mark_stays,
        };
        drawn.mark_to = Some((mark, picked));
        let how = if picked {
            self.pick_spring()
        } else {
            self.spring_for(overview.view.motion)
        };
        let spring = match how {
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

    /// The quiet lines: each light on dark, or dark on light, with its opposite around it, so that
    /// it is seen on any wallpaper.
    fn draw_outlines(
        &self,
        overview: &Overview,
        drawn: &mut Drawn,
        glide: Option<SpringConfig>,
        scene: &mut SceneGraph,
    ) {
        let (ink, _, paper) = self.label_colors();
        let radius = self.config.corner_radius * 0.5;
        let around = |rect: Rect| {
            [(paper, 1.0), (ink, 0.0)].map(|(color, more)| {
                let line = PLACE_LINE + 2.0 * more;
                Draw::outline(color, line, rect.expand(more), 0).round(radius + more)
            })
        };
        let plus = |place: Rect| {
            let c = place.center();
            let arms = |x: f32, y: f32| Rect::new(c.x - x, c.y - y, 2.0 * x, 2.0 * y);
            let half = PLACE_LINE * 0.5;
            let edge = half + 1.0;
            [
                Draw::solid(paper, arms(PLUS + 1.0, edge), 0),
                Draw::solid(paper, arms(edge, PLUS + 1.0), 0),
                Draw::solid(ink, arms(PLUS, half), 0),
                Draw::solid(ink, arms(half, PLUS), 0),
            ]
        };
        let new_place = overview.new_place;
        drawn.outlines.retain(|space, nodes| {
            let stays = match space {
                Some(space) => overview.outlines.iter().any(|(s, _)| s == space),
                None => new_place.is_some(),
            };
            if !stays {
                for id in nodes.iter().flatten() {
                    scene.remove_node(*id);
                }
            }
            stays
        });
        let pictures = overview.outlines.iter().map(|&(s, rect)| (Some(s), rect));
        for (space, rect) in pictures.chain(new_place.map(|place| (None, place))) {
            let arms = space.is_none().then(|| plus(rect));
            let lines = around(rect).into_iter().chain(arms.into_iter().flatten());
            let nodes = drawn.outlines.entry(space).or_default();
            for (line, node) in lines.zip(nodes) {
                (line.opacity(PLACE_INK)).put(scene, drawn.front, node, true, glide);
            }
        }
    }

    /// What was typed, with a bar after it, and to the right how much that finds.
    fn draw_search(&self, search: Option<&SearchField>, drawn: &mut Drawn, scene: &mut SceneGraph) {
        let Some(SearchField { rect, text, note }) = search else {
            for id in drawn.search.iter_mut().filter_map(Option::take) {
                scene.remove_node(id);
            }
            return;
        };
        let (ink, soft, paper) = self.label_colors();
        let regular = TextFont::default().with_weight(500);
        let bold = TextFont::default().with_weight(600);
        let y = rect.y + (rect.h - KEY) * 0.5;
        let right = self.label_width(note, &regular) + 1.0;
        let room = (rect.w - 3.0 * KEY_GAP - right).max(1.0);
        let left = (self.label_width(text, &bold) + 1.0).min(room);
        let x = rect.x + KEY_GAP;
        let pieces = [
            Draw::solid(paper, *rect, 0).round(KEY_RADIUS).opacity(PILL),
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
    fn draw_label(&self, label: &PictureLabel, nodes: &mut LabelNodes, scene: &mut SceneGraph) {
        let parent = nodes.group;
        let (ink, soft, paper) = self.label_colors();
        let row = label.rect;
        let regular = TextFont::default().with_weight(500);
        let bold = TextFont::default().with_weight(600);
        let key_width = |text: f32| (text + 12.0).max(KEY);
        let mut x = row.x + PILL_PAD;
        if label.centered {
            // As wide as it gets below, with a gap between two parts.
            let key = label.key.as_ref();
            let words = [(&label.name, &bold), (&label.note, &regular)];
            let words = words.into_iter().filter(|(text, _)| !text.is_empty());
            let widths = (key
                .map(|k| key_width(self.label_width(k, &bold)))
                .into_iter())
            .chain(words.map(|(text, font)| self.label_width(text, font) + 1.0))
            .chain(label.pinned.then_some(PIN));
            let whole = widths.map(|w| w + KEY_GAP).sum::<f32>() - KEY_GAP + 4.0 * PILL_PAD;
            x += ((row.w - whole) * 0.5).max(0.0).round();
        }
        let left_edge = x - PILL_PAD;
        let y = row.y + (row.h - KEY) * 0.5;
        if let Some(key) = &label.key {
            let text = self.label_width(key, &bold);
            let cap = Rect::new(x, y, key_width(text), KEY);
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
            x += PILL_PAD;
            for slot in [&mut nodes.key, &mut nodes.key_line, &mut nodes.key_text] {
                if let Some(id) = slot.take() {
                    scene.remove_node(id);
                }
            }
        }
        let sign = if label.pinned { PIN + KEY_GAP } else { 0.0 };
        let room = (row.right() - 2.0 * PILL_PAD - sign - x).max(0.0);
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
        for (rect, slot) in (pin_sign(x, y + (KEY - PIN) * 0.5).into_iter()).zip(&mut nodes.pin) {
            Draw::solid(ink, rect, 1)
                .round(0.5)
                .put(scene, parent, slot, label.pinned, None);
        }
        x += sign;
        // `x` is a gap past the last of them.
        let named = !label.name.is_empty() || !label.note.is_empty() || label.pinned;
        let end = x - KEY_GAP + if named { 2.0 * PILL_PAD } else { PILL_PAD };
        let pill = Rect::new(
            left_edge,
            y - PILL_PAD,
            end - left_edge,
            KEY + 2.0 * PILL_PAD,
        );
        Draw::solid(paper, pill, -1)
            .round(KEY_RADIUS + PILL_PAD)
            .opacity(PILL)
            .put(scene, parent, &mut nodes.pill, true, None);
    }
}
