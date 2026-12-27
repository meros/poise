//! What a decoration means. The look draws it, the WM acts on it.

use poise_math::{Point, Rect};

use poise_types::WindowId;

use crate::ItemKey;

/// Marks the hit tags of frames ([`frame_tag`]). The highest bit is for the tags of a look.
const FRAME_TAG: u64 = 1 << 62;

/// The hit tag (`HitTag::Shell`) of everything that a look draws of the frame of `window`: its
/// border, its title bar and what is around them. So whose frame is at a point has one answer in
/// every look, and nothing falls through to what is below.
#[must_use]
pub const fn frame_tag(window: WindowId) -> u64 {
    debug_assert!(window.raw() < FRAME_TAG);
    FRAME_TAG | window.raw()
}

/// The window of a [`frame_tag`]; `None` for any other tag.
#[must_use]
pub const fn window_of_frame(tag: u64) -> Option<WindowId> {
    if tag >> 62 == 1 {
        Some(WindowId(tag & !FRAME_TAG))
    } else {
        None
    }
}

/// The user did something with a part of an item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub item: ItemKey,
    pub part: Part,
    pub pointer: PartPointer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    Title,
    Menu,
    Close,
    Minimise,
    Maximise,
    Edge(ResizeEdge),
    Slot(ItemKey),
    Icon,
}

impl Part {
    #[must_use]
    pub const fn kind(self) -> PartKind {
        match self {
            Self::Title => PartKind::Title,
            Self::Menu => PartKind::Menu,
            Self::Close => PartKind::Close,
            Self::Minimise => PartKind::Minimise,
            Self::Maximise => PartKind::Maximise,
            Self::Edge(_) => PartKind::Edge,
            Self::Slot(_) => PartKind::Slot,
            Self::Icon => PartKind::Icon,
        }
    }
}

/// An edge or a corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// A [`Part`] without saying which edge or slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum PartKind {
    Title,
    Menu,
    Close,
    Minimise,
    Maximise,
    Edge,
    Slot,
    Icon,
}

/// Parts that the WM acts on for an item, so that a look draws no dead button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PartSet(u8);

impl PartSet {
    pub const EMPTY: Self = Self(0);

    #[must_use]
    pub const fn with(self, part: PartKind) -> Self {
        Self(self.0 | (1 << part as u8))
    }

    #[must_use]
    pub const fn contains(self, part: PartKind) -> bool {
        (self.0 & (1 << part as u8)) != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartPointer {
    pub action: PointerAction,
    /// Linux button code, such as `BTN_LEFT`.
    pub button: u32,
    pub modifiers: Modifiers,
    pub position: Point,
    /// Where the part was drawn.
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction {
    Press,
    Drag,
    Release,
    DoubleClick,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
}
