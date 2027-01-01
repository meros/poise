//! From a [`Desktop`] to the nodes the look wants, parents first, bottom to top. A pure function:
//! nothing here knows what was drawn before.

use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, FrameKind, Item, ItemKey, Placement, Preview, PreviewKind, Resize, SeamMark, Seams,
    Selection, Shown, Space, View,
};
use poise_math::{Mat4, Point, Rect};
use poise_scene::SceneNodeKind;
use poise_types::SurfaceId;

use crate::paint::{Canvas, Grid, Px, Tools, px, solid};
use crate::sync::{Key, Owner, Want};
use crate::{Input, OutputInfo, menu, overview, window};

/// Below the surfaces of the `background` layer, such as a wallpaper program.
const BACKGROUND_Z: i32 = -1000;
/// Panels below something fullscreen that moves, that itself, and what the pointer carries: above
/// all other spaces, below the `top` layer.
pub(crate) const PANELS_Z: i32 = 480;
const ABOVE_PANELS_Z: i32 = 490;
const CARRIED_Z: i32 = 496;

pub(crate) fn wants(
    tools: Tools<'_>,
    input: &Input<'_>,
    has_picture: &dyn Fn(SurfaceId) -> bool,
) -> Vec<Want> {
    let desktop = input.desktop;
    let mut out = Vec::new();
    for output in input.outputs {
        background(&mut out, tools, desktop, output);
    }
    // Where each drawn item is, for the menu.
    let mut placed: BTreeMap<ItemKey, (Mat4, OutputInfo)> = BTreeMap::new();
    for space in &desktop.spaces {
        let output = input.outputs.iter().find(|o| Some(o.id) == space.output);
        let Some(output) = output.filter(|_| space.view.is_visible()) else {
            continue;
        };
        let grid = Grid::new(Point::new(output.rect.x, output.rect.y), output.scale);
        let view = space_transform(space, grid);
        let mut node = space_node(space, view);
        let mut items = desktop.placements();
        if items.any(|p| p.space == Some(space.id) && p.carried.is_some()) {
            node.z = Some(CARRIED_Z);
        } else if (input.above)(space.id) {
            node.z = Some(ABOVE_PANELS_Z);
        }
        out.push(node);
        let previews = || {
            let mine = |p: &&Preview| p.space == Some(space.id);
            desktop.previews.iter().filter(mine)
        };
        let is_well = |p: &&Preview| p.kind == PreviewKind::Well;
        let parent = Some(Key::Space(space.id));
        let mut wells = previews().filter(is_well).peekable();
        if wells.peek().is_some() {
            let owner = Owner::Wells(space.id);
            let (mut c, _) = Canvas::new(&mut out, tools, grid, owner, parent, space.clip);
            for well in wells {
                let r = c.outline(c.on(well.rect));
                c.ring(r, c.size.line, [c.t.highlight; 4]);
            }
        }
        for item in &desktop.items {
            if item.space() != Some(space.id) || !drawn(item) {
                continue;
            }
            let at = draw_item(&mut out, tools, grid, space, item, input, has_picture);
            placed.insert(item.key(), (view * at, *output));
        }
        marks(
            &mut out,
            tools,
            grid,
            space,
            previews().filter(|p| !is_well(p)),
            desktop,
        );
    }
    for shown in &desktop.overviews {
        if let Some(output) = input.outputs.iter().find(|o| o.id == shown.output) {
            overview::draw(&mut out, tools, output, shown);
        }
    }
    if let Some(menu) = input.menu {
        menu::draw(&mut out, tools, desktop, menu, &placed);
    }
    out
}

/// The desktop of an output, seen where there is no wallpaper.
fn background(out: &mut Vec<Want>, tools: Tools<'_>, desktop: &Desktop, output: &OutputInfo) {
    let grid = Grid::new(Point::new(output.rect.x, output.rect.y), output.scale);
    let owner = Owner::Background(output.id);
    let node = out.len();
    let (mut c, r) = Canvas::new(out, tools, grid, owner, None, output.rect);
    c.fill(r, c.t.desktop);
    let empty = |space: &Space| {
        let mut items = desktop.items.iter();
        !items.any(|item| item.space() == Some(space.id))
    };
    let mut here = desktop
        .spaces
        .iter()
        .filter(|s| s.output == Some(output.id) && s.view.is_visible());
    if desktop.overviews.is_empty() && here.all(empty) {
        let text = "No windows. Enjoy the fresh air.";
        let row = c.size.row;
        let width = c.text_width(text, row);
        c.text(r.middle(width, row), text, None, c.t.face);
    }
    out[node].z = Some(BACKGROUND_Z);
}

fn space_node(space: &Space, view: Mat4) -> Want {
    let kind = SceneNodeKind::Group {
        offscreen_required: false,
    };
    let mut node = Want::new(Key::Space(space.id), None, kind, space.clip);
    node.transform = view;
    node.opacity = space.view.opacity.clamp(0.0, 1.0);
    // The scene cuts everything under the space to its clip, text and clients too. A picture is
    // cut to its own part, which moves with it. A view that cannot be undone shows nothing.
    let clip = space.picture.or_else(|| inverse_rect(view, space.clip));
    node.clip_rect = Some(clip.unwrap_or_default());
    node
}

/// Draws an item, and says where its own view puts it in its space.
fn draw_item(
    out: &mut Vec<Want>,
    tools: Tools<'_>,
    grid: Grid,
    space: &Space,
    item: &Item,
    input: &Input<'_>,
    has_picture: &dyn Fn(SurfaceId) -> bool,
) -> Mat4 {
    let key = item.key();
    let (view, zoom, pivot, outer) = match item {
        Item::Window(p) => (
            p.view.unwrap_or(View::REST),
            p.zoom,
            p.carried.unwrap_or(p.outer.center()),
            p.outer,
        ),
        Item::Group(g) => (View::REST, 1.0, Point::ZERO, g.outer),
    };
    let scale = view.scale;
    let by = Point::new(
        view.offset.x + pivot.x * (1.0 - scale),
        view.offset.y + pivot.y * (1.0 - scale),
    );
    let grid = grid.under(scale, zoom, by);
    let kind = SceneNodeKind::Group {
        offscreen_required: false,
    };
    let mut node = Want::new(Key::Item(key), Some(Key::Space(space.id)), kind, outer);
    node.transform = place(scale, by);
    node.opacity = view.opacity.clamp(0.0, 1.0);
    let at = node.transform;
    out.push(node);
    let owner = Owner::Frame(key);
    let parent = Some(Key::Item(key));
    match item {
        Item::Group(g) => {
            let (mut c, _) = Canvas::new(out, tools, grid, owner, parent, outer);
            window::titles(&mut c, g);
        }
        Item::Window(p) => {
            let surface = (input.surface)(p.window);
            let blank = !surface.is_some_and(has_picture);
            if p.shown == Shown::Minimised {
                let (mut c, r) = Canvas::new(out, tools, grid, owner, parent, outer);
                window::icon(&mut c, r, p);
                return at;
            }
            if p.frame.kind != FrameKind::Fullscreen {
                let (mut c, r) = Canvas::new(out, tools, grid, owner, parent, outer);
                window::frame(&mut c, r, p, input.shell_menu, blank);
            }
            client(out, tools, grid, p, surface);
        }
    }
    at
}

/// What the client draws, and the shade over it. Its node stays in the coordinates of the space:
/// the shell and the engine read them.
fn client(
    out: &mut Vec<Want>,
    tools: Tools<'_>,
    grid: Grid,
    p: &Placement,
    surface: Option<SurfaceId>,
) {
    let parent = Some(Key::Item(ItemKey::Window(p.window)));
    let content = grid.snap(p.content);
    if content.is_empty() {
        return;
    }
    let style = &p.frame.style;
    if let Some(surface) = surface {
        let kind = SceneNodeKind::SurfaceInstance {
            surface,
            window: Some(p.window),
            use_frozen_snapshot: false,
        };
        let mut node = Want::new(Key::Client(p.window), parent, kind, content);
        node.opacity = style.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
        out.push(node);
    }
    let dim = style.dim_inactive.unwrap_or(tools.theme.dim_inactive);
    if dim > 0.0 && !p.in_focus && p.frame.kind != FrameKind::Fullscreen {
        let kind = solid(tools.theme.line);
        let mut node = Want::new(Key::Dim(p.window), parent, kind, content);
        node.opacity = dim.clamp(0.0, 1.0);
        out.push(node);
    }
}

/// What stands above the windows of a space for a while.
fn marks<'a>(
    out: &mut Vec<Want>,
    tools: Tools<'_>,
    grid: Grid,
    space: &Space,
    previews: impl Iterator<Item = &'a Preview>,
    desktop: &Desktop,
) {
    let here = |of: Option<_>| of == Some(space.id);
    let selection = desktop.selection.filter(|s| here(s.space));
    let resize = desktop.resize.filter(|r| r.held && here(r.space));
    let seams = desktop.seams.filter(|s| here(Some(s.space)));
    let mut previews = previews.peekable();
    if selection.is_none() && resize.is_none() && seams.is_none() && previews.peek().is_none() {
        return;
    }
    let owner = Owner::Marks(space.id);
    let parent = Some(Key::Space(space.id));
    let (mut c, all) = Canvas::new(out, tools, grid, owner, parent, space.clip);
    let line = c.size.line;
    for preview in previews {
        let r = c.on(preview.rect);
        let inside = c.outline(r);
        match preview.kind {
            PreviewKind::DropTitle => c.fill(inside, c.t.active),
            // White between two black lines: it shows on everything.
            PreviewKind::Drop | PreviewKind::Snap | PreviewKind::Well => {
                c.ring(inside, 2 * line, [c.t.highlight; 4]);
                c.outline(inside.inset(2 * line));
            }
        }
    }
    if let Some(Selection { rect, .. }) = selection {
        let r = c.on(rect);
        c.ring(r, 2 * line, [c.t.active; 4]);
        c.ring(r.inset(2 * line), line, [c.t.highlight; 4]);
        c.ring(r.inset(3 * line), 2 * line, [c.t.active; 4]);
    }
    if let Some(Resize { rect, share, .. }) = resize {
        let mut text = format!("{:.0} × {:.0}", rect.w, rect.h);
        if let Some(share) = share {
            text += &format!("  {:.0} %", share * 100.0);
        }
        let r = c.on(rect);
        tag(&mut c, all, r, &text);
    }
    if let Some(seams) = seams {
        draw_seams(&mut c, all, &seams);
    }
}

/// The edges between tiles that the pointer is on, and what each side gets while they are held.
fn draw_seams(c: &mut Canvas<'_>, all: Px, seams: &Seams) {
    let line = c.size.line;
    let share = |m: SeamMark| {
        let [a, b] = m.shares.map(|s| s * 100.0);
        format!("{a:.0} % | {b:.0} %")
    };
    let mut texts = Vec::new();
    for (mark, upright) in [(seams.upright, true), (seams.level, false)] {
        let Some(mark) = mark else { continue };
        let r = c.on(mark.rect);
        let r = if upright {
            r.middle(r.w.max(5 * line), r.h)
        } else {
            r.middle(r.w, r.h.max(5 * line))
        };
        let inside = c.outline(r);
        let color = if seams.held { c.t.active } else { c.t.face };
        c.fill(inside, color);
        texts.push(share(mark));
    }
    if seams.held {
        let at = c.on(Rect::new(seams.at.x, seams.at.y, 0.0, 0.0));
        tag(c, all, at, &texts.join("  "));
    }
}

/// A small box with a line of text in the middle of `r`, inside `all`.
fn tag(c: &mut Canvas<'_>, all: Px, r: Px, text: &str) {
    let high = c.size.row;
    let width = c.text_width(text, high);
    let wide = width + high;
    let mut at = r.middle(wide, high);
    at.x = at.x.min(all.right() - wide).max(all.x);
    at.y = at.y.min(all.bottom() - high).max(all.y);
    let inside = c.outline(at);
    c.fill(inside, c.t.paper);
    let ink = c.t.ink;
    c.text(px(at.x + high / 2, at.y, width, high), text, None, ink);
}

/// Whether an item gets any node: hidden ones and those of a view that is not on screen do not.
fn drawn(item: &Item) -> bool {
    let own_view_visible = match item {
        Item::Window(p) => p.view.is_none_or(|v| v.is_visible()),
        Item::Group(g) => g.shown == Shown::Normal,
    };
    !matches!(item.shown(), Shown::Hidden | Shown::Covered) && own_view_visible
}

/// Scale by `zoom`, then move by `by`.
fn place(zoom: f32, by: Point) -> Mat4 {
    if zoom == 1.0 && by == Point::ZERO {
        return Mat4::IDENTITY;
    }
    Mat4::translation(by.x, by.y, 0.0) * Mat4::scale(zoom, zoom, 1.0)
}

/// The view of a space. One that is only moved, such as a strip, moves by whole pixels: every
/// line in it stays on them. The motion is ignored: everything jumps.
fn space_transform(space: &Space, grid: Grid) -> Mat4 {
    let View { offset, scale, .. } = space.view;
    if scale == 1.0 {
        return place(1.0, grid.snap_offset(offset));
    }
    let pivot = space.pivot;
    let by = Point::new(
        offset.x + pivot.x * (1.0 - scale),
        offset.y + pivot.y * (1.0 - scale),
    );
    place(scale, by)
}

/// `rect` brought back through `tx`, which only scales and moves.
fn inverse_rect(tx: Mat4, rect: Rect) -> Option<Rect> {
    if tx == Mat4::IDENTITY {
        return Some(rect);
    }
    let a = tx.inverse_transform_point_2d(Point::new(rect.x, rect.y))?;
    let b = tx.inverse_transform_point_2d(Point::new(rect.right(), rect.bottom()))?;
    Some(Rect::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (b.x - a.x).abs(),
        (b.y - a.y).abs(),
    ))
}
