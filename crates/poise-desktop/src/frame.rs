//! Frames: what one looks like to the layout, what it says, and what rules, users and the shell
//! set for one item.

use std::collections::BTreeMap;

use poise_math::{Oklch, Rect, Size};
use poise_shell::Edges;

use crate::{GroupKind, PartSet};

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub kind: FrameKind,
    pub label: String,
    /// What the WM acts on for this item.
    pub parts: PartSet,
    pub style: StyleOverrides,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrameKind {
    #[default]
    Normal,
    /// A floating window that belongs to another one.
    Dialog,
    Maximised,
    /// Covers its output alone.
    Fullscreen,
    /// The user wants no frame.
    Bare,
}

/// What is set for one item and differs from the theme. Layout and look read the same value. A
/// look may clamp or ignore what does not change the layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StyleOverrides {
    /// In place of [`FrameMetrics::border`].
    pub border_width: Option<f32>,
    /// The border is at least this wide, also where a rule takes the frame or the border away.
    /// Only fullscreen comes before it.
    pub min_border: Option<f32>,
    /// Edges without a border.
    pub hidden_edges: Edges,
    pub blur: Option<bool>,
    pub shadow: Option<bool>,
    /// Colour of the border, in place of the theme's.
    pub accent: Option<Oklch>,
    pub halo: Option<Halo>,
    pub badge: Option<Badge>,
    /// A short glow around the item that fades away.
    pub pulse: Option<Pulse>,
    /// Draw above everything that is not raised, such as the veil of a spotlight. Nothing that is
    /// fullscreen is raised.
    pub raise: bool,
    /// The one of several windows that is picked when the user lets go, as in an overview.
    pub chosen: bool,
}

/// A soft glow behind the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Halo {
    pub color: Oklch,
    /// How far it reaches outside of the frame, in logical pixels.
    pub expand: f32,
    pub opacity: f32,
    pub rim: Option<Rim>,
}

/// A line on the frame that stands out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rim {
    pub color: Oklch,
    pub thickness: f32,
    pub highlight: f32,
}

/// A small sign in a corner of the window, or a dot in its slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Badge {
    pub text: String,
    /// sRGB.
    pub fill: [u8; 3],
    pub dot: Oklch,
    /// It waits for the user.
    pub asks: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pulse {
    pub color: Oklch,
    /// From 0 to 1.
    pub intensity: f32,
}

/// What layout must know about a look. Plain data, made by the look for each output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LookMetrics {
    /// A kind that is missing has no frame when it is fullscreen or bare, and else the frame of
    /// [`FrameKind::Normal`].
    pub frames: BTreeMap<FrameKind, FrameMetrics>,
    pub groups: BTreeMap<GroupKind, GroupInsets>,
    pub minimised: Size,
    /// The smallest content that the look can draw a frame around.
    pub min_content: Size,
}

/// Space that a frame takes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameMetrics {
    /// On every edge. This is what [`StyleOverrides::border_width`] replaces.
    pub border: f32,
    /// Inside of the border, such as a title bar at the top.
    pub inner: Insets,
}

/// Space that the titles of a group take at the top: `insets`, and `per_slot` for each row.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GroupInsets {
    pub insets: Insets,
    pub per_slot: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Insets {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Insets {
    #[must_use]
    pub fn apply(self, rect: Rect) -> Rect {
        Rect::new(
            rect.x + self.left,
            rect.y + self.top,
            (rect.w - (self.left + self.right)).max(0.0),
            (rect.h - (self.top + self.bottom)).max(0.0),
        )
    }
}

impl LookMetrics {
    /// The space that frames of `kind` take without any override.
    #[must_use]
    pub fn frame(&self, kind: FrameKind) -> FrameMetrics {
        let own = self.frames.get(&kind);
        let fallback = match kind {
            FrameKind::Fullscreen | FrameKind::Bare => None,
            _ => self.frames.get(&FrameKind::Normal),
        };
        own.or(fallback).copied().unwrap_or_default()
    }

    /// Border width of a frame, on the edges that have one.
    #[must_use]
    pub fn border_width(&self, kind: FrameKind, style: &StyleOverrides) -> f32 {
        let own = self.frame(kind).border;
        if kind == FrameKind::Fullscreen {
            return own.max(0.0);
        }
        style
            .border_width
            .unwrap_or(own)
            .max(style.min_border.unwrap_or(0.0))
            .max(0.0)
    }

    /// Where the client draws inside of `outer`. The only place that works this out.
    #[must_use]
    pub fn content_rect(&self, kind: FrameKind, style: &StyleOverrides, outer: Rect) -> Rect {
        let border = self.border_width(kind, style);
        let on = |hidden: bool| if hidden { 0.0 } else { border };
        let hidden = style.hidden_edges;
        let inner = self.frame(kind).inner;
        Insets {
            left: on(hidden.left) + inner.left,
            right: on(hidden.right) + inner.right,
            top: on(hidden.top) + inner.top,
            bottom: on(hidden.bottom) + inner.bottom,
        }
        .apply(outer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTER: Rect = Rect::new(10.0, 20.0, 200.0, 100.0);

    fn metrics() -> LookMetrics {
        let mut metrics = LookMetrics::default();
        let title_bar = FrameMetrics {
            border: 2.0,
            inner: Insets {
                top: 18.0,
                ..Insets::default()
            },
        };
        metrics.frames.insert(FrameKind::Normal, title_bar);
        metrics
    }

    #[test]
    fn a_missing_kind_has_the_normal_frame_or_none() {
        let m = metrics();
        let style = StyleOverrides::default();
        let framed = Rect::new(12.0, 40.0, 196.0, 78.0);
        assert_eq!(m.content_rect(FrameKind::Normal, &style, OUTER), framed);
        assert_eq!(m.content_rect(FrameKind::Dialog, &style, OUTER), framed);
        assert_eq!(m.content_rect(FrameKind::Bare, &style, OUTER), OUTER);
        assert_eq!(m.content_rect(FrameKind::Fullscreen, &style, OUTER), OUTER);
    }

    #[test]
    fn overrides_change_the_border_and_leave_the_title_bar() {
        let m = metrics();
        let mut style = StyleOverrides {
            border_width: Some(0.0),
            ..StyleOverrides::default()
        };
        let no_border = Rect::new(10.0, 38.0, 200.0, 82.0);
        assert_eq!(m.content_rect(FrameKind::Normal, &style, OUTER), no_border);

        style.min_border = Some(3.0);
        assert_eq!(m.border_width(FrameKind::Normal, &style), 3.0);
        assert_eq!(m.border_width(FrameKind::Bare, &style), 3.0);
        assert_eq!(m.border_width(FrameKind::Fullscreen, &style), 0.0);

        style.hidden_edges.left = true;
        let content = m.content_rect(FrameKind::Normal, &style, OUTER);
        assert_eq!(content, Rect::new(10.0, 41.0, 197.0, 76.0));
    }

    #[test]
    fn content_never_has_a_negative_size() {
        let tiny = Rect::new(0.0, 0.0, 3.0, 3.0);
        let content = metrics().content_rect(FrameKind::Normal, &StyleOverrides::default(), tiny);
        assert_eq!((content.w, content.h), (0.0, 0.0));
    }
}
