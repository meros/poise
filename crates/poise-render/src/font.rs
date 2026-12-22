//! Real vector HiDPI typography powered by `cosmic-text` + `swash` with a dynamic
//! shelf-packed GPU glyph atlas texture.
//!
//! Two font sources ([`FontSource`]):
//!
//! - **Embedded**: `Inter Regular` and `Inter Bold` 3.019 (SIL OFL 1.1), compiled in. The
//!   default, and what every test and golden frame uses, so `nix flake check` and `llvmpipe`
//!   goldens never depend on the host's fonts. Bold is there so tests can exercise weights.
//! - **System**: the fonts fontconfig's configuration names (read by `fontdb`, no libfontconfig),
//!   plus Inter as the last resort, with per-glyph fallback to colour emoji and CJK fonts. The
//!   compositor selects it at startup with [`configure_fonts`]; the database loads on a helper
//!   thread while the backend starts.
//!
//! The family, weight, style and size come from a [`FontDescription`] (sway's `font` directive).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};

use cosmic_text::fontdb::{Database, Source};
use cosmic_text::{
    Attrs, Buffer, CacheKey, Fallback, Family, FontSystem, Metrics, PlatformFallback, Shaping,
    Style, SubpixelBin, SwashCache, SwashContent, Weight, Wrap,
};
use poise_types::{FontDescription, FontFamily, FontStyle, TextFont, TextMeasure, TextRender};
use unicode_script::Script;

/// Embedded SIL OFL 1.1 `Inter Regular` vector font bytes (deterministic, zero host dependency).
pub const EMBEDDED_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");

/// Embedded SIL OFL 1.1 `Inter Bold` 3.019 (the release's `Inter Desktop/Inter-Bold.otf`,
/// unmodified), for weights of 600 and up in the embedded source only.
pub const EMBEDDED_BOLD_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.otf");

/// Default dynamic shelf-packed glyph atlas width in pixels.
pub const DEFAULT_ATLAS_W: u32 = 1024;
/// Default dynamic shelf-packed glyph atlas height in pixels.
pub const DEFAULT_ATLAS_H: u32 = 1024;
/// Transparent pixel gutter between packed glyphs to prevent bilinear texture bleed.
const GLYPH_PAD: u32 = 1;

/// One laid-out vector glyph quad ready for batched GPU submission.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    /// Horizontal offset from the start of the text run in physical pixels.
    pub x: f32,
    /// Vertical offset from the top of the text run line box in physical pixels.
    pub y: f32,
    /// Width of the rasterized glyph quad in physical pixels.
    pub w: f32,
    /// Height of the rasterized glyph quad in physical pixels.
    pub h: f32,
    /// Normalized `(u0, v0, u_span, v_span)` inside the dynamic glyph atlas texture.
    pub uv: [f32; 4],
    /// `true` for a colour glyph (emoji): draw its texels, not the text colour.
    pub color: bool,
}

/// Dirty sub-rectangle of the RGBA8 glyph atlas pending upload to the GPU texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasDirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl AtlasDirtyRect {
    fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Shelf {
    y: u32,
    height: u32,
    next_x: u32,
}

#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    atlas_x: u32,
    atlas_y: u32,
    width: u32,
    height: u32,
    placement_left: i32,
    placement_top: i32,
    is_empty: bool,
    color: bool,
}

/// Where the atlas finds its fonts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FontSource {
    /// Inter only: deterministic, independent of the host. Tests and goldens use this.
    #[default]
    Embedded,
    /// The host's fontconfig fonts, Inter last, with emoji and CJK fallback per glyph.
    System,
}

/// The font source and the configured font for titles and tabs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FontSettings {
    pub source: FontSource,
    /// Sway's `font`; `None` is the source's sans-serif at the size each label asks for.
    pub description: Option<FontDescription>,
}

/// `(generation, settings)` every atlas built with [`GlyphAtlas::new`] follows.
static GLOBAL_SETTINGS: Mutex<(u64, Option<FontSettings>)> = Mutex::new((0, None));
/// The generation in [`GLOBAL_SETTINGS`], readable without the lock on every label drawn.
static GLOBAL_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Set the fonts every [`GlyphAtlas::new`] atlas uses, now and when they next lay out text.
/// With [`FontSource::System`] the system font database starts loading on a helper thread.
/// Nothing calls this in tests: they keep the embedded font.
pub fn configure_fonts(settings: FontSettings) {
    if settings.source == FontSource::System {
        preload_system_fonts();
    }
    let mut guard = GLOBAL_SETTINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.1.as_ref() != Some(&settings) {
        guard.0 += 1;
        guard.1 = Some(settings);
        GLOBAL_GENERATION.store(guard.0, Ordering::Release);
    }
}

/// Change the configured font (a config reload) and keep the source. Does nothing until
/// [`configure_fonts`] has run, so tests that reload configs keep the embedded font.
pub fn update_font_description(description: Option<FontDescription>) {
    let mut guard = GLOBAL_SETTINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (generation, settings) = &mut *guard;
    if let Some(settings) = settings
        && settings.description != description
    {
        settings.description = description;
        *generation += 1;
        GLOBAL_GENERATION.store(*generation, Ordering::Release);
    }
}

/// Fonts looks registered with [`register_font`], loaded into every font system built after.
static REGISTERED_FONTS: Mutex<Vec<Arc<[u8]>>> = Mutex::new(Vec::new());

/// Make a font file (TrueType or OpenType bytes) available to every atlas by its family name,
/// as [`FontFamily::Named`]. Atlases that follow [`configure_fonts`] pick it up when they next
/// lay out text; atlases built with fixed fonts see fonts registered before they were built.
/// Registering the same bytes again does nothing.
pub fn register_font(bytes: Arc<[u8]>) {
    {
        let mut fonts = REGISTERED_FONTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fonts.iter().any(|f| **f == *bytes) {
            return;
        }
        fonts.push(bytes);
    }
    let mut guard = GLOBAL_SETTINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.0 += 1;
    GLOBAL_GENERATION.store(guard.0, Ordering::Release);
}

/// Load the registered fonts into `db`.
fn load_registered_fonts(db: &mut Database) {
    let fonts = REGISTERED_FONTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for bytes in fonts.iter() {
        db.load_font_source(Source::Binary(Arc::new(Arc::clone(bytes))));
    }
}

fn global_settings() -> (u64, FontSettings) {
    let guard = GLOBAL_SETTINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (guard.0, guard.1.clone().unwrap_or_default())
}

/// Start loading the system font database on a helper thread (once per process). The first
/// layout with [`FontSource::System`] waits for it if it has not finished.
pub fn preload_system_fonts() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("poise-fonts".into())
            .spawn(|| {
                LazyLock::force(&SYSTEM_DATABASE);
            });
        if let Err(err) = spawned {
            tracing::warn!("could not start the font loading thread, loading on first use: {err}");
        }
    });
}

/// The host's fonts as fontconfig's configuration lists them, read once per process.
static SYSTEM_DATABASE: LazyLock<Database> = LazyLock::new(|| {
    let started = std::time::Instant::now();
    let mut db = Database::new();
    db.load_system_fonts();
    tracing::info!(
        faces = db.len(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "loaded system fonts"
    );
    db
});

/// Families tried, in order, when fontconfig's alias names no installed family.
const SANS_CANDIDATES: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "Cantarell",
    "Liberation Sans",
    "Roboto",
    "Ubuntu",
    "Inter",
];
const SERIF_CANDIDATES: &[&str] = &["Noto Serif", "DejaVu Serif", "Liberation Serif", "Inter"];
const MONO_CANDIDATES: &[&str] = &[
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Inter",
];

/// Common fallbacks: sans text fonts first, then colour emoji before the monochrome symbol fonts,
/// so 🎵 is drawn in colour and not as a `Noto Sans Symbols2` outline.
const COMMON_FALLBACK: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "FreeSans",
    "Noto Color Emoji",
    "Twemoji",
    "Twitter Color Emoji",
    "JoyPixels",
    "Apple Color Emoji",
    "Noto Emoji",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "FreeMono",
    "Noto Sans Symbols",
    "Noto Sans Symbols2",
    "Symbola",
    "Inter",
];

/// cosmic-text's Unix per-script lists (CJK by locale, and so on) with Poise's common list:
/// the configured families after the first, then [`COMMON_FALLBACK`].
struct PoiseFallback {
    common: Vec<&'static str>,
}

impl Fallback for PoiseFallback {
    fn common_fallback(&self) -> &[&'static str] {
        &self.common
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        &[]
    }

    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
        // cosmic-text picks the Han font by exact locale: `ja` and `ko`, not `ja-JP`.
        let locale = match locale.split('-').next() {
            Some("ja") => "ja",
            Some("ko") => "ko",
            _ => locale,
        };
        PlatformFallback.script_fallback(script, locale)
    }
}

/// Interned family names for fallback lists, which cosmic-text wants as `&'static str`. Only
/// configured families land here, so it grows with config reloads that name new families.
fn intern_family(name: &str) -> &'static str {
    static INTERNED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut list = INTERNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&found) = list.iter().find(|&&n| n == name) {
        return found;
    }
    let leaked: &'static str = Box::leak(name.to_string().into_boxed_str());
    list.push(leaked);
    leaked
}

/// The family, weight and style labels are shaped with, owned so `Attrs` can borrow it.
#[derive(Debug, Clone, PartialEq)]
enum FamilyChoice {
    SansSerif,
    Serif,
    Monospace,
    Named(String),
}

#[derive(Debug, Clone, PartialEq)]
struct TextStyle {
    family: FamilyChoice,
    weight: u16,
    style: FontStyle,
    /// Configured size in logical pixels, if the description gave one.
    size_px: Option<f32>,
}

impl TextStyle {
    const EMBEDDED_DEFAULT: Self = Self {
        family: FamilyChoice::SansSerif,
        weight: 400,
        style: FontStyle::Normal,
        size_px: None,
    };

    fn attrs(&self) -> Attrs<'_> {
        let family = match &self.family {
            FamilyChoice::SansSerif => Family::SansSerif,
            FamilyChoice::Serif => Family::Serif,
            FamilyChoice::Monospace => Family::Monospace,
            FamilyChoice::Named(name) => Family::Name(name),
        };
        let attrs = Attrs::new().family(family);
        if *self == Self::EMBEDDED_DEFAULT {
            // Exactly the attributes the goldens were drawn with.
            return attrs;
        }
        attrs.weight(Weight(self.weight)).style(match self.style {
            FontStyle::Normal => Style::Normal,
            FontStyle::Italic => Style::Italic,
            FontStyle::Oblique => Style::Oblique,
        })
    }
}

/// The attributes `font` is shaped with, given the configured `style`. The default font gives
/// exactly `style.attrs()`, so labels that ask for nothing look as before.
fn label_attrs<'a>(style: &'a TextStyle, font: &'a TextFont) -> Attrs<'a> {
    let family = match &font.family {
        FontFamily::Configured => {
            let attrs = style.attrs();
            return match font.weight {
                Some(w) => attrs.weight(Weight(w)),
                None => attrs,
            };
        }
        FontFamily::SansSerif => Family::SansSerif,
        FontFamily::Monospace => Family::Monospace,
        FontFamily::Named(name) => Family::Name(name),
    };
    Attrs::new()
        .family(family)
        .weight(Weight(font.weight.unwrap_or(400)))
}

fn generic_family(name: &str) -> Option<FamilyChoice> {
    match name.to_ascii_lowercase().as_str() {
        "sans" | "sans-serif" | "sans serif" | "system-ui" | "ui-sans-serif" => {
            Some(FamilyChoice::SansSerif)
        }
        "serif" | "ui-serif" => Some(FamilyChoice::Serif),
        "monospace" | "mono" | "ui-monospace" => Some(FamilyChoice::Monospace),
        _ => None,
    }
}

fn has_family(db: &Database, name: &str) -> bool {
    db.faces()
        .any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)))
}

/// The installed spelling of `name`, matched without regard to case as fontconfig does.
fn installed_family(db: &Database, name: &str) -> Option<String> {
    db.faces().find_map(|f| {
        f.families
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(n, _)| n.clone())
    })
}

/// Point a generic family at an installed one: keep fontconfig's choice if installed, else the
/// first installed candidate.
fn settle_generic(db: &Database, current: Option<String>, candidates: &[&str]) -> String {
    current
        .filter(|n| has_family(db, n))
        .or_else(|| {
            candidates
                .iter()
                .find(|c| has_family(db, c))
                .map(|c| (*c).to_string())
        })
        .unwrap_or_else(|| "Inter".to_string())
}

/// A `ll-CC` locale from `LC_ALL`, `LC_CTYPE` or `LANG` (`ja_JP.UTF-8` is `ja-JP`), for
/// cosmic-text's Han fallback; `en-US` when none is set.
fn system_locale() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
        .and_then(|v| {
            let base = v.split(['.', '@']).next()?.replace('_', "-");
            (!base.is_empty()).then_some(base)
        })
        .unwrap_or_else(|| "en-US".to_string())
}

/// Build the font system and label style for `settings`.
fn build_font_system(settings: &FontSettings) -> (FontSystem, TextStyle) {
    match settings.source {
        FontSource::Embedded => {
            let mut style = TextStyle::EMBEDDED_DEFAULT;
            if let Some(desc) = &settings.description {
                style.weight = desc.weight;
                style.style = desc.style;
                style.size_px = desc.size_px();
            }
            (build_embedded_font_system(), style)
        }
        FontSource::System => build_system_font_system(settings.description.as_ref()),
    }
}

fn build_system_font_system(desc: Option<&FontDescription>) -> (FontSystem, TextStyle) {
    let mut db = SYSTEM_DATABASE.clone();
    load_registered_fonts(&mut db);
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_FONT_BYTES)));

    // `Database` has no getters for its generic families, so re-resolve fontconfig's aliases
    // by asking which family a generic query names.
    let current = |db: &Database, f: Family<'_>| Some(db.family_name(&f).to_string());
    let sans = settle_generic(
        &db,
        current(&SYSTEM_DATABASE, Family::SansSerif),
        SANS_CANDIDATES,
    );
    let serif = settle_generic(
        &db,
        current(&SYSTEM_DATABASE, Family::Serif),
        SERIF_CANDIDATES,
    );
    let mono = settle_generic(
        &db,
        current(&SYSTEM_DATABASE, Family::Monospace),
        MONO_CANDIDATES,
    );
    db.set_sans_serif_family(sans);
    db.set_serif_family(serif);
    db.set_monospace_family(mono);

    let mut style = TextStyle {
        family: FamilyChoice::SansSerif,
        weight: 400,
        style: FontStyle::Normal,
        size_px: None,
    };
    let mut extra: Vec<&'static str> = Vec::new();
    if let Some(desc) = desc {
        style.weight = desc.weight;
        style.style = desc.style;
        style.size_px = desc.size_px();
        // The first installed family (or generic) leads; the others become fallbacks, in order.
        let mut primary: Option<FamilyChoice> = None;
        for name in &desc.families {
            let choice = generic_family(name)
                .or_else(|| installed_family(&db, name).map(FamilyChoice::Named));
            match (choice, &primary) {
                (Some(c), None) => primary = Some(c),
                (Some(FamilyChoice::Named(n)), Some(_)) => extra.push(intern_family(&n)),
                (Some(_), Some(_)) => {}
                (None, _) => tracing::warn!(family = %name, "font family is not installed"),
            }
        }
        if let Some(p) = primary {
            style.family = p;
        }
    }
    extra.extend_from_slice(COMMON_FALLBACK);
    let fallback = PoiseFallback { common: extra };
    (
        FontSystem::new_with_locale_and_db_and_fallback(system_locale(), db, fallback),
        style,
    )
}

/// Dynamic shelf-packed RGBA8 glyph atlas backed by `cosmic-text` shaping & `swash` rasterization.
///
/// Glyphs are white with coverage in alpha, except colour glyphs (emoji), which keep their colour:
/// [`PositionedGlyph::color`] tells them apart.
pub struct GlyphAtlas {
    font_system: FontSystem,
    text_style: TextStyle,
    /// `Some(generation)` when the atlas follows [`configure_fonts`]; `None` when its fonts were
    /// given to it.
    settings_generation: Option<u64>,
    swash_cache: SwashCache,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
    /// Rasterized glyphs by key and whether they were drawn as pixel glyphs.
    cache: HashMap<(CacheKey, bool), CachedGlyph>,
    generation: u64,
    dirty_rect: Option<AtlasDirtyRect>,
}

impl Default for GlyphAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphAtlas {
    /// Create a new dynamic shelf-packed glyph atlas with default `1024x1024` dimensions.
    #[must_use]
    pub fn new() -> Self {
        Self::with_dimensions(DEFAULT_ATLAS_W, DEFAULT_ATLAS_H)
    }

    /// Create a new dynamic shelf-packed glyph atlas with explicit dimensions. It uses the fonts
    /// [`configure_fonts`] set (the embedded font until something calls it) and follows changes.
    #[must_use]
    pub fn with_dimensions(width: u32, height: u32) -> Self {
        let (generation, settings) = global_settings();
        let mut atlas = Self::with_dimensions_and_fonts(width, height, &settings);
        atlas.settings_generation = Some(generation);
        atlas
    }

    /// Create an atlas with these fonts, which [`configure_fonts`] does not change.
    #[must_use]
    pub fn with_fonts(settings: &FontSettings) -> Self {
        Self::with_dimensions_and_fonts(DEFAULT_ATLAS_W, DEFAULT_ATLAS_H, settings)
    }

    /// Create an atlas with explicit dimensions and these fonts, which [`configure_fonts`] does
    /// not change.
    #[must_use]
    pub fn with_dimensions_and_fonts(width: u32, height: u32, settings: &FontSettings) -> Self {
        let width = width.max(64);
        let height = height.max(64);
        let (font_system, text_style) = build_font_system(settings);
        let swash_cache = SwashCache::new();
        Self {
            font_system,
            text_style,
            settings_generation: None,
            swash_cache,
            width,
            height,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
            shelves: Vec::new(),
            next_shelf_y: GLYPH_PAD,
            cache: HashMap::new(),
            generation: 1,
            dirty_rect: Some(AtlasDirtyRect {
                x: 0,
                y: 0,
                width,
                height,
            }),
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Monotonic generation bumped whenever the atlas is cleared/repacked.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn cached_glyph_count(&self) -> usize {
        self.cache.len()
    }

    /// Return and clear the pending dirty region to upload to the GPU atlas texture.
    pub fn take_dirty_rect(&mut self) -> Option<AtlasDirtyRect> {
        self.dirty_rect.take()
    }

    /// Extract tightly packed RGBA8 sub-rectangle pixels for `glTexSubImage2D`.
    #[must_use]
    pub fn extract_subrect_rgba8(&self, rect: AtlasDirtyRect) -> Vec<u8> {
        let mut out = Vec::with_capacity((rect.width as usize) * (rect.height as usize) * 4);
        let stride = (self.width as usize) * 4;
        let row_bytes = (rect.width as usize) * 4;
        for row in rect.y..(rect.y + rect.height) {
            let start = (row as usize) * stride + (rect.x as usize) * 4;
            out.extend_from_slice(&self.pixels[start..start + row_bytes]);
        }
        out
    }

    /// The configured font size in logical pixels (sway's `font … 10` is `13.33`), if any.
    /// Callers scale it to physical pixels and pass it as `font_size_px`. It applies only to
    /// labels whose family is [`FontFamily::Configured`].
    pub fn configured_size_px(&mut self) -> Option<f32> {
        self.follow_global_settings();
        self.text_style.size_px
    }

    /// Rebuild the font system when [`configure_fonts`] changed the settings this atlas follows.
    /// Clears the atlas, so glyph UVs from before are stale (the generation says so).
    fn follow_global_settings(&mut self) {
        let Some(mine) = self.settings_generation else {
            return;
        };
        if GLOBAL_GENERATION.load(Ordering::Acquire) == mine {
            return;
        }
        let (generation, settings) = global_settings();
        let (font_system, text_style) = build_font_system(&settings);
        self.font_system = font_system;
        self.text_style = text_style;
        self.swash_cache = SwashCache::new();
        self.settings_generation = Some(generation);
        self.reset_atlas();
    }

    /// Measure the shaped horizontal advance width of `text` in `font` at `font_size_px`
    /// physical pixels. Uses the same fonts and fallback as [`GlyphAtlas::layout_text_line`].
    pub fn measure_text_width(&mut self, text: &str, font: &TextFont, font_size_px: f32) -> f32 {
        self.follow_global_settings();
        if text.is_empty() {
            return 0.0;
        }
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_single_line(text, font, font_size, line_height);
        buf.layout_runs().next().map_or(0.0, |run| run.line_w)
    }

    /// The height of `font` at `font_size_px` as sway takes it from Pango (`get_text_metrics`:
    /// integer ascent plus integer descent): ascent and descent of the face the font resolves
    /// to, scaled to the size, each rounded down, added. Falls back to the layout line height
    /// when the font has no glyph for a probe character.
    pub fn line_height(&mut self, font: &TextFont, font_size_px: f32) -> f32 {
        self.follow_global_settings();
        let font_size = font_size_px.clamp(6.0, 256.0);
        let layout_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_single_line("x", font, font_size, layout_height);
        let face = buf
            .layout_runs()
            .next()
            .and_then(|run| run.glyphs.first().map(|g| (g.font_id, g.font_weight)));
        let Some((id, weight)) = face else {
            return layout_height;
        };
        let Some(face) = self.font_system.get_font(id, weight) else {
            return layout_height;
        };
        let m = face.metrics();
        if m.units_per_em == 0 {
            return layout_height;
        }
        // skrifa's descent is negative, as in the font tables. The small slack keeps a value
        // that is a whole pixel up to float error from rounding down a pixel less.
        let px = |units: f32| (units * font_size / f32::from(m.units_per_em) + 1e-3).floor();
        px(m.ascent) + px(-m.descent)
    }

    /// Shape, truncate with `…` if wider than `max_width_px`, rasterize into the shelf-packed
    /// atlas, and return `(glyphs, total_width_px, line_height_px)`.
    pub fn layout_text_line(
        &mut self,
        text: &str,
        font: &TextFont,
        max_width_px: f32,
        font_size_px: f32,
    ) -> (Vec<PositionedGlyph>, f32, f32) {
        self.follow_global_settings();
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        if text.is_empty() || max_width_px <= 1.0 {
            return (Vec::new(), 0.0, line_height);
        }

        let buf = self.shape_truncated_line(text, font, max_width_px, font_size, line_height);
        let pixel = font.render == TextRender::Pixel;
        let Some(run) = buf.layout_runs().next() else {
            return (Vec::new(), 0.0, line_height);
        };
        let total_w = run.line_w;
        let line_y = run.line_y;

        // Collect physical glyph descriptors first to avoid borrowing `buf` while mutating atlas.
        let physical_glyphs: Vec<(i32, i32, CacheKey)> = run
            .glyphs
            .iter()
            .map(|g| {
                let mut phys = g.physical((0.0, line_y), 1.0);
                if pixel {
                    // Whole pixels: round the position and drop the subpixel offset.
                    let x = (phys.x as f32 + phys.cache_key.x_bin.as_float()).round() as i32;
                    let y = (phys.y as f32 + phys.cache_key.y_bin.as_float()).round() as i32;
                    phys.cache_key.x_bin = SubpixelBin::Zero;
                    phys.cache_key.y_bin = SubpixelBin::Zero;
                    (phys.x, phys.y) = (x, y);
                }
                (phys.x, phys.y, phys.cache_key)
            })
            .collect();

        // Ensure every glyph fits in the current atlas generation. If packing triggers a reset
        // mid-run, retry once cleanly so all returned UVs belong to the same atlas state.
        for attempt in 0..2 {
            let start_gen = self.generation;
            let mut out = Vec::with_capacity(physical_glyphs.len());
            let mut reset_happened = false;

            let atlas_w = self.width as f32;
            let atlas_h = self.height as f32;

            for &(px_x, px_y, key) in &physical_glyphs {
                let entry = self.get_or_rasterize(key, pixel);
                if self.generation != start_gen {
                    reset_happened = true;
                    break;
                }
                if entry.is_empty || entry.width == 0 || entry.height == 0 {
                    continue;
                }
                let gx = (px_x + entry.placement_left) as f32;
                let gy = (px_y - entry.placement_top) as f32;
                let u0 = entry.atlas_x as f32 / atlas_w;
                let v0 = entry.atlas_y as f32 / atlas_h;
                let u_span = entry.width as f32 / atlas_w;
                let v_span = entry.height as f32 / atlas_h;
                out.push(PositionedGlyph {
                    x: gx,
                    y: gy,
                    w: entry.width as f32,
                    h: entry.height as f32,
                    uv: [u0, v0, u_span, v_span],
                    color: entry.color,
                });
            }

            if !reset_happened || attempt == 1 {
                return (out, total_w, line_height);
            }
        }

        (Vec::new(), total_w, line_height)
    }

    fn shape_single_line(
        &mut self,
        text: &str,
        font: &TextFont,
        font_size: f32,
        line_height: f32,
    ) -> Buffer {
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, Some(line_height * 2.0));
        let attrs = label_attrs(&self.text_style, font);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    /// `(glyph id, font family)` of each shaped glyph in `text`; glyph id `0` is a missing glyph.
    #[cfg(test)]
    fn shaped_glyphs(&mut self, text: &str) -> Vec<(u16, String)> {
        let buf = self.shape_single_line(text, &TextFont::default(), 16.0, 20.0);
        let ids: Vec<(u16, cosmic_text::fontdb::ID)> = buf
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().map(|g| (g.glyph_id, g.font_id)))
            .collect();
        ids.into_iter()
            .map(|(glyph, font)| {
                let family = self
                    .font_system
                    .db()
                    .face(font)
                    .and_then(|f| f.families.first().map(|(n, _)| n.clone()))
                    .unwrap_or_default();
                (glyph, family)
            })
            .collect()
    }

    fn shape_truncated_line(
        &mut self,
        text: &str,
        font: &TextFont,
        max_width_px: f32,
        font_size: f32,
        line_height: f32,
    ) -> Buffer {
        let full = self.shape_single_line(text, font, font_size, line_height);
        let full_w = full.layout_runs().next().map_or(0.0, |r| r.line_w);
        if full_w <= max_width_px + 0.5 {
            return full;
        }

        // Binary-search the longest character prefix that fits with `"…"` appended.
        let char_ends: Vec<usize> = text
            .char_indices()
            .map(|(i, ch)| i + ch.len_utf8())
            .collect();
        let mut lo = 0usize;
        let mut hi = char_ends.len();
        let mut best_buf: Option<Buffer> = None;

        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let prefix = text[..char_ends[mid - 1]].trim_end();
            let candidate = format!("{prefix}…");
            let buf = self.shape_single_line(&candidate, font, font_size, line_height);
            let w = buf.layout_runs().next().map_or(0.0, |r| r.line_w);
            if w <= max_width_px + 0.5 {
                best_buf = Some(buf);
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }

        if let Some(buf) = best_buf {
            return buf;
        }

        // Even 1 char + ellipsis didn't fit; fall back to just `"…"` if it fits.
        let ell = self.shape_single_line("…", font, font_size, line_height);
        let ell_w = ell.layout_runs().next().map_or(0.0, |r| r.line_w);
        if ell_w <= max_width_px + 0.5 {
            ell
        } else {
            self.shape_single_line("", font, font_size, line_height)
        }
    }

    /// Rasterize `key` into the atlas once. A `pixel` glyph has hard edges (coverage below half
    /// is dropped, the rest is full) and a colour glyph is left out of it.
    fn get_or_rasterize(&mut self, key: CacheKey, pixel: bool) -> CachedGlyph {
        if let Some(&cached) = self.cache.get(&(key, pixel)) {
            return cached;
        }

        let Some(image) = self
            .swash_cache
            .get_image_uncached(&mut self.font_system, key)
        else {
            let empty = CachedGlyph {
                atlas_x: 0,
                atlas_y: 0,
                width: 0,
                height: 0,
                placement_left: 0,
                placement_top: 0,
                is_empty: true,
                color: false,
            };
            self.cache.insert((key, pixel), empty);
            return empty;
        };

        let gw = image.placement.width;
        let gh = image.placement.height;
        if gw == 0 || gh == 0 || (pixel && matches!(image.content, SwashContent::Color)) {
            let empty = CachedGlyph {
                atlas_x: 0,
                atlas_y: 0,
                width: 0,
                height: 0,
                placement_left: image.placement.left,
                placement_top: image.placement.top,
                is_empty: true,
                color: false,
            };
            self.cache.insert((key, pixel), empty);
            return empty;
        }

        // Allocate space in a shelf; reset the atlas once if full.
        let (ax, ay) = match self.allocate_shelf_rect(gw, gh) {
            Some(pos) => pos,
            None => {
                self.reset_atlas();
                match self.allocate_shelf_rect(gw, gh) {
                    Some(pos) => pos,
                    None => {
                        let empty = CachedGlyph {
                            atlas_x: 0,
                            atlas_y: 0,
                            width: 0,
                            height: 0,
                            placement_left: 0,
                            placement_top: 0,
                            is_empty: true,
                            color: false,
                        };
                        return empty;
                    }
                }
            }
        };

        // Blit rasterized swash coverage/color pixels into RGBA8 atlas backing store.
        let stride = (self.width as usize) * 4;
        match image.content {
            SwashContent::Mask => {
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw) as usize;
                    for col in 0..gw {
                        let alpha = hard_edge(image.data[src_row + col as usize], pixel);
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        self.pixels[dst_off] = 255;
                        self.pixels[dst_off + 1] = 255;
                        self.pixels[dst_off + 2] = 255;
                        self.pixels[dst_off + 3] = alpha;
                    }
                }
            }
            SwashContent::Color => {
                // Straight sRGB from swash, stored premultiplied so bilinear sampling at glyph
                // edges does not bleed the transparent black around it. The shader undoes it.
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw * 4) as usize;
                    for col in 0..gw {
                        let s = src_row + (col as usize) * 4;
                        let a = u16::from(image.data[s + 3]);
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        for c in 0..3 {
                            let v = u16::from(image.data[s + c]);
                            self.pixels[dst_off + c] = ((v * a + 127) / 255) as u8;
                        }
                        self.pixels[dst_off + 3] = a as u8;
                    }
                }
            }
            SwashContent::SubpixelMask => {
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw * 4) as usize;
                    for col in 0..gw {
                        let s = src_row + (col as usize) * 4;
                        let r = u16::from(image.data[s]);
                        let g = u16::from(image.data[s + 1]);
                        let b = u16::from(image.data[s + 2]);
                        let cov = hard_edge(((r + g + b) / 3) as u8, pixel);
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        self.pixels[dst_off] = 255;
                        self.pixels[dst_off + 1] = 255;
                        self.pixels[dst_off + 2] = 255;
                        self.pixels[dst_off + 3] = cov;
                    }
                }
            }
        }

        let dirty = AtlasDirtyRect {
            x: ax.saturating_sub(GLYPH_PAD),
            y: ay.saturating_sub(GLYPH_PAD),
            width: (gw + GLYPH_PAD * 2).min(self.width - ax.saturating_sub(GLYPH_PAD)),
            height: (gh + GLYPH_PAD * 2).min(self.height - ay.saturating_sub(GLYPH_PAD)),
        };
        self.dirty_rect = Some(match self.dirty_rect {
            Some(prev) => prev.union(dirty),
            None => dirty,
        });

        let cached = CachedGlyph {
            atlas_x: ax,
            atlas_y: ay,
            width: gw,
            height: gh,
            placement_left: image.placement.left,
            placement_top: image.placement.top,
            is_empty: false,
            color: matches!(image.content, SwashContent::Color),
        };
        self.cache.insert((key, pixel), cached);
        cached
    }

    fn allocate_shelf_rect(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let need_w = w.checked_add(GLYPH_PAD)?;
        let need_h = h.checked_add(GLYPH_PAD)?;
        if need_w + GLYPH_PAD > self.width || need_h + GLYPH_PAD > self.height {
            return None;
        }

        // Best-fit existing shelf whose height matches closely (within 1.5x).
        let mut best_idx = None;
        let mut best_waste = u32::MAX;
        for (idx, shelf) in self.shelves.iter().enumerate() {
            if shelf.height >= h
                && shelf.height <= h.saturating_mul(2).max(16)
                && shelf.next_x + need_w <= self.width
            {
                let waste = shelf.height - h;
                if waste < best_waste {
                    best_waste = waste;
                    best_idx = Some(idx);
                }
            }
        }

        if let Some(idx) = best_idx {
            let shelf = &mut self.shelves[idx];
            let x = shelf.next_x;
            let y = shelf.y;
            shelf.next_x += need_w;
            return Some((x, y));
        }

        // Open a new shelf.
        if self.next_shelf_y + need_h <= self.height {
            let y = self.next_shelf_y;
            let shelf_h = h.max(12);
            self.next_shelf_y = y + shelf_h + GLYPH_PAD;
            self.shelves.push(Shelf {
                y,
                height: shelf_h,
                next_x: GLYPH_PAD + need_w,
            });
            return Some((GLYPH_PAD, y));
        }

        None
    }

    fn reset_atlas(&mut self) {
        self.pixels.fill(0);
        self.shelves.clear();
        self.next_shelf_y = GLYPH_PAD;
        self.cache.clear();
        self.generation = self.generation.saturating_add(1);
        self.dirty_rect = Some(AtlasDirtyRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        });
    }
}

/// Coverage as drawn: unchanged, or for a pixel glyph all or nothing.
const fn hard_edge(coverage: u8, pixel: bool) -> u8 {
    if !pixel {
        coverage
    } else if coverage >= 128 {
        255
    } else {
        0
    }
}

fn build_embedded_font_system() -> FontSystem {
    let mut db = Database::new();
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_FONT_BYTES)));
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_BOLD_FONT_BYTES)));
    load_registered_fonts(&mut db);
    db.set_sans_serif_family("Inter");
    db.set_serif_family("Inter");
    db.set_monospace_family("Inter");
    FontSystem::new_with_locale_and_db("en-US".to_string(), db)
}

/// Convenience one-shot text width measurement of `text` in the configured font at
/// `font_size_px` pixels. Builds a font system on each call: keep a [`RendererTextMeasure`] to
/// measure often.
#[must_use]
pub fn measure_text_width(text: &str, font_size_px: f32) -> f32 {
    measure_text_width_in(text, &TextFont::default(), font_size_px)
}

/// [`measure_text_width`] in `font`.
#[must_use]
pub fn measure_text_width_in(text: &str, font: &TextFont, font_size_px: f32) -> f32 {
    let mut atlas = GlyphAtlas::with_dimensions(64, 64);
    atlas.measure_text_width(text, font, font_size_px)
}

/// [`TextMeasure`] with the fonts the renderer draws with: it follows [`configure_fonts`] and
/// [`register_font`] as the renderer's atlases do. Measuring rasterizes nothing.
pub struct RendererTextMeasure {
    atlas: Mutex<GlyphAtlas>,
}

impl std::fmt::Debug for RendererTextMeasure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RendererTextMeasure")
            .finish_non_exhaustive()
    }
}

impl Default for RendererTextMeasure {
    fn default() -> Self {
        Self::new()
    }
}

impl RendererTextMeasure {
    #[must_use]
    pub fn new() -> Self {
        Self {
            atlas: Mutex::new(GlyphAtlas::with_dimensions(64, 64)),
        }
    }
}

impl TextMeasure for RendererTextMeasure {
    fn text_width(&self, text: &str, font: &TextFont, size_px: f32) -> f32 {
        self.atlas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .measure_text_width(text, font, size_px)
    }

    fn line_height(&self, font: &TextFont, size_px: f32) -> f32 {
        self.atlas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .line_height(font, size_px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl GlyphAtlas {
        fn layout_text_line_default(
            &mut self,
            text: &str,
            max_width_px: f32,
            font_size_px: f32,
        ) -> (Vec<PositionedGlyph>, f32, f32) {
            self.layout_text_line(text, &TextFont::default(), max_width_px, font_size_px)
        }

        fn measure_text_width_default(&mut self, text: &str, font_size_px: f32) -> f32 {
            self.measure_text_width(text, &TextFont::default(), font_size_px)
        }
    }

    #[test]
    fn vector_glyph_atlas_packs_hidpi_antialiased_glyphs_and_tracks_dirty_rect() {
        let mut atlas = GlyphAtlas::new();
        assert!(atlas.take_dirty_rect().is_some());
        assert!(atlas.take_dirty_rect().is_none());

        let (glyphs_1x, w_1x, h_1x) =
            atlas.layout_text_line_default("Poise Compositor", 400.0, 14.0);
        assert!(!glyphs_1x.is_empty());
        assert!(w_1x > 60.0);
        assert!(h_1x >= 16.0);
        let dirty_1x = atlas
            .take_dirty_rect()
            .expect("packing new glyphs marks dirty rect");
        assert!(dirty_1x.width > 0 && dirty_1x.height > 0);

        // Second identical layout hits the shelf cache with zero dirty pixels.
        let (glyphs_repeat, _, _) = atlas.layout_text_line_default("Poise Compositor", 400.0, 14.0);
        assert_eq!(glyphs_1x, glyphs_repeat);
        assert!(
            atlas.take_dirty_rect().is_none(),
            "cached glyphs must not re-dirty the GPU atlas"
        );

        // HiDPI 2x renders sharper, larger vector glyphs (approx 2x dimensions).
        let (glyphs_2x, w_2x, h_2x) =
            atlas.layout_text_line_default("Poise Compositor", 800.0, 28.0);
        assert!(!glyphs_2x.is_empty());
        assert!(
            w_2x > w_1x * 1.7 && w_2x < w_1x * 2.3,
            "2x HiDPI width should scale cleanly: 1x={w_1x}, 2x={w_2x}"
        );
        assert!(h_2x > h_1x * 1.7);

        // Verify real anti-aliased grayscale coverage values (intermediate alpha, not 1-bit bitmap).
        let has_antialiased_edge = atlas
            .pixels()
            .chunks_exact(4)
            .any(|px| px[3] > 16 && px[3] < 240);
        assert!(
            has_antialiased_edge,
            "swash rasterization must emit smooth anti-aliased coverage"
        );
    }

    #[test]
    fn layout_truncates_with_ellipsis_when_width_is_constrained() {
        let mut atlas = GlyphAtlas::new();
        let text = "Alacritty — ~/git/personal/poise";
        let full_w = atlas.measure_text_width_default(text, 14.0);
        assert!(full_w > 150.0);

        let (glyphs, total_w, line_h) = atlas.layout_text_line_default(text, 80.0, 14.0);
        assert!(!glyphs.is_empty());
        assert!(
            total_w <= 80.5,
            "truncated width {total_w} must fit within 80px"
        );
        assert!(line_h >= 16.0);
    }

    #[test]
    fn proportional_advances_give_narrow_i_and_wide_m() {
        let mut atlas = GlyphAtlas::new();
        let wi = atlas.measure_text_width_default("i", 16.0);
        let wm = atlas.measure_text_width_default("m", 16.0);
        assert!(
            wi < wm * 0.5,
            "expected proportional width: i={wi} << m={wm}"
        );
    }

    #[test]
    fn nordic_and_unicode_punctuation_rasterize_cleanly() {
        let mut atlas = GlyphAtlas::new();
        let (glyphs, width, _) =
            atlas.layout_text_line_default("ÅÄÖ åäö Øø Éé — – … •", 500.0, 16.0);
        assert!(glyphs.len() >= 12);
        assert!(width > 80.0);
    }

    fn system_settings(description: Option<&str>) -> FontSettings {
        FontSettings {
            source: FontSource::System,
            description: description.and_then(FontDescription::parse),
        }
    }

    /// Whether any font the atlas can reach has a glyph for `c`.
    fn any_font_covers(atlas: &mut GlyphAtlas, c: char) -> bool {
        let ids: Vec<_> = atlas.font_system.db().faces().map(|f| f.id).collect();
        ids.into_iter().any(|id| {
            atlas
                .font_system
                .get_font(id, Weight::NORMAL)
                .is_some_and(|f| f.as_swash().charmap().map(c) != 0)
        })
    }

    #[test]
    fn embedded_is_the_default_and_has_no_emoji_or_cjk() {
        let mut atlas = GlyphAtlas::new();
        assert_eq!(atlas.text_style, TextStyle::EMBEDDED_DEFAULT);
        assert_eq!(
            atlas.font_system.db().len(),
            2,
            "only Inter Regular and Bold"
        );
        let glyphs = atlas.shaped_glyphs("a🎵日");
        assert!(glyphs[0].0 != 0);
        assert!(glyphs[1..].iter().all(|(g, _)| *g == 0), "{glyphs:?}");
    }

    #[test]
    fn system_fonts_keep_inter_as_last_resort() {
        // Holds on any machine, the Nix sandbox with no fonts included.
        let mut atlas = GlyphAtlas::with_fonts(&system_settings(Some("pango:No Such Family 10")));
        let glyphs = atlas.shaped_glyphs("Poise");
        assert!(glyphs.iter().all(|(g, _)| *g != 0), "{glyphs:?}");
        assert_eq!(atlas.configured_size_px().map(f32::round), Some(13.0));
    }

    #[test]
    fn system_fonts_find_emoji_and_cjk_glyphs_when_installed() {
        let mut atlas = GlyphAtlas::with_fonts(&system_settings(Some("pango:Sans Medium 10")));
        for text in ["🎵", "📧", "日本語", "한국어"] {
            let first = text.chars().next().unwrap();
            if !any_font_covers(&mut atlas, first) {
                eprintln!(
                    "skipped {text}: no installed font has U+{:04X}",
                    first as u32
                );
                continue;
            }
            let glyphs = atlas.shaped_glyphs(&format!("Mail {text} x"));
            assert!(
                glyphs.iter().all(|(g, _)| *g != 0),
                "{text} has missing glyphs: {glyphs:?}"
            );
        }
    }

    #[test]
    fn colour_emoji_rasterize_in_colour_when_a_colour_font_is_installed() {
        let mut atlas = GlyphAtlas::with_fonts(&system_settings(None));
        let has_colour_font = atlas
            .font_system
            .db()
            .faces()
            .any(|f| f.families.iter().any(|(n, _)| n.contains("Color Emoji")));
        if !has_colour_font {
            eprintln!("skipped: no colour emoji font installed");
            return;
        }
        let (glyphs, _, line_h) = atlas.layout_text_line_default("🎵 a", 400.0, 16.0);
        let emoji = glyphs.first().expect("emoji glyph");
        assert!(emoji.color, "the emoji is a colour glyph: {glyphs:?}");
        assert!(!glyphs.last().unwrap().color, "text stays a coverage mask");
        assert!(
            emoji.h <= line_h * 1.5,
            "bitmap strike scaled to the text size: {} vs line {line_h}",
            emoji.h
        );
        // Colour texels are premultiplied: no channel above alpha.
        let px = atlas.pixels();
        let w = atlas.width() as usize;
        let (u0, v0) = (
            (emoji.uv[0] * atlas.width() as f32).round() as usize,
            (emoji.uv[1] * atlas.height() as f32).round() as usize,
        );
        let mut coloured = false;
        for y in v0..v0 + emoji.h as usize {
            for x in u0..u0 + emoji.w as usize {
                let p = &px[(y * w + x) * 4..(y * w + x) * 4 + 4];
                assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
                coloured |= p[3] > 200 && (p[0] != p[1] || p[1] != p[2]);
            }
        }
        assert!(coloured, "the emoji has non-grey texels");
    }

    #[test]
    fn measuring_and_drawing_use_the_same_fallback_fonts() {
        let mut atlas = GlyphAtlas::with_fonts(&system_settings(Some("Sans 10")));
        let text = "🎵 Spotify — 日本語 📧";
        let measured = atlas.measure_text_width_default(text, 14.0);
        let (_, drawn, _) = atlas.layout_text_line_default(text, 10_000.0, 14.0);
        assert!((measured - drawn).abs() < 0.01, "{measured} vs {drawn}");
        let (_, truncated, _) = atlas.layout_text_line_default(text, measured * 0.5, 14.0);
        assert!(truncated <= measured * 0.5 + 0.5);
    }

    fn rss_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0)
    }

    /// Startup and memory cost of the system font source on this machine:
    /// `cargo nextest run -p poise-render font::tests::measure_system_font_cost --run-ignored only --no-capture`
    #[test]
    #[ignore = "measurement, depends on the host's fonts"]
    fn measure_system_font_cost() {
        let rss0 = rss_kib();
        let t = std::time::Instant::now();
        let faces = SYSTEM_DATABASE.len();
        let load = t.elapsed();
        let rss_db = rss_kib();
        let t = std::time::Instant::now();
        let mut atlas = GlyphAtlas::with_fonts(&system_settings(Some("pango:Sans Medium 10")));
        let build = t.elapsed();
        let t = std::time::Instant::now();
        let _ = atlas.layout_text_line_default("🎵 Spotify — 日本語 📧 Inbox", 600.0, 14.0);
        let first = t.elapsed();
        let rss_text = rss_kib();
        let t = std::time::Instant::now();
        let mut embedded = GlyphAtlas::with_fonts(&FontSettings::default());
        let _ = embedded.layout_text_line_default("Spotify — Inbox", 600.0, 14.0);
        let embedded_first = t.elapsed();
        eprintln!(
            "faces {faces}; load {load:?}; font system {build:?}; first emoji+CJK title {first:?} \
             (embedded first title {embedded_first:?}); RSS +{} KiB after load, +{} KiB after \
             first title",
            rss_db.saturating_sub(rss0),
            rss_text.saturating_sub(rss0)
        );
    }

    #[test]
    fn shelf_packer_resets_cleanly_when_small_atlas_fills() {
        let mut atlas = GlyphAtlas::with_dimensions(64, 64);
        let gen0 = atlas.generation();
        // Pack large glyphs until the tiny 64x64 atlas wraps around.
        for size in [20.0, 24.0, 28.0, 32.0, 36.0] {
            let (glyphs, _, _) = atlas.layout_text_line_default("ABCDEFGH", 500.0, size);
            assert!(!glyphs.is_empty());
        }
        assert!(
            atlas.generation() > gen0,
            "expected atlas generation bump on overflow reset"
        );
    }

    #[test]
    fn default_label_font_shapes_exactly_as_before() {
        let style = TextStyle::EMBEDDED_DEFAULT;
        assert_eq!(label_attrs(&style, &TextFont::default()), style.attrs());
        let bold = TextFont::default().with_weight(700);
        assert_eq!(label_attrs(&style, &bold).weight, Weight(700));
        let mono = TextFont {
            family: FontFamily::Monospace,
            ..TextFont::default()
        };
        let attrs = label_attrs(&style, &mono);
        assert_eq!(attrs.family, Family::Monospace);
        assert_eq!(attrs.weight, Weight(400));
        let named = TextFont::named("Fixedsys");
        assert_eq!(label_attrs(&style, &named).family, Family::Name("Fixedsys"));
    }

    /// Alpha values of the atlas texels under `glyphs`.
    fn glyph_alphas(atlas: &GlyphAtlas, glyphs: &[PositionedGlyph]) -> Vec<u8> {
        let (w, h) = (atlas.width() as f32, atlas.height() as f32);
        let mut out = Vec::new();
        for g in glyphs {
            let (x0, y0) = (
                (g.uv[0] * w).round() as usize,
                (g.uv[1] * h).round() as usize,
            );
            for y in y0..y0 + g.h as usize {
                for x in x0..x0 + g.w as usize {
                    out.push(atlas.pixels()[(y * atlas.width() as usize + x) * 4 + 3]);
                }
            }
        }
        out
    }

    #[test]
    fn pixel_text_has_hard_edges_at_whole_pixels() {
        let mut atlas = GlyphAtlas::with_fonts(&FontSettings::default());
        let pixel = TextFont::default().with_render(TextRender::Pixel);
        let (glyphs, width, _) = atlas.layout_text_line("Pixel 123 Wg", &pixel, 500.0, 13.0);
        assert!(!glyphs.is_empty() && width > 0.0);
        for g in &glyphs {
            assert_eq!(g.x.fract(), 0.0);
            assert_eq!(g.y.fract(), 0.0);
        }
        let alphas = glyph_alphas(&atlas, &glyphs);
        assert!(alphas.contains(&255));
        assert!(
            alphas.iter().all(|&a| a == 0 || a == 255),
            "pixel glyphs are covered or not"
        );

        // The same text antialiased keeps partial coverage, in its own cache entries.
        let (smooth, smooth_w, _) =
            atlas.layout_text_line("Pixel 123 Wg", &TextFont::default(), 500.0, 13.0);
        assert!((smooth_w - width).abs() < 0.01, "same advances");
        let alphas = glyph_alphas(&atlas, &smooth);
        assert!(alphas.iter().any(|&a| a > 0 && a < 255));
    }

    /// Inter with its family renamed to `name` (five letters) in the `name` table, so a test can
    /// register a font no other font system has.
    fn renamed_inter(name: &str) -> Vec<u8> {
        assert_eq!(name.len(), 5);
        let mut bytes = EMBEDDED_FONT_BYTES.to_vec();
        let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
        let (mut start, mut len) = (0, 0);
        for t in 0..num_tables {
            let rec = 12 + t * 16;
            if &bytes[rec..rec + 4] == b"name" {
                let at = |o: usize| {
                    u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                        as usize
                };
                (start, len) = (at(rec + 8), at(rec + 12));
            }
        }
        assert!(len > 0, "Inter has a name table");
        let utf16 = |s: &str| s.bytes().flat_map(|b| [0, b]).collect::<Vec<u8>>();
        let (from, to) = (utf16("Inter"), utf16(name));
        let table = &mut bytes[start..start + len];
        let mut replaced = 0;
        let mut i = 0;
        while i + from.len() <= table.len() {
            if table[i..i + from.len()] == from[..] {
                table[i..i + from.len()].copy_from_slice(&to);
                replaced += 1;
                i += from.len();
            } else {
                i += 1;
            }
        }
        assert!(replaced > 0, "renamed Inter's family");
        bytes
    }

    #[test]
    fn a_registered_font_is_found_by_its_family_name() {
        let before = GLOBAL_GENERATION.load(Ordering::Acquire);
        register_font(Arc::from(renamed_inter("Qwxyz")));
        assert!(GLOBAL_GENERATION.load(Ordering::Acquire) > before);
        let again = GLOBAL_GENERATION.load(Ordering::Acquire);
        register_font(Arc::from(renamed_inter("Qwxyz")));
        assert_eq!(
            GLOBAL_GENERATION.load(Ordering::Acquire),
            again,
            "registered once"
        );

        let mut atlas = GlyphAtlas::with_fonts(&FontSettings::default());
        let font = TextFont::named("Qwxyz");
        let buf = atlas.shape_single_line("Hello", &font, 16.0, 20.0);
        let ids: Vec<_> = buf
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().map(|g| g.font_id))
            .collect();
        assert!(!ids.is_empty());
        for id in ids {
            let face = atlas.font_system.db().face(id).expect("face");
            assert!(
                face.families.iter().any(|(n, _)| n == "Qwxyz"),
                "shaped with the registered font, not {:?}",
                face.families
            );
        }
        let measure = RendererTextMeasure::new();
        let w = measure.text_width("Hello", &font, 16.0);
        assert!((w - atlas.measure_text_width("Hello", &font, 16.0)).abs() < 0.01);
    }

    #[test]
    fn line_height_comes_from_the_font_metrics() {
        let mut atlas = GlyphAtlas::with_fonts(&FontSettings::default());
        let font = TextFont::default();
        // Inter: ascender 2728, descender -680, 2816 units per em. At 16 px that is 15.50 and
        // 3.86, so 15 + 3; at 32 px exactly 31 and 7.73, so 31 + 7.
        let lh = atlas.line_height(&font, 16.0);
        assert_eq!(lh, 18.0);
        assert_eq!(atlas.line_height(&font, 32.0), 38.0);
        let measure = RendererTextMeasure::new();
        assert!((measure.line_height(&font, 16.0) - lh).abs() < 0.01);
    }

    #[test]
    fn the_embedded_source_draws_bold_with_its_bold_face() {
        let mut atlas = GlyphAtlas::with_fonts(&FontSettings::default());
        let regular = TextFont::default();
        let bold = TextFont::default().with_weight(700);
        let text = "Program Manager";
        let face_weight = |atlas: &mut GlyphAtlas, font: &TextFont| {
            let buf = atlas.shape_single_line(text, font, 16.0, 20.0);
            let id = buf.layout_runs().next().unwrap().glyphs[0].font_id;
            atlas.font_system.db().face(id).unwrap().weight.0
        };
        assert_eq!(face_weight(&mut atlas, &regular), 400);
        assert_eq!(face_weight(&mut atlas, &bold), 700);
        let w400 = atlas.measure_text_width(text, &regular, 16.0);
        let w700 = atlas.measure_text_width(text, &bold, 16.0);
        assert!(w700 > w400 * 1.03, "bold is wider: {w700} vs {w400}");
        // Bold glyphs cover more pixels.
        let ink = |atlas: &mut GlyphAtlas, font: &TextFont| {
            let (glyphs, _, _) = atlas.layout_text_line(text, font, 500.0, 16.0);
            glyph_alphas(atlas, &glyphs)
                .iter()
                .map(|&a| u32::from(a))
                .sum::<u32>()
        };
        let (i400, i700) = (ink(&mut atlas, &regular), ink(&mut atlas, &bold));
        assert!(
            i700 as f32 > i400 as f32 * 1.2,
            "bold has more ink: {i700} vs {i400}"
        );
    }
}
