//! The menu of a window, below its title bar, or above its icon.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, ItemKey, Shown};
use poise_math::{Mat4, Point};

use crate::paint::{Canvas, Grid, Tools, px, raised};
use crate::sync::{Owner, Tag, Want};
use crate::{MenuEntry, OutputInfo, SystemMenu};

pub(crate) fn draw(
    out: &mut Vec<Want>,
    tools: Tools<'_>,
    desktop: &Desktop,
    menu: &SystemMenu,
    placed: &BTreeMap<ItemKey, (Mat4, OutputInfo)>,
) {
    let Some(p) = desktop.placement(menu.window) else {
        return;
    };
    let Some((view, output)) = placed.get(&ItemKey::Window(p.window)) else {
        return;
    };
    let grid = Grid::new(Point::new(output.rect.x, output.rect.y), output.scale);
    let (mut c, all) = Canvas::new(out, tools, grid, Owner::Menu, None, output.rect);
    let line = c.size.line;
    let row = c.size.row;
    let pad = row * 3 / 4;

    let (mut labels, mut shortcuts, mut high) = (0, 0, 2 * line);
    for entry in &menu.entries {
        match entry {
            MenuEntry::Command {
                label, shortcut, ..
            } => {
                labels = labels.max(c.text_width(label, row));
                let shortcut = shortcut.as_deref().unwrap_or_default();
                shortcuts = shortcuts.max(c.text_width(shortcut, row));
                high += row;
            }
            MenuEntry::Separator => high += c.size.separator,
        }
    }
    let gap = if shortcuts > 0 { 2 * pad } else { 0 };
    let wide = (2 * pad + labels + gap + shortcuts + 2 * line).max(7 * row);

    let minimised = p.shown == Shown::Minimised;
    let y = if minimised { p.outer.y } else { p.content.y };
    let at = view.transform_point_2d(Point::new(p.outer.x, y));
    let at = c.on(poise_math::Rect::new(at.x, at.y, 0.0, 0.0));
    // With its shadow, on the output of its window.
    let shadow = 2 * line;
    let y = if minimised { at.y - high } else { at.y };
    let x = at.x.min(all.right() - wide - shadow).max(all.x);
    let y = y.min(all.bottom() - high - shadow).max(all.y);
    let r = px(x, y, wide, high);

    c.fill(px(r.right(), r.y + shadow, shadow, high), c.t.line);
    c.fill(
        px(r.x + shadow, r.bottom(), wide - shadow, shadow),
        c.t.line,
    );
    c.zone(r, Tag::Menu);
    let inside = c.outline(r);
    let mut y = inside.y;
    for (index, entry) in menu.entries.iter().enumerate() {
        let MenuEntry::Command {
            label,
            shortcut,
            enabled,
        } = entry
        else {
            let at = px(inside.x, y, inside.w, c.size.separator);
            c.fill(at, c.t.paper);
            let [dark, light] = [at.middle(at.w, 2 * line), at.middle(at.w, 0)];
            c.fill(px(dark.x, dark.y, dark.w, line), c.t.shadow);
            c.fill(px(light.x, light.y, light.w, line), c.t.face);
            y += at.h;
            continue;
        };
        let at = px(inside.x, y, inside.w, row);
        let lit = *enabled && menu.highlighted == Some(index);
        let (fill, ink) = match (lit, enabled) {
            (true, _) => (c.t.active, c.t.active_text),
            (false, true) => (c.t.paper, c.t.ink),
            (false, false) => (c.t.paper, c.t.shadow),
        };
        let index = u16::try_from(index).unwrap_or(u16::MAX);
        c.part(at, fill, Tag::MenuEntry(index));
        if lit {
            c.ring(at, line, raised(c.t));
        }
        let mut text = at;
        text.take_left(pad);
        text.take_right(pad);
        if let Some(shortcut) = shortcut {
            let width = c.text_width(shortcut, row).min(text.w);
            let at = text.take_right(width);
            c.text(at, shortcut, None, ink);
        }
        c.text(text, label, None, ink);
        y += row;
    }
}
