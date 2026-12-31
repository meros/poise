//! What the window looks like.

use super::{Action, Ui};
use crate::case::{Case, Group};
use crate::client::{A, Way};
use crate::paint::{Canvas, Painter, Rect, Style, painter};
use crate::record::{Happened, Mark};
use crate::run::Verdict;

const BACK: u32 = 0xff17_1a1f;
const LIST: u32 = 0xff1e_2229;
const FIELD: u32 = 0xff11_1317;
const HOVER: u32 = 0xff2a_3039;
const CHOSEN: u32 = 0xff30_4a6e;
const BUTTON: u32 = 0xff3f_74c0;
const QUIET_BUTTON: u32 = 0xff36_3d48;
const ASK: u32 = 0xff4d_3d14;
const TEXT: u32 = 0xffef_f2f6;
const FAINT: u32 = 0xffa3_adba;
const GOOD: u32 = 0xff7f_d18c;
const BAD: u32 = 0xffff_9089;
const WAITS: u32 = 0xfff0_c667;

const BAR: f32 = 48.0;
const FOOT: f32 = 30.0;
const ROW: f32 = 30.0;
const MARGIN: f32 = 24.0;
/// Messages that are shown. All of them are in `fussy run --json`.
const MOST_LINES: usize = 200;

pub const ARROW: (i32, i32) = (12, 18);

pub fn list_width(width: f32) -> f32 {
    (width * 0.42).min(320.0)
}

/// A pointer for compositors that have no shapes: a white triangle with a dark edge.
pub fn arrow() -> Vec<u32> {
    let at = |i: i32| {
        let (x, y) = (i % ARROW.0, i / ARROW.0);
        let inside = |x: i32, y: i32| x >= 0 && x * 3 <= y * 2 && y + x / 2 < 16;
        match (inside(x, y), inside(x - 1, y - 2) && inside(x + 1, y + 1)) {
            (true, true) => 0xffff_ffff,
            (true, false) => 0xff00_0000,
            _ => 0,
        }
    };
    (0..ARROW.0 * ARROW.1).map(at).collect()
}

const fn style(size: f32, bold: bool, colour: u32) -> Style {
    Style { size, bold, colour }
}

const fn colour(verdict: Verdict) -> u32 {
    match verdict {
        Verdict::Passed => GOOD,
        Verdict::Failed => BAD,
        Verdict::NeedsPerson => WAITS,
        Verdict::NotOffered | Verdict::Cancelled => FAINT,
    }
}

impl Ui {
    pub(super) fn draw(&mut self) {
        let (w, h) = self.size;
        let pixels = |v: f32| ((v * self.scale).round() as i32).max(1);
        // Without a viewport only whole scales can be shown.
        let scale = if self.viewport.is_some() {
            self.scale
        } else {
            self.scale.ceil()
        };
        let (pw, ph) = if self.viewport.is_some() {
            (pixels(w), pixels(h))
        } else {
            ((w * scale) as i32, (h * scale) as i32)
        };
        let mut canvas = Canvas::new(pw as usize, ph as usize, scale, BACK);
        self.places.clear();
        let mut painter = painter();
        self.draw_case(&mut canvas, &mut painter);
        self.draw_list(&mut canvas, &mut painter);
        self.draw_bars(&mut canvas, &mut painter);
        drop(painter);

        let surface = self.window.surface;
        if let Some(viewport) = self.viewport {
            let size = vec![A::I(w as i32), A::I(h as i32)];
            self.client.call(viewport, "set_destination", size);
        } else {
            let whole = vec![A::I(scale as i32)];
            self.client.call(surface, "set_buffer_scale", whole);
        }
        self.client.draw_pixels(surface, pw, ph, &canvas.pixels);
        self.client.flush();
    }

    /// A place that does something, in the colour that says whether the pointer is on it.
    fn place(&mut self, rect: Rect, action: Action, colour: u32, hover: u32) -> u32 {
        self.places.push((rect, action));
        if rect.contains(self.at.0, self.at.1) {
            hover
        } else {
            colour
        }
    }

    fn draw_bars(&mut self, canvas: &mut Canvas, painter: &mut Painter) {
        let (w, h) = self.size;
        let bar = Rect::new(0.0, 0.0, w, BAR);
        canvas.fill(bar, 0.0, LIST);
        if self.own_bar {
            self.places.push((bar, Action::Move));
        }
        canvas.text(
            painter,
            (16.0, 11.0),
            "fussy",
            style(17.0, true, TEXT),
            None,
        );
        let on = self.offers.compositor.as_deref().unwrap_or("unknown");
        let on = format!("on {on}");
        canvas.text(painter, (74.0, 14.0), &on, style(14.0, false, FAINT), None);

        let mut right = w - 12.0;
        if self.own_bar {
            right -= 68.0;
            let close = Rect::new(right, 10.0, 68.0, 28.0);
            let back = self.place(close, Action::Close, QUIET_BUTTON, HOVER);
            button(canvas, painter, close, "Close", back);
            right -= 8.0;
        }
        let (label, action) = if self.running.is_some() {
            ("Stop", Action::Stop)
        } else {
            ("Run all shown", Action::All)
        };
        let all = Rect::new(right - 124.0, 10.0, 124.0, 28.0);
        let back = self.place(all, action, QUIET_BUTTON, HOVER);
        button(canvas, painter, all, label, back);

        canvas.fill(Rect::new(0.0, h - FOOT, w, FOOT), 0.0, LIST);
        let keys = "Type to search    Up, Down: choose    Enter: start    Esc: stop    Page Up, Page Down: read    Ctrl+Q: close";
        let faint = style(12.0, false, FAINT);
        canvas.text(painter, (16.0, h - FOOT + 6.0), keys, faint, None);
    }

    fn draw_list(&mut self, canvas: &mut Canvas, painter: &mut Painter) {
        let width = list_width(self.size.0);
        let top = BAR + 52.0;
        let bottom = self.size.1 - FOOT;
        canvas.fill(Rect::new(0.0, BAR, width, bottom - BAR), 0.0, LIST);
        let field = Rect::new(12.0, BAR + 4.0, width - 24.0, 36.0);
        canvas.fill(field, 8.0, FIELD);
        let (text, look) = if self.search.is_empty() {
            ("Search".to_owned(), style(14.0, false, FAINT))
        } else {
            (format!("{}|", self.search), style(14.0, false, TEXT))
        };
        canvas.text(painter, (field.x + 12.0, field.y + 8.0), &text, look, None);

        let shown = self.shown();
        let groups: Vec<Group> = Group::ALL.into_iter().collect();
        let groups = groups
            .iter()
            .filter(|g| shown.iter().any(|c| c.group == **g));
        let height = shown.len() as f32 * ROW + groups.clone().count() as f32 * 36.0;
        let room = bottom - top;
        if self.show_chosen {
            self.show_chosen = false;
            let mut y = 0.0;
            for group in groups.clone() {
                y += 36.0;
                for case in shown.iter().filter(|c| c.group == *group) {
                    if case.name == self.chosen {
                        let least = y + ROW - room;
                        self.scroll_list = self.scroll_list.clamp(least.min(y - 36.0), y - 36.0);
                    }
                    y += ROW;
                }
            }
        }
        self.scroll_list = self.scroll_list.clamp(0.0, (height - room).max(0.0));
        let area = Rect::new(0.0, top, width, room);
        canvas.clip(Some(area));
        let mut y = top - self.scroll_list;
        if shown.is_empty() {
            let faint = style(14.0, false, FAINT);
            canvas.text(painter, (20.0, y + 8.0), "Nothing found", faint, None);
        }
        for group in groups {
            let head = style(12.0, true, FAINT);
            canvas.text(painter, (20.0, y + 13.0), group.title(), head, None);
            y += 36.0;
            for case in shown.iter().filter(|c| c.group == *group) {
                self.draw_row(canvas, painter, case, y, area);
                y += ROW;
            }
        }
        canvas.clip(None);
    }

    fn draw_row(
        &mut self,
        canvas: &mut Canvas,
        painter: &mut Painter,
        case: &'static Case,
        y: f32,
        area: Rect,
    ) {
        let row = Rect::new(8.0, y, area.w - 16.0, ROW - 2.0);
        // A row that is scrolled away takes no clicks.
        let seen = Rect::new(
            row.x,
            y.max(area.y),
            row.w,
            (y + row.h).min(area.y + area.h) - y.max(area.y),
        );
        let back = self.place(seen, Action::Choose(case.name), LIST, HOVER);
        let chosen = case.name == self.chosen;
        canvas.fill(row, 6.0, if chosen { CHOSEN } else { back });
        let running = self.running.as_ref().is_some_and(|r| r.case == case);
        let mark = if running {
            Some(("Running", WAITS))
        } else if let Some(report) = self.reports.get(case.name) {
            Some((report.verdict.title(), colour(report.verdict)))
        } else {
            let missing = self.offers.missing(case);
            missing.map(|_| ("Not offered", FAINT))
        };
        let mut room = row.w - 24.0;
        if let Some((text, colour)) = mark {
            let look = style(12.0, false, colour);
            let (w, _) = painter.measure(text, look, None, canvas.scale);
            let place = (row.x + row.w - 10.0 - w, y + 5.0);
            canvas.text(painter, place, text, look, None);
            room -= w + 10.0;
        }
        let look = style(14.0, false, TEXT);
        let title = cut(painter, case.title, look, room, canvas.scale);
        canvas.text(painter, (row.x + 12.0, y + 4.0), &title, look, None);
    }

    fn draw_case(&mut self, canvas: &mut Canvas, painter: &mut Painter) {
        let left = list_width(self.size.0);
        let area = Rect::new(left, BAR, self.size.0 - left, self.size.1 - BAR - FOOT);
        let Some(case) = crate::cases::ALL.iter().find(|c| c.name == self.chosen) else {
            return;
        };
        canvas.clip(Some(area));
        let mut page = Page {
            x: left + MARGIN,
            y: area.y + 20.0 - self.scroll_case,
            width: area.w - 2.0 * MARGIN,
            canvas,
            painter,
        };
        let from = page.y;
        page.text(case.title, style(21.0, true, TEXT), 2.0);
        page.text(case.name, style(13.0, false, FAINT), 14.0);
        page.text("What to do", style(12.0, true, FAINT), 1.0);
        page.text(case.to_do, style(15.0, false, TEXT), 10.0);
        page.text("What should happen", style(12.0, true, FAINT), 1.0);
        page.text(case.expect, style(15.0, false, TEXT), 10.0);
        page.text("What it speaks", style(12.0, true, FAINT), 1.0);
        for found in self.offers.of(case) {
            let colour = if found.enough() { TEXT } else { WAITS };
            page.text(&found.text(), style(13.0, false, colour), 1.0);
        }
        page.y += 12.0;
        if let Some(missing) = self.offers.missing(case) {
            page.text(&missing, style(14.0, true, WAITS), 12.0);
        }
        if let Some(changes) = case.changes {
            page.text(changes, style(14.0, false, WAITS), 12.0);
        }

        let running = self.running.as_ref().filter(|r| r.case == *case);
        let running = running.map(|r| r.record.clone());
        let (label, action, back) = if running.is_some() {
            ("Stop", Action::Stop, QUIET_BUTTON)
        } else {
            ("Start", Action::Start, BUTTON)
        };
        let place = Rect::new(page.x, page.y, 120.0, 36.0);
        let back = self.place(place, action, back, brighter(back));
        button(page.canvas, page.painter, place, label, back);
        let report = self.reports.get(case.name);
        if let Some(report) = report {
            let look = style(16.0, true, colour(report.verdict));
            let at = (page.x + 136.0, page.y + 6.0);
            let text = report.verdict.title();
            page.canvas.text(page.painter, at, text, look, None);
        }
        page.y += 50.0;
        if let Some(why) = report.and_then(|r| r.why.as_ref()) {
            page.text(why, style(14.0, false, TEXT), 10.0);
        }
        let record = running.or_else(|| report.map(|r| r.record.clone()));
        if let Some(record) = record {
            page.happened(&record.read());
        }
        let height = page.y - from + 20.0;
        self.scroll_case = self.scroll_case.clamp(0.0, (height - area.h).max(0.0));
        canvas.clip(None);
    }
}

/// The right side, written from top to bottom.
struct Page<'a> {
    x: f32,
    y: f32,
    width: f32,
    canvas: &'a mut Canvas,
    painter: &'a mut Painter,
}

impl Page<'_> {
    fn text(&mut self, text: &str, look: Style, below: f32) {
        let at = (self.x, self.y);
        let height = self
            .canvas
            .text(self.painter, at, text, look, Some(self.width));
        self.y += height + below;
    }

    fn happened(&mut self, happened: &Happened) {
        if let Some(ask) = &happened.ask {
            let look = style(16.0, true, TEXT);
            let room = self.width - 28.0;
            let (_, height) = self
                .painter
                .measure(ask, look, Some(room), self.canvas.scale);
            let back = Rect::new(self.x, self.y, self.width, height + 24.0);
            self.canvas.fill(back, 8.0, ASK);
            let at = (self.x + 14.0, self.y + 12.0);
            self.canvas.text(self.painter, at, ask, look, Some(room));
            self.y += height + 38.0;
        }
        for step in &happened.steps {
            let (word, colour) = match step.mark {
                Mark::Passed => ("Yes", GOOD),
                Mark::Failed => ("No", BAD),
                Mark::Note => ("Note", FAINT),
            };
            let (at, look) = ((self.x, self.y), style(14.0, true, colour));
            self.canvas.text(self.painter, at, word, look, None);
            self.indented(44.0, &step.text, style(14.0, false, TEXT));
        }
        if happened.lines.is_empty() {
            return;
        }
        self.y += 14.0;
        let head = "What was sent and what came, the newest first";
        self.text(head, style(12.0, true, FAINT), 4.0);
        for line in happened.lines.iter().rev().take(MOST_LINES) {
            let (word, colour) = match line.way {
                Way::Sent => ("Sent", FAINT),
                Way::Came => ("Came", GOOD),
            };
            let (at, look) = ((self.x, self.y), style(12.0, false, colour));
            self.canvas.text(self.painter, at, word, look, None);
            let times = if line.times > 1 {
                format!("  ({} times)", line.times)
            } else {
                String::new()
            };
            let text = format!("{}: {}({}){times}", line.who, line.what, line.args);
            self.indented(44.0, &text, style(12.0, false, TEXT));
        }
    }

    fn indented(&mut self, by: f32, text: &str, look: Style) {
        let at = (self.x + by, self.y);
        let width = Some(self.width - by);
        self.y += self.canvas.text(self.painter, at, text, look, width) + 2.0;
    }
}

fn button(canvas: &mut Canvas, painter: &mut Painter, rect: Rect, text: &str, back: u32) {
    canvas.fill(rect, 7.0, back);
    let look = style(14.0, true, TEXT);
    let (w, h) = painter.measure(text, look, None, canvas.scale);
    let at = (rect.x + (rect.w - w) / 2.0, rect.y + (rect.h - h) / 2.0);
    canvas.text(painter, at, text, look, None);
}

fn brighter(colour: u32) -> u32 {
    colour + 0x0010_1010
}

/// `text`, or its start and a mark, on a line of `room`.
fn cut(painter: &mut Painter, text: &str, look: Style, room: f32, scale: f32) -> String {
    let mut short = text.to_owned();
    while painter.measure(&short, look, None, scale).0 > room {
        let mut chars = short.trim_end_matches('…').chars();
        if chars.next_back().is_none() {
            break;
        }
        short = format!("{}…", chars.as_str().trim_end());
    }
    short
}
