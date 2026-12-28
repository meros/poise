//! The question whether an app gets its shortcuts, in the middle of the focused screen.
//!
//! The owner must see what they allow: an answer counts only after the question was on the screen
//! for [`READ_MS`], and more shortcuts than fit come in pages, which all have to be seen. Only a
//! real keyboard or pointer answers. The question has the keyboard, so that nobody allows
//! something with the Enter of a sentence they were writing, and so that they can press the keys
//! that a shortcut is to have.

use std::collections::VecDeque;
use std::sync::Arc;

use poise_math::{Mat4, Point, Rect, Srgba};
use poise_render::font::RendererTextMeasure;
use poise_scene::{
    PartNode, SceneNodeId, SceneNodeKind, SceneOverride, TextFont, TextMeasure, part_line,
    part_surface,
};
use poise_shell::{AskedShortcut, ShortcutSession};
use poise_types::{LayerEffects, OutputId, PartStyle};

use super::keys::Keys;
use crate::said::{cut, visible};

/// How long the question must have been on the screen, and no other key pressed, before an answer
/// counts.
pub(crate) const READ_MS: u64 = 500;

const WIDTH: f32 = 520.0;
const MARGIN: f32 = 8.0;
const GAP: f32 = 12.0;
/// So many shortcuts are on one page.
const ROWS: usize = 8;
/// Below an agent's request, above the notice of the config.
const Z: i32 = 5_950;
/// Ids of the nodes, away from those of the scene and of the other overlays.
const NODE: u64 = u64::MAX - 92_000;

/// Who has keys that a shortcut wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Holder {
    Config,
    App(String),
}

impl Holder {
    fn name(&self) -> String {
        match self {
            Self::Config => "your config".to_owned(),
            Self::App(app) => app_name(app),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub asked: AskedShortcut,
    pub keys: Option<Keys>,
}

/// An app that waits for an answer.
#[derive(Debug)]
pub(crate) struct Question {
    pub session: ShortcutSession,
    pub app: String,
    pub rows: Vec<Row>,
    selected: usize,
    /// The last page that was on the screen.
    seen: usize,
    /// Keys that were pressed and cannot be had, and why.
    refused: Option<String>,
}

impl Question {
    pub fn new(session: ShortcutSession, app: &str, rows: Vec<Row>) -> Self {
        Self {
            session,
            app: app.to_owned(),
            rows,
            selected: 0,
            seen: 0,
            refused: None,
        }
    }

    fn page(&self) -> usize {
        self.selected / ROWS
    }

    fn pages(&self) -> usize {
        self.rows.len().div_ceil(ROWS).max(1)
    }

    fn all_seen(&self) -> bool {
        self.seen + 1 >= self.pages()
    }
}

/// What a key or a click on the question means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Allow,
    Refuse,
}

/// The questions that wait, the oldest first. That one is on the screen.
#[derive(Debug, Default)]
pub(crate) struct Questions {
    waiting: VecDeque<Question>,
    laid: Option<Laid>,
    /// It is not what `laid` has any more.
    changed: bool,
    /// When a frame with it was first on the screen, or a key was last pressed after that.
    since: Option<u64>,
    measure: Option<Arc<RendererTextMeasure>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Laid {
    output: OutputId,
    area: Rect,
    style: PartStyle,
    rect: Rect,
    parts: Vec<Part>,
    yes: Rect,
    no: Rect,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String, Ink, Rect),
    /// Behind the shortcut that keys are for.
    Selected(Rect),
    Button(Rect),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    Title,
    Body,
    Strong,
    Soft,
    Wrong,
}

impl Questions {
    pub fn ask(&mut self, question: Question) {
        self.waiting.push_back(question);
        if self.waiting.len() == 1 {
            self.start_over();
        }
    }

    pub fn front(&self) -> Option<&Question> {
        self.waiting.front()
    }

    /// The oldest was answered.
    pub fn take(&mut self) -> Option<Question> {
        self.start_over();
        self.waiting.pop_front()
    }

    /// The app of `session` does not wait any more. Whether it did.
    pub fn forget(&mut self, session: ShortcutSession) -> bool {
        let Some(at) = self.waiting.iter().position(|q| q.session == session) else {
            return false;
        };
        self.waiting.remove(at);
        if at == 0 {
            self.start_over();
        }
        true
    }

    /// Another question is on the screen, or none: what was read before does not count.
    pub fn start_over(&mut self) {
        self.laid = None;
        self.since = None;
    }

    pub const fn is_shown(&self) -> bool {
        self.laid.is_some()
    }

    /// A frame is on the screen, with the question if there is one.
    pub fn presented(&mut self, now_ms: u64) {
        if self.is_shown() {
            self.since.get_or_insert(now_ms);
        }
    }

    pub fn was_read(&self, now_ms: u64) -> bool {
        self.since
            .is_some_and(|since| now_ms.saturating_sub(since) >= READ_MS)
    }

    /// A key went down that has the name `name` and is pressed as `keys`, if an app can have those.
    pub fn key(
        &mut self,
        name: &str,
        keys: Option<Keys>,
        now_ms: u64,
        holder: impl Fn(&Keys) -> Option<Holder>,
    ) -> Option<Answer> {
        let read = self.was_read(now_ms);
        let question = self.waiting.front_mut()?;
        let last = question.rows.len().saturating_sub(1);
        match name {
            "return" | "kp_enter" if keys.is_none() => {
                if !read {
                    return None;
                }
                if question.all_seen() {
                    return Some(Answer::Allow);
                }
                question.selected = (question.seen + 1) * ROWS;
            }
            "escape" if keys.is_none() => return read.then_some(Answer::Refuse),
            "up" if keys.is_none() => question.selected = question.selected.saturating_sub(1),
            "down" if keys.is_none() => question.selected = (question.selected + 1).min(last),
            _ => {
                question.refused = None;
                if let Some(keys) = keys {
                    let others = question.rows.iter().enumerate();
                    let twice = others
                        .filter(|(i, _)| *i != question.selected)
                        .any(|(_, row)| row.keys.as_ref() == Some(&keys));
                    let text = keys.text();
                    if let Some(holder) = holder(&keys) {
                        question.refused = Some(format!("{text} is taken by {}.", holder.name()));
                    } else if twice {
                        question.refused = Some(format!("{text} is on this list already."));
                    } else if let Some(row) = question.rows.get_mut(question.selected) {
                        row.keys = Some(keys);
                    }
                }
            }
        }
        self.changed = true;
        if question.page() > question.seen {
            // Shortcuts that were not on the screen yet.
            question.seen = question.page();
            self.since = None;
        } else if self.since.is_some() {
            // Who types a sentence does not answer with its last key.
            self.since = Some(now_ms);
        }
        None
    }

    /// Whether `at` is on the question, which takes the pointer from what is below it.
    pub fn covers(&self, at: Point) -> bool {
        self.laid.as_ref().is_some_and(|l| l.rect.contains(at))
    }

    /// The middle of the buttons that allow and refuse, for tests.
    pub fn buttons(&self) -> (Option<[f32; 2]>, Option<[f32; 2]>) {
        let middle = |of: fn(&Laid) -> Rect| {
            let at = of(self.laid.as_ref()?).center();
            Some([at.x, at.y])
        };
        (middle(|l| l.yes), middle(|l| l.no))
    }

    /// The button at `at`, once the question was read.
    pub fn button_at(&mut self, at: Point, now_ms: u64) -> Option<Answer> {
        let read = self.was_read(now_ms);
        let laid = self.laid.as_ref().filter(|_| read)?;
        if laid.no.contains(at) {
            return Some(Answer::Refuse);
        }
        if !laid.yes.contains(at) {
            return None;
        }
        self.key("return", None, now_ms, |_| None)
    }

    /// Whether it has to be laid out again for a frame that shows it like this.
    pub fn is_stale(&self, output: OutputId, area: Rect, style: &PartStyle) -> bool {
        let same = |l: &Laid| l.output == output && l.area == area && l.style == *style;
        self.changed || !self.laid.as_ref().is_some_and(same)
    }

    pub fn lay_out(
        &mut self,
        output: OutputId,
        area: Rect,
        style: &PartStyle,
        holder: impl Fn(&Keys) -> Option<Holder>,
    ) {
        let Some(question) = self.waiting.front() else {
            return;
        };
        let measure = self
            .measure
            .get_or_insert_with(|| Arc::new(RendererTextMeasure::new()));
        let page = Page {
            style,
            measure: measure.as_ref(),
            pad: 1.5 * style.padding,
        };
        self.laid = Some(page.lay_out(question, output, area, holder));
        self.changed = false;
    }

    /// The config or the apps changed: who has which keys may be news.
    pub fn refresh(&mut self) {
        self.changed = true;
    }

    /// What draws the question. `glass` is that of its style.
    pub fn nodes(
        &self,
        glass: impl FnOnce(&PartStyle, Rect) -> Option<LayerEffects>,
    ) -> Vec<SceneOverride> {
        let Some(laid) = &self.laid else {
            return Vec::new();
        };
        let (style, rect) = (&laid.style, laid.rect);
        // Its line says that it waits for an answer.
        let asks = PartStyle {
            line: style.warning,
            line_width: style.line_width.max(2.0),
            ..style.clone()
        };
        // What stands inside, all in its colours.
        let inside = |line_width, fill| PartStyle {
            line: style.text_soft,
            line_width,
            fill,
            radius: style.radius.min(6.0),
            ..style.clone()
        };
        let clear = Srgba {
            a: 0.0,
            ..style.text_soft
        };
        let selected = Srgba {
            a: 0.18 * style.text_soft.a,
            ..style.text_soft
        };
        let mut drawn = vec![
            (part_surface(style, glass(style, rect), rect), rect),
            (part_line(&asks, rect), rect),
        ];
        drawn.extend(laid.parts.iter().map(|part| match part {
            Part::Text(text, ink, rect) => {
                let color = match ink {
                    Ink::Title | Ink::Body | Ink::Strong => style.text,
                    Ink::Soft => style.text_soft,
                    Ink::Wrong => style.danger,
                };
                let kind = SceneNodeKind::TextLabel {
                    text: text.clone(),
                    color: color.to_linear(),
                    font_size: style.font_size,
                    font: font_of(style, *ink),
                    names: None,
                };
                let text = PartNode {
                    kind,
                    opacity: 1.0,
                    clip: None,
                };
                (text, *rect)
            }
            Part::Selected(rect) => (part_surface(&inside(0.0, selected), None, *rect), *rect),
            Part::Button(rect) => (part_line(&inside(1.0, clear), *rect), *rect),
        }));
        let nodes = (0_i32..)
            .zip(drawn)
            .map(|(i, (node, local_rect))| SceneOverride::InjectNode {
                id: SceneNodeId(NODE - u64::from(i.unsigned_abs())),
                kind: node.kind,
                local_rect,
                transform: Mat4::IDENTITY,
                opacity: node.opacity,
                clip: node.clip,
                z_index: Z + i,
            });
        nodes.collect()
    }
}

fn font_of(style: &PartStyle, ink: Ink) -> TextFont {
    match ink {
        Ink::Title | Ink::Strong => style.strong_font(),
        Ink::Body | Ink::Soft | Ink::Wrong => style.plain_font(),
    }
}

/// The name of an app that is only known by its id.
fn app_name(app: &str) -> String {
    cut(&visible(app), 48)
}

/// What a question is laid out with.
struct Page<'a> {
    style: &'a PartStyle,
    measure: &'a dyn TextMeasure,
    /// Between the edge of the box and what is in it.
    pad: f32,
}

impl Page<'_> {
    fn width(&self, text: &str, ink: Ink) -> f32 {
        let font = font_of(self.style, ink);
        (self.measure.text_width(text, &font, self.style.font_size) + 1.0).ceil()
    }

    /// `text`, cut to `room`.
    fn fit(&self, text: &str, ink: Ink, room: f32) -> String {
        let mut shown = text.to_owned();
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() && self.width(&shown, ink) > room {
            chars.truncate(chars.len() - (chars.len() / 16).max(1));
            shown = chars.iter().chain(&['…']).collect();
        }
        shown
    }

    fn lay_out(
        &self,
        question: &Question,
        output: OutputId,
        area: Rect,
        holder: impl Fn(&Keys) -> Option<Holder>,
    ) -> Laid {
        let line = (self
            .measure
            .line_height(&self.style.plain_font(), self.style.font_size)
            + 4.0)
            .round();
        let row = line + 8.0;
        let pad = self.pad;
        let width = WIDTH.min(area.w - 2.0 * MARGIN).max(1.0);
        let room = (width - 2.0 * pad).max(1.0);
        let page = question.page();
        let shown = question
            .rows
            .iter()
            .enumerate()
            .skip(page * ROWS)
            .take(ROWS);
        let count = shown.len() as f32;
        let height = pad + 2.0 * line + GAP + count * row + GAP + line + GAP + row + pad;
        let rect = Rect::new(
            (area.x + (area.w - width) / 2.0).round(),
            (area.y + (area.h - height) / 2.0).round().max(area.y),
            width,
            height,
        );
        let x = rect.x + pad;
        let mut y = rect.y + pad;
        let mut parts = Vec::new();

        let what = match question.rows.len() {
            1 => " wants a shortcut".to_owned(),
            n => format!(" wants {n} shortcuts"),
        };
        let name = self.fit(
            &app_name(&question.app),
            Ink::Title,
            room - self.width(&what, Ink::Title),
        );
        let title = format!("{name}{what}");
        parts.push(Part::Text(title, Ink::Title, Rect::new(x, y, room, line)));
        y += line;
        let says = "It hears these keys also while you use another app.";
        let says = self.fit(says, Ink::Soft, room);
        parts.push(Part::Text(says, Ink::Soft, Rect::new(x, y, room, line)));
        y += line + GAP;

        for (index, shortcut) in shown {
            if index == question.selected && question.rows.len() > 1 {
                parts.push(Part::Selected(Rect::new(x - 8.0, y, room + 16.0, row)));
            }
            let (keys, ink) = match &shortcut.keys {
                None => ("no keys".to_owned(), Ink::Wrong),
                Some(keys) => match holder(keys) {
                    None => (keys.text(), Ink::Strong),
                    Some(by) => (
                        format!("{}: taken by {}", keys.text(), by.name()),
                        Ink::Wrong,
                    ),
                },
            };
            let keys = self.fit(&keys, ink, room * 0.6);
            let taken = self.width(&keys, ink);
            let at = Rect::new(x + room - taken, y + 4.0, taken, line);
            let does = match shortcut.asked.description.trim() {
                "" => &shortcut.asked.name,
                does => does,
            };
            let left = room - taken - GAP;
            let does = self.fit(&visible(does), Ink::Body, left);
            parts.push(Part::Text(
                does,
                Ink::Body,
                Rect::new(x, y + 4.0, left, line),
            ));
            parts.push(Part::Text(keys, ink, at));
            y += row;
        }
        y += GAP;

        let (hint, ink) = match (&question.refused, question.rows.len()) {
            (Some(refused), _) => (refused.clone(), Ink::Wrong),
            (None, 1) => (
                "Press other keys to use those instead.".to_owned(),
                Ink::Soft,
            ),
            (None, _) if question.pages() > 1 => (
                format!(
                    "Page {} of {}. Up and Down choose one, other keys replace its own.",
                    page + 1,
                    question.pages()
                ),
                Ink::Soft,
            ),
            (None, _) => (
                "Up and Down choose one, other keys replace its own.".to_owned(),
                Ink::Soft,
            ),
        };
        let hint = self.fit(&hint, ink, room);
        parts.push(Part::Text(hint, ink, Rect::new(x, y, room, line)));
        y += line + GAP;

        // From the right: the answer that gives nothing away is the last one.
        let mut right = x + room;
        let mut button = |text: &str| {
            let w = self.width(text, Ink::Body) + 24.0;
            let rect = Rect::new(right - w, y, w, row);
            right -= w + GAP;
            parts.push(Part::Button(rect));
            let inside = Rect::new(rect.x + 12.0, y + 4.0, w - 24.0, line);
            parts.push(Part::Text(text.to_owned(), Ink::Body, inside));
            rect
        };
        let no = button("Don't allow  (Esc)");
        let yes = button(if question.all_seen() {
            "Allow  (Enter)"
        } else {
            "Next page  (Enter)"
        });
        Laid {
            output,
            area,
            style: self.style.clone(),
            rect,
            parts,
            yes,
            no,
        }
    }
}
