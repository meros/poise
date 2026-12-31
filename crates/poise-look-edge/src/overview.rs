//! The overview as the edge look draws it (docs/OVERVIEW.md): the wallpaper in each picture, one
//! plain surface behind all of them, and on it the labels and the mark.

use std::collections::BTreeMap;

use poise_desktop::{
    Align, Desktop, MatchName, Motion, Overview, PickMark, PictureLabel, SearchField, SpaceId,
    WindowPlate,
};
use poise_math::{Point, Rect, SpringConfig, Srgba};
use poise_scene::{
    About, NodeView, SceneGraph, SceneNodeId, Transition, part_fill_on, part_line, part_surface,
};
use poise_types::{LayerEffects, OutputId, StyledPart, WindowId};

use crate::edge::{Draw, GROUP, pin_sign};
use crate::reconciler::{SceneReconciler, is_seen, node_view};

/// Labels and the mark: over the pictures, below what is not in one.
const Z_LABELS: i32 = -10;
/// The mark is a line this wide, this far around what it marks.
const MARK: f32 = 3.0;
const MARK_GAP: f32 = 2.0;
/// The key in a label.
const KEY: f32 = 24.0;
const KEY_GAP: f32 = 10.0;
/// The sign of a pin.
const PIN: f32 = 10.0;
/// The line around a window that asks for attention, and the radius of its dot.
const ASKS: f32 = 2.0;
const DOT: f32 = 5.0;
/// The edge of the empty last place, and the arms of the plus in it, from its middle.
const PLACE_LINE: f32 = 1.5;
const PLUS: f32 = 10.0;
const PLACE_INK: f32 = 0.6;
/// The bar after what was typed.
const CARET: f32 = 1.5;

#[derive(Debug, Clone)]
struct LabelNodes {
    /// All of it hangs under this, which glides as the pictures do.
    group: SceneNodeId,
    row: Rect,
    pill: Option<SceneNodeId>,
    line: Option<SceneNodeId>,
    key: Option<SceneNodeId>,
    key_line: Option<SceneNodeId>,
    key_text: Option<SceneNodeId>,
    name: Option<SceneNodeId>,
    note: Option<SceneNodeId>,
    pin: [Option<SceneNodeId>; 4],
}

/// The name of a window that was found: what it stands on, its edge and the title, in a group that
/// fades and goes along with the picture.
#[derive(Debug, Clone)]
struct NameNodes {
    group: SceneNodeId,
    rect: Rect,
    parts: [Option<SceneNodeId>; 3],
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
    /// What the plate of a window stands on, its edge, the title, and for each word its button and
    /// the word.
    plate: Vec<Option<SceneNodeId>>,
    names: BTreeMap<WindowId, NameNodes>,
    /// Names of windows that are not found any more, while they fade.
    names_fading: Vec<SceneNodeId>,
    /// The line, the dot and the edge of the dot, for each window that asks for attention.
    asking: Vec<Option<SceneNodeId>>,
    mark: Option<SceneNodeId>,
    /// Where the mark goes, and whether the user sent it there: then it is quicker.
    mark_to: Option<(Rect, bool)>,
}

/// What this look drew last of the overview.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverviewState {
    outputs: BTreeMap<OutputId, Drawn>,
    /// What belongs to an arrangement that was given up, and fades where it is.
    fading: Vec<SceneNodeId>,
}

impl OverviewState {
    /// The nodes that are in no group of a space.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        let fading = self.fading.iter().copied();
        self.outputs.values().map(|d| d.front).chain(fading)
    }
}

impl SceneReconciler {
    /// The line around the picked one, here and in what the shell draws.
    pub(crate) fn pick_mark(&self) -> PickMark {
        PickMark {
            color: self.ring_color(),
            width: MARK,
            gap: MARK_GAP,
            radius: self.config.corner_radius * 0.5,
        }
    }

    /// Draw what stands around the pictures of every output that shows its workspaces so.
    pub(crate) fn draw_overviews(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let mut state = std::mem::take(&mut self.overview);
        state.fading.retain(|id| {
            let goes_on = !scene.node_view_settled(*id);
            if !goes_on {
                scene.remove_node(*id);
            }
            goes_on
        });
        let rearranged = self.is_rearranged(desktop);
        state.outputs.retain(|output, drawn| {
            // The words of a row are not those of a grid, and do not go to their places.
            let shown = desktop.overviews.iter().any(|o| o.output == *output);
            let stays = shown && !rearranged;
            if !stays {
                let how = self.spring_for(Motion::Settle);
                let seen = scene.node_view(drawn.front).filter(|v| is_seen(*v));
                if let (Some(view), true) = (seen, how != Transition::Jump) {
                    let to = NodeView {
                        opacity: 0.0,
                        ..view
                    };
                    let pivot = scene.view_pivot(drawn.front).unwrap_or_default();
                    scene.move_view(drawn.front, to, pivot, how, now_ms);
                    state.fading.push(drawn.front);
                } else {
                    scene.remove_node(drawn.front);
                }
            }
            stays
        });
        for overview in &desktop.overviews {
            self.draw_overview(&mut state, overview, glass, scene, now_ms);
        }
        self.overview = state;
    }

    fn draw_overview(
        &self,
        state: &mut OverviewState,
        overview: &Overview,
        glass: &BTreeMap<String, LayerEffects>,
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
                plate: Vec::new(),
                names: BTreeMap::new(),
                names_fading: Vec::new(),
                asking: Vec::new(),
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
                    line: None,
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
            self.draw_label(label, nodes, glass, scene);
        }

        let glide = match how {
            Transition::Spring(spring) => Some(spring),
            _ => None,
        };
        self.draw_outlines(overview, drawn, glide, scene);

        self.draw_search(overview.search.as_ref(), drawn, glass, scene);
        self.draw_plate(overview.plate.as_ref(), drawn, glass, scene);
        self.draw_names(&overview.names, drawn, how, scene, now_ms);
        self.draw_asking(&overview.asking, drawn, glide, scene);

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
        let line = self.pick_mark();
        Draw::outline(line.color, line.width, mark, 1)
            .round(line.radius + line.gap + line.width)
            .put(
                scene,
                drawn.front,
                &mut drawn.mark,
                overview.mark.is_some(),
                spring,
            );
        if let Some(id) = drawn.mark {
            scene.set_about(id, overview.search.as_ref().map(|_| About::Typed));
        }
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
        let label = self.style(StyledPart::OverviewLabel);
        let solid = |c: Srgba| Srgba { a: 1.0, ..c }.to_linear();
        let (ink, paper) = (solid(label.text), solid(label.fill));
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
    fn draw_search(
        &self,
        search: Option<&SearchField>,
        drawn: &mut Drawn,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
    ) {
        let Some(SearchField { rect, text, note }) = search else {
            for id in drawn.search.iter_mut().filter_map(Option::take) {
                scene.remove_node(id);
            }
            return;
        };
        let style = self.style(StyledPart::Search);
        let (regular, bold, size) = (style.plain_font(), style.strong_font(), style.font_size);
        // The text stands in the middle, clear of round ends.
        let pad = style.padding.min(rect.w * 0.25);
        let y = rect.y + (rect.h - KEY) * 0.5;
        let right = self.label_width(note, &regular, size) + 1.0;
        let room = (rect.w - 2.0 * pad - KEY_GAP - right).max(1.0);
        let left = (self.label_width(text, &bold, size) + 1.0).min(room);
        let x = rect.x + pad;
        let pane = style.glass(glass, rect.h.min(rect.w));
        let note_at = Rect::new(rect.right() - pad - right, y, right, KEY);
        let pieces = [
            Draw::part(part_surface(&style, pane, *rect), *rect, 0),
            Draw::part(part_line(&style, *rect), *rect, 1),
            Self::words(text, style.text, &bold, size, Rect::new(x, y, left, KEY)),
            Draw::solid(
                style.text.to_linear(),
                Rect::new(x + left, y + 4.0, CARET, KEY - 8.0),
                2,
            ),
            Self::words(note, style.text_soft, &regular, size, note_at),
        ];
        for (piece, slot) in pieces.into_iter().zip(&mut drawn.search) {
            let id = piece.put(scene, drawn.front, slot, true, None);
            scene.set_about(id, Some(About::Typed));
        }
    }

    /// The title of the marked window that is put away, and the words beside it.
    fn draw_plate(
        &self,
        plate: Option<&WindowPlate>,
        drawn: &mut Drawn,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
    ) {
        let mut pieces = Vec::new();
        if let Some(plate) = plate {
            let style = self.style(StyledPart::OverviewLabel);
            let (bold, size) = (style.strong_font(), style.font_size);
            let pane = style.glass(glass, plate.rect.h.min(plate.rect.w));
            pieces.push(Draw::part(
                part_surface(&style, pane, plate.rect),
                plate.rect,
                0,
            ));
            pieces.push(Draw::part(part_line(&style, plate.rect), plate.rect, 1));
            pieces.push(
                Self::words(&plate.title, style.text, &bold, size, plate.title_at)
                    .naming(Some(plate.window)),
            );
            let ink = |a: f32| Srgba { a, ..style.text };
            for word in &plate.words {
                let radius = style.inner_radius(style.padding);
                let fill = ink(if word.hover { 0.24 } else { 0.12 }).to_linear();
                pieces.push(Draw::solid(fill, word.rect, 1).round(radius));
                let font = style.plain_font();
                let wide = self.label_width(word.text, &font, size);
                let x = word.rect.x + (word.rect.w - wide) * 0.5;
                let at = Rect::new(x, word.rect.y, wide + 1.0, word.rect.h);
                pieces.push(Self::words(word.text, style.text, &font, size, at));
            }
        }
        put_all(pieces, &mut drawn.plate, drawn.front, None, scene);
        for id in drawn.plate.iter().flatten() {
            scene.set_about(*id, plate.map(|p| About::Window(p.window)));
        }
    }

    /// The titles of what was found, each on its picture: as the plate is, with thinner letters and
    /// without glass, which each of many would have to blur for itself. They fade in where they
    /// stand, and go along with a picture that moves.
    fn draw_names(
        &self,
        names: &[MatchName],
        drawn: &mut Drawn,
        how: Transition,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        drawn.names_fading.retain(|id| {
            let goes_on = !scene.node_view_settled(*id);
            if !goes_on {
                scene.remove_node(*id);
            }
            goes_on
        });
        let gone = NodeView {
            opacity: 0.0,
            ..NodeView::REST
        };
        let fading = &mut drawn.names_fading;
        drawn.names.retain(|window, nodes| {
            let stays = names.iter().any(|n| n.window == *window);
            if !stays && how == Transition::Jump {
                scene.remove_node(nodes.group);
            } else if !stays {
                scene.move_view(nodes.group, gone, nodes.rect.center(), how, now_ms);
                fading.push(nodes.group);
            }
            stays
        });
        if names.is_empty() {
            return;
        }
        let mut style = self.style(StyledPart::OverviewLabel);
        // What an app draws may be white or black: it does not show through.
        style.fill.a = 1.0;
        let (font, size) = (style.plain_font(), style.font_size);
        for name in names {
            let rect = name.rect;
            let nodes = drawn.names.entry(name.window).or_insert_with(|| {
                let group = scene.add_node(drawn.front, GROUP, rect);
                scene.set_about(group, Some(About::Window(name.window)));
                scene.move_view(group, gone, rect.center(), Transition::Jump, now_ms);
                NameNodes {
                    group,
                    rect,
                    parts: [None; 3],
                }
            });
            if nodes.rect != rect {
                let (from, to) = (nodes.rect.center(), rect.center());
                let by = Point::new(from.x - to.x, from.y - to.y);
                scene.shift_view(nodes.group, by, how);
                if let Some(n) = scene.get_mut(nodes.group) {
                    n.local_rect = rect;
                }
                nodes.rect = rect;
            }
            scene.move_view(nodes.group, NodeView::REST, rect.center(), how, now_ms);
            let pieces = [
                Draw::part(part_surface(&style, None, rect), rect, 0),
                Draw::part(part_line(&style, rect), rect, 1),
                Self::words(&name.title, style.text, &font, size, name.title_at)
                    .naming(Some(name.window)),
            ];
            for (piece, slot) in pieces.into_iter().zip(&mut nodes.parts) {
                piece.put(scene, nodes.group, slot, true, None);
            }
        }
    }

    /// A line around each, and a dot at its corner: it reads without the colour too.
    fn draw_asking(
        &self,
        asking: &[Rect],
        drawn: &mut Drawn,
        glide: Option<SpringConfig>,
        scene: &mut SceneGraph,
    ) {
        let style = self.style(StyledPart::OverviewLabel);
        let radius = self.config.corner_radius * 0.5 + MARK_GAP;
        let paper = Srgba {
            a: 1.0,
            ..style.text
        };
        let mut pieces = Vec::with_capacity(asking.len() * 3);
        for rect in asking {
            let danger = style.danger.to_linear();
            let around = rect.expand(MARK_GAP + ASKS);
            let dot = |r: f32| {
                let (x, y) = (rect.right(), rect.y);
                Rect::new(x - r, y - r, 2.0 * r, 2.0 * r)
            };
            pieces.push(Draw::outline(danger, ASKS, around, 1).round(radius + ASKS));
            pieces.push(Draw::solid(paper.to_linear(), dot(DOT + 2.0), 2).round(DOT + 2.0));
            pieces.push(Draw::solid(danger, dot(DOT), 3).round(DOT));
        }
        put_all(pieces, &mut drawn.asking, drawn.front, glide, scene);
    }

    /// The key, the name, and to the right the title or the number of windows. The name has the
    /// room it needs, and the rest is the note's.
    fn draw_label(
        &self,
        label: &PictureLabel,
        nodes: &mut LabelNodes,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
    ) {
        let parent = nodes.group;
        let current = label.current;
        let (style, key_style) = if label.in_row {
            (
                self.style(StyledPart::SwitcherLabel),
                self.style(StyledPart::SwitcherKey { current }),
            )
        } else {
            (
                self.style(StyledPart::OverviewLabel),
                self.style(StyledPart::OverviewKey { current }),
            )
        };
        let row = label.rect;
        // The row is as high as it is, whatever the style says.
        let pad = style.padding.min(((row.h - KEY) * 0.5).max(0.0));
        let (regular, bold, size) = (style.plain_font(), style.strong_font(), style.font_size);
        let key_font = key_style.strong_font();
        let key_text = |key: &str| self.label_width(key, &key_font, key_style.font_size);
        let key_width = |text: f32| (text + 12.0).max(KEY);
        let mut x = row.x + pad;
        if label.align != Align::Start {
            // As wide as it gets below, with a gap between two parts.
            let key = label.key.as_ref();
            let words = [(&label.name, &bold), (&label.note, &regular)];
            let words = words.into_iter().filter(|(text, _)| !text.is_empty());
            let widths = (key.map(|k| key_width(key_text(k))).into_iter())
                .chain(words.map(|(text, font)| self.label_width(text, font, size) + 1.0))
                .chain(label.pinned.then_some(PIN));
            let whole = widths.map(|w| w + KEY_GAP).sum::<f32>() - KEY_GAP + 4.0 * pad;
            let part = if label.align == Align::End { 1.0 } else { 0.5 };
            x += ((row.w - whole) * part).max(0.0).round();
        }
        let left_edge = x - pad;
        let y = row.y + (row.h - KEY) * 0.5;
        if let Some(key) = &label.key {
            let text = key_text(key);
            let cap = Rect::new(x, y, key_width(text), KEY);
            Draw::part(part_fill_on(&key_style, style.fill, cap), cap, 0).put(
                scene,
                parent,
                &mut nodes.key,
                true,
                None,
            );
            Draw::part(part_line(&key_style, cap), cap, 1).put(
                scene,
                parent,
                &mut nodes.key_line,
                true,
                None,
            );
            let at = Rect::new(cap.x + (cap.w - text) * 0.5, y, text + 1.0, KEY);
            Self::words(key, key_style.text, &key_font, key_style.font_size, at).put(
                scene,
                parent,
                &mut nodes.key_text,
                true,
                None,
            );
            x = cap.right() + KEY_GAP;
        } else {
            x += pad;
            for slot in [&mut nodes.key, &mut nodes.key_line, &mut nodes.key_text] {
                if let Some(id) = slot.take() {
                    scene.remove_node(id);
                }
            }
        }
        let sign = if label.pinned { PIN + KEY_GAP } else { 0.0 };
        let room = (row.right() - 2.0 * pad - sign - x).max(0.0);
        let parts = [
            (&label.name, None, style.text, &bold, &mut nodes.name),
            (
                &label.note,
                label.note_names,
                style.text_soft,
                &regular,
                &mut nodes.note,
            ),
        ];
        let mut left = room;
        for (text, names, color, font, slot) in parts {
            let whole = self.label_width(text, font, size) + 1.0;
            let width = whole.min(left);
            // Cut to less than this it says nothing. A short one, such as `1`, is whole.
            let shown = !text.is_empty() && width >= whole.min(12.0);
            let at = Rect::new(x, y, width.max(1.0), KEY);
            Self::words(text, color, font, size, at)
                .naming(names)
                .put(scene, parent, slot, shown, None);
            if shown {
                x += width + KEY_GAP;
                left = (left - width - KEY_GAP).max(0.0);
            }
        }
        for (rect, slot) in (pin_sign(x, y + (KEY - PIN) * 0.5).into_iter()).zip(&mut nodes.pin) {
            Draw::solid(style.text.to_linear(), rect, 1).round(0.5).put(
                scene,
                parent,
                slot,
                label.pinned,
                None,
            );
        }
        x += sign;
        // `x` is a gap past the last of them.
        let named = !label.name.is_empty() || !label.note.is_empty() || label.pinned;
        let end = x - KEY_GAP + if named { 2.0 * pad } else { pad };
        let pill = Rect::new(left_edge, y - pad, end - left_edge, KEY + 2.0 * pad);
        let pane = style.glass(glass, pill.h.min(pill.w));
        Draw::part(part_surface(&style, pane, pill), pill, -1).put(
            scene,
            parent,
            &mut nodes.pill,
            true,
            None,
        );
        Draw::part(part_line(&style, pill), pill, -1).put(
            scene,
            parent,
            &mut nodes.line,
            true,
            None,
        );
    }
}

/// Draw `pieces` as `nodes`, and drop the nodes that are too many.
fn put_all(
    pieces: Vec<Draw>,
    nodes: &mut Vec<Option<SceneNodeId>>,
    parent: SceneNodeId,
    glide: Option<SpringConfig>,
    scene: &mut SceneGraph,
) {
    for id in nodes.drain(pieces.len().min(nodes.len())..).flatten() {
        scene.remove_node(id);
    }
    let known = nodes.len();
    nodes.resize(pieces.len(), None);
    for (i, (piece, node)) in pieces.into_iter().zip(nodes).enumerate() {
        piece.put(scene, parent, node, true, glide.filter(|_| i < known));
    }
}
