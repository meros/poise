//! The row of the windows used last, while the [window switcher](crate::window_switcher) is up for
//! longer than a tap: live pictures side by side, the last used one first, with the picked one in the
//! middle and largest.
//!
//! It is made as a pin is ([`crate::pins`]): the shell draws the plates, and the windows are views that
//! the engine draws, paces and covers in a share. Only what shows of the row has nodes, so an app
//! behind a tab or on a hidden workspace draws only while its picture is in sight.
//!
//! A step moves two groups for each picture and draws nothing anew but the plates of the two that
//! change places.

use std::collections::BTreeMap;
use std::sync::Arc;

use poise_config::Keymap;
use poise_desktop::{Desktop, PickMark, Shown};
use poise_input::SceneHit;
use poise_math::{Point, Rect, Size, SpringConfig, Srgba};
use poise_render::font::RendererTextMeasure;
use poise_scene::{
    About, HitTag, NodeView, PartNode, SceneGraph, SceneNodeId, SceneNodeKind, TextFont,
    TextMeasure, Transition, part_fill_on, part_line, part_surface,
};
use poise_shell::{Effects, Engine, ShellView, World};
use poise_types::{LayerEffects, PartStyle, StyledPart, WindowId};
use poise_wm::BoundWorkspace;

use crate::ShellI3;
use crate::overview::{key_of, name_of, workspace_keys};
use crate::switcher::app_name;
use crate::window_switcher::WindowSwitcher;

/// Over the panels and their menus, and below what the shell asks or warns of.
const Z: i32 = 4_900;
/// Marks the hit tags of the row; those of pins and looks have a bit above it.
const TAG: u64 = 1 << 60;

/// The most that the picked picture has of the screen, by width and height.
const MOST: (f32, f32) = (0.32, 0.44);
/// How large the others are beside it.
const ASIDE: f32 = 0.55;
/// Between two of them, of the width of the screen.
const GAP: f32 = 0.014;
/// No picture has less room than this, so that its name says something.
const LEAST: f32 = 140.0;
/// The middle of the pictures, from the top.
const MIDDLE: f32 = 0.44;
/// Where the hint stands, from the top.
const HINT: f32 = 0.82;
/// The widest plate, of the width of the screen.
const PLATE: f32 = 0.42;
/// Below a picture.
const PLATE_GAP: f32 = 14.0;
/// The key of a workspace.
const KEY: f32 = 24.0;
const KEY_GAP: f32 = 10.0;
/// How dark the desktop behind it gets.
const DIM: f32 = 0.55;
/// It comes and goes in this time, also with reduced motion: nothing moves in a fade.
const FADE_MS: f32 = 120.0;
/// As opaque as it is before it shows, while it is made ready: the scene counts it as there, so its
/// apps wake up, and of so little the renderer makes only the small copies (`graph/emit.rs`).
const UNSEEN: f32 = 0.0011;

fn window_of_tag(tag: u64) -> Option<WindowId> {
    (tag >> 60 == 1 && tag != TAG).then_some(WindowId(tag & !TAG))
}

/// What stands below a picture.
#[derive(Debug, Clone, PartialEq)]
struct Plate {
    title: String,
    /// Only the picked one says more.
    more: Option<More>,
}

#[derive(Debug, Clone, PartialEq)]
struct More {
    /// The key that goes to its workspace.
    key: Option<String>,
    /// Its workspace, its app, where it hides, and its place in the row.
    words: String,
    /// The user is there now.
    current: bool,
}

/// What a card looks like. Its plate is drawn anew when this changes.
#[derive(Debug, Clone, PartialEq)]
struct Face {
    /// The picture when it is the picked one.
    picture: Size,
    plate: Plate,
    /// The plate has at most this width.
    most: f32,
    style: PartStyle,
    key_style: PartStyle,
    glass: Option<LayerEffects>,
    mark: PickMark,
}

impl Face {
    const fn picked(&self) -> bool {
        self.plate.more.is_some()
    }
}

/// Where a card is: the middle of its picture, and how large that is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Spot {
    at: Point,
    scale: f32,
}

/// One window of the row as drawn.
struct Card {
    /// The picture with what is around it. It counts from its middle.
    group: SceneNodeId,
    /// The window goes in here.
    picture: SceneNodeId,
    /// The plate. It counts from the middle of its upper edge.
    plate: SceneNodeId,
    parts: Vec<SceneNodeId>,
    face: Face,
    spot: Spot,
}

/// What is on the screen of the row.
#[derive(Default)]
pub(crate) struct RowBoard {
    drawn: Option<Drawn>,
    views: Vec<ShellView>,
    measure: Option<Arc<RendererTextMeasure>>,
}

struct Drawn {
    /// Which opening it is ([`WindowSwitcher::opened_ms`]).
    opened_ms: u64,
    /// All of it, which fades as one.
    front: SceneNodeId,
    screen: Rect,
    cards: BTreeMap<WindowId, Card>,
    /// Where every window of the row is or would be: a card that comes into sight comes from there.
    spots: BTreeMap<WindowId, Spot>,
    keys: Vec<(BoundWorkspace, String)>,
    hint: Option<(PartStyle, Vec<SceneNodeId>)>,
    /// It fades in, or has.
    shows: bool,
    leaves: bool,
}

/// `size` as large as the picked picture may be on `screen`, and no larger than life.
fn picture_size(size: Size, screen: Rect) -> Size {
    if size.w <= 0.0 || size.h <= 0.0 {
        // It has not drawn yet.
        return picture_size(Size::new(1600.0, 1000.0), screen);
    }
    let scale = (screen.w * MOST.0 / size.w)
        .min(screen.h * MOST.1 / size.h)
        .min(1.0);
    // Even, so that the middle is between two pixels.
    let even = |v: f32| ((v * scale * 0.5).round() * 2.0).max(2.0);
    Size::new(even(size.w), even(size.h))
}

/// Where the pictures go: number `picked` in the middle of `screen`, with `plate` as the width of
/// what is below it.
fn spots(sizes: &[Size], picked: usize, plate: f32, screen: Rect) -> Vec<Spot> {
    let room = |i: usize| {
        if i == picked {
            sizes[i].w.max(plate)
        } else {
            (sizes[i].w * ASIDE).max(LEAST)
        }
    };
    let gap = (screen.w * GAP).max(16.0);
    let middle = Point::new(
        screen.center().x.round(),
        (screen.y + screen.h * MIDDLE).round(),
    );
    let spot = |i: usize, x: f32| Spot {
        at: Point::new(x, middle.y),
        scale: if i == picked { 1.0 } else { ASIDE },
    };
    let mut all = vec![spot(picked, middle.x); sizes.len()];
    let mut x = middle.x;
    for (i, place) in all.iter_mut().enumerate().skip(picked + 1) {
        x += (room(i - 1) + room(i)) * 0.5 + gap;
        *place = spot(i, x);
    }
    x = middle.x;
    for (i, place) in all.iter_mut().enumerate().take(picked).rev() {
        x -= (room(i + 1) + room(i)) * 0.5 + gap;
        *place = spot(i, x);
    }
    all
}

/// Whether something shows on `screen` of what is `wide` around `spot`.
fn in_sight(spot: Spot, wide: f32, screen: Rect) -> bool {
    let half = wide * spot.scale * 0.5;
    spot.at.x + half > screen.x && spot.at.x - half < screen.right()
}

/// How it moves.
#[derive(Debug, Clone, Copy)]
struct Pace {
    step: Transition,
    fade: Transition,
}

impl RowBoard {
    /// Whether the last frame that it needs is still to come.
    pub(crate) fn is_leaving(&self) -> bool {
        self.drawn.as_ref().is_some_and(|d| d.leaves)
    }

    pub(crate) fn views(&self) -> &[ShellView] {
        &self.views
    }

    /// The row as it is on the screen, from the left, for diagnostics.
    pub(crate) fn inspect(&self) -> serde_json::Value {
        let Some(drawn) = &self.drawn else {
            return serde_json::Value::Null;
        };
        let mut cards: Vec<_> = drawn.cards.iter().collect();
        cards.sort_by(|a, b| a.1.spot.at.x.total_cmp(&b.1.spot.at.x));
        let cards = cards.into_iter().map(|(window, card)| {
            let Spot { at, scale } = card.spot;
            let (w, h) = (card.face.picture.w * scale, card.face.picture.h * scale);
            serde_json::json!({
                "window": window.raw(),
                "rect": [at.x - w * 0.5, at.y - h * 0.5, w, h],
                "title": card.face.plate.title,
                "words": card.face.plate.more.as_ref().map(|m| &m.words),
                "key": card.face.plate.more.as_ref().and_then(|m| m.key.as_ref()),
            })
        });
        serde_json::json!({
            "cards": cards.collect::<Vec<_>>(),
            "hint": drawn.hint.is_some(),
            "shows": drawn.shows,
            "leaves": drawn.leaves,
        })
    }

    /// Be there, or gone, without the fade.
    #[cfg(test)]
    pub(crate) fn end_fade(&self, scene: &mut SceneGraph) {
        if let Some(drawn) = &self.drawn {
            let end = NodeView {
                opacity: if drawn.leaves { 0.0 } else { 1.0 },
                ..NodeView::REST
            };
            let now = scene.now_ms();
            scene.move_view(drawn.front, end, Point::ZERO, Transition::Jump, now);
        }
    }

    fn clear(&mut self, scene: &mut SceneGraph) -> bool {
        self.views.clear();
        let drawn = self.drawn.take();
        if let Some(drawn) = &drawn {
            scene.remove_node(drawn.front);
        }
        drawn.is_some()
    }
}

/// A window of the row, before it is drawn.
struct Entry {
    window: WindowId,
    face: Face,
}

impl ShellI3 {
    /// Bring the row on the screen up to date, before a frame. Returns whether there was something
    /// to do.
    pub(crate) fn draw_window_row(&mut self, world: &World, scene: &mut SceneGraph) -> bool {
        let switcher = self.stage.window_switcher().filter(|s| s.draws());
        if switcher.is_none() && self.window_row.drawn.is_none() {
            return false;
        }
        if world.locked() {
            return self.window_row.clear(scene);
        }
        let pace = self.row_pace();
        let mut board = std::mem::take(&mut self.window_row);
        let changed = match switcher {
            Some(switcher) => self.show_window_row(&mut board, switcher, pace, scene),
            None => board.leave(scene, pace),
        };
        self.window_row = board;
        changed
    }

    fn row_pace(&self) -> Pace {
        let look = self.config.appearance.look;
        let appearance = self.config.appearance.for_look(look);
        let spring =
            |ms: f32| Transition::Spring(SpringConfig::critically_damped_in(f64::from(ms)));
        let step = if self.animates_layout() {
            spring(appearance.animation_duration_ms)
        } else {
            Transition::Jump
        };
        let still = self.edge().is_some()
            && self.config.appearance.reduced_motion
            && appearance.animate_layout
            && appearance.animation_duration_ms > 0.0;
        let fade = if self.animates_layout() || still {
            spring(FADE_MS)
        } else {
            Transition::Jump
        };
        Pace { step, fade }
    }

    fn show_window_row(
        &self,
        board: &mut RowBoard,
        switcher: &WindowSwitcher,
        pace: Pace,
        scene: &mut SceneGraph,
    ) -> bool {
        let Some(output) = self.wm.outputs.get(&switcher.output()) else {
            return board.leave(scene, pace);
        };
        let screen = output.rect;
        let measure =
            Arc::clone((board.measure).get_or_insert_with(|| Arc::new(RendererTextMeasure::new())));
        let same =
            |d: &Drawn| d.opened_ms == switcher.opened_ms() && !d.leaves && d.screen == screen;
        if !board.drawn.as_ref().is_some_and(same) {
            board.clear(scene);
        }
        let fresh = board.drawn.is_none();
        let drawn = (board.drawn)
            .get_or_insert_with(|| Drawn::new(scene, switcher.opened_ms(), screen, &self.keymap));

        let (row, picked) = switcher.row();
        let entries = self.row_entries(&row, picked, switcher.start(), screen, &drawn.keys);
        // From an empty workspace nothing may be picked: the row starts beside its middle.
        let middle = picked.unwrap_or(0);
        let sizes: Vec<Size> = entries.iter().map(|e| e.face.picture).collect();
        let plate = picked.map_or(0.0, |i| plate_width(&entries[i].face, measure.as_ref()));
        let spots = spots(&sizes, middle, plate, screen);

        let mut changed = drawn.show_hint(
            scene,
            switcher.stays(),
            &self.look.style(StyledPart::SwitcherLabel),
            measure.as_ref(),
        );
        // A window that went leaves its place at once.
        drawn.cards.retain(|window, card| {
            let stays = row.contains(window);
            if !stays {
                card.remove(scene);
                changed = true;
            }
            stays
        });
        board.views.clear();
        for (entry, spot) in entries.into_iter().zip(&spots) {
            let Entry { window, face } = entry;
            let wide = face.picture.w + 2.0 * (face.mark.gap + face.mark.width);
            let wide = wide.max(LEAST / spot.scale);
            let shown = in_sight(*spot, wide, screen);
            let known = drawn.cards.contains_key(&window);
            let on_its_way = known && !scene.node_view_settled(drawn.cards[&window].group);
            if !shown && !on_its_way {
                if let Some(card) = drawn.cards.remove(&window) {
                    card.remove(scene);
                    changed = true;
                }
                continue;
            }
            let from = drawn.spots.get(&window).copied().unwrap_or(*spot);
            let front = drawn.front;
            let card = drawn.cards.entry(window).or_insert_with(|| {
                changed = true;
                Card::new(scene, front, window, &face, from)
            });
            if card.face != face || !known {
                card.draw(scene, window, face, measure.as_ref());
                changed = true;
            }
            if card.spot != *spot || !known {
                card.spot = *spot;
                card.go(scene, pace.step);
                changed = true;
            }
            let picture = card.face.picture;
            board.views.push(ShellView {
                host: card.picture,
                id: 0,
                window,
                source: None,
                to: Rect::new(0.0, 0.0, picture.w, picture.h),
                radii: [card.face.mark.radius; 4],
            });
        }
        drawn.spots = row.into_iter().zip(spots).collect();
        let begins = switcher.shows() && !std::mem::replace(&mut drawn.shows, switcher.shows());
        if begins {
            scene.set_hit_place(drawn.front, None);
            let now = scene.now_ms();
            scene.move_view(drawn.front, NodeView::REST, Point::ZERO, pace.fade, now);
        }
        changed | fresh | begins
    }

    /// The windows of `row` and how each looks.
    fn row_entries(
        &self,
        row: &[WindowId],
        picked: Option<usize>,
        start: Option<WindowId>,
        screen: Rect,
        keys: &[(BoundWorkspace, String)],
    ) -> Vec<Entry> {
        let style = self.look.style(StyledPart::SwitcherLabel);
        let mut quiet = style.clone();
        // What stands behind it may be white or black, and each of many would blur for itself.
        quiet.fill.a = 1.0;
        let glass = style.glass(&self.wm.layer_effects, KEY);
        let mark = self.look.mark();
        let desktop: &Desktop = self.desktop_cache.kept().0;
        let places: BTreeMap<_, _> = desktop.placements().map(|p| (p.window, p)).collect();
        let entries = row.iter().enumerate().map(|(i, &window)| {
            let place = places.get(&window);
            let size = place.map_or(Size::ZERO, |p| {
                Size::new(p.content.w * p.zoom, p.content.h * p.zoom)
            });
            let picture = picture_size(size, screen);
            let is_picked = picked == Some(i);
            let leaf = (self.wm.window_to_node.get(&window))
                .and_then(|node| self.wm.containers.get(node)?.as_leaf());
            let title = leaf.map_or("", |leaf| leaf.title.trim());
            let app = leaf.map_or("", |leaf| leaf.app_id.as_str());
            let title = if title.is_empty() {
                app_name(app)
            } else {
                title
            };
            let more = is_picked.then(|| {
                let hidden = place.is_some_and(|p| p.shown == Shown::Hidden);
                let rank = format!("{} of {}", i + 1, row.len());
                self.words_of(window, app, hidden, start == Some(window), &rank, keys)
            });
            let current = more.as_ref().is_some_and(|m| m.current);
            Entry {
                window,
                face: Face {
                    most: if is_picked {
                        screen.w * PLATE
                    } else {
                        (picture.w * ASIDE).max(LEAST)
                    },
                    picture,
                    plate: Plate {
                        title: title.to_string(),
                        more,
                    },
                    style: if is_picked {
                        style.clone()
                    } else {
                        quiet.clone()
                    },
                    key_style: self.look.style(StyledPart::SwitcherKey { current }),
                    glass: glass.clone().filter(|_| is_picked),
                    mark,
                },
            }
        });
        entries.collect()
    }

    /// What the plate of the picked window says below its title.
    fn words_of(
        &self,
        window: WindowId,
        app: &str,
        hidden: bool,
        here: bool,
        rank: &str,
        keys: &[(BoundWorkspace, String)],
    ) -> More {
        let ws = (self.wm.window_workspace(window)).and_then(|id| self.wm.workspaces.get(&id));
        let key = ws.and_then(|ws| key_of(keys, &ws.name, ws.num));
        let name = ws.map_or_else(String::new, |ws| {
            name_of(ws.title.as_deref(), &ws.name, ws.num, key.as_deref())
        });
        // A number alone says nothing.
        let name = match (&key, name.parse::<i32>()) {
            (None, Ok(num)) => format!("Workspace {num}"),
            _ => name,
        };
        let elsewhere = ws.is_some_and(|ws| ws.output != self.wm.focused_output);
        let words = [
            name.as_str(),
            app_name(app),
            if hidden { "behind a tab" } else { "" },
            if elsewhere { "other screen" } else { "" },
            if here { "you are here" } else { "" },
            rank,
        ];
        let words: Vec<_> = words.into_iter().filter(|w| !w.is_empty()).collect();
        More {
            current: ws.map(|ws| ws.id) == self.wm.active_workspace_id(),
            key,
            words: words.join(" · "),
        }
    }

    /// A button went down while the row shows: on a picture it goes there, and elsewhere nowhere.
    pub(crate) fn press_window_row(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        fx: &mut Effects,
    ) {
        if button != crate::pointer::BTN_LEFT {
            return;
        }
        let on = match poise_input::hit_test_scene(eng.scene(), at) {
            Some(SceneHit::Shell { tag, .. }) => window_of_tag(tag),
            _ => None,
        };
        if let Some(window) = on {
            self.stage.pick_window(window);
        }
        self.leave_window_switcher(eng, on.is_some(), fx);
    }
}

impl RowBoard {
    /// It ended: it fades where it is, and then it is gone.
    fn leave(&mut self, scene: &mut SceneGraph, pace: Pace) -> bool {
        let Some(drawn) = &mut self.drawn else {
            return false;
        };
        if !drawn.shows {
            return self.clear(scene);
        }
        if !drawn.leaves {
            drawn.leaves = true;
            let gone = NodeView {
                opacity: 0.0,
                ..NodeView::REST
            };
            scene.set_hit_place(drawn.front, Some(Rect::ZERO));
            let now = scene.now_ms();
            scene.move_view(drawn.front, gone, Point::ZERO, pace.fade, now);
        }
        if scene.node_view_settled(drawn.front) {
            return self.clear(scene);
        }
        // A window that closed meanwhile has nothing to show.
        true
    }
}

fn group() -> SceneNodeKind {
    SceneNodeKind::Group {
        offscreen_required: false,
    }
}

/// `rect` around its middle at the origin.
fn around(size: Size) -> Rect {
    Rect::new(-size.w * 0.5, -size.h * 0.5, size.w, size.h)
}

fn put(
    scene: &mut SceneGraph,
    parent: SceneNodeId,
    node: PartNode,
    rect: Rect,
    z: i32,
    hit: HitTag,
) -> SceneNodeId {
    let id = scene.add_node(parent, node.kind, rect);
    if let Some(n) = scene.get_mut(id) {
        n.z_index = z;
        n.clip = node.clip;
        n.opacity = node.opacity;
        n.hit = hit;
    }
    id
}

fn words(text: &str, color: Srgba, font: &TextFont, size: f32) -> PartNode {
    PartNode {
        kind: SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: color.to_linear(),
            font_size: size,
            font: font.clone(),
            names: None,
        },
        opacity: 1.0,
        clip: None,
    }
}

fn width_of(measure: &dyn TextMeasure, text: &str, font: &TextFont, size: f32) -> f32 {
    (measure.text_width(text, font, size) + 1.0).ceil()
}

impl Drawn {
    fn new(scene: &mut SceneGraph, opened_ms: u64, screen: Rect, keymap: &Keymap) -> Self {
        let front = scene.add_node(scene.root, group(), screen);
        if let Some(n) = scene.get_mut(front) {
            n.z_index = Z;
            n.only_output = Some(screen);
        }
        let gone = NodeView {
            opacity: UNSEEN,
            ..NodeView::REST
        };
        scene.set_hit_place(front, Some(Rect::ZERO));
        let now = scene.now_ms();
        scene.move_view(front, gone, Point::ZERO, Transition::Jump, now);
        let dim = PartNode {
            kind: SceneNodeKind::SolidRect {
                color: Srgba::new(0.0, 0.0, 0.0, 1.0).to_linear(),
            },
            opacity: DIM,
            clip: None,
        };
        put(scene, front, dim, screen, 0, HitTag::Shell(TAG));
        Self {
            opened_ms,
            front,
            screen,
            cards: BTreeMap::new(),
            spots: BTreeMap::new(),
            keys: workspace_keys(keymap),
            hint: None,
            shows: false,
            leaves: false,
        }
    }

    /// Where no key is held, nothing tells how it ends but this.
    fn show_hint(
        &mut self,
        scene: &mut SceneGraph,
        stays: bool,
        style: &PartStyle,
        measure: &dyn TextMeasure,
    ) -> bool {
        const SAYS: &str = "Tab moves · Enter goes · Esc cancels";
        if !stays || self.hint.as_ref().is_some_and(|(s, _)| s == style) {
            return false;
        }
        for id in self.hint.take().into_iter().flat_map(|(_, ids)| ids) {
            scene.remove_node(id);
        }
        let (font, size) = (style.plain_font(), style.font_size);
        let wide = width_of(measure, SAYS, &font, size);
        let high = measure.line_height(&font, size).ceil();
        let pad = style.padding.clamp(4.0, 16.0);
        let rect = Rect::new(
            (self.screen.center().x - wide * 0.5 - 2.0 * pad).round(),
            (self.screen.y + self.screen.h * HINT).round(),
            wide + 4.0 * pad,
            high + 2.0 * pad,
        );
        let at = Rect::new(rect.x + 2.0 * pad, rect.y + pad, wide, high);
        let mut solid = style.clone();
        solid.fill.a = 1.0;
        let pieces = [
            (part_surface(&solid, None, rect), rect, 1),
            (part_line(style, rect), rect, 2),
            (words(SAYS, style.text, &font, size), at, 3),
        ];
        let ids =
            pieces.map(|(node, rect, z)| put(scene, self.front, node, rect, z, HitTag::Inert));
        self.hint = Some((style.clone(), ids.to_vec()));
        true
    }
}

/// The room beside the words of a plate, and above and below them.
fn pads(style: &PartStyle) -> (f32, f32) {
    let pad = style.padding.clamp(4.0, 16.0);
    (2.0 * pad, pad)
}

/// The size of a title: that of the picked one is larger.
fn title_size(face: &Face) -> f32 {
    let size = face.style.font_size;
    if face.picked() {
        (size * 1.25).round()
    } else {
        size
    }
}

fn title_font(face: &Face) -> TextFont {
    if face.picked() {
        face.style.strong_font()
    } else {
        face.style.plain_font()
    }
}

/// The width of a key with its text.
fn key_width(face: &Face, key: &str, measure: &dyn TextMeasure) -> f32 {
    let font = face.key_style.strong_font();
    (width_of(measure, key, &font, face.key_style.font_size) + 12.0).max(KEY)
}

fn plate_width(face: &Face, measure: &dyn TextMeasure) -> f32 {
    let title = width_of(
        measure,
        &face.plate.title,
        &title_font(face),
        title_size(face),
    );
    let below = face.plate.more.as_ref().map_or(0.0, |more| {
        let key = more.key.as_ref();
        let key = key.map_or(0.0, |key| key_width(face, key, measure) + KEY_GAP);
        key + width_of(
            measure,
            &more.words,
            &face.style.plain_font(),
            face.style.font_size,
        )
    });
    (title.max(below) + 2.0 * pads(&face.style).0).min(face.most)
}

impl Card {
    fn new(
        scene: &mut SceneGraph,
        front: SceneNodeId,
        window: WindowId,
        face: &Face,
        spot: Spot,
    ) -> Self {
        let mut add = |z: i32| {
            let id = scene.add_node(front, group(), Rect::ZERO);
            if let Some(n) = scene.get_mut(id) {
                n.z_index = z;
            }
            id
        };
        let (picture_group, plate) = (add(1), add(2));
        // All that names a private window is left out of a share.
        scene.set_about(plate, Some(About::Window(window)));
        let picture = scene.add_node(picture_group, group(), Rect::ZERO);
        if let Some(n) = scene.get_mut(picture) {
            n.z_index = 1;
        }
        let card = Self {
            group: picture_group,
            picture,
            plate,
            parts: Vec::new(),
            face: face.clone(),
            spot,
        };
        card.go(scene, Transition::Jump);
        card
    }

    fn remove(&self, scene: &mut SceneGraph) {
        scene.remove_node(self.group);
        scene.remove_node(self.plate);
    }

    /// Go to `spot`, the picture and its plate alike.
    fn go(&self, scene: &mut SceneGraph, how: Transition) {
        let Spot { at, scale } = self.spot;
        let now = scene.now_ms();
        let view = |at: Point, scale: f32| NodeView {
            offset: at,
            scale,
            opacity: 1.0,
        };
        scene.move_view(self.group, view(at, scale), Point::ZERO, how, now);
        let below = at.y + self.face.picture.h * 0.5 * scale + PLATE_GAP;
        let below = Point::new(at.x, below.round());
        scene.move_view(self.plate, view(below, 1.0), Point::ZERO, how, now);
    }

    /// Draw all but the window.
    fn draw(
        &mut self,
        scene: &mut SceneGraph,
        window: WindowId,
        face: Face,
        measure: &dyn TextMeasure,
    ) {
        for id in self.parts.drain(..) {
            scene.remove_node(id);
        }
        let hit = HitTag::Shell(TAG | window.raw());
        let whole = around(face.picture);
        scene.place_rect(self.group, whole);
        scene.place_rect(self.picture, whole);
        let (style, mark) = (&face.style, face.mark);
        // Behind a window that is see-through, or that has not drawn yet.
        let mut paper = style.clone();
        (paper.fill.a, paper.radius) = (1.0, mark.radius);
        self.parts.push(put(
            scene,
            self.group,
            part_surface(&paper, None, whole),
            whole,
            0,
            hit,
        ));
        if face.picked() {
            let line = PartStyle {
                line: mark.color.to_srgba(),
                line_width: mark.width,
                radius: mark.radius + mark.gap + mark.width,
                ..paper
            };
            let rect = whole.expand(mark.gap + mark.width);
            self.parts.push(put(
                scene,
                self.group,
                part_line(&line, rect),
                rect,
                2,
                HitTag::Inert,
            ));
        }

        let (side, pad) = pads(style);
        let (font, size) = (title_font(&face), title_size(&face));
        let high = measure.line_height(&font, size).ceil();
        let wide = plate_width(&face, measure);
        let room = wide - 2.0 * side;
        let more = face.plate.more.as_ref();
        let below = more.map_or(0.0, |_| pad * 0.5 + KEY);
        let rect = Rect::new((-wide * 0.5).round(), 0.0, wide, high + below + 2.0 * pad);
        scene.place_rect(self.plate, rect);
        let middle = |w: f32| (rect.x + (rect.w - w) * 0.5).round();
        let mut pieces = vec![
            (part_surface(style, face.glass.clone(), rect), rect, 0),
            (part_line(style, rect), rect, 1),
        ];
        let title = width_of(measure, &face.plate.title, &font, size).min(room);
        pieces.push((
            words(&face.plate.title, style.text, &font, size),
            Rect::new(middle(title), pad, title, high),
            2,
        ));
        if let Some(More {
            key, words: says, ..
        }) = more
        {
            let y = pad + high + pad * 0.5;
            let (font, size) = (style.plain_font(), style.font_size);
            let cap = (key.as_ref()).map(|key| (key, key_width(&face, key, measure)));
            let before = cap.map_or(0.0, |(_, w)| w + KEY_GAP);
            let wide = width_of(measure, says, &font, size).min(room - before);
            let mut x = middle(before + wide);
            if let Some((key, w)) = cap {
                let look = &face.key_style;
                let cap = Rect::new(x, y, w, KEY);
                let (font, size) = (look.strong_font(), look.font_size);
                let text = width_of(measure, key, &font, size);
                pieces.push((part_fill_on(look, style.fill, cap), cap, 1));
                pieces.push((part_line(look, cap), cap, 2));
                let at = Rect::new(x + (w - text) * 0.5, y, text, KEY);
                pieces.push((words(key, look.text, &font, size), at, 3));
                x += before;
            }
            let at = Rect::new(x, y, wide.max(1.0), KEY);
            pieces.push((words(says, style.text_soft, &font, size), at, 2));
        }
        for (node, rect, z) in pieces {
            self.parts.push(put(scene, self.plate, node, rect, z, hit));
        }
        self.face = face;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(100.0, 50.0, 2560.0, 1440.0);

    #[test]
    fn a_picture_fits_and_is_no_larger_than_life() {
        assert_eq!(
            picture_size(Size::new(2560.0, 1440.0), SCREEN),
            Size::new(820.0, 460.0)
        );
        let tall = picture_size(Size::new(600.0, 1400.0), SCREEN);
        assert!(tall.h <= 1440.0 * MOST.1 + 1.0 && tall.w < tall.h);
        assert_eq!(
            picture_size(Size::new(300.0, 200.0), SCREEN),
            Size::new(300.0, 200.0)
        );
        // One that has not drawn yet has a place.
        assert!(picture_size(Size::ZERO, SCREEN).w > 100.0);
    }

    #[test]
    fn the_picked_one_is_in_the_middle_and_the_others_have_the_same_gap() {
        let sizes = [Size::new(800.0, 450.0); 11];
        for picked in [0, 4, 10] {
            let spots = spots(&sizes, picked, 300.0, SCREEN);
            assert_eq!(spots[picked].at.x, SCREEN.center().x);
            let gaps = spots
                .windows(2)
                .map(|w| w[1].at.x - w[0].at.x - 400.0 * (w[0].scale + w[1].scale));
            for gap in gaps {
                assert!((gap - SCREEN.w * GAP).abs() < 0.01, "{gap}");
            }
            // About five are in sight, however many there are.
            let seen = spots.iter().filter(|s| in_sight(**s, 800.0, SCREEN));
            assert!(seen.count() <= 5);
        }
        // A long title pushes the others away.
        let far = spots(&sizes, 4, 1000.0, SCREEN);
        assert!(far[5].at.x > spots(&sizes, 4, 300.0, SCREEN)[5].at.x);
    }

    #[test]
    fn a_tag_of_the_row_is_no_tag_of_another() {
        assert_eq!(window_of_tag(TAG | 7), Some(WindowId(7)));
        for tag in [TAG, 7, 1 << 61 | 7, 1 << 62 | TAG | 7, 1 << 63 | 7] {
            assert_eq!(window_of_tag(tag), None, "{tag:x}");
        }
    }
}
