//! A retro look, in the style of early 1990s desktops: the second look on contract 2, and the proof that the contract between a
//! WM and a look is not shaped after SwayFX. See `docs/ENGINE_AND_SHELL.md`.
//!
//! It reads a [`Desktop`] and nothing of any WM: grey bevelled frames with resize borders and
//! corner notches, a blue title bar while the window is activated, a system-menu box, minimise and
//! maximise buttons only where [`Frame::parts`](poise_desktop::Frame) has them, maximised windows
//! without side borders, minimised windows as labelled icons, and tabs and stacks as rows of
//! buttons. Nothing moves: [`Motion`](poise_desktop::Motion) is ignored and every change jumps.
//! Edges are snapped to whole physical pixels of the output that a space is on.
//!
//! Every piece that means something carries a tag, and [`RetroLook::hit_at`] turns a position on
//! the last drawn scene back into the [`Hit`] that the WM acts on.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

mod draw;
mod hold;
mod look;
mod menu;
mod overview;
mod paint;
mod sync;
mod theme;
mod window;

use poise_desktop::{
    Desktop, FrameKind, FrameMetrics, GroupInsets, GroupKind, Hit, Insets, ItemKey, LookMetrics,
    Part, PartPointer,
};
use poise_input::SceneHit;
use poise_math::{Point, Rect, Size};
use poise_scene::{SceneGraph, SurfaceId};
use poise_types::{OutputId, WindowId};

pub use theme::{Align, Rgb, Theme};

use sync::{Synced, Tag};
use theme::Sizes;

/// An output as the look needs it. The caller hands these over.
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
    /// What the client draws.
    Client(WindowId),
    /// An entry of the system menu, by its index.
    MenuEntry(usize),
    /// The system menu, but no entry of it.
    Menu,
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

pub struct RetroLook {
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
    /// The engine's settle rule, as the retro look shows it.
    hold: hold::Hold,
}

impl Default for RetroLook {
    fn default() -> Self {
        Self::new(Theme::default())
    }
}

impl std::fmt::Debug for RetroLook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetroLook")
            .field("theme", &self.theme)
            .finish_non_exhaustive()
    }
}

impl RetroLook {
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

    /// Measures text with the renderer's own measure, which the caller passes.
    #[must_use]
    pub fn with_measure(mut self, measure: Measure) -> Self {
        self.measure = measure;
        self.widths.borrow_mut().clear();
        self
    }

    /// What layout must know about this look on an output of `scale`.
    #[must_use]
    pub fn metrics(&self, scale: f32) -> LookMetrics {
        let size = Sizes::new(self.theme.font_size, scale);
        let logical = |px: i32| px as f32 / scale.max(0.01);
        let title = Insets {
            top: logical(size.caption + size.line),
            ..Insets::default()
        };
        let frame = |border: i32| FrameMetrics {
            border: logical(border),
            inner: title,
        };
        let mut metrics = LookMetrics::default();
        metrics.frames.insert(FrameKind::Normal, frame(size.border));
        metrics.frames.insert(FrameKind::Dialog, frame(size.border));
        metrics.frames.insert(FrameKind::Maximised, frame(0));
        for kind in [GroupKind::Tabs, GroupKind::Stack] {
            let slots = GroupInsets {
                insets: Insets::default(),
                per_slot: logical(size.slot),
            };
            metrics.groups.insert(kind, slots);
        }
        metrics.minimised = Size::new(logical(size.icon.0), logical(size.icon.1));
        // Room for the box of the menu, two buttons and a little of the title.
        metrics.min_content = Size::new(logical(5 * size.caption), 0.0);
        metrics
    }

    /// Makes `scene` show `input`. Returns how many nodes were written, added or removed.
    pub fn scene(&mut self, input: &Input<'_>, scene: &mut SceneGraph) -> u64 {
        // Measuring shapes the text; titles rarely change, so the widths are kept.
        if self.widths.borrow().len() > 4096 {
            self.widths.borrow_mut().clear();
        }
        let measure = |text: &str, font: &poise_scene::TextFont, size: f32| {
            let key = (text.to_string(), size.to_bits());
            if let Some(w) = self.widths.borrow().get(&key) {
                return *w;
            }
            let w = (self.measure)(text, font, size);
            self.widths.borrow_mut().insert(key, w);
            w
        };
        let has_picture = |s: SurfaceId| {
            let surface = scene.surfaces.get(s);
            surface.is_some_and(|s| s.live_buffer.is_some())
        };
        let tools = paint::Tools {
            theme: &self.theme,
            measure: &measure,
        };
        let wants = draw::wants(tools, input, &has_picture);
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
        // The engine's own answer, so that it and the look never differ.
        let node = match poise_input::hit_test_scene(scene, point)? {
            SceneHit::Surface(hit) => return hit.window_id.map(Target::Client),
            SceneHit::Shell { node_id, .. } => node_id,
        };
        let tag = self.synced.tag(node)?;
        // A part can be several pieces; its rect is all of them, as far as they are shown.
        let drawn = || {
            let order = scene.collect_paint_order();
            let same = order.iter().filter(|n| self.synced.tag(n.id) == Some(tag));
            same.filter_map(|n| match n.clip_rect {
                Some(clip) => clip.intersection(n.world_bounds),
                None => Some(n.world_bounds),
            })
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
