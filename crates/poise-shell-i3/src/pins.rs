//! Pins on the screen (`docs/PINS.md`): small live pictures of a workspace, or of a part of a
//! window, over what the screen shows. Which there are is the WM's ([`poise_wm::pins`]); here is
//! where they stand, what is drawn of them and what the pointer does with them.
//!
//! A pin has nodes only while something of it is to be seen. The windows in it are views that the
//! engine draws ([`poise_shell::Shell::window_views`]), so an app that draws costs a pin the same as
//! any other place where its window shows, and a pin of windows that stand still costs nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use poise_desktop::{Desktop, Item, Shown, SpaceId};
use poise_input::SceneHit;
use poise_math::{Point, Rect, Size, SpringConfig, Srgba};
use poise_render::font::RendererTextMeasure;
use poise_scene::{
    HitTag, NodeView, PartNode, SceneGraph, SceneNodeId, SceneNodeKind, TextFont, TextMeasure,
    Transition, part_fill_on, part_line, part_surface,
};
use poise_shell::{CursorShape, Effect, Effects, Engine, ShellView, World};
use poise_types::{LayerEffects, OutputId, PartStyle, PinCorner, StyledPart, WindowId};
use poise_wm::{Output, Pin, PinCommand, PinEvent, PinPlace, PinShows, WmCommand, WmEvent};

use crate::ShellI3;
use crate::hold::{On, Owner};
use crate::stage::Arrangement;

/// A new pin shows itself for so long, also where its workspace is in sight anyway: long enough to
/// see where it lives.
const INTRODUCE_MS: u64 = 1600;
/// The token of the timer that ends it.
pub(crate) const PIN_TIMER: u64 = 3;
/// From the sides and the top of the screen, less its panels.
const MARGIN: f32 = 16.0;
/// A corner at the bottom stays clear of a bar that keeps no room for itself.
const BOTTOM: f32 = 64.0;
/// Between two pins.
const GAP: f32 = 12.0;
/// Below the picture, with the name.
const FOOTER: f32 = 32.0;
/// It comes from, and goes to, the side of the screen by this much.
const SLIDE: f32 = 48.0;
/// Let go this near to the usual margin, it is put there.
const SNAP: f32 = 16.0;
/// Over all windows, and below the panels at the top, whose menus may open here.
const Z: i32 = 599;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Marks the hit tags of pins; those of a look have one of the two bits above it.
const TAG: u64 = 1 << 61;

/// A part of a pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinPart {
    /// Goes there, or moves it.
    Body,
    /// Takes it away.
    Close,
    /// Lets it go with the others again.
    Follow,
}

const fn tag_of(key: u64, part: PinPart) -> u64 {
    TAG | (key << 2) | part as u64
}

const fn pin_of_tag(tag: u64) -> Option<(u64, PinPart)> {
    if tag >> 61 != 1 {
        return None;
    }
    let part = match tag & 3 {
        0 => PinPart::Body,
        1 => PinPart::Close,
        _ => PinPart::Follow,
    };
    Some(((tag & !TAG) >> 2, part))
}

/// The pointer has a pin: by this point from its top left.
#[derive(Debug, Clone, Copy)]
struct Drag {
    key: u64,
    grip: Point,
}

/// What is on the screen of the pins.
#[derive(Default)]
pub(crate) struct PinBoard {
    cards: BTreeMap<u64, Card>,
    views: Vec<ShellView>,
    /// The new ones, and when they are not new any more.
    fresh: BTreeMap<u64, u64>,
    over: Option<(u64, PinPart)>,
    drag: Option<Drag>,
    measure: Option<Arc<RendererTextMeasure>>,
}

/// One pin as drawn.
struct Card {
    /// All of it, moved and faded as one. What is in it counts from its top left.
    group: SceneNodeId,
    /// The windows go in here.
    picture: SceneNodeId,
    parts: Vec<SceneNodeId>,
    face: Face,
    output: OutputId,
    /// Where it stands, or goes.
    at: Point,
    left: bool,
    leaves: bool,
}

/// What a card looks like. Drawn anew when it changes.
#[derive(Debug, Clone, PartialEq)]
struct Face {
    picture: Size,
    label: String,
    /// The window that the label tells of.
    names: Option<WindowId>,
    fixed: bool,
    over: Option<PinPart>,
    style: PartStyle,
    glass: Option<LayerEffects>,
    /// A button, and the one below the pointer.
    buttons: [PartStyle; 2],
}

impl Face {
    fn size(&self) -> Size {
        card_size(self.picture, self.style.padding)
    }
}

fn card_size(picture: Size, pad: f32) -> Size {
    Size::new(picture.w + 2.0 * pad, picture.h + 2.0 * pad + FOOTER)
}

/// A window in a picture, in its coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tile {
    window: WindowId,
    source: Option<Rect>,
    to: Rect,
}

/// The picture of a pin.
struct Picture {
    size: Size,
    tiles: Vec<Tile>,
}

/// `size` as large as `most` allows, and no larger than it is.
fn fit(size: Size, most: Size) -> f32 {
    (most.w / size.w).min(most.h / size.h).min(1.0)
}

/// The windows that `ws` shows, as one picture of all of them and nothing around them.
fn picture_of_workspace(
    desktop: &Desktop,
    spaces: &[(SpaceId, f32)],
    screen: Rect,
    most: Size,
) -> Picture {
    let mut shown: Vec<(WindowId, Rect)> = Vec::new();
    for item in &desktop.items {
        let Item::Window(p) = item else { continue };
        let Some((_, scroll)) = spaces.iter().find(|(id, _)| Some(*id) == p.space) else {
            continue;
        };
        if p.shown != Shown::Normal {
            continue;
        }
        // Zoomed out in the layout, it is larger than its place.
        let middle = p.outer.center();
        let c = p.content;
        let at = Rect::new(
            middle.x + (c.x - middle.x) * p.zoom - scroll,
            middle.y + (c.y - middle.y) * p.zoom,
            c.w * p.zoom,
            c.h * p.zoom,
        );
        if at.intersection(screen).is_some_and(|r| !r.is_empty()) {
            shown.push((p.window, at));
        }
    }
    let all = (shown.iter())
        .filter_map(|(_, at)| at.intersection(screen))
        .reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect::new(
                x,
                y,
                a.right().max(b.right()) - x,
                a.bottom().max(b.bottom()) - y,
            )
        })
        .unwrap_or(screen);
    let scale = fit(all.size(), most);
    let tiles = shown.into_iter().map(|(window, at)| Tile {
        window,
        source: None,
        to: Rect::new(
            (at.x - all.x) * scale,
            (at.y - all.y) * scale,
            at.w * scale,
            at.h * scale,
        ),
    });
    Picture {
        size: Size::new((all.w * scale).round(), (all.h * scale).round()),
        tiles: tiles.collect(),
    }
}

/// `crop` of a window of `content`.
fn picture_of_region(window: WindowId, crop: [f32; 4], content: Size, most: Size) -> Picture {
    let [x, y, w, h] = crop;
    let source = Rect::new(x * content.w, y * content.h, w * content.w, h * content.h);
    let scale = fit(source.size(), most);
    let size = Size::new(
        (source.w * scale).round().max(1.0),
        (source.h * scale).round().max(1.0),
    );
    Picture {
        size,
        tiles: vec![Tile {
            window,
            source: Some(source),
            to: Rect::new(0.0, 0.0, size.w, size.h),
        }],
    }
}

/// The corners of a window at `tile` in a picture of `whole`, clockwise from the top left: `round`
/// in a corner of the picture, and `small` where windows meet.
fn corners(tile: Rect, whole: Size, round: f32, small: f32) -> [f32; 4] {
    let (left, top) = (tile.x < 0.5, tile.y < 0.5);
    let (right, bottom) = (tile.right() > whole.w - 0.5, tile.bottom() > whole.h - 0.5);
    [top && left, top && right, bottom && right, bottom && left]
        .map(|of_picture| if of_picture { round } else { small })
}

/// How far from the edges of its screen, at `corner`, a pin stands that nobody moved.
fn margins(output: &Output, corner: PinCorner) -> (f32, f32) {
    let (screen, free) = (output.rect, output.usable_area);
    let side = if corner.is_left() {
        free.x - screen.x
    } else {
        screen.right() - free.right()
    };
    let end = if corner.is_top() {
        free.y - screen.y + MARGIN
    } else {
        (screen.bottom() - free.bottom() + MARGIN).max(BOTTOM)
    };
    (side + MARGIN, end)
}

/// The top left of a card of `size`, `x` and `y` from the edges of `screen` at `corner`, and on it.
fn stand(screen: Rect, corner: PinCorner, (x, y): (f32, f32), size: Size) -> Point {
    let left = if corner.is_left() {
        screen.x + x
    } else {
        screen.right() - x - size.w
    };
    let top = if corner.is_top() {
        screen.y + y
    } else {
        screen.bottom() - y - size.h
    };
    keep_on(screen, Point::new(left, top), size)
}

fn keep_on(screen: Rect, at: Point, size: Size) -> Point {
    Point::new(
        at.x.min(screen.right() - size.w).max(screen.x).round(),
        at.y.min(screen.bottom() - size.h).max(screen.y).round(),
    )
}

/// The place of a card of `size` that was let go at `at` on `output`: from the nearest corner, so
/// that it is there too when the screen has another size.
fn place_at(output: &Output, at: Point, size: Size) -> PinPlace {
    let screen = output.rect;
    let at = keep_on(screen, at, size);
    let middle = Point::new(at.x + size.w / 2.0, at.y + size.h / 2.0);
    let corner = match (middle.x < screen.center().x, middle.y < screen.center().y) {
        (true, true) => PinCorner::TopLeft,
        (true, false) => PinCorner::BottomLeft,
        (false, true) => PinCorner::TopRight,
        (false, false) => PinCorner::BottomRight,
    };
    let x = if corner.is_left() {
        at.x - screen.x
    } else {
        screen.right() - at.x - size.w
    };
    let y = if corner.is_top() {
        at.y - screen.y
    } else {
        screen.bottom() - at.y - size.h
    };
    let usual = margins(output, corner);
    let snap = |at: f32, usual: f32| {
        if (at - usual).abs() <= SNAP {
            usual
        } else {
            at
        }
    };
    PinPlace {
        output: output.output_ref(),
        corner,
        x: snap(x, usual.0),
        y: snap(y, usual.1),
    }
}

/// Where the pins of one corner that nobody moved stand, the first nearest to it. A column that is
/// full goes on in another beside it.
struct Stack {
    corner: PinCorner,
    start: f32,
    column: f32,
    wide: f32,
    y: f32,
}

impl Stack {
    fn new(output: &Output, corner: PinCorner) -> Self {
        let (column, start) = margins(output, corner);
        Self {
            corner,
            start,
            column,
            wide: 0.0,
            y: start,
        }
    }

    fn next(&mut self, screen: Rect, size: Size) -> Point {
        if self.y > self.start && self.y + size.h + MARGIN > screen.h {
            self.column += self.wide + GAP;
            self.wide = 0.0;
            self.y = self.start;
        }
        let at = stand(screen, self.corner, (self.column, self.y), size);
        self.y += size.h + GAP;
        self.wide = self.wide.max(size.w);
        at
    }
}

/// A pin that is to be seen now.
struct Wish {
    key: u64,
    output: OutputId,
    screen: Rect,
    at: Point,
    left: bool,
    held: bool,
    face: Face,
    tiles: Vec<Tile>,
}

impl PinBoard {
    /// Whether the last frame that they need is still to come.
    pub(crate) fn is_leaving(&self) -> bool {
        self.cards.values().any(|c| c.leaves)
    }

    pub(crate) fn views(&self) -> &[ShellView] {
        &self.views
    }

    /// The pins as they are on the screen, for diagnostics.
    pub(crate) fn inspect(&self) -> serde_json::Value {
        let cards = self.cards.iter().map(|(key, card)| {
            let size = card.face.size();
            serde_json::json!({
                "key": key,
                "rect": [card.at.x, card.at.y, size.w, size.h],
                "label": card.face.label,
                "leaves": card.leaves,
            })
        });
        cards.collect()
    }
}

impl ShellI3 {
    /// What the WM's `events` say of new pins.
    pub(crate) fn hear_of_pins(&mut self, events: &[WmEvent], now_ms: u64, fx: &mut Effects) {
        for event in events {
            if let WmEvent::PinsChanged { change, pin } = event
                && let Some(key) = pin.as_ref().map(|p| p.key)
            {
                match change {
                    // The switcher shows the sign of it, and the user may go there next.
                    PinEvent::Pinned if self.stage.shows_row() => {}
                    PinEvent::Pinned => {
                        self.pins.fresh.insert(key, now_ms + INTRODUCE_MS);
                        self.wait_for_pins(now_ms, fx);
                    }
                    PinEvent::Unpinned | PinEvent::Gone => {
                        self.pins.fresh.remove(&key);
                    }
                    _ => {}
                }
            }
        }
    }

    fn wait_for_pins(&self, now_ms: u64, fx: &mut Effects) {
        if let Some(next) = self.pins.fresh.values().min() {
            fx.push(Effect::Timer {
                token: PIN_TIMER,
                after_ms: next.saturating_sub(now_ms).max(1),
            });
        }
    }

    /// A pin is not new any more.
    pub(crate) fn pin_timer_due(&mut self, now_ms: u64, fx: &mut Effects) {
        self.pins.fresh.retain(|_, until| *until > now_ms);
        self.wait_for_pins(now_ms, fx);
        fx.push(Effect::Redraw);
    }

    /// Whether the desktop is where pins belong: it is shown as it is, or fingers move it.
    fn pins_have_room(&self) -> bool {
        // Closed, the pictures are still on their way back to their places.
        let settles = !self.stage.at_rest() && self.stage.swipe_state().is_none();
        self.stage.arrangement() != Arrangement::Pictures && self.stage.on_desktop() && !settles
    }

    /// The screen that `pin` is on now. `None`: it is not to be seen.
    fn pin_screen(&self, pin: &Pin) -> Option<&Output> {
        if !self.pins.fresh.contains_key(&pin.key)
            && (self.wm.pins.tucked() || self.wm.pin_is_at_home(pin))
        {
            return None;
        }
        let output = self.wm.pin_output(pin).or(self.wm.focused_output)?;
        let output = self.wm.outputs.get(&output)?;
        // As the panels at the top, it is below what is fullscreen.
        (!self.wm.is_output_covered(output.id)).then_some(output)
    }

    fn pin_picture(&self, pin: &Pin, desktop: &Desktop) -> Option<Picture> {
        let [w, h] = self.config.pins.size.limits();
        let most = Size::new(w, h);
        match pin.shows {
            PinShows::Workspace(ws) => {
                let screen = self.wm.workspace_output_rect(ws)?;
                let scroll = self.wm.strip_scroll(ws).unwrap_or(0.0);
                let spaces = [
                    (ws.into(), scroll),
                    (poise_wm::desktop::still_space(ws), 0.0),
                ];
                Some(picture_of_workspace(desktop, &spaces, screen, most))
            }
            PinShows::Region { window, crop } => {
                let p = desktop.items.iter().find_map(|i| match i {
                    Item::Window(p) if p.window == window => Some(p),
                    _ => None,
                })?;
                let content = p.content.size();
                (content.w > 0.0 && content.h > 0.0)
                    .then(|| picture_of_region(window, crop, content, most))
            }
        }
    }

    /// The pins that are to be seen, and where.
    fn wished_pins(&self, desktop: &Desktop, pointer: Point) -> Vec<Wish> {
        let mut wishes = Vec::new();
        let mut stack: Option<Stack> = None;
        let style = self.look.style(StyledPart::Pin);
        let buttons = [false, true].map(|hover| self.look.style(StyledPart::PinButton { hover }));
        for pin in self.wm.pins.list() {
            let held = self.pins.drag.filter(|d| d.key == pin.key);
            let Some(output) = self.pin_screen(pin) else {
                continue;
            };
            let (Some(picture), Some(info)) =
                (self.pin_picture(pin, desktop), self.wm.pin_info(pin))
            else {
                continue;
            };
            let size = card_size(picture.size, style.padding);
            let place = (pin.place.as_ref()).filter(|_| self.wm.pin_output(pin).is_some());
            let corner = place.map_or(self.config.pins.corner, |p| p.corner);
            let mut at = match place {
                Some(place) => stand(output.rect, corner, (place.x, place.y), size),
                None => stack
                    .get_or_insert_with(|| Stack::new(output, corner))
                    .next(output.rect, size),
            };
            if let Some(drag) = held {
                at = Point::new(pointer.x - drag.grip.x, pointer.y - drag.grip.y);
            }
            let names = match pin.shows {
                PinShows::Region { window, .. } => Some(window),
                PinShows::Workspace(_) => None,
            };
            wishes.push(Wish {
                key: pin.key,
                output: output.id,
                screen: output.rect,
                at,
                left: corner.is_left(),
                held: held.is_some(),
                face: Face {
                    picture: picture.size,
                    label: info.label,
                    names,
                    fixed: info.fixed,
                    over: (self.pins.over).and_then(|(key, part)| (key == pin.key).then_some(part)),
                    glass: style.glass(&self.wm.layer_effects, size.w.min(size.h)),
                    style: style.clone(),
                    buttons: buttons.clone(),
                },
                tiles: picture.tiles,
            });
        }
        wishes
    }

    /// Bring the pins on the screen up to date, before a frame. Returns whether there was
    /// something to do.
    pub(crate) fn draw_pins(&mut self, world: &World, scene: &mut SceneGraph) -> bool {
        if self.wm.pins.list().is_empty() && self.pins.cards.is_empty() {
            return false;
        }
        if world.locked() {
            for (_, card) in std::mem::take(&mut self.pins.cards) {
                scene.remove_node(card.group);
            }
            self.pins.views.clear();
            return true;
        }
        let wishes = if self.pins_have_room() {
            let cache = std::mem::take(&mut self.desktop_cache);
            let wishes = self.wished_pins(cache.kept().0, world.seat().pointer);
            self.desktop_cache = cache;
            wishes
        } else {
            Vec::new()
        };
        let ms = if self.animates_layout() {
            let look = self.config.appearance.look;
            self.config.appearance.for_look(look).animation_duration_ms
        } else {
            0.0
        };
        let how = if ms > 0.0 {
            Transition::Spring(SpringConfig::critically_damped_in(f64::from(ms)))
        } else {
            Transition::Jump
        };
        let measure = Arc::clone(
            (self.pins.measure).get_or_insert_with(|| Arc::new(RendererTextMeasure::new())),
        );

        let mut changed = false;
        let board = &mut self.pins;
        board.views.clear();
        for (key, card) in &mut board.cards {
            if !card.leaves && !wishes.iter().any(|w| w.key == *key) {
                card.leaves = true;
                scene.set_hit_place(card.group, Some(Rect::ZERO));
                move_card(scene, card, how);
                changed = true;
            }
        }
        for wish in wishes {
            changed |= board.show(scene, wish, how, measure.as_ref());
        }
        // What left is gone once nothing of it is to be seen.
        board.cards.retain(|_, card| {
            let gone = card.leaves
                && (scene.node_view_settled(card.group)
                    || scene.get(card.group).is_none_or(|n| n.opacity <= 0.001));
            if gone {
                scene.remove_node(card.group);
                changed = true;
            }
            !gone
        });
        // The ones on their way out go with their windows.
        let cards = &board.cards;
        board
            .views
            .retain(|v| cards.values().any(|c| c.picture == v.host));
        if board
            .over
            .is_some_and(|(key, _)| !cards.get(&key).is_some_and(|c| !c.leaves))
        {
            board.over = None;
        }
        changed
    }

    /// The pin at `at`, as last drawn.
    fn pin_at(&self, scene: &SceneGraph, at: Point) -> Option<(u64, PinPart)> {
        if self.pins.cards.is_empty() {
            return None;
        }
        match poise_input::hit_test_scene(scene, at)? {
            SceneHit::Shell { tag, .. } => pin_of_tag(tag),
            SceneHit::Surface(_) => None,
        }
    }

    pub(crate) fn is_on_pin(&self, scene: &SceneGraph, at: Point) -> bool {
        self.pin_at(scene, at).is_some()
    }

    /// The pointer went to `at`. Returns whether it is on a pin.
    pub(crate) fn hover_pin(&mut self, scene: &SceneGraph, at: Point, fx: &mut Effects) -> bool {
        let over = match self.owner {
            Owner::ClientGrab => None,
            _ if self.on_card(at) => None,
            _ => self.pin_at(scene, at),
        };
        self.point_at_pin(over, fx);
        over.is_some()
    }

    fn point_at_pin(&mut self, over: Option<(u64, PinPart)>, fx: &mut Effects) {
        let was = std::mem::replace(&mut self.pins.over, over);
        if was == over {
            return;
        }
        fx.push(Effect::Redraw);
        if was.is_some() != over.is_some() {
            fx.push(Effect::CursorShape(over.map(|_| CursorShape::Pointer)));
        }
    }

    /// `button` went down at `at`. Returns whether it was on a pin.
    pub(crate) fn press_pin(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        fx: &mut Effects,
    ) -> bool {
        let Some((key, part)) = self.pin_at(eng.scene(), at) else {
            return false;
        };
        match button {
            BTN_LEFT => self.press_is_on(On::Pin(key, part), fx),
            BTN_RIGHT | BTN_MIDDLE => self.command_pin(eng, PinCommand::Remove(key), fx),
            _ => {}
        }
        true
    }

    /// The button came up where it went down.
    pub(crate) fn click_pin(
        &mut self,
        eng: &mut dyn Engine,
        key: u64,
        part: PinPart,
        at: Point,
        fx: &mut Effects,
    ) {
        if self.pin_at(eng.scene(), at) != Some((key, part)) {
            return;
        }
        let command = match part {
            PinPart::Body => PinCommand::Go(key),
            PinPart::Close => PinCommand::Remove(key),
            PinPart::Follow => PinCommand::Follow(key),
        };
        self.command_pin(eng, command, fx);
        // It may not be below the pointer any more.
        self.point_at_pin(None, fx);
    }

    fn command_pin(&mut self, eng: &mut dyn Engine, command: PinCommand, fx: &mut Effects) {
        let events = self.wm.apply(WmCommand::Pin(command));
        self.handle_wm_events(eng, events, fx);
    }

    /// The pointer went on from `from` with the button down: it takes the pin along.
    pub(crate) fn pick_up_pin(&mut self, key: u64, button: u32, from: Point, fx: &mut Effects) {
        let Some(card) = self.pins.cards.get(&key) else {
            return;
        };
        let grip = Point::new(from.x - card.at.x, from.y - card.at.y);
        self.pins.drag = Some(Drag { key, grip });
        self.hold(Owner::Pin { key, button }, fx);
        fx.push(Effect::CursorShape(Some(CursorShape::Grabbing)));
    }

    /// The pin that the pointer had is let go, or given back.
    pub(crate) fn end_pin_drag(
        &mut self,
        eng: &mut dyn Engine,
        done: bool,
        pointer: Point,
        fx: &mut Effects,
    ) {
        let Some(drag) = self.pins.drag.take() else {
            return;
        };
        if done && let Some(card) = self.pins.cards.get(&drag.key) {
            let size = card.face.size();
            let at = Point::new(pointer.x - drag.grip.x, pointer.y - drag.grip.y);
            let outputs = || self.wm.outputs.values();
            let output = (outputs().find(|o| o.rect.contains(pointer)))
                .or_else(|| outputs().find(|o| o.id == card.output));
            if let Some(output) = output {
                let place = place_at(output, at, size);
                let key = drag.key;
                self.command_pin(eng, PinCommand::Place { key, place }, fx);
            }
        }
        self.pins.over = None;
        fx.push(Effect::CursorShape(None));
        fx.push(Effect::Redraw);
    }

    /// Whether the pin is on the screen, for what holds it.
    pub(crate) fn has_pin_card(&self, key: u64) -> bool {
        self.pins.cards.get(&key).is_some_and(|c| !c.leaves)
    }
}

/// Let `card` go to where it stands, or out of sight.
fn move_card(scene: &mut SceneGraph, card: &Card, how: Transition) {
    let out = if card.left { -SLIDE } else { SLIDE };
    let view = if card.leaves {
        NodeView {
            offset: Point::new(card.at.x + out, card.at.y),
            scale: 1.0,
            opacity: 0.0,
        }
    } else {
        NodeView {
            offset: card.at,
            scale: 1.0,
            opacity: 1.0,
        }
    };
    let now = scene.now_ms();
    scene.move_view(card.group, view, Point::ZERO, how, now);
}

impl PinBoard {
    /// Draw one pin. Returns whether anything of it changed besides its windows.
    fn show(
        &mut self,
        scene: &mut SceneGraph,
        wish: Wish,
        how: Transition,
        measure: &dyn TextMeasure,
    ) -> bool {
        let Wish {
            key,
            output,
            screen,
            at,
            left,
            held,
            face,
            tiles,
        } = wish;
        // Held by a transition that ended, or drawn on another screen: it comes in there anew.
        let elsewhere = |c: &Card| c.output != output && !held && !screen.contains(c.at);
        if self
            .cards
            .get(&key)
            .is_some_and(|c| elsewhere(c) || scene.get(c.group).is_none())
            && let Some(card) = self.cards.remove(&key)
        {
            scene.remove_node(card.group);
        }
        let mut changed = false;
        let card = self.cards.entry(key).or_insert_with(|| {
            changed = true;
            let group = SceneNodeKind::Group {
                offscreen_required: false,
            };
            let size = face.size();
            let whole = Rect::new(0.0, 0.0, size.w, size.h);
            let id = scene.add_node(scene.root, group.clone(), whole);
            if let Some(node) = scene.get_mut(id) {
                node.z_index = Z;
            }
            let picture = scene.add_node(id, group, Rect::ZERO);
            if let Some(node) = scene.get_mut(picture) {
                node.z_index = 2;
            }
            let card = Card {
                group: id,
                picture,
                parts: Vec::new(),
                face: Face {
                    picture: Size::ZERO,
                    ..face.clone()
                },
                output,
                at,
                left,
                leaves: true,
            };
            // It comes from where it would go.
            move_card(scene, &card, Transition::Jump);
            card
        });
        if card.face != face {
            card.draw(scene, key, face, measure);
            changed = true;
        }
        let only = (!held).then_some(screen);
        if scene.get(card.group).is_some_and(|n| n.only_output != only)
            && let Some(node) = scene.get_mut(card.group)
        {
            node.only_output = only;
            changed = true;
        }
        if card.leaves || held || card.at != at || card.left != left {
            changed |= card.leaves || card.at != at;
            card.leaves = false;
            card.at = at;
            card.left = left;
            scene.set_hit_place(card.group, None);
            move_card(scene, card, if held { Transition::Follow } else { how });
        }
        card.output = output;
        let host = card.picture;
        // Around the same middle as the corner of the card, and a little round in any round card.
        let style = &card.face.style;
        let small = style.radius.min(4.0);
        let round = style.inner_radius(style.padding).max(small);
        let whole = card.face.picture;
        self.views
            .extend((0..).zip(tiles).map(|(id, tile)| ShellView {
                host,
                id,
                window: tile.window,
                source: tile.source,
                to: tile.to,
                radii: corners(tile.to, whole, round, small),
            }));
        changed
    }
}

impl Card {
    /// Draw all but the windows.
    fn draw(&mut self, scene: &mut SceneGraph, key: u64, face: Face, measure: &dyn TextMeasure) {
        for id in self.parts.drain(..) {
            scene.remove_node(id);
        }
        let size = face.size();
        let pad = face.style.padding;
        let whole = Rect::new(0.0, 0.0, size.w, size.h);
        scene.place_rect(self.group, whole);
        let picture = Rect::new(pad, pad, face.picture.w, face.picture.h);
        scene.place_rect(self.picture, picture);

        let style = &face.style;
        let (group, parts) = (self.group, &mut self.parts);
        let mut put = |node: PartNode, rect, z, part: Option<PinPart>| {
            let id = scene.add_node(group, node.kind, rect);
            if let Some(n) = scene.get_mut(id) {
                n.z_index = z;
                n.clip = node.clip;
                n.opacity = node.opacity;
                n.hit = part.map_or(HitTag::Inert, |part| HitTag::Shell(tag_of(key, part)));
            }
            parts.push(id);
        };
        let surface = part_surface(style, face.glass.clone(), whole);
        if style.shadow {
            let (blur, down) = (24.0, 8.0);
            let shadow = PartNode {
                kind: SceneNodeKind::WindowShadow {
                    color: Srgba::new(0.0, 0.0, 0.0, 0.35),
                    blur_radius: blur,
                    offset: [0.0, down],
                },
                opacity: 1.0,
                clip: part_line(style, whole).clip,
            };
            let room = Rect::new(-blur, down - blur, size.w + 2.0 * blur, size.h + 2.0 * blur);
            put(shadow, room, 0, None);
        }
        put(surface, whole, 1, Some(PinPart::Body));
        put(part_line(style, whole), whole, 3, None);

        let row = Rect::new(pad, pad + picture.h + pad * 0.5, picture.w, FOOTER);
        let font = style.plain_font();
        let high = measure.line_height(&font, style.font_size).ceil();
        let y = (row.y + (row.h - high) * 0.5).round();
        let width = |text: &str, font: &TextFont, size: f32| {
            (measure.text_width(text, font, size) + 1.0).ceil()
        };
        let text = |text: &str, color: Srgba, font: &TextFont, size: f32, names| PartNode {
            kind: SceneNodeKind::TextLabel {
                text: text.to_string(),
                color: color.to_linear(),
                font_size: size,
                font: font.clone(),
                names: None,
            }
            .naming(names),
            opacity: 1.0,
            clip: None,
        };
        let mut right = row.right();
        if let Some(over) = face.over {
            let mut buttons = vec![("×", PinPart::Close)];
            if face.fixed {
                buttons.push(("Follow focus", PinPart::Follow));
            }
            for (word, part) in buttons {
                let look = &face.buttons[usize::from(over == part)];
                // The place does not change with the pointer.
                let pad = face.buttons[0].padding;
                let (font, size) = (look.plain_font(), look.font_size);
                let wide = width(word, &font, size).max(8.0) + 2.0 * pad;
                let rect = Rect::new(right - wide, row.y + 3.0, wide, row.h - 6.0);
                put(part_fill_on(look, style.fill, rect), rect, 3, Some(part));
                put(part_line(look, rect), rect, 3, None);
                let at = Rect::new(rect.x + pad, y, wide - 2.0 * pad, high);
                put(text(word, look.text, &font, size, None), at, 4, None);
                right -= wide + 6.0;
            }
        }
        let x = row.x + 4.0;
        let size = style.font_size;
        let label = width(&face.label, &font, size).min((right - x).max(0.0));
        if label >= 8.0 {
            let at = Rect::new(x, y, label, high);
            let words = text(&face.label, style.text, &font, size, face.names);
            put(words, at, 4, None);
        }
        // What a click does, where there is room to say so.
        let says = "Click to go";
        let (from, wide) = (x + label + 10.0, width(says, &font, size));
        if face.over.is_some() && from + wide <= right {
            let at = Rect::new(from, y, wide, high);
            put(text(says, style.text_soft, &font, size, None), at, 4, None);
        }
        self.face = face;
    }
}

#[cfg(test)]
mod tests {
    use poise_wm::WmState;

    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);

    #[test]
    fn only_the_corners_of_the_picture_are_as_round_as_the_card() {
        let whole = Size::new(400.0, 250.0);
        let of = |tile| corners(tile, whole, 20.0, 4.0);
        assert_eq!(of(Rect::new(0.0, 0.0, 400.0, 250.0)), [20.0; 4]);
        let left = of(Rect::new(0.0, 0.0, 198.0, 250.0));
        assert_eq!(left, [20.0, 4.0, 4.0, 20.0]);
        let below = of(Rect::new(202.0, 126.0, 198.0, 124.0));
        assert_eq!(below, [4.0, 4.0, 20.0, 4.0]);
    }

    fn output(bottom_bar: f32) -> Output {
        let mut wm = WmState::new();
        let (id, _) = wm.add_output("DP-1", SCREEN, 1.0);
        let mut output = wm.outputs[&id].clone();
        output.usable_area = Rect::new(0.0, 0.0, 1000.0, 800.0 - bottom_bar);
        output
    }

    #[test]
    fn a_tag_is_its_pin_and_no_window() {
        for part in [PinPart::Body, PinPart::Close, PinPart::Follow] {
            let tag = tag_of(77, part);
            assert_eq!(pin_of_tag(tag), Some((77, part)));
            assert_eq!(poise_desktop::window_of_frame(tag), None);
            assert_eq!(poise_desktop::slot_of_tag(tag), None);
        }
        assert_eq!(pin_of_tag(poise_desktop::frame_tag(WindowId(5))), None);
        assert_eq!(pin_of_tag(0), None);
    }

    /// The oldest is nearest to the corner, and a full column goes on beside.
    #[test]
    fn pins_stack_from_their_corner() {
        let output = output(0.0);
        let size = Size::new(200.0, 300.0);
        let mut stack = Stack::new(&output, PinCorner::BottomRight);
        let places: Vec<_> = (0..3).map(|_| stack.next(SCREEN, size)).collect();
        assert_eq!(places[0], Point::new(784.0, 436.0));
        assert_eq!(places[1], Point::new(784.0, 124.0));
        assert_eq!(places[2], Point::new(572.0, 436.0));
        let mut stack = Stack::new(&output, PinCorner::TopLeft);
        assert_eq!(stack.next(SCREEN, size), Point::new(16.0, 16.0));
        assert_eq!(stack.next(SCREEN, size), Point::new(16.0, 328.0));
    }

    #[test]
    fn a_bar_that_keeps_room_moves_them_up_no_more_than_it_must() {
        assert_eq!(margins(&output(0.0), PinCorner::BottomLeft), (16.0, 64.0));
        assert_eq!(margins(&output(40.0), PinCorner::BottomLeft), (16.0, 64.0));
        assert_eq!(margins(&output(90.0), PinCorner::BottomLeft), (16.0, 106.0));
    }

    /// Where it is let go is where it stands, from the nearest corner, and near to the usual margin
    /// it goes there.
    #[test]
    fn a_pin_stays_where_it_is_let_go() {
        let output = output(0.0);
        let size = Size::new(200.0, 100.0);
        for (at, corner) in [
            (Point::new(100.0, 150.0), PinCorner::TopLeft),
            (Point::new(700.0, 150.0), PinCorner::TopRight),
            (Point::new(100.0, 500.0), PinCorner::BottomLeft),
            (Point::new(700.0, 500.0), PinCorner::BottomRight),
        ] {
            let place = place_at(&output, at, size);
            assert_eq!(place.corner, corner);
            assert_eq!(stand(SCREEN, corner, (place.x, place.y), size), at);
        }
        let near = place_at(&output, Point::new(25.0, 4.0), size);
        assert_eq!((near.x, near.y), (16.0, 16.0));
        let beyond = place_at(&output, Point::new(980.0, 300.0), size);
        assert_eq!((beyond.corner, beyond.x), (PinCorner::TopRight, 16.0));
    }

    #[test]
    fn a_picture_is_as_large_as_it_may_be_and_no_larger_than_life() {
        let most = Size::new(400.0, 250.0);
        let half = [0.5, 0.0, 0.5, 1.0];
        let content = Size::new(1600.0, 1000.0);
        let picture = picture_of_region(WindowId(1), half, content, most);
        assert_eq!(picture.size, Size::new(200.0, 250.0));
        assert_eq!(
            picture.tiles[0].source,
            Some(Rect::new(800.0, 0.0, 800.0, 1000.0))
        );
        let small = picture_of_region(WindowId(1), half, Size::new(100.0, 60.0), most);
        assert_eq!(small.size, Size::new(50.0, 60.0));
    }
}
