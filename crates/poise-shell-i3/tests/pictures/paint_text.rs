//! What a frame shows, as text: one line for each part, from the bottom up.
//!
//! A line holds what is drawn and nothing else. Lengths have two digits after the point, colours are
//! those of the screen in full (`#rrggbbaa`), and a surface has the title of its window. There are no
//! ids, and no note of who takes a click. Parts that do not touch each other have no order that can be
//! seen: they stand from the top left to the bottom right, in whatever order they were made.

use std::collections::BTreeMap;
use std::fmt::{Display, Write as _};

use poise_math::{LinearRgba, Rect, Squircle, Srgba};
use poise_scene::{CrossfadeParams, HeavySides, ResolvedNode, RoundedRect, SceneNodeKind, ViewCut};
use poise_types::{FontFamily, LayerEffects, SurfaceId, TextFont, TextRender, WindowBlur};
use serde::Serialize;
use serde_json::Value;

use crate::rig::Shown;

/// `0.1 + 0.2` as `0.3`, and no `-0`.
fn n(v: f32) -> String {
    let rounded = (f64::from(v) * 100.0).round() / 100.0;
    format!("{}", rounded + 0.0)
}

fn rect(r: Rect) -> String {
    format!("{},{} {}x{}", n(r.x), n(r.y), n(r.w), n(r.h))
}

fn four(v: [f32; 4]) -> String {
    v.map(n).join("/")
}

fn srgb(c: Srgba) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b, a) = (byte(c.r), byte(c.g), byte(c.b), byte(c.a));
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}

fn color(c: LinearRgba) -> String {
    srgb(c.to_srgba())
}

fn squircle(s: Squircle) -> String {
    let Squircle {
        radius,
        exponent,
        past,
    } = s;
    let mut out = format!("{}^{}", n(radius), n(exponent));
    if past != [0.0, 0.0] {
        write!(out, " past {}/{}", n(past[0]), n(past[1])).unwrap();
    }
    out
}

/// The settings in `of` that are not the usual ones. They are factors, so they stand in full.
fn settings<T: Serialize + Default>(of: &T) -> String {
    let fields = |of: &T| match serde_json::to_value(of).expect("json") {
        Value::Object(fields) => fields,
        other => panic!("{other} has no fields"),
    };
    let usual = fields(&T::default());
    let own = fields(of).into_iter().filter(|(k, v)| usual[k] != *v);
    let text = |(k, v): (String, Value)| match v.as_f64() {
        Some(number) => format!("{k}={}", number as f32),
        None => format!("{k}={v}"),
    };
    own.map(text).collect::<Vec<_>>().join(" ")
}

struct Names<'a>(&'a BTreeMap<SurfaceId, String>);

impl Names<'_> {
    fn of(&self, surface: SurfaceId) -> String {
        format!("{:?}", self.0.get(&surface).expect("a window's"))
    }

    /// What is drawn, without where. Every field is named, so that a new one is thought of here.
    fn kind(&self, kind: &SceneNodeKind) -> Option<String> {
        Some(match kind {
            SceneNodeKind::Root | SceneNodeKind::Group { .. } => return None,
            SceneNodeKind::SurfaceInstance {
                surface,
                window: _,
                use_frozen_snapshot,
            } => {
                let old = if *use_frozen_snapshot { " frozen" } else { "" };
                format!("window {}{old}", self.of(*surface))
            }
            SceneNodeKind::CrossfadeSurface {
                surface,
                window: _,
                params,
            } => {
                let CrossfadeParams {
                    old_buffer,
                    old_src_rect: _,
                    old_logical_size: (w, h),
                    blend,
                } = **params;
                let old = (old_buffer.width, old_buffer.height);
                format!(
                    "crossfade {} {} from {}x{} of {old:?}",
                    self.of(*surface),
                    n(blend),
                    n(w),
                    n(h)
                )
            }
            SceneNodeKind::LayerSurface { surface, namespace } => {
                format!("panel {} {namespace:?}", self.of(*surface))
            }
            SceneNodeKind::CloneNode {
                source,
                window: _,
                prefer_mipmapped,
                cut,
            } => {
                let small = if *prefer_mipmapped { " small" } else { "" };
                let mut out = format!("copy of {}{small}", self.of(*source));
                if let Some(ViewCut { full, rounded }) = cut.as_deref() {
                    write!(out, " cut from {}", rect(*full)).unwrap();
                    if let Some(RoundedRect { rect: r, radii }) = rounded {
                        write!(out, " round {} in {}", four(*radii), rect(*r)).unwrap();
                    }
                }
                out
            }
            SceneNodeKind::SolidRect { color: c } => format!("solid {}", color(*c)),
            SceneNodeKind::Wallpaper => "wallpaper".into(),
            SceneNodeKind::HaloOutline {
                color: c,
                thickness,
                rim_highlight,
                heavy,
            } => {
                let mut out = format!("outline {} {}", color(*c), n(*thickness));
                if *rim_highlight != 0.0 {
                    write!(out, " rim {}", n(*rim_highlight)).unwrap();
                }
                if let Some(HeavySides { by, color: c }) = heavy.as_deref() {
                    write!(out, " heavy {} by {}", color(*c), four(*by)).unwrap();
                }
                out
            }
            SceneNodeKind::BackdropBlur {
                surface,
                blur,
                xray,
            } => {
                let xray = if *xray { " xray" } else { "" };
                let blur = settings::<WindowBlur>(blur);
                format!("blur below {}{xray} {blur}", self.of(*surface))
            }
            SceneNodeKind::WindowShadow {
                color: c,
                blur_radius,
                offset: [x, y],
            } => format!(
                "shadow {} {} off {},{}",
                srgb(*c),
                n(*blur_radius),
                n(*x),
                n(*y)
            ),
            SceneNodeKind::LiquidGlassRect {
                material,
                radii,
                feather,
            } => format!(
                "glass round {} feather {} {}",
                four(*radii),
                n(*feather),
                settings::<LayerEffects>(material)
            ),
            SceneNodeKind::TabSlot {
                container: _,
                child: _,
                window: _,
                is_leaf: _,
                active: _,
                focused: _,
                color: c,
            } => format!("tab {}", color(*c)),
            SceneNodeKind::TextLabel {
                text,
                color: c,
                font_size,
                font,
                names: _,
            } => {
                let TextFont {
                    family,
                    weight,
                    render,
                } = font;
                let mut out = format!("text {text:?} {} {}px", color(*c), n(*font_size));
                if let Some(weight) = weight {
                    write!(out, " weight {weight}").unwrap();
                }
                if *family != FontFamily::default() {
                    write!(out, " {family:?}").unwrap();
                }
                if *render != TextRender::default() {
                    write!(out, " {render:?}").unwrap();
                }
                out
            }
        })
    }
}

/// Nothing of it is seen, whatever lies above.
fn is_clear(node: &ResolvedNode) -> bool {
    let alpha = match &node.kind {
        SceneNodeKind::SolidRect { color }
        | SceneNodeKind::TabSlot { color, .. }
        | SceneNodeKind::TextLabel { color, .. }
        | SceneNodeKind::HaloOutline {
            color, heavy: None, ..
        } => color.a,
        SceneNodeKind::WindowShadow { color, .. } => color.a,
        _ => 1.0,
    };
    alpha * node.opacity < 0.5 / 255.0
}

/// A part, and where on the screen it can be seen.
struct Part {
    line: String,
    seen: Rect,
    /// It also draws what is around it below: everything before it stays before it.
    reads_below: bool,
}

impl Part {
    fn new(node: &ResolvedNode, names: &Names, screen: Rect) -> Option<Self> {
        let what = names.kind(&node.kind)?;
        let mut seen = node.world_bounds.intersection(screen)?;
        for clip in [node.clip_rect, node.only_output].into_iter().flatten() {
            seen = seen.intersection(clip)?;
        }
        if seen.is_empty() || is_clear(node) {
            return None;
        }
        let mut line = format!("{what} at {}", rect(node.world_bounds));
        let mut add = |name: &str, value: &dyn Display| {
            write!(line, ", {name} {value}").unwrap();
        };
        if node.surface_bounds != node.world_bounds {
            add("drawn in", &rect(node.surface_bounds));
        }
        // A label, an outline and the like have it in their own numbers.
        if node.surface_id().is_some() {
            let (x, y) = node.world_transform.approx_2d_scale();
            if (x, y) != (1.0, 1.0) {
                add("scale", &format!("{}x{}", n(x), n(y)));
            }
            let size = node.buffer.map(|b| (b.width as f32, b.height as f32));
            let size = size.map(|(w, h)| Rect::new(0.0, 0.0, w, h));
            if let Some(part) = node.src_rect.filter(|r| Some(*r) != size) {
                add("part", &rect(part));
            }
            if size.is_none() {
                add("without a picture", &"");
            }
        }
        if !node.world_transform.is_axis_aligned_2d() {
            add("turned", &format!("{:?}", node.world_transform));
        }
        if node.opacity < 1.0 {
            add("opacity", &n(node.opacity));
        }
        if node.desaturation > 0.0 {
            add("grey", &n(node.desaturation));
        }
        if let Some(clip) = node.clip {
            add("corners", &squircle(clip));
        }
        if let Some(clip) = node.clip_rect.filter(|c| *c != node.world_bounds) {
            // What is left of it: how far beyond the part the clip goes is not seen.
            let left = clip.intersection(node.world_bounds);
            if left != Some(node.world_bounds) {
                add("only in", &rect(left.unwrap_or(Rect::ZERO)));
            }
        }
        if node.content_below > 0.0 {
            add("content below", &n(node.content_below));
        }
        if let Some(glass) = &node.glass {
            add("glass", &format!("{glass:?}"));
        }
        let reads_below = matches!(
            node.kind,
            SceneNodeKind::BackdropBlur { .. } | SceneNodeKind::LiquidGlassRect { .. }
        );
        Some(Self {
            line,
            seen,
            reads_below,
        })
    }

    /// Whether the order of the two can be seen.
    fn meets(&self, other: &Self) -> bool {
        self.reads_below || other.reads_below || self.seen.expand(1.0).intersects(other.seen)
    }
}

/// All that `shown` shows on `screen`.
pub fn paint_text(shown: &Shown, screen: Rect) -> String {
    let names = Names(&shown.names);
    let paint = shown.scene.collect_paint_order();
    let parts = paint.iter().filter_map(|n| Part::new(n, &names, screen));
    let mut parts: Vec<Part> = parts.collect();
    let mut out = String::new();
    while !parts.is_empty() {
        let is_free = |&at: &usize| !parts[..at].iter().any(|below| below.meets(&parts[at]));
        let first = (0..parts.len()).filter(is_free).min_by(|&a, &b| {
            let (a, b) = (&parts[a], &parts[b]);
            let by_place = (a.seen.y.total_cmp(&b.seen.y)).then(a.seen.x.total_cmp(&b.seen.x));
            by_place.then_with(|| a.line.cmp(&b.line))
        });
        // The lowest one is always free.
        out += &parts.remove(first.expect("one is free")).line;
        out.push('\n');
    }
    out
}
