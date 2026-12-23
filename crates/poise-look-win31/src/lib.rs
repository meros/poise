//! A Windows 3.1 look: the second look on contract 2, and the proof that the contract between a
//! WM and a look is not shaped after SwayFX. See `docs/ENGINE_AND_SHELL.md`, step 4.
//!
//! It reads a [`Desktop`] and nothing of any WM: grey bevelled frames with resize borders and
//! corner notches, a blue title bar while the window is activated, a system-menu box, minimise and
//! maximise buttons only where [`Frame::parts`](poise_desktop::Frame) has them, maximised windows
//! without side borders, minimised windows as labelled icons, and tabs and stacks as rows of
//! buttons. Nothing moves: [`Motion`](poise_desktop::Motion) is ignored and every change jumps.
//! Edges are snapped to whole physical pixels of the output that a space is on.
//!
//! Every piece that means something carries a tag, and [`Win31Look::hit_at`] turns a position on
//! the last drawn scene back into the [`Hit`] that the WM acts on.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

mod draw;
mod hold;
mod look;
mod sync;
mod theme;

use poise_desktop::{
    Desktop, FrameKind, FrameMetrics, GroupInsets, GroupKind, Hit, Insets, ItemKey, LookMetrics,
    Part, PartPointer,
};
use poise_math::{Point, Rect, Size};
use poise_scene::{SceneGraph, SurfaceId};
use poise_types::{OutputId, WindowId};

pub use theme::{Rgb, Theme};

use sync::{Synced, Tag};
use theme::size;

/// An output as the look needs it. Until `World` (step 5) the caller hands these over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputInfo {
    pub id: OutputId,
    pub rect: Rect,
    pub scale: f32,
}

/// The menu of a window's system-menu box, as its owner wants it drawn.
///
/// The menu is an overlay of the shell (`poise-shell-i3` since v0.8 step 6d): the shell keeps
/// which window it is open on, its entries, the highlight and what each entry does, and passes
/// it here for each draw. The look supplies only the style, draws it above everything, and hits
/// its entries as [`Target::MenuEntry`].
#[derive(Debug, Clone, PartialEq)]
pub struct SystemMenu {
    pub window: WindowId,
    pub entries: Vec<MenuEntry>,
    pub highlighted: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MenuEntry {
    Command {
        label: String,
        shortcut: Option<String>,
        enabled: bool,
    },
    Separator,
}

/// What to draw this time.
pub struct Input<'a> {
    pub desktop: &'a Desktop,
    pub outputs: &'a [OutputInfo],
    /// The surface of a window, if the engine has one for it.
    pub surface: &'a dyn Fn(WindowId) -> Option<SurfaceId>,
    pub menu: Option<&'a SystemMenu>,
    /// The caller has a system menu for every window that can close, so the box of such a
    /// window is [`Part::Menu`] even when its WM has no menu of its own.
    pub shell_menu: bool,
}

/// What is under a position of the last drawn scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// A part that the WM acts on, and where it was drawn.
    Part {
        item: ItemKey,
        part: Part,
        rect: Rect,
    },
    /// Decoration of an item that means nothing to its WM, such as the border of a tile.
    Decoration(ItemKey),
    /// What the client draws, or where it will.
    Client(WindowId),
    /// An entry of the system menu, by its index.
    MenuEntry(usize),
    /// The system menu, but no entry of it.
    Menu,
    Desktop(OutputId),
}

impl Target {
    /// The hit for the WM, with `pointer.rect` set to where the part was drawn.
    #[must_use]
    pub fn hit(&self, pointer: PartPointer) -> Option<Hit> {
        match *self {
            Self::Part { item, part, rect } => Some(Hit {
                item,
                part,
                pointer: PartPointer { rect, ..pointer },
            }),
            _ => None,
        }
    }
}

/// Measures the width of a line of text in logical pixels, in a font at a size in logical
/// pixels, as the renderer draws it.
pub type Measure = Box<dyn Fn(&str, &poise_scene::TextFont, f32) -> f32 + Send>;

pub struct Win31Look {
    pub theme: Theme,
    measure: Measure,
    widths: RefCell<HashMap<(String, u32), f32>>,
    synced: Synced,
    /// What [`poise_desktop::Look`] keeps: the surfaces of windows, the scale of each output and
    /// the metrics made for it, and those at scale 1.
    surfaces: BTreeMap<WindowId, SurfaceId>,
    scales: BTreeMap<OutputId, f32>,
    by_output: BTreeMap<OutputId, LookMetrics>,
    base: LookMetrics,
    /// What [`poise_desktop::Look::draw`] passes as [`Input::menu`] and [`Input::shell_menu`]:
    /// the shell sets them before it draws.
    pub menu: Option<SystemMenu>,
    pub shell_menu: bool,
    /// The engine's settle rule, as the 3.1 look shows it.
    hold: hold::Hold,
}

impl Default for Win31Look {
    fn default() -> Self {
        Self::new(Theme::default())
    }
}

impl std::fmt::Debug for Win31Look {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win31Look")
            .field("theme", &self.theme)
            .finish_non_exhaustive()
    }
}

impl Win31Look {
    /// Without a way to measure text, titles are centred on a guess of their width.
    #[must_use]
    pub fn new(theme: Theme) -> Self {
        let mut look = Self {
            theme,
            measure: Box::new(|text, _, size| text.chars().count() as f32 * size * 0.55),
            widths: RefCell::default(),
            synced: Synced::default(),
            surfaces: BTreeMap::new(),
            scales: BTreeMap::new(),
            by_output: BTreeMap::new(),
            base: LookMetrics::default(),
            menu: None,
            shell_menu: false,
            hold: hold::Hold::default(),
        };
        look.base = look.metrics(1.0);
        look
    }

    /// Text can be measured outside of drawing (through `World` from step 5); until then the
    /// caller passes the renderer's measure.
    #[must_use]
    pub fn with_measure(mut self, measure: Measure) -> Self {
        self.measure = measure;
        self.widths.borrow_mut().clear();
        self
    }

    /// What layout must know about this look on an output of `scale`.
    #[must_use]
    pub fn metrics(&self, scale: f32) -> LookMetrics {
        let px = |n: f32| snap_len(n, scale);
        let line = unit(scale);
        let title = Insets {
            top: px(size::CAPTION) + line,
            ..Insets::default()
        };
        let mut metrics = LookMetrics::default();
        let framed = FrameMetrics {
            border: px(size::BORDER),
            inner: title,
        };
        metrics.frames.insert(FrameKind::Normal, framed);
        metrics.frames.insert(FrameKind::Dialog, framed);
        metrics.frames.insert(
            FrameKind::Maximised,
            FrameMetrics {
                border: 0.0,
                inner: title,
            },
        );
        let slots = GroupInsets {
            insets: Insets::default(),
            per_slot: px(size::SLOT),
        };
        metrics.groups.insert(GroupKind::Tabs, slots);
        metrics.groups.insert(GroupKind::Stack, slots);
        metrics.minimised = Size::new(px(size::ICON_W), px(size::ICON_H));
        // Room for the system-menu box, two buttons and a little of the title.
        metrics.min_content = Size::new(px(4.0 * size::CAPTION + 8.0), 0.0);
        metrics
    }

    /// Makes `scene` show `input`. Returns how many nodes were written, added or removed.
    pub fn scene(&mut self, input: &Input<'_>, scene: &mut SceneGraph) -> u64 {
        // Measuring shapes the text; titles rarely change, so the widths are kept.
        if self.widths.borrow().len() > 4096 {
            self.widths.borrow_mut().clear();
        }
        let measure = |text: &str, size: f32| {
            let key = (text.to_string(), size.to_bits());
            if let Some(w) = self.widths.borrow().get(&key) {
                return *w;
            }
            let w = (self.measure)(text, &self.theme.font, size);
            self.widths.borrow_mut().insert(key, w);
            w
        };
        let wants = draw::wants(&self.theme, &measure, input, |scale| self.metrics(scale));
        self.synced.apply(scene, wants);
        self.synced.writes
    }

    /// Takes everything this look drew out of `scene`, as when another look takes over.
    pub fn clear(&mut self, scene: &mut SceneGraph) {
        self.synced.clear(scene);
    }

    /// What is under `point`, in logical pixels of the whole layout, on the scene as last drawn.
    #[must_use]
    pub fn hit_at(&self, scene: &SceneGraph, point: Point) -> Option<Target> {
        let order = scene.collect_paint_order();
        // What the scene shows of a node: its bounds cut to the clip of its space.
        let shown = |n: &poise_scene::ResolvedNode| match n.clip_rect {
            Some(c) => c.intersection(n.world_bounds),
            None => Some(n.world_bounds),
        };
        let tag = order.iter().rev().find_map(|node| {
            if !shown(node).is_some_and(|b| b.contains(point)) {
                return None;
            }
            self.synced.tag(node.id)
        })?;
        // A part is drawn in several pieces; its rect is all of them, as far as they are shown.
        let drawn = || {
            order
                .iter()
                .filter(|n| self.synced.tag(n.id) == Some(tag))
                .filter_map(shown)
                .reduce(union)
                .unwrap_or(Rect::ZERO)
        };
        Some(match tag {
            Tag::Part(item, part) => Target::Part {
                item,
                part,
                rect: drawn(),
            },
            Tag::Inert(item) => Target::Decoration(item),
            Tag::Client(window) => Target::Client(window),
            Tag::Desktop(output) => Target::Desktop(output),
            Tag::MenuEntry(i) => Target::MenuEntry(usize::from(i)),
            Tag::Menu => Target::Menu,
        })
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    Rect::new(
        x0,
        y0,
        a.right().max(b.right()) - x0,
        a.bottom().max(b.bottom()) - y0,
    )
}

/// One line: a whole number of physical pixels, at least one.
pub(crate) fn unit(scale: f32) -> f32 {
    let scale = scale.max(0.01);
    scale.round().max(1.0) / scale
}

/// `n` logical pixels, rounded to whole physical pixels.
pub(crate) fn snap_len(n: f32, scale: f32) -> f32 {
    let scale = scale.max(0.01);
    (n * scale).round() / scale
}
