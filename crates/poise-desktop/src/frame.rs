//! Frames: what one looks like to the layout, what it says, and what rules, users and the shell
//! set for one item.

use std::collections::BTreeMap;

use poise_math::{Rect, Size};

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
    /// A tile, or a window in a container that floats.
    #[default]
    Normal,
    /// It floats, and leaves its title bar to Poise. So do the two after it.
    Floating,
    /// A floating window that belongs to another one.
    Dialog,
    /// It floats, and fills the space that the panels leave.
    Maximised,
    /// A border and no title bar: the app has its own, or the user wants none.
    Plain,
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
    pub blur: Option<bool>,
    pub shadow: Option<bool>,
    /// In place of the look's radius.
    pub corner_radius: Option<f32>,
    /// How much the look dims the window while it has no focus, in place of its own amount.
    pub dim_inactive: Option<f32>,
    /// How much of the window shows, frame and shadow included; `None` is all of it.
    pub opacity: Option<f32>,
    pub badge: Option<Badge>,
}

/// A small sign in a corner of the window, or a dot in its slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Badge {
    pub text: String,
    /// Hue of its dot, in degrees, as in Oklch.
    pub hue: f32,
    /// It waits for the user.
    pub asks: bool,
}

/// What layout must know about a look. Plain data, made by the look for each output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LookMetrics {
    /// A kind that is missing has the frame of [`FrameKind::Normal`]; a dialog and a maximised
    /// window first that of [`FrameKind::Floating`], and a plain one only the border. Fullscreen
    /// and bare ones have none.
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
        let normal = self.frames.get(&FrameKind::Normal);
        let fallback = match kind {
            FrameKind::Fullscreen | FrameKind::Bare => None,
            FrameKind::Dialog | FrameKind::Maximised => {
                self.frames.get(&FrameKind::Floating).or(normal)
            }
            FrameKind::Plain => {
                return own.copied().unwrap_or(FrameMetrics {
                    border: normal.map_or(0.0, |f| f.border),
                    inner: Insets::default(),
                });
            }
            FrameKind::Normal | FrameKind::Floating => normal,
        };
        own.or(fallback).copied().unwrap_or_default()
    }

    /// Border width of a frame, on the edges that have one, in the window's own coordinates: a
    /// window that is shown at `zoom` has a border as wide on the screen as the others.
    #[must_use]
    pub fn border_width(&self, kind: FrameKind, style: &StyleOverrides, zoom: f32) -> f32 {
        let own = self.frame(kind).border;
        if kind == FrameKind::Fullscreen {
            return own.max(0.0) / zoom;
        }
        let width = style
            .border_width
            .unwrap_or(own)
            .max(style.min_border.unwrap_or(0.0));
        width.max(0.0) / zoom
    }

    /// Where the client draws inside of `outer`, both in the window's own coordinates. The frame
    /// keeps its size on the screen at any `zoom`. The only place that works this out.
    #[must_use]
    pub fn content_rect(
        &self,
        kind: FrameKind,
        style: &StyleOverrides,
        outer: Rect,
        zoom: f32,
    ) -> Rect {
        let border = self.border_width(kind, style, zoom);
        let inner = self.frame(kind).inner;
        Insets {
            left: border + inner.left / zoom,
            right: border + inner.right / zoom,
            top: border + inner.top / zoom,
            bottom: border + inner.bottom / zoom,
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
        assert_eq!(
            m.content_rect(FrameKind::Normal, &style, OUTER, 1.0),
            framed
        );
        assert_eq!(
            m.content_rect(FrameKind::Dialog, &style, OUTER, 1.0),
            framed
        );
        assert_eq!(m.content_rect(FrameKind::Bare, &style, OUTER, 1.0), OUTER);
        assert_eq!(
            m.content_rect(FrameKind::Fullscreen, &style, OUTER, 1.0),
            OUTER
        );
    }

    #[test]
    fn overrides_change_the_border_and_leave_the_title_bar() {
        let m = metrics();
        let mut style = StyleOverrides {
            border_width: Some(0.0),
            ..StyleOverrides::default()
        };
        let no_border = Rect::new(10.0, 38.0, 200.0, 82.0);
        assert_eq!(
            m.content_rect(FrameKind::Normal, &style, OUTER, 1.0),
            no_border
        );

        style.min_border = Some(3.0);
        assert_eq!(m.border_width(FrameKind::Normal, &style, 1.0), 3.0);
        assert_eq!(m.border_width(FrameKind::Bare, &style, 1.0), 3.0);
        assert_eq!(m.border_width(FrameKind::Fullscreen, &style, 1.0), 0.0);

        let content = m.content_rect(FrameKind::Normal, &style, OUTER, 1.0);
        assert_eq!(content, Rect::new(13.0, 41.0, 194.0, 76.0));
    }

    #[test]
    fn content_never_has_a_negative_size() {
        let tiny = Rect::new(0.0, 0.0, 3.0, 3.0);
        let content =
            metrics().content_rect(FrameKind::Normal, &StyleOverrides::default(), tiny, 1.0);
        assert_eq!((content.w, content.h), (0.0, 0.0));
    }

    #[test]
    fn a_plain_frame_is_the_border_alone_and_floats_may_differ_from_tiles() {
        let mut m = metrics();
        let style = StyleOverrides::default();
        let content = |m: &LookMetrics, kind| m.content_rect(kind, &style, OUTER, 1.0);
        let border = Rect::new(12.0, 22.0, 196.0, 96.0);
        assert_eq!(content(&m, FrameKind::Plain), border);

        // No bar on tiles, one on what floats.
        let bar = m.frame(FrameKind::Normal);
        m.frames.insert(FrameKind::Floating, bar);
        let tile = FrameMetrics {
            border: 2.0,
            inner: Insets::default(),
        };
        m.frames.insert(FrameKind::Normal, tile);
        assert_eq!(content(&m, FrameKind::Normal), border);
        assert_eq!(content(&m, FrameKind::Plain), border);
        let framed = Rect::new(12.0, 40.0, 196.0, 78.0);
        for kind in [FrameKind::Floating, FrameKind::Dialog, FrameKind::Maximised] {
            assert_eq!(content(&m, kind), framed);
        }
    }

    #[test]
    fn a_zoomed_frame_keeps_its_size_on_the_screen() {
        let m = metrics();
        let style = StyleOverrides::default();
        for zoom in [0.25, 0.5, 2.0, 3.0] {
            let content = m.content_rect(FrameKind::Normal, &style, OUTER, zoom);
            let near = |a: f32, b: f32| assert!((a * zoom - b).abs() < 0.01, "{a} at {zoom}");
            near(content.x - OUTER.x, 2.0);
            near(content.y - OUTER.y, 20.0);
            near(OUTER.bottom() - content.bottom(), 2.0);
        }
    }
}
