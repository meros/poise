//! From a [`Desktop`] to the nodes the look wants, parents first, bottom to top.

use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, FrameKind, Group, Insets, Item, ItemKey, LookMetrics, Overview, Part, PartKind,
    Placement, ResizeEdge, Shown, Slot, View,
};
use poise_math::{Mat4, Point, Rect};
use poise_scene::SceneNodeKind;
use poise_types::{OutputId, WindowId};

use crate::sync::{Key, Tag, Want};
use crate::theme::{Rgb, Theme, size};
use crate::{Input, MenuEntry, OutputInfo, SystemMenu, snap_len, unit};

pub(crate) fn wants(
    theme: &Theme,
    measure: &dyn Fn(&str, f32) -> f32,
    input: &Input<'_>,
    metrics_for: impl Fn(f32) -> LookMetrics,
) -> Vec<Want> {
    let desktop = input.desktop;
    let mut out = Vec::new();
    for output in input.outputs {
        let stepped_back = desktop.overviews.iter().any(|o| o.output == output.id);
        // The overview's surface goes a little past the output: a renderer takes an opaque
        // rectangle of just its size for the desktop, and shows the wallpaper instead.
        let (color, rect) = if stepped_back {
            (theme.shadow, output.rect.expand(4.0))
        } else {
            (theme.desktop, output.rect)
        };
        let mut bg = Want::new(Key::Background(output.id), None, solid(color), rect);
        bg.tag = Some(Tag::Desktop(output.id));
        out.push(bg);
    }

    let scales: BTreeMap<OutputId, f32> = input.outputs.iter().map(|o| (o.id, o.scale)).collect();
    let fallback_scale = input.outputs.first().map_or(1.0, |o| o.scale);
    let mut metrics: BTreeMap<u32, LookMetrics> = BTreeMap::new();
    // Where each drawn space is, for the menu.
    let mut placed: BTreeMap<ItemKey, (Mat4, f32)> = BTreeMap::new();

    // What a picture has behind its windows is below its other spaces, as the still one of a strip.
    let (backed, others): (Vec<_>, Vec<_>) =
        (desktop.spaces.iter()).partition(|s| s.picture.is_some_and(|p| p.background));
    for space in backed.into_iter().chain(others) {
        if space.output.is_none() || !space.view.is_visible() {
            continue;
        }
        let scale = space
            .output
            .and_then(|o| scales.get(&o).copied())
            .unwrap_or(fallback_scale);
        let m = metrics
            .entry(scale.to_bits())
            .or_insert_with(|| metrics_for(scale))
            .clone();
        let space_tx = view_transform(&space.view, space.pivot);
        let mut node = Want::new(
            Key::Space(space.id),
            None,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            space.clip,
        );
        node.transform = space_tx;
        node.opacity = space.view.opacity.clamp(0.0, 1.0);
        // The scene cuts everything under the space to its clip, text and clients too. A view
        // that cannot be undone (scale 0) shows nothing.
        // A picture is cut to its own part, which moves with it.
        let clip = match space.picture {
            Some(picture) => Some(picture.part),
            None => inverse_rect(space_tx, space.clip),
        };
        node.clip_rect = Some(clip.unwrap_or_default());
        out.push(node);
        if let Some(picture) = space.picture.filter(|p| p.background) {
            out.push(Want::new(
                Key::Picture(space.id),
                Some(Key::Space(space.id)),
                SceneNodeKind::Wallpaper {
                    plain: theme.desktop.linear(),
                },
                picture.part,
            ));
        }

        for item in desktop.items.iter().filter(|i| i.space() == Some(space.id)) {
            if !drawn(item) {
                continue;
            }
            let key = item.key();
            let (item_tx, opacity) = match item {
                Item::Window(p) => p.view.map_or((Mat4::IDENTITY, 1.0), |v| {
                    (
                        view_transform(&v, p.carried.unwrap_or(p.outer.center())),
                        v.opacity,
                    )
                }),
                Item::Group(_) => (Mat4::IDENTITY, 1.0),
            };
            let bounds = match item {
                Item::Window(p) => p.outer,
                Item::Group(g) => g.outer,
            };
            let mut node = Want::new(
                Key::Item(key),
                Some(Key::Space(space.id)),
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                bounds,
            );
            node.transform = item_tx;
            node.opacity = opacity.clamp(0.0, 1.0);
            out.push(node);
            placed.insert(key, (space_tx * item_tx, scale));

            let mut p = Painter {
                out: &mut out,
                theme,
                measure,
                scale,
                u: unit(scale),
                item: key,
                n: 0,
                shell_menu: input.shell_menu,
            };
            match item {
                Item::Window(pl) => {
                    let surface = (input.surface)(pl.window);
                    p.placement(pl, &m, surface);
                }
                Item::Group(g) => p.group(g),
            }
        }

        // Previews, above the items of their space: this look shows where a window goes as an outline
        // with no fill. With no XOR in the scene it is two lines, black outside and white inside,
        // which shows on any background. Nothing animates.
        let u = unit(scale);
        let line = |v: f32| (v * scale).round() / scale;
        for (i, preview) in desktop
            .previews
            .iter()
            .enumerate()
            .filter(|(_, p)| p.space == Some(space.id))
        {
            let r = preview.rect;
            let (x0, y0, x1, y1) = (line(r.x), line(r.y), line(r.right()), line(r.bottom()));
            let (w, h) = (x1 - x0, y1 - y0);
            if w < 4.0 * u || h < 4.0 * u {
                continue;
            }
            let mut n = 0u16;
            let mut edge = |rect: Rect, color: Rgb| {
                out.push(Want::new(
                    Key::Preview(i as u16, n),
                    Some(Key::Space(space.id)),
                    solid(color),
                    rect,
                ));
                n += 1;
            };
            for (inset, color) in [(0.0, theme.line), (u, theme.highlight)] {
                let (x, y, w, h) = (x0 + inset, y0 + inset, w - 2.0 * inset, h - 2.0 * inset);
                edge(Rect::new(x, y, w, u), color);
                edge(Rect::new(x, y + h - u, w, u), color);
                edge(Rect::new(x, y + u, u, h - 2.0 * u), color);
                edge(Rect::new(x + w - u, y + u, u, h - 2.0 * u), color);
            }
        }
    }

    for overview in &desktop.overviews {
        let scale = scales
            .get(&overview.output)
            .copied()
            .unwrap_or(fallback_scale);
        overview_wants(&mut out, theme, measure, overview, scale);
    }

    if let Some(menu) = input.menu {
        menu_wants(
            &mut out,
            theme,
            measure,
            desktop,
            menu,
            &placed,
            input.outputs,
        );
    }
    out
}

/// The labels below the pictures, and the line around the picked one. This look does not move them
/// along with the pictures: they stand where they belong once the overview is open.
fn overview_wants(
    out: &mut Vec<Want>,
    theme: &Theme,
    measure: &dyn Fn(&str, f32) -> f32,
    overview: &Overview,
    scale: f32,
) {
    if overview.view.opacity < 1.0 {
        return;
    }
    let u = unit(scale);
    let snap = |v: f32| (v * scale).round() / scale;
    let whole = |r: Rect| {
        let (x, y) = (snap(r.x), snap(r.y));
        Rect::new(x, y, snap(r.right()) - x, snap(r.bottom()) - y)
    };
    for label in &overview.labels {
        let mut n = 0u16;
        let mut push = |kind: SceneNodeKind, rect: Rect| {
            out.push(Want::new(
                Key::Label(overview.output, label.space, n),
                None,
                kind,
                whole(rect),
            ));
            n += 1;
        };
        let words = |text: &str, color: Rgb| SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: color.linear(),
            font_size: theme.font_size,
            font: theme.font.clone(),
            names: None,
        };
        let width = |text: &str| measure(text, theme.font_size).ceil() + u;
        let row = label.rect;
        let h = size::CAPTION;
        let y = row.y + (row.h - h) * 0.5;
        let mut x = row.x;
        if let Some(key) = &label.key {
            // A small caption: the active colour is the workspace the user is on.
            let (fill, ink) = if label.current {
                (theme.active_caption, theme.active_caption_text)
            } else {
                (theme.inactive_caption, theme.inactive_caption_text)
            };
            let text = width(key);
            let cap = Rect::new(x, y, (text + 8.0).max(h), h);
            push(solid(theme.line), cap);
            push(
                solid(fill),
                Rect::new(cap.x + u, cap.y + u, cap.w - 2.0 * u, cap.h - 2.0 * u),
            );
            let at = Rect::new(cap.x + (cap.w - text) * 0.5, y, text, h);
            push(words(key, ink), at);
            x = cap.right() + 8.0;
        }
        for ((text, color), names) in [
            (&label.name, theme.highlight),
            (&label.note, theme.icon_text),
        ]
        .into_iter()
        .zip([None, label.note_names])
        {
            let whole = width(text);
            let w = whole.min(row.right() - x);
            // Cut to less than this it says nothing. A short one, such as `1`, is whole.
            if !text.is_empty() && w >= whole.min(h * 0.5) {
                push(words(text, color).naming(names), Rect::new(x, y, w, h));
                x += w + 8.0;
            }
        }
    }
    if let Some(place) = overview.new_place {
        let r = whole(place);
        let middle = whole(Rect::new(r.center().x, r.center().y, 0.0, 0.0));
        let arm = (8.0 * u).min(r.h * 0.25);
        let lines = [
            Rect::new(r.x, r.y, r.w, u),
            Rect::new(r.x, r.bottom() - u, r.w, u),
            Rect::new(r.x, r.y + u, u, r.h - 2.0 * u),
            Rect::new(r.right() - u, r.y + u, u, r.h - 2.0 * u),
            Rect::new(middle.x - arm, middle.y, 2.0 * arm + u, u),
            Rect::new(middle.x, middle.y - arm, u, 2.0 * arm + u),
        ];
        for (n, line) in lines.into_iter().enumerate() {
            let key = Key::NewPlace(overview.output, n as u16);
            out.push(Want::new(key, None, solid(theme.icon_text), line));
        }
    }
    if let Some(search) = &overview.search {
        // An edit field: white in a line, and a bar after the text.
        let r = whole(search.rect);
        let inside = Rect::new(r.x + u, r.y + u, r.w - 2.0 * u, r.h - 2.0 * u);
        let words = |text: &str, color: Rgb| SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: color.linear(),
            font_size: theme.font_size,
            font: theme.font.clone(),
            names: None,
        };
        let width = |text: &str| measure(text, theme.font_size).ceil() + u;
        let h = size::CAPTION;
        let y = snap(r.y + (r.h - h) * 0.5);
        let note = width(&search.note);
        let text = width(&search.text).min((r.w - note - 24.0).max(1.0));
        let x = inside.x + 8.0;
        let pieces = [
            (solid(theme.line), r),
            (solid(theme.window), inside),
            (
                words(&search.text, theme.menu_text),
                Rect::new(x, y, text, h),
            ),
            (solid(theme.menu_text), Rect::new(x + text + u, y, u, h)),
            (
                words(&search.note, theme.menu_disabled_text),
                Rect::new(inside.right() - 8.0 - note, y, note, h),
            ),
        ];
        for (n, (kind, rect)) in pieces.into_iter().enumerate() {
            let key = Key::Search(overview.output, n as u16);
            out.push(Want::new(key, None, kind, whole(rect)));
        }
    }
    if let Some(mark) = overview.mark {
        let thick = 3.0 * u;
        let r = whole(mark.expand(thick));
        let sides = [
            Rect::new(r.x, r.y, r.w, thick),
            Rect::new(r.x, r.bottom() - thick, r.w, thick),
            Rect::new(r.x, r.y + thick, thick, r.h - 2.0 * thick),
            Rect::new(r.right() - thick, r.y + thick, thick, r.h - 2.0 * thick),
        ];
        for (n, side) in sides.into_iter().enumerate() {
            let key = Key::Mark(overview.output, n as u16);
            out.push(Want::new(key, None, solid(theme.active_caption), side));
        }
    }
}

/// Whether an item gets any node: hidden ones and those of a view that is not on screen do not.
fn drawn(item: &Item) -> bool {
    let own_view_visible = match item {
        Item::Window(p) => p.view.is_none_or(|v| v.is_visible()),
        Item::Group(_) => true,
    };
    !matches!(item.shown(), Shown::Hidden | Shown::Covered) && own_view_visible
}

/// Scale around `pivot`, then move by the offset. The motion is ignored: everything jumps.
fn view_transform(view: &View, pivot: Point) -> Mat4 {
    if view.scale == 1.0 && view.offset == Point::ZERO {
        return Mat4::IDENTITY;
    }
    Mat4::translation(view.offset.x, view.offset.y, 0.0)
        * Mat4::scale_around(view.scale, view.scale, pivot)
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

fn solid(color: Rgb) -> SceneNodeKind {
    SceneNodeKind::SolidRect {
        color: color.linear(),
    }
}

/// Draws the pieces of one item.
struct Painter<'a> {
    out: &'a mut Vec<Want>,
    theme: &'a Theme,
    measure: &'a dyn Fn(&str, f32) -> f32,
    scale: f32,
    /// One line, in logical pixels.
    u: f32,
    item: ItemKey,
    n: u16,
    /// The caller shows a system menu for every window that can close.
    shell_menu: bool,
}

impl Painter<'_> {
    fn snap(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    fn snap_rect(&self, r: Rect) -> Rect {
        let x0 = self.snap(r.x);
        let y0 = self.snap(r.y);
        let x1 = self.snap(r.right());
        let y1 = self.snap(r.bottom());
        Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    fn push(&mut self, kind: SceneNodeKind, rect: Rect, tag: Tag) {
        self.out.push(Want {
            key: Key::Piece(self.item, self.n),
            parent: Some(Key::Item(self.item)),
            kind,
            rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip_rect: None,
            tag: Some(tag),
        });
        self.n = self.n.wrapping_add(1);
    }

    /// A filled rectangle on whole pixels. The space's clip cuts it in the scene.
    fn rect(&mut self, r: Rect, color: Rgb, tag: Tag) {
        self.whole(solid(color), r, tag);
    }

    /// Any node on whole pixels: a rectangle, text or a client.
    fn whole(&mut self, kind: SceneNodeKind, r: Rect, tag: Tag) {
        let r = self.snap_rect(r);
        if r.is_empty() {
            return;
        }
        self.push(kind, r, tag);
    }

    /// One line of text, centred in `r` when it fits and cut with an ellipsis when it does not.
    fn label(&mut self, r: Rect, text: &str, names: Option<WindowId>, color: Rgb, tag: Tag) {
        if text.is_empty() {
            return;
        }
        let size = self.theme.font_size;
        let pad = 2.0 * self.u;
        let room = r.w - 2.0 * pad;
        if room <= 0.0 {
            return;
        }
        let width = (self.measure)(text, size).ceil() + self.u;
        let w = width.min(room);
        let x = r.x + pad + ((room - w) * 0.5).max(0.0);
        let kind = SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: color.linear(),
            font_size: size,
            font: self.theme.font.clone(),
            names: None,
        };
        self.whole(kind.naming(names), Rect::new(x, r.y, w, r.h), tag);
    }

    fn part_or_inert(&self, parts: poise_desktop::PartSet, part: Part) -> Tag {
        if parts.contains(part.kind()) {
            Tag::Part(self.item, part)
        } else {
            Tag::Inert(self.item)
        }
    }

    fn placement(
        &mut self,
        pl: &Placement,
        m: &LookMetrics,
        surface: Option<poise_scene::SurfaceId>,
    ) {
        let client = Tag::Client(pl.window);
        match pl.shown {
            Shown::Hidden | Shown::Covered => return,
            Shown::Minimised => {
                self.icon(pl);
                return;
            }
            Shown::Normal => {}
        }
        let content = pl.content;
        if pl.frame.kind != FrameKind::Fullscreen {
            let inner = m.frame(pl.frame.kind).inner;
            let framed = Rect::new(
                content.x - inner.left,
                content.y - inner.top,
                content.w + inner.left + inner.right,
                content.h + inner.top + inner.bottom,
            );
            let o = pl.outer;
            let band = Insets {
                left: (framed.x - o.x).max(0.0),
                top: (framed.y - o.y).max(0.0),
                right: (o.right() - framed.right()).max(0.0),
                bottom: (o.bottom() - framed.bottom()).max(0.0),
            };
            let resizable =
                pl.frame.parts.contains(PartKind::Edge) && pl.frame.kind != FrameKind::Maximised;
            if resizable {
                self.resize_border(o, band);
            } else {
                self.plain_border(o, band);
            }
            if inner.top >= 2.0 * self.u {
                let caption = Rect::new(framed.x, framed.y, framed.w, inner.top - self.u);
                self.caption(pl, caption);
            }
            self.rect(content, self.theme.window, client);
        }
        if let Some(surface) = surface {
            let kind = SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(pl.window),
                use_frozen_snapshot: false,
            };
            self.whole(kind, content, client);
        }
    }

    /// A border without resize parts: a line, the face, a line.
    fn plain_border(&mut self, o: Rect, b: Insets) {
        let tag = Tag::Inert(self.item);
        let pieces = [
            Rect::new(o.x, o.y, o.w, b.top),
            Rect::new(o.x, o.bottom() - b.bottom, o.w, b.bottom),
            Rect::new(o.x, o.y, b.left, o.h),
            Rect::new(o.right() - b.right, o.y, b.right, o.h),
        ];
        for r in pieces {
            self.rect(r, self.theme.line, tag);
        }
        let u = self.u;
        let faces = [
            (
                b.top,
                Rect::new(o.x + u, o.y + u, o.w - 2.0 * u, b.top - 2.0 * u),
            ),
            (
                b.bottom,
                Rect::new(
                    o.x + u,
                    o.bottom() - b.bottom + u,
                    o.w - 2.0 * u,
                    b.bottom - 2.0 * u,
                ),
            ),
            (
                b.left,
                Rect::new(o.x + u, o.y + u, b.left - 2.0 * u, o.h - 2.0 * u),
            ),
            (
                b.right,
                Rect::new(
                    o.right() - b.right + u,
                    o.y + u,
                    b.right - 2.0 * u,
                    o.h - 2.0 * u,
                ),
            ),
        ];
        for (width, r) in faces {
            if width >= 3.0 * u {
                self.rect(r, self.theme.face, tag);
            }
        }
    }

    /// Eight resize zones. A corner reaches as far as the title bar is high; the line where it
    /// meets an edge is the notch.
    fn resize_border(&mut self, o: Rect, b: Insets) {
        let u = self.u;
        let k = snap_len(size::CAPTION + size::BORDER, self.scale)
            .min((o.w * 0.5).floor())
            .min((o.h * 0.5).floor())
            .max(0.0);
        let (x, y, w, h) = (o.x, o.y, o.w, o.h);
        let (l, t, r, bo) = (b.left, b.top, b.right, b.bottom);
        // Each zone: (edge, line rects, face rects).
        let zones: [(ResizeEdge, Vec<Rect>, Vec<Rect>); 8] = [
            (
                ResizeEdge::TopLeft,
                vec![Rect::new(x, y, k, t), Rect::new(x, y, l, k)],
                vec![
                    Rect::new(x + u, y + u, k - 2.0 * u, t - 2.0 * u),
                    Rect::new(x + u, y + u, l - 2.0 * u, k - 2.0 * u),
                ],
            ),
            (
                ResizeEdge::Top,
                vec![Rect::new(x + k, y, w - 2.0 * k, t)],
                vec![Rect::new(x + k, y + u, w - 2.0 * k, t - 2.0 * u)],
            ),
            (
                ResizeEdge::TopRight,
                vec![Rect::new(x + w - k, y, k, t), Rect::new(x + w - r, y, r, k)],
                vec![
                    Rect::new(x + w - k + u, y + u, k - 2.0 * u, t - 2.0 * u),
                    Rect::new(x + w - r + u, y + u, r - 2.0 * u, k - 2.0 * u),
                ],
            ),
            (
                ResizeEdge::Left,
                vec![Rect::new(x, y + k, l, h - 2.0 * k)],
                vec![Rect::new(x + u, y + k, l - 2.0 * u, h - 2.0 * k)],
            ),
            (
                ResizeEdge::Right,
                vec![Rect::new(x + w - r, y + k, r, h - 2.0 * k)],
                vec![Rect::new(x + w - r + u, y + k, r - 2.0 * u, h - 2.0 * k)],
            ),
            (
                ResizeEdge::BottomLeft,
                vec![
                    Rect::new(x, y + h - bo, k, bo),
                    Rect::new(x, y + h - k, l, k),
                ],
                vec![
                    Rect::new(x + u, y + h - bo + u, k - 2.0 * u, bo - 2.0 * u),
                    Rect::new(x + u, y + h - k + u, l - 2.0 * u, k - 2.0 * u),
                ],
            ),
            (
                ResizeEdge::Bottom,
                vec![Rect::new(x + k, y + h - bo, w - 2.0 * k, bo)],
                vec![Rect::new(x + k, y + h - bo + u, w - 2.0 * k, bo - 2.0 * u)],
            ),
            (
                ResizeEdge::BottomRight,
                vec![
                    Rect::new(x + w - k, y + h - bo, k, bo),
                    Rect::new(x + w - r, y + h - k, r, k),
                ],
                vec![
                    Rect::new(x + w - k + u, y + h - bo + u, k - 2.0 * u, bo - 2.0 * u),
                    Rect::new(x + w - r + u, y + h - k + u, r - 2.0 * u, k - 2.0 * u),
                ],
            ),
        ];
        // Lines first, so that faces of a corner cover the line between its two arms.
        for (edge, lines, _) in &zones {
            for &line in lines {
                self.rect(
                    line,
                    self.theme.line,
                    Tag::Part(self.item, Part::Edge(*edge)),
                );
            }
        }
        for (edge, _, faces) in &zones {
            for &face in faces {
                // A band too thin for a face is a line only.
                if face.w >= u && face.h >= u {
                    self.rect(
                        face,
                        self.theme.face,
                        Tag::Part(self.item, Part::Edge(*edge)),
                    );
                }
            }
        }
    }

    /// System-menu box, title, minimise and maximise.
    fn caption(&mut self, pl: &Placement, c: Rect) {
        let theme = self.theme;
        let u = self.u;
        let parts = pl.frame.parts;
        let title = self.part_or_inert(parts, Part::Title);
        let active = pl.plan.states.activated;
        // The line below the title bar.
        self.rect(Rect::new(c.x, c.bottom(), c.w, u), theme.line, title);

        let side = c.h;
        let mut x0 = c.x;
        let mut x1 = c.right();
        // Double click closes. A WM with a menu gets `Menu`, and so does a window that
        // closes when the caller (the shell) has the menu; one without, but that closes, gets
        // `Close` for the same box.
        let menu_part = if parts.contains(PartKind::Menu)
            || (self.shell_menu && parts.contains(PartKind::Close))
        {
            Some(Part::Menu)
        } else if parts.contains(PartKind::Close) {
            Some(Part::Close)
        } else {
            None
        };
        if let Some(part) = menu_part
            && c.w >= side + u
        {
            let tag = Tag::Part(self.item, part);
            let b = Rect::new(x0, c.y, side, side);
            self.rect(b, theme.face, tag);
            let left = b.x + ((b.w / u - 12.0) * 0.5).floor() * u;
            let top = b.y + ((b.h / u - 4.0) * 0.5).floor() * u;
            self.rect(
                Rect::new(left + u, top + u, 12.0 * u, 3.0 * u),
                theme.shadow,
                tag,
            );
            self.rect(Rect::new(left, top, 12.0 * u, 3.0 * u), theme.line, tag);
            self.rect(
                Rect::new(left + u, top + u, 10.0 * u, u),
                theme.highlight,
                tag,
            );
            self.rect(Rect::new(b.right(), c.y, u, side), theme.line, title);
            x0 = b.right() + u;
        }
        let maximised = pl.frame.kind == FrameKind::Maximised || pl.plan.states.maximised;
        for (kind, glyph) in [
            (
                PartKind::Maximise,
                if maximised { Glyph::Restore } else { Glyph::Up },
            ),
            (PartKind::Minimise, Glyph::Down),
        ] {
            if !parts.contains(kind) || x1 - x0 < side + u {
                continue;
            }
            let part = match kind {
                PartKind::Maximise => Part::Maximise,
                _ => Part::Minimise,
            };
            let b = Rect::new(x1 - side, c.y, side, side);
            self.button(b, glyph, Tag::Part(self.item, part));
            self.rect(Rect::new(b.x - u, c.y, u, side), theme.line, title);
            x1 = b.x - u;
        }
        let bar = Rect::new(x0, c.y, (x1 - x0).max(0.0), side);
        let (fill, text) = if active {
            (theme.active_caption, theme.active_caption_text)
        } else {
            (theme.inactive_caption, theme.inactive_caption_text)
        };
        self.rect(bar, fill, title);
        self.label(bar, &pl.frame.label, Some(pl.window), text, title);
    }

    /// A raised button with a glyph.
    fn button(&mut self, b: Rect, glyph: Glyph, tag: Tag) {
        let t = self.theme;
        let u = self.u;
        self.rect(b, t.face, tag);
        self.rect(Rect::new(b.x, b.y, b.w - u, u), t.highlight, tag);
        self.rect(Rect::new(b.x, b.y, u, b.h - u), t.highlight, tag);
        self.rect(Rect::new(b.x, b.bottom() - u, b.w, u), t.shadow, tag);
        self.rect(Rect::new(b.right() - u, b.y, u, b.h), t.shadow, tag);
        self.rect(
            Rect::new(b.x + u, b.bottom() - 2.0 * u, b.w - 2.0 * u, u),
            t.shadow,
            tag,
        );
        self.rect(
            Rect::new(b.right() - 2.0 * u, b.y + u, u, b.h - 2.0 * u),
            t.shadow,
            tag,
        );
        let left = b.x + ((b.w / u - 7.0) * 0.5).floor() * u;
        let rows = |top: f32, up: bool, painter: &mut Self| {
            for i in 0..4 {
                let i_f = i as f32;
                let (dx, w) = if up {
                    ((3.0 - i_f) * u, (1.0 + 2.0 * i_f) * u)
                } else {
                    (i_f * u, (7.0 - 2.0 * i_f) * u)
                };
                painter.rect(Rect::new(left + dx, top + i_f * u, w, u), t.line, tag);
            }
        };
        match glyph {
            Glyph::Up | Glyph::Down => {
                let top = b.y + ((b.h / u - 4.0) * 0.5).floor() * u;
                rows(top, glyph == Glyph::Up, self);
            }
            Glyph::Restore => {
                let top = b.y + ((b.h / u - 9.0) * 0.5).floor() * u;
                rows(top, true, self);
                rows(top + 5.0 * u, false, self);
            }
        }
    }

    /// A minimised window: a small window as its icon, its title below.
    fn icon(&mut self, pl: &Placement) {
        let t = self.theme;
        let u = self.u;
        let tag = self.part_or_inert(pl.frame.parts, Part::Icon);
        let o = pl.outer;
        let i = Rect::new(
            o.x + ((o.w - size::ICON) * 0.5).floor(),
            o.y + 2.0 * u,
            size::ICON,
            size::ICON,
        );
        let win = Rect::new(i.x + 2.0, i.y + 4.0, 28.0, 24.0);
        self.rect(win, t.line, tag);
        let inside = Rect::new(win.x + u, win.y + u, win.w - 2.0 * u, win.h - 2.0 * u);
        self.rect(inside, t.window, tag);
        let bar = Rect::new(inside.x, inside.y, inside.w, 6.0);
        self.rect(bar, t.active_caption, tag);
        self.rect(Rect::new(inside.x, bar.bottom(), inside.w, u), t.line, tag);
        self.rect(Rect::new(inside.x, inside.y, 6.0, 6.0), t.face, tag);

        let text = &pl.frame.label;
        if text.is_empty() {
            return;
        }
        let measured = (self.measure)(text, t.font_size).ceil() + 5.0 * u;
        let w = measured.min(o.w);
        let label = Rect::new(
            o.x + ((o.w - w) * 0.5).floor(),
            i.bottom() + 2.0 * u,
            w,
            (o.bottom() - i.bottom() - 2.0 * u).max(0.0),
        );
        let color = if pl.plan.states.activated {
            self.rect(label, t.active_caption, tag);
            t.active_caption_text
        } else {
            t.icon_text
        };
        self.label(label, text, Some(pl.window), color, tag);
    }

    /// Tabs side by side and stacks below each other, as rows of buttons.
    fn group(&mut self, g: &Group) {
        if g.shown != Shown::Normal {
            return;
        }
        let t = self.theme;
        let u = self.u;
        for slot in &g.slots {
            let tag = self.part_or_inert(g.frame.parts, Part::Slot(slot.item));
            let s = slot.rect;
            self.rect(s, t.line, tag);
            let inner = Rect::new(s.x + u, s.y + u, s.w - 2.0 * u, s.h - 2.0 * u);
            let text = self.slot_face(slot, inner, tag);
            self.label(inner, &slot.label, slot.names, text, tag);
        }
    }

    fn slot_face(&mut self, slot: &Slot, r: Rect, tag: Tag) -> Rgb {
        let t = self.theme;
        let u = self.u;
        if slot.active && slot.focused {
            self.rect(r, t.active_caption, tag);
            return t.active_caption_text;
        }
        if slot.active {
            self.rect(r, t.inactive_caption, tag);
            return t.inactive_caption_text;
        }
        self.rect(r, t.face, tag);
        self.rect(Rect::new(r.x, r.y, r.w - u, u), t.highlight, tag);
        self.rect(Rect::new(r.x, r.y, u, r.h - u), t.highlight, tag);
        self.rect(Rect::new(r.x, r.bottom() - u, r.w, u), t.shadow, tag);
        self.rect(Rect::new(r.right() - u, r.y, u, r.h), t.shadow, tag);
        t.inactive_caption_text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Up,
    Down,
    Restore,
}

/// The system menu, below the box of its window, or above the icon of a minimised one.
fn menu_wants(
    out: &mut Vec<Want>,
    theme: &Theme,
    measure: &dyn Fn(&str, f32) -> f32,
    desktop: &Desktop,
    menu: &SystemMenu,
    placed: &BTreeMap<ItemKey, (Mat4, f32)>,
    outputs: &[OutputInfo],
) {
    let Some(pl) = desktop.placement(menu.window) else {
        return;
    };
    let Some(&(tx, scale)) = placed.get(&ItemKey::Window(pl.window)) else {
        return;
    };
    let u = unit(scale);
    let snap = |v: f32| (v * scale).round() / scale;
    let entry_h = snap_len(size::MENU_ENTRY, scale);
    let sep_h = snap_len(size::MENU_SEPARATOR, scale);
    let pad = snap_len(16.0, scale);
    let size_px = theme.font_size;
    let mut labels = 0.0_f32;
    let mut shortcuts = 0.0_f32;
    let mut height = 2.0 * u;
    for entry in &menu.entries {
        match entry {
            MenuEntry::Command {
                label, shortcut, ..
            } => {
                labels = labels.max(measure(label, size_px));
                if let Some(s) = shortcut {
                    shortcuts = shortcuts.max(measure(s, size_px));
                }
                height += entry_h;
            }
            MenuEntry::Separator => height += sep_h,
        }
    }
    let gap = if shortcuts > 0.0 { pad * 1.5 } else { 0.0 };
    let width = snap(
        (pad + labels + gap + shortcuts + pad)
            .ceil()
            .max(size::MENU_MIN_W),
    );
    let anchor = if pl.shown == Shown::Minimised {
        let p = tx.transform_point_2d(Point::new(pl.outer.x, pl.outer.y));
        Point::new(p.x, p.y - height)
    } else {
        tx.transform_point_2d(Point::new(pl.outer.x, pl.content.y))
    };
    let mut x = snap(anchor.x);
    let mut y = snap(anchor.y);
    // Keep it on the output it opens on.
    if let Some(o) = outputs.iter().find(|o| o.rect.contains(anchor)) {
        x = x.min(o.rect.right() - width - 2.0 * u).max(o.rect.x);
        y = y.min(o.rect.bottom() - height - 2.0 * u).max(o.rect.y);
    }
    let mut n: u16 = 0;
    let mut push = |kind: SceneNodeKind, rect: Rect, tag: Tag, out: &mut Vec<Want>| {
        let mut want = Want::new(Key::Menu(n), None, kind, rect);
        want.tag = Some(tag);
        out.push(want);
        n = n.wrapping_add(1);
    };
    let frame = Rect::new(x, y, width, height);
    push(
        solid(theme.shadow),
        Rect::new(x + 2.0 * u, y + 2.0 * u, width, height),
        Tag::Menu,
        out,
    );
    push(solid(theme.line), frame, Tag::Menu, out);
    push(
        solid(theme.menu),
        Rect::new(x + u, y + u, width - 2.0 * u, height - 2.0 * u),
        Tag::Menu,
        out,
    );
    let mut ey = y + u;
    for (index, entry) in menu.entries.iter().enumerate() {
        match entry {
            MenuEntry::Separator => {
                let line = Rect::new(x + u, snap(ey + sep_h * 0.5 - u * 0.5), width - 2.0 * u, u);
                push(solid(theme.line), line, Tag::Menu, out);
                ey += sep_h;
            }
            MenuEntry::Command {
                label,
                shortcut,
                enabled,
            } => {
                let tag = Tag::MenuEntry(u16::try_from(index).unwrap_or(u16::MAX));
                let row = Rect::new(x + u, ey, width - 2.0 * u, entry_h);
                let lit = menu.highlighted == Some(index);
                let (fill, text) = match (lit, enabled) {
                    (true, true) => (theme.menu_highlight, theme.menu_highlight_text),
                    (true, false) => (theme.menu_highlight, theme.menu_disabled_text),
                    (false, true) => (theme.menu, theme.menu_text),
                    (false, false) => (theme.menu, theme.menu_disabled_text),
                };
                push(solid(fill), row, tag, out);
                let text_kind = |s: &str| SceneNodeKind::TextLabel {
                    text: s.to_string(),
                    color: text.linear(),
                    font_size: size_px,
                    font: theme.font.clone(),
                    names: None,
                };
                let lw = snap((measure(label, size_px).ceil() + u).min(row.w - 2.0 * pad));
                push(
                    text_kind(label),
                    Rect::new(row.x + pad, ey, lw.max(0.0), entry_h),
                    tag,
                    out,
                );
                if let Some(s) = shortcut {
                    let sw = snap(measure(s, size_px).ceil() + u);
                    push(
                        text_kind(s),
                        Rect::new(row.right() - pad - sw, ey, sw, entry_h),
                        tag,
                        out,
                    );
                }
                ey += entry_h;
            }
        }
    }
}
