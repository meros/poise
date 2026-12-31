//! What stands around the pictures of an overview: names, lines, the mark, the search field.

use poise_desktop::{Align, MatchName, Overview, PictureLabel, SearchField, WindowPlate};
use poise_math::Point;
use poise_scene::About;

use crate::OutputInfo;
use crate::paint::{Canvas, Grid, Px, Tools, px};
use crate::sync::{Owner, Want};
use crate::window::PIN;

/// The pieces do not move along with the pictures: they come and go where they belong.
pub(crate) fn draw(out: &mut Vec<Want>, tools: Tools<'_>, output: &OutputInfo, o: &Overview) {
    if !o.view.is_visible() {
        return;
    }
    let grid = Grid::new(Point::new(output.rect.x, output.rect.y), output.scale);
    let node = out.len();
    let (mut c, _) = Canvas::new(
        out,
        tools,
        grid,
        Owner::Overview(output.id),
        None,
        output.rect,
    );
    let line = c.size.line;
    for label in &o.labels {
        draw_label(&mut c, label);
    }
    // Around what has no window: white in black, seen on every wallpaper.
    let places = o.outlines.iter().map(|(_, r)| *r).chain(o.new_place);
    for place in places {
        let r = c.on(place);
        c.outline(r.inset(-line));
        c.ring(r, line, [c.t.highlight; 4]);
    }
    if let Some(place) = o.new_place {
        plus(&mut c, place);
    }
    if let Some(search) = &o.search {
        c.about = Some(About::Typed);
        field(&mut c, search);
        c.about = None;
    }
    for name in &o.names {
        c.about = Some(About::Window(name.window));
        draw_name(&mut c, name);
        c.about = None;
    }
    for asks in &o.asking {
        // A line in the colour of what is wrong, and a square at its corner.
        let r = c.on(*asks);
        c.ring(r.inset(-3 * line), 2 * line, [c.t.urgent; 4]);
        let side = 10 * line;
        let at = px(r.x + r.w - side / 2, r.y - side / 2, side, side);
        let inside = c.outline(at);
        c.fill(inside, c.t.urgent);
    }
    if let Some(plate) = &o.plate {
        c.about = Some(About::Window(plate.window));
        draw_plate(&mut c, plate);
        c.about = None;
    }
    if let Some(mark) = o.mark {
        c.about = o.search.as_ref().map(|_| About::Typed);
        let r = c.on(mark).inset(-5 * line);
        c.ring(r, line, [c.t.line; 4]);
        c.ring(r.inset(line), line, [c.t.highlight; 4]);
        c.ring(r.inset(2 * line), 3 * line, [c.t.active; 4]);
    }
    out[node].opacity = o.view.opacity.clamp(0.0, 1.0);
}

fn plus(c: &mut Canvas<'_>, place: poise_math::Rect) {
    let line = c.size.line;
    let r = c.on(place);
    let arm = (9 * line).min(r.h / 4);
    let (across, up) = (
        r.middle(2 * arm + line, line),
        r.middle(line, 2 * arm + line),
    );
    for (grow, color) in [(line, c.t.line), (0, c.t.highlight)] {
        c.fill(across.inset(-grow), color);
        c.fill(up.inset(-grow), color);
    }
}

/// The key and the name of a workspace, on plates, as they stand on the wallpaper.
fn draw_label(c: &mut Canvas<'_>, label: &PictureLabel) {
    let line = c.size.line;
    let high = c.size.row;
    let pad = 4 * line;
    let row = c.on(label.rect);
    let mut rest = row.middle(row.w, high);
    if label.align != Align::Start {
        let key = (label.key.as_ref()).map(|k| (c.text_width(k, high) + 2 * pad).max(high) + pad);
        let words = [&label.name, &label.note].map(|text| match c.text_width(text, high) {
            0 => 0,
            width => width + 2 * pad,
        });
        let sign = if label.pinned { high } else { 0 };
        let whole = key.unwrap_or(0) + words.iter().sum::<i32>() + sign;
        rest = row.middle(whole.min(row.w), high);
        if label.align == Align::End {
            rest.x = row.x + row.w - rest.w;
        }
    }
    if let Some(key) = &label.key {
        let (fill, ink) = if label.current {
            (c.t.active, c.t.active_text)
        } else {
            (c.t.face, c.t.ink)
        };
        let width = c.text_width(key, high);
        let cap = rest.take_left((width + 2 * pad).max(high));
        let inside = c.outline(cap);
        c.fill(inside, fill);
        c.text(cap.middle(width, high), key, None, ink);
        rest.take_left(pad);
    }
    let sign = label.pinned.then(|| rest.take_right(high.min(rest.w)));
    for (text, names) in [(&label.name, None), (&label.note, label.note_names)] {
        let whole = c.text_width(text, high);
        let width = whole.min(rest.w - 2 * pad);
        // Cut to less than this it says nothing. A short one, such as `1`, is whole.
        if whole == 0 || width < whole.min(high / 2) {
            continue;
        }
        let mut plate = rest.take_left(width + 2 * pad);
        c.fill(plate, c.t.face);
        plate = plate.middle(width, high);
        let ink = c.t.ink;
        c.text(plate, text, names, ink);
    }
    if let Some(sign) = sign {
        // Right after the words, also when they are short.
        let at = px(rest.x, sign.y, sign.w, sign.h);
        c.fill(at, c.t.face);
        c.stamp(at, PIN, c.t.ink);
    }
}

/// The title of a window that was found, on its picture.
fn draw_name(c: &mut Canvas<'_>, name: &MatchName) {
    let at = c.on(name.rect);
    let inside = c.outline(at);
    c.fill(inside, c.t.face);
    let title = c.on(name.title_at);
    let (high, ink) = (c.size.row.min(inside.h), c.t.ink);
    c.text(
        title.middle(title.w, high),
        &name.title,
        Some(name.window),
        ink,
    );
}

/// The title of a window on a plate, and the words as buttons.
fn draw_plate(c: &mut Canvas<'_>, plate: &WindowPlate) {
    let high = c.size.row;
    let at = c.on(plate.rect);
    c.fill(at, c.t.face);
    let title = c.on(plate.title_at);
    let ink = c.t.ink;
    c.text(
        title.middle(title.w, high),
        &plate.title,
        Some(plate.window),
        ink,
    );
    for word in &plate.words {
        let inside = c.outline(c.on(word.rect));
        let (fill, ink) = if word.hover {
            (c.t.active, c.t.active_text)
        } else {
            (c.t.paper, c.t.ink)
        };
        c.fill(inside, fill);
        let width = c.text_width(word.text, high).min(inside.w);
        c.text(inside.middle(width, high), word.text, None, ink);
    }
}

/// White in a line, and a bar after what was typed.
fn field(c: &mut Canvas<'_>, search: &SearchField) {
    let line = c.size.line;
    let high = c.size.row;
    let r = c.on(search.rect);
    let inside = c.outline(r);
    c.fill(inside, c.t.paper);
    let mut rest: Px = r.middle(r.w, high);
    rest.take_left(8 * line);
    rest.take_right(8 * line);
    let note = c.text_width(&search.note, high);
    let at = rest.take_right(note.min(rest.w));
    c.text(at, &search.note, None, c.t.shadow);
    rest.take_right(8 * line);
    let typed = rest.take_left(c.text_width(&search.text, high).min(rest.w - 2 * line));
    c.text(typed, &search.text, None, c.t.ink);
    c.fill(
        px(
            typed.right() + line,
            typed.y + 2 * line,
            line,
            high - 4 * line,
        ),
        c.t.ink,
    );
}
