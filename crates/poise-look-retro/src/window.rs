//! A window: its frame, its title bar, its icon; and the titles of a group.

use poise_desktop::{
    Badge, FrameKind, Group, ItemKey, OpensAt, Part, PartKind, Placement, ResizeEdge, Side, Slot,
};
use poise_types::{Privacy, WindowId};

use crate::paint::{Canvas, Px, Sides, pressed, px, raised, strips};
use crate::sync::Tag;
use crate::theme::{Align, Rgb, Theme};

/// What a frame and a title say about their window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Plain,
    /// It has the focus of a screen that the user is not on.
    Resting,
    Focused,
    Urgent,
}

impl State {
    fn of(p: &Placement) -> Self {
        if p.urgent {
            Self::Urgent
        } else if p.in_focus {
            Self::Focused
        } else if p.resting_focus {
            Self::Resting
        } else {
            Self::Plain
        }
    }

    /// The colour of its title, and of the text on it.
    const fn colors(self, t: &Theme) -> (Rgb, Rgb) {
        match self {
            Self::Plain => (t.face, t.ink),
            Self::Resting => (t.paper, t.ink),
            Self::Focused => (t.active, t.active_text),
            Self::Urgent => (t.urgent, t.ink),
        }
    }

    /// The light on its title: what has the focus of a screen is pressed in, seen without colour.
    const fn light(self, t: &Theme) -> Sides<Rgb> {
        match self {
            Self::Focused | Self::Resting => pressed(t),
            Self::Plain | Self::Urgent => raised(t),
        }
    }

    /// The colour of a frame that has no title to say it.
    const fn border(self, t: &Theme) -> Rgb {
        match self {
            Self::Plain => t.face,
            Self::Resting => t.shadow,
            Self::Focused => t.active,
            Self::Urgent => t.urgent,
        }
    }
}

const UP: &[&str] = &["...#...", "..###..", ".#####.", "#######"];
const DOWN: &[&str] = &["#######", ".#####.", "..###..", "...#..."];
const BOTH: &[&str] = &[
    "...#...", "..###..", ".#####.", "#######", ".......", "#######", ".#####.", "..###..",
    "...#...",
];
const URGENT: &[&str] = &["##", "##", "##", "##", "##", "..", "##", "##"];
pub(crate) const PIN: &[&str] = &[
    ".#####.", "..###..", "..###..", ".#####.", "#######", "...#...", "...#...", "...#...",
];
const PADLOCK: &[&str] = &[
    "..###..", ".#...#.", ".#...#.", "#######", "###.###", "###.###", "#######", "#######",
];
const HOURGLASS: &[&str] = &[
    "###########",
    ".#.......#.",
    ".#.......#.",
    ".#.#.#.#.#.",
    "..#.#.#.#..",
    "...#.#.#...",
    "....#.#....",
    ".....#.....",
    "....#.#....",
    "...#...#...",
    "..#..#..#..",
    ".#..#.#..#.",
    ".#.#.#.#.#.",
    ".##.#.#.##.",
    "###########",
];

/// The frame of `p`, its title bar, and what stands where its client has not drawn yet.
pub(crate) fn frame(c: &mut Canvas<'_>, r: Px, p: &Placement, shell_menu: bool, blank: bool) {
    let content = c.on(p.content);
    let state = State::of(p);
    let titled = !matches!(
        p.frame.kind,
        FrameKind::Plain | FrameKind::Bare | FrameKind::Fullscreen
    );
    // The bar is what is left above the client once the border is as thick there as elsewhere.
    let band = (content.x - r.x).max(0);
    let above = (content.y - r.y).max(0);
    let title = if titled { (above - band).max(0) } else { 0 };
    let bands = [
        above - title,
        band,
        (r.bottom() - content.bottom()).max(0),
        (r.right() - content.right()).max(0),
    ];
    let side = title - c.size.line;
    zones(c, r, bands, p);
    border(c, r, bands, p.opens_at, titled, state);
    if side > 0 {
        let inside = px(r.x + bands[1], r.y + bands[0], content.w, side);
        // The lines of the bar belong to the title: no press falls through between two parts.
        let whole = px(inside.x, inside.y, inside.w, title);
        c.part(whole, c.t.line, part_or_inert(p, Part::Title));
        bar(c, inside, p, shell_menu, state);
    }
    if blank {
        c.fill(content, c.t.face);
        c.stamp(content, HOURGLASS, c.t.shadow);
    }
}

fn part_or_inert(p: &Placement, part: Part) -> Tag {
    let item = ItemKey::Window(p.window);
    if p.frame.parts.contains(part.kind()) {
        Tag::Part(item, part)
    } else {
        Tag::Inert(item)
    }
}

/// How far a corner of a frame reaches along its sides.
fn corner(c: &Canvas<'_>, r: Px) -> i32 {
    (c.size.caption + c.size.border).min(r.w / 2).min(r.h / 2)
}

/// Where the frame is pressed: its eight parts, or the whole of it when it means nothing.
fn zones(c: &mut Canvas<'_>, r: Px, bands: Sides<i32>, p: &Placement) {
    use ResizeEdge as E;
    let whole = strips(r, bands);
    let item = ItemKey::Window(p.window);
    if !p.frame.parts.contains(PartKind::Edge) || p.frame.kind == FrameKind::Maximised {
        for strip in whole {
            c.zone(strip, Tag::Inert(item));
        }
        return;
    }
    let k = corner(c, r);
    let [top, left, bottom, right] = whole;
    let mut zone = |r: Px, edge| c.zone(r, Tag::Part(item, Part::Edge(edge)));
    for (strip, from, to, edge) in [
        (top, E::TopLeft, E::TopRight, E::Top),
        (bottom, E::BottomLeft, E::BottomRight, E::Bottom),
    ] {
        zone(px(strip.x, strip.y, k, strip.h), from);
        zone(px(strip.x + k, strip.y, strip.w - 2 * k, strip.h), edge);
        zone(px(strip.right() - k, strip.y, k, strip.h), to);
    }
    for (strip, from, to, edge) in [
        (left, E::TopLeft, E::BottomLeft, E::Left),
        (right, E::TopRight, E::BottomRight, E::Right),
    ] {
        let (first, last) = (r.y + k, r.bottom() - k);
        zone(px(strip.x, strip.y, strip.w, first - strip.y), from);
        zone(px(strip.x, first, strip.w, last - first), edge);
        zone(px(strip.x, last, strip.w, strip.bottom() - last), to);
    }
}

/// A line, light, the face, dark, a line. A thinner one loses the light first, then the lines.
fn border(
    c: &mut Canvas<'_>,
    r: Px,
    bands: Sides<i32>,
    opens: Option<OpensAt>,
    titled: bool,
    state: State,
) {
    let t = c.t;
    let line = c.size.line;
    let own = if titled && state == State::Plain {
        t.face
    } else {
        state.border(t)
    };
    let mut colors = [own; 4];
    if let Some(OpensAt { side, .. }) = opens {
        let side = match side {
            Side::Top => 0,
            Side::Left => 1,
            Side::Bottom => 2,
            Side::Right => 3,
        };
        colors[side] = t.highlight;
    }
    let thin = bands.into_iter().filter(|b| *b > 0).min().unwrap_or(0);
    let mut ring = |r: Px, thick: Sides<i32>, colors: Sides<Rgb>| {
        for (strip, color) in strips(r, thick).into_iter().zip(colors) {
            c.fill(strip, color);
        }
    };
    if thin < 3 * line {
        ring(r, bands, colors);
        return;
    }
    // A side without a border has no lines either.
    let lines = bands.map(|b| if b > 0 { line } else { 0 });
    let bevel = thin >= 5 * line;
    let within = |r: Px, by: Sides<i32>| {
        px(
            r.x + by[1],
            r.y + by[0],
            r.w - by[1] - by[3],
            r.h - by[0] - by[2],
        )
    };
    let mut left = bands;
    let mut at = r;
    let mut take = |thick: Sides<i32>, colors: Sides<Rgb>| {
        ring(at, thick, colors);
        at = within(at, thick);
        for (left, thick) in left.iter_mut().zip(thick) {
            *left -= thick;
        }
        left
    };
    let mut rest = take(lines, [t.line; 4]);
    if bevel {
        rest = take(lines, raised(t));
    }
    let inner = if bevel { 2 } else { 1 };
    let mut face = rest;
    for (face, line) in face.iter_mut().zip(lines) {
        *face -= inner * line;
    }
    take(face, colors);
    if bevel {
        take(lines, pressed(t));
    }
    take(lines, [t.line; 4]);
}

/// The title bar: the box of the menu, the title, and the buttons that its WM has.
fn bar(c: &mut Canvas<'_>, r: Px, p: &Placement, shell_menu: bool, state: State) {
    let line = c.size.line;
    let side = r.h;
    let parts = p.frame.parts;
    let item = ItemKey::Window(p.window);
    let mut rest = r;
    // A WM with a menu gets `Menu`, and so does a window that closes when the caller (the shell)
    // has the menu. One without a menu, but that closes, gets `Close` for the same box.
    let closes = parts.contains(PartKind::Close);
    let first = if parts.contains(PartKind::Menu) || (shell_menu && closes) {
        Some(Part::Menu)
    } else {
        closes.then_some(Part::Close)
    };
    let fits = |rest: Px| rest.w >= 2 * side;
    if let Some(part) = first.filter(|_| fits(rest)) {
        let at = rest.take_left(side);
        let inside = button(c, at, Tag::Part(item, part));
        // A bar, as on a drawer.
        let high = (side / 5).max(3 * line);
        let handle = inside.middle(inside.w - 4 * line, high);
        c.ring(handle, line, [c.t.line; 4]);
        c.fill(handle.inset(line), c.t.highlight);
        rest.take_left(line);
    }
    let maximised = p.frame.kind == FrameKind::Maximised || p.plan.states.maximised;
    for (part, picture) in [
        (Part::Maximise, if maximised { BOTH } else { UP }),
        (Part::Minimise, DOWN),
    ] {
        if parts.contains(part.kind()) && fits(rest) {
            let at = rest.take_right(side);
            let inside = button(c, at, Tag::Part(item, part));
            c.stamp(inside, picture, c.t.line);
            rest.take_right(line);
        }
    }
    let title = Title {
        text: &p.frame.label,
        names: Some(p.window),
        state,
        sticky: p.sticky,
        private: p.plan.private != Privacy::default(),
        badge: p.frame.style.badge.as_ref(),
    };
    title.draw(c, rest, part_or_inert(p, Part::Title));
}

/// A raised button, and the room for the picture on it.
fn button(c: &mut Canvas<'_>, r: Px, tag: Tag) -> Px {
    c.part(r, c.t.face, tag);
    c.ring(r, c.size.line, raised(c.t));
    r.inset(c.size.line)
}

/// A title in a bar or on a tab.
struct Title<'a> {
    text: &'a str,
    names: Option<WindowId>,
    state: State,
    sticky: bool,
    private: bool,
    badge: Option<&'a Badge>,
}

impl Title<'_> {
    fn draw(&self, c: &mut Canvas<'_>, r: Px, tag: Tag) {
        if r.is_empty() {
            return;
        }
        let line = c.size.line;
        let (fill, ink) = self.state.colors(c.t);
        c.part(r, fill, tag);
        c.ring(r, line, self.state.light(c.t));
        let mut rest = r.inset(line);
        rest.take_left(2 * line);
        rest.take_right(2 * line);
        let signs = [
            (self.state == State::Urgent, URGENT),
            (self.sticky, PIN),
            (self.private, PADLOCK),
        ];
        for (_, picture) in signs.into_iter().filter(|(on, _)| *on) {
            let wide = (picture[0].len() as i32 + 3) * line;
            if rest.w >= 3 * wide {
                let at = rest.take_left(wide);
                c.stamp(at, picture, ink);
            }
        }
        if let Some(badge) = self.badge {
            let wide = c.text_width(&badge.text, r.h) + 6 * line;
            if rest.w >= 2 * wide {
                let at = rest.take_right(wide);
                let inside = c.outline(px(at.x, r.y + 2 * line, at.w, r.h - 4 * line));
                let paper = if badge.asks { c.t.urgent } else { c.t.paper };
                c.fill(inside, paper);
                let ink = c.t.ink;
                c.text(
                    px(at.x + 3 * line, r.y, wide - 6 * line, r.h),
                    &badge.text,
                    None,
                    ink,
                );
                rest.take_right(2 * line);
            }
        }
        let wide = c.text_width(self.text, r.h).min(rest.w);
        let x = match c.t.title_align {
            Align::Left => rest.x,
            // In the middle of the bar, unless a sign is in the way.
            Align::Centre => (r.x + (r.w - wide) / 2).clamp(rest.x, rest.right() - wide),
            Align::Right => rest.right() - wide,
        };
        c.text(px(x, r.y, wide, r.h), self.text, self.names, ink);
    }
}

/// The titles of a group: buttons, side by side or below each other. The shown one is pressed in.
pub(crate) fn titles(c: &mut Canvas<'_>, g: &Group) {
    let line = c.size.line;
    for (i, slot) in g.slots.iter().enumerate() {
        let r = c.on(slot.rect);
        // Two that touch have one line between them.
        let next = g.slots.get(i + 1).map(|s| c.on(s.rect));
        let beside = next.is_some_and(|n| n.x == r.right());
        let below = next.is_some_and(|n| n.y == r.bottom());
        let sides = [
            line,
            line,
            if below { 0 } else { line },
            if beside { 0 } else { line },
        ];
        for strip in strips(r, sides) {
            c.fill(strip, c.t.line);
        }
        let inside = px(
            r.x + line,
            r.y + line,
            r.w - line - sides[3],
            r.h - line - sides[2],
        );
        let part = Part::Slot(slot.item);
        let item = ItemKey::Group(g.id);
        let tag = if g.frame.parts.contains(PartKind::Slot) {
            Tag::Part(item, part)
        } else {
            Tag::Inert(item)
        };
        // The lines too: no gap between two titles.
        c.zone(r, tag);
        slot_title(slot).draw(c, inside, tag);
    }
}

fn slot_title(slot: &Slot) -> Title<'_> {
    let state = match (slot.urgent, slot.active, slot.focused) {
        (true, ..) => State::Urgent,
        (_, true, true) => State::Focused,
        (_, true, false) => State::Resting,
        _ => State::Plain,
    };
    Title {
        text: &slot.label,
        names: slot.names,
        state,
        sticky: false,
        private: false,
        badge: slot.style.badge.as_ref(),
    }
}

/// A minimised window: a small window, and its title below.
pub(crate) fn icon(c: &mut Canvas<'_>, r: Px, p: &Placement) {
    let line = c.size.line;
    let tag = part_or_inert(p, Part::Icon);
    c.zone(r, tag);
    let row = c.size.row;
    let picture = px(r.x, r.y, r.w, r.h - row).middle(c.size.picture, c.size.picture * 3 / 4);
    let mut inside = c.outline(picture);
    let high = (picture.h / 4).max(line);
    c.fill(px(inside.x, inside.y, inside.w, high), c.t.active);
    inside.y += high;
    inside.h -= high;
    c.fill(px(inside.x, inside.y, inside.w, line), c.t.line);
    c.fill(
        px(inside.x, inside.y + line, inside.w, inside.h - line),
        c.t.paper,
    );
    let text = &p.frame.label;
    let label = px(r.x, r.bottom() - row, r.w, row);
    let wide = c.text_width(text, row).min(label.w - 4 * line);
    let plate = label.middle(wide + 4 * line, row);
    let (fill, ink) = State::of(p).colors(c.t);
    if wide > 0 {
        c.fill(plate, fill);
        c.text(plate.middle(wide, row), text, Some(p.window), ink);
    }
}
