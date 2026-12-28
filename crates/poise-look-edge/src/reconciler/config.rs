//! What the config says about the look, and the borders and titles that follow from it.

use std::sync::Arc;

use poise_desktop::{FrameKind, FrameMetrics, GroupInsets, GroupKind, Insets, LookMetrics};
use poise_math::{LinearRgba, Oklch, SpringConfig, Squircle};
use poise_types::{FontDescription, MotionTime, PartStyles, TextMeasure, TitleBars, WindowBlur};

use crate::edge::{self, EdgeStyle};

/// Sway's default font, `monospace 10`, is 10 points: this many pixels.
const SWAY_DEFAULT_FONT_PX: f32 = 10.0 * 96.0 / 72.0;

/// Visual tuning for `SceneReconciler`.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    pub spring: SpringConfig,
    pub border_width: f32,
    pub corner_radius: f32,
    /// Superellipse exponent of window corners (`2.0` is a circular arc, as in SwayFX).
    pub corner_exponent: f32,
    pub focused_border: Oklch,
    pub blur: WindowBlur,
    pub background_color: LinearRgba,
    pub animate_layout: bool,
    /// Base duration in milliseconds for open/close and resize crossfade transitions
    /// (matches SwayFX `animation_duration_ms`, default `250.0`).
    pub animation_duration_ms: f32,
    /// Starting/ending scale factor for tiled & floating window open/close animations
    /// (tabbed/stacked windows always fade without scaling; default `0.92`).
    pub open_scale: f32,
    /// How long a new window without a buffer (one that came back after a live switch) may wait
    /// for one before it is drawn, and how long a resized window's cross-fade waits for its new
    /// buffer. The layout itself waits for the engine's transactions ([`crate::settle`]). `0`
    /// draws new windows at once, as scene-only callers expect; the compositor uses
    /// [`crate::settle::SETTLE_TIMEOUT_MS`].
    pub settle_timeout_ms: u64,
    /// The `client.*` colours and the title paddings of the config. `None` keeps the look's own.
    pub titles: Option<TitleBars>,
    /// The configured font of titles (sway's `font`), which also makes them higher when it needs
    /// it.
    pub font: Option<FontDescription>,
    /// How the renderer measures text. Without it the font counts for no height.
    pub text_measure: Option<Arc<dyn TextMeasure>>,
    /// What the config says about titles and shadows ([`crate::edge`]).
    pub edge: EdgeStyle,
    /// `poise_style`.
    pub parts: PartStyles,
}

/// Every field counts, so that a change of the config always draws anew; the measure counts by
/// identity, as it has no value to compare. A new field fails to compile here until it is added.
impl PartialEq for ReconcilerConfig {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            spring,
            border_width,
            corner_radius,
            corner_exponent,
            focused_border,
            blur,
            background_color,
            animate_layout,
            animation_duration_ms,
            open_scale,
            settle_timeout_ms,
            titles,
            font,
            text_measure,
            edge,
            parts,
        } = self;
        let same_measure = match (text_measure, &other.text_measure) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        same_measure
            && *spring == other.spring
            && *border_width == other.border_width
            && *corner_radius == other.corner_radius
            && *corner_exponent == other.corner_exponent
            && *focused_border == other.focused_border
            && *blur == other.blur
            && *background_color == other.background_color
            && *animate_layout == other.animate_layout
            && *animation_duration_ms == other.animation_duration_ms
            && *open_scale == other.open_scale
            && *settle_timeout_ms == other.settle_timeout_ms
            && *titles == other.titles
            && *font == other.font
            && *edge == other.edge
            && *parts == other.parts
    }
}

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            spring: SpringConfig::snappy(),
            border_width: 2.0,
            corner_radius: 0.0,
            corner_exponent: Squircle::smooth(0.0).exponent,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            blur: WindowBlur::default(),
            background_color: LinearRgba::new(0.025, 0.03, 0.045, 1.0),
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            settle_timeout_ms: 0,
            titles: None,
            font: None,
            text_measure: None,
            edge: EdgeStyle::default(),
            parts: PartStyles::default(),
        }
    }
}

impl ReconcilerConfig {
    pub(crate) fn window_corner(&self, radius: f32) -> Squircle {
        Squircle::new(radius, self.corner_exponent)
    }

    /// Whether windows and workspaces glide to their places (`animation move`).
    #[must_use]
    pub fn moves(&self) -> bool {
        let moving = self.edge.settings.animation.moving;
        self.animate_layout && moving.is_none_or(|t| t.0 > 0.0)
    }

    /// A time of `animation`, else `other`; 0 when nothing moves at all.
    fn time(&self, set: Option<MotionTime>, other: f32) -> f32 {
        if !self.animate_layout || self.animation_duration_ms <= 0.0 {
            return 0.0;
        }
        set.map_or(other, |t| t.0)
    }

    pub(super) fn open_ms(&self) -> f32 {
        self.time(
            self.edge.settings.animation.open,
            self.animation_duration_ms,
        )
    }

    /// Windows take 300 ms to open and 200 to close.
    pub(super) fn close_ms(&self) -> f32 {
        let other = self.animation_duration_ms * (2.0 / 3.0);
        self.time(self.edge.settings.animation.close, other)
    }

    /// How long a ring, the fill of a tab and the dimming take to change.
    pub(crate) fn ring_ms(&self) -> f32 {
        self.time(self.edge.settings.animation.ring, edge::STATE_MS)
    }

    /// The size in pixels of the configured font, or of sway's default one.
    #[must_use]
    pub fn title_font_px(&self) -> f32 {
        self.font
            .as_ref()
            .and_then(FontDescription::size_px)
            .unwrap_or(SWAY_DEFAULT_FONT_PX)
    }

    /// What decides [`Self::metrics`]: when it is the same, so are they.
    pub(super) fn metrics_key(&self) -> MetricsKey {
        MetricsKey {
            border_width: self.border_width,
            titles: self.titles,
            font: self.font.clone(),
            edge: self.edge,
            measure: self
                .text_measure
                .as_ref()
                .map(|m| Arc::as_ptr(m).cast::<()>() as usize),
        }
    }

    /// What layout must know about this look: a border on every edge, a title bar on what
    /// floats, and one row of titles per group. The same on every output, as sway's font height is.
    #[must_use]
    pub fn metrics(&self) -> LookMetrics {
        let mut metrics = LookMetrics::default();
        let frame = FrameMetrics {
            border: self.border_width,
            inner: Insets::default(),
        };
        metrics.frames.insert(FrameKind::Normal, frame);
        // Tiles have no title bar, and that of a floating window is as high as the tab strip.
        let floating = FrameMetrics {
            inner: Insets {
                top: edge::bar_height(self),
                ..Insets::default()
            },
            ..frame
        };
        metrics.frames.insert(FrameKind::Floating, floating);
        let titles = GroupInsets {
            insets: Insets::default(),
            per_slot: edge::row_height(self),
        };
        metrics.groups.insert(GroupKind::Tabs, titles);
        metrics.groups.insert(GroupKind::Stack, titles);
        metrics
    }
}

/// The config values that [`ReconcilerConfig::metrics`] depends on.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct MetricsKey {
    border_width: f32,
    titles: Option<TitleBars>,
    font: Option<FontDescription>,
    edge: EdgeStyle,
    /// Which measure, by address.
    measure: Option<usize>,
}
