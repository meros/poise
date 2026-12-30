//! Drawing one thing in its place: a pane of glass, a line, a label, a tag.

use std::collections::BTreeMap;

use poise_math::{LinearRgba, Rect, SpringConfig, Squircle, Srgba};
use poise_scene::{
    Corner, Hold, Part, PartNode, SceneGraph, SceneNodeId, SceneNodeKind, TextFont, part_line,
    part_surface,
};
use poise_types::{GlassSurfaceKind, LayerEffects, Material, PartStyle, TextMeasure, WindowId};

use super::palette::{Paint, Tone};
use crate::reconciler::{remove_aux_node, set_node_rect, update_node_if_changed, write_part};

/// What is drawn of a window, for the nodes around it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) group: SceneNodeId,
    pub(crate) visible: bool,
    /// The size of its content where it goes.
    pub(crate) content: Rect,
    /// It has a border.
    pub(crate) framed: bool,
    /// How much shows of the window itself (`opacity`).
    pub(crate) opacity: f32,
    /// How much shows of the lines around the window.
    pub(crate) parts: f32,
}

/// How a node gets to its rect.
#[derive(Debug, Clone, Copy)]
pub(crate) enum How {
    Jump,
    Glide(SpringConfig),
    /// It follows the window whose group it is in. Its rect counts from those edges: `x` and `y`
    /// from the left and top one, the far ends from the right and bottom one.
    With(Hold),
    /// The same for a node in a group of its own in that window: the window is this one.
    Within(SceneNodeId, Hold),
}

impl From<Option<SpringConfig>> for How {
    fn from(spring: Option<SpringConfig>) -> Self {
        spring.map_or(Self::Jump, Self::Glide)
    }
}

/// The rect of what is `by` larger than the window edges it follows.
pub(super) const fn wider(by: f32) -> Rect {
    Rect::new(-by, -by, 2.0 * by, 2.0 * by)
}

/// One node: made when it is missing, written when it changed.
#[derive(Debug, Clone)]
pub(crate) struct Draw {
    kind: SceneNodeKind,
    rect: Rect,
    z: i32,
    opacity: f32,
    clip: Option<Squircle>,
    turn: f32,
    corner: Corner,
}

impl Draw {
    pub(crate) fn new(kind: SceneNodeKind, rect: Rect, z: i32) -> Self {
        Self {
            kind,
            rect,
            z,
            opacity: 1.0,
            clip: None,
            turn: 0.0,
            corner: Corner::Own,
        }
    }

    /// What a [`poise_types::PartStyle`] says of `rect`.
    pub(crate) fn part(part: PartNode, rect: Rect, z: i32) -> Self {
        Self::new(part.kind, rect, z)
            .opacity(part.opacity)
            .clip(part.clip)
    }

    pub(crate) fn solid(color: LinearRgba, rect: Rect, z: i32) -> Self {
        Self::new(SceneNodeKind::SolidRect { color }, rect, z)
    }

    /// A line `thickness` wide on the inside of `rect`.
    pub(crate) fn outline(color: LinearRgba, thickness: f32, rect: Rect, z: i32) -> Self {
        Self::new(
            SceneNodeKind::HaloOutline {
                color,
                thickness,
                rim_highlight: 0.0,
                heavy: None,
            },
            rect,
            z,
        )
    }

    pub(super) fn line((color, opacity): Paint, rect: Rect, z: i32) -> Self {
        Self::outline(color, 1.0, rect, z).opacity(opacity)
    }

    /// It is the title of `window`.
    pub(crate) fn naming(mut self, window: Option<WindowId>) -> Self {
        self.kind = self.kind.naming(window);
        self
    }

    pub(crate) const fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Round corners as circles are, for what is not a window.
    pub(crate) fn round(self, radius: f32) -> Self {
        self.clip((radius > 0.0).then(|| Squircle::new(radius, 2.0)))
    }

    /// Less of it shows, by the factor `part`.
    pub(super) const fn faded(mut self, part: f32) -> Self {
        self.opacity *= part;
        self
    }

    /// Turned by `angle` around its middle, in a window that it follows.
    pub(super) const fn turned(mut self, angle: f32) -> Self {
        self.turn = angle;
        self
    }

    pub(super) const fn clip(mut self, clip: Option<Squircle>) -> Self {
        self.clip = clip;
        self
    }

    /// The corners of the window it follows.
    pub(super) const fn corner(mut self, corner: Corner) -> Self {
        self.corner = corner;
        self
    }

    /// Put it under `parent`; its rect jumps, glides, or follows the window there.
    pub(crate) fn put(
        self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        slot: &mut Option<SceneNodeId>,
        visible: bool,
        how: impl Into<How>,
    ) -> SceneNodeId {
        let id = match *slot {
            Some(id) if scene.get(id).is_some() => id,
            _ => {
                let id = scene.add_node(parent, self.kind.clone(), self.rect);
                *slot = Some(id);
                id
            }
        };
        let shows = visible && self.opacity > 0.001;
        let (z, opacity, clip, kind) = (self.z, self.opacity, self.clip, self.kind);
        let how = how.into();
        let follows = match how {
            How::With(hold) => Some((parent, hold)),
            How::Within(window, hold) => Some((window, hold)),
            How::Jump | How::Glide(_) => None,
        };
        if let Some((window, hold)) = follows {
            let r = self.rect;
            let part = Part {
                by: [r.x, r.y, r.right(), r.bottom()],
                turn: self.turn,
                ..Part::new(hold, self.corner)
            };
            write_part(scene, (window, id), part, shows, z, opacity, clip, kind);
            return id;
        }
        update_node_if_changed(scene, id, shows, z, opacity, clip, kind);
        let (glides, spring) = match how {
            How::Glide(spring) => (true, spring),
            _ => (false, SpringConfig::snappy()),
        };
        set_node_rect(scene, id, self.rect, glides, spring);
        id
    }
}

/// What a pane or a tag is drawn with.
pub(super) struct Brush<'a> {
    pub(super) glass: &'a BTreeMap<String, LayerEffects>,
    pub(super) tone: Tone,
    /// How titles look, whose glass all else of glass has too.
    pub(super) title: PartStyle,
    pub(super) measure: Option<&'a dyn TextMeasure>,
}

impl Brush<'_> {
    #[allow(clippy::too_many_arguments)] // Where, what and how it moves: all of them differ.
    pub(super) fn pane(
        &self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        pane: &mut Pane,
        rect: Rect,
        radius: f32,
        z: i32,
        visible: bool,
        how: impl Into<How>,
    ) {
        let how = how.into();
        let radius = radius.min(rect.h * 0.5).min(rect.w * 0.5).max(0.0);
        let style = PartStyle {
            radius,
            ..self.title.clone()
        };
        let surface = part_surface(&style, self.title_glass(rect.h.min(rect.w)), rect);
        Draw::part(surface, rect, z).put(scene, parent, &mut pane.glass, visible, how);
        Draw::part(part_line(&style, rect), rect, z).put(
            scene,
            parent,
            &mut pane.rim,
            visible,
            how,
        );
    }

    /// The glass of titles, `short` at its smallest. None with `material none`: their fill alone.
    fn title_glass(&self, short: f32) -> Option<LayerEffects> {
        if self.title.material == Material::Plain {
            return None;
        }
        let named = self.title.glass(self.glass, short);
        named.or_else(|| {
            let own = glass_of(self.glass, &self.tone, short);
            Some(self.title.tint(own, short))
        })
    }

    /// The surface of a part in `rect`, and the line on its edge.
    #[allow(clippy::too_many_arguments)] // As `pane`.
    fn surface(
        &self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        pane: &mut Pane,
        style: &PartStyle,
        rect: Rect,
        z: i32,
        visible: bool,
        how: How,
    ) {
        let short = rect.h.min(rect.w);
        let glass = match style.material {
            Material::Titles => self.title_glass(short).map(|g| style.tint(g, short)),
            _ => style.glass(self.glass, short),
        };
        // As titles without glass are, unless it has a fill of its own.
        let as_titles = (glass.is_none() && style.material == Material::Titles && !style.tinted)
            .then(|| PartStyle {
                fill: self.title.fill,
                ..style.clone()
            });
        let surface = part_surface(as_titles.as_ref().unwrap_or(style), glass, rect);
        Draw::part(surface, rect, z).put(scene, parent, &mut pane.glass, visible, how);
        Draw::part(part_line(style, rect), rect, z).put(scene, parent, &mut pane.rim, visible, how);
    }

    pub(super) fn text_width(&self, text: &str, font: &TextFont, size: f32) -> f32 {
        self.measure
            .map_or(text.chars().count() as f32 * size * 0.55, |m| {
                m.text_width(text, font, size)
            })
            .ceil()
    }

    /// The words of a title, `size` pixels high.
    pub(super) fn label(
        text: &str,
        color: LinearRgba,
        (font, font_size): (&TextFont, f32),
        rect: Rect,
        z: i32,
    ) -> Draw {
        Draw::new(
            SceneNodeKind::TextLabel {
                text: text.to_string(),
                color,
                font_size,
                font: font.clone(),
                names: None,
            },
            rect,
            z,
        )
    }

    /// How wide a tag with these parts is.
    pub(super) fn tag_width(&self, style: &PartStyle, dot: bool, text: &str, more: &str) -> f32 {
        let size = style.font_size;
        let mut width = 2.0 * style.padding + self.text_width(text, &style.strong_font(), size);
        if dot {
            width += 16.0;
        }
        if !more.is_empty() {
            width += 8.0 + self.text_width(more, &style.plain_font(), size);
        }
        width
    }

    /// A tag 28 high in `rect`.
    #[allow(clippy::too_many_arguments)] // As `pane`.
    pub(super) fn tag(
        &self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        nodes: &mut TagNodes,
        style: &PartStyle,
        rect: Rect,
        (dot, text, more): (Option<LinearRgba>, &str, &str),
        z: i32,
        visible: bool,
        how: impl Into<How>,
    ) {
        let how = how.into();
        self.surface(scene, parent, &mut nodes.pane, style, rect, z, visible, how);
        let mut x = rect.x + style.padding;
        if let Some(color) = dot {
            let at = Rect::new(x, rect.y + (rect.h - 8.0) * 0.5, 8.0, 8.0);
            Draw::solid(color, at, z + 1).round(4.0).put(
                scene,
                parent,
                &mut nodes.dot,
                visible,
                how,
            );
            x += 16.0;
        } else {
            remove_aux_node(scene, &mut nodes.dot);
        }
        let ink = Srgba {
            a: 1.0,
            ..style.text
        };
        for (words, opacity, font, slot) in [
            (text, style.text.a, style.strong_font(), &mut nodes.text),
            (more, 0.6, style.plain_font(), &mut nodes.more),
        ] {
            if words.is_empty() {
                remove_aux_node(scene, slot);
                continue;
            }
            // One pixel to spare, so that rounding never cuts the last letter.
            let width = self.text_width(words, &font, style.font_size) + 1.0;
            let at = Rect::new(x, rect.y, width, rect.h);
            let kind = SceneNodeKind::TextLabel {
                text: words.to_string(),
                color: ink.to_linear(),
                font_size: style.font_size,
                font,
                names: None,
            };
            Draw::new(kind, at, z + 1)
                .opacity(opacity)
                .put(scene, parent, slot, visible, how);
            x += width + 7.0;
        }
    }
}

/// A piece of glass with the line on its edge.
#[derive(Debug, Clone, Default)]
pub(super) struct Pane {
    pub(super) glass: Option<SceneNodeId>,
    pub(super) rim: Option<SceneNodeId>,
}

/// A tag of glass: a dot, and one or two words.
#[derive(Debug, Clone, Default)]
pub(super) struct TagNodes {
    pub(super) pane: Pane,
    dot: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
    more: Option<SceneNodeId>,
}

pub(super) fn remove_pane(scene: &mut SceneGraph, pane: &mut Pane) {
    remove_aux_node(scene, &mut pane.glass);
    remove_aux_node(scene, &mut pane.rim);
}

pub(super) fn remove_tag(scene: &mut SceneGraph, tag: &mut TagNodes) {
    remove_pane(scene, &mut tag.pane);
    for slot in [&mut tag.dot, &mut tag.text, &mut tag.more] {
        remove_aux_node(scene, slot);
    }
}

/// A material as glass that is `height` high at its smallest.
pub(super) fn glass_of(
    config: &BTreeMap<String, LayerEffects>,
    tone: &Tone,
    height: f32,
) -> LayerEffects {
    let own = config
        .get("tab-strip")
        .filter(|fx| fx.has_backdrop_effect());
    let mut glass = own.cloned().unwrap_or_else(own_glass);
    if glass.fill_color == "none" || glass.fill_alpha <= 0.0 {
        // A panel paints its fill itself, as a key: here it is the fill.
        if glass.fill_key != "none" && glass.fill_key_alpha > 0.0 {
            glass.fill_color.clone_from(&glass.fill_key);
            glass.fill_alpha = glass.fill_key_alpha;
        } else {
            let [r, g, b] = [tone.glass.r, tone.glass.g, tone.glass.b]
                .map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8);
            glass.fill_color = format!("#{r:02x}{g:02x}{b:02x}");
            glass.fill_alpha = 0.56;
        }
    }
    glass.bezel = glass.bezel.min((height * 0.5 - 1.0).max(1.0));
    glass
}

/// The glass of titles in a config without any.
pub(super) fn own_glass() -> LayerEffects {
    LayerEffects {
        liquid_glass: true,
        surface: GlassSurfaceKind::Droplet,
        absorb: 0.0,
        bezel: 18.0,
        contact_angle: 85.0,
        dispersion: 0.012,
        frost: 0.35,
        frost_radius: 18.0,
        lensing: 0.05,
        mask_threshold: 0.4,
        photochromic: 0.89,
        reflect_blur: 0.07,
        reflection: 0.08,
        refraction: 1.56,
        samples: 8.0,
        shine: 4096.0,
        specular: 0.0,
        tail: 0.25,
        tail_length: 0.15,
        thickness: 84.0,
        ..LayerEffects::default()
    }
}
