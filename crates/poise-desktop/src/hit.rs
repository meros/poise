//! What a decoration means. The look draws it, the WM acts on it.

use poise_types::WindowId;

use crate::{GroupId, ItemKey};

/// Marks the hit tags of frames ([`frame_tag`]). The highest bit marks a slot ([`slot_tag`]).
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

const SLOT_TAG: u64 = 1 << 63;

/// The hit tag of the title of `item` in `group`. Bit 62 says that `item` is a window, bits 31 to
/// 61 are the group and bits 0 to 30 the window or the inner group. Ids are counters that never come
/// near 2^31 in one session.
#[must_use]
pub const fn slot_tag(group: GroupId, item: ItemKey) -> u64 {
    const MASK: u64 = (1 << 31) - 1;
    let (leaf, child) = match item {
        ItemKey::Window(w) => (1, w.raw()),
        ItemKey::Group(g) => (0, g.raw()),
    };
    debug_assert!(group.raw() <= MASK && child <= MASK);
    SLOT_TAG | (leaf << 62) | ((group.raw() & MASK) << 31) | (child & MASK)
}

/// The group and the slot of a [`slot_tag`]; `None` for any other tag.
#[must_use]
pub const fn slot_of_tag(tag: u64) -> Option<(GroupId, ItemKey)> {
    const MASK: u64 = (1 << 31) - 1;
    if tag & SLOT_TAG == 0 {
        return None;
    }
    let child = tag & MASK;
    let item = if tag & (1 << 62) != 0 {
        ItemKey::Window(WindowId(child))
    } else {
        ItemKey::Group(GroupId(child))
    };
    Some((GroupId((tag >> 31) & MASK), item))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A slot's tag turns back into its group and slot, and no other tag does.
    #[test]
    fn slot_tags_round_trip() {
        const MOST: u64 = (1 << 31) - 1;
        for (group, item) in [
            (GroupId(7), ItemKey::Window(WindowId(42))),
            (GroupId(1), ItemKey::Group(GroupId(3))),
            (GroupId(MOST), ItemKey::Window(WindowId(MOST))),
        ] {
            let tag = slot_tag(group, item);
            assert_eq!(slot_of_tag(tag), Some((group, item)));
            assert_eq!(window_of_frame(tag), None);
        }
        assert_eq!(slot_of_tag(frame_tag(WindowId(5))), None);
    }
}
