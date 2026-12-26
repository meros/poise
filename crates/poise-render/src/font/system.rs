//! Which fonts there are: those of the system, those built in, and which one stands in for another.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};

use cosmic_text::fontdb::{Database, Source};
use cosmic_text::{Attrs, Fallback, Family, FontSystem, PlatformFallback, Style, Weight};
use poise_types::{FontDescription, FontFamily, FontStyle, TextFont};
use unicode_script::Script;

use super::{EMBEDDED_BOLD_FONT_BYTES, EMBEDDED_FONT_BYTES};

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

const MONO_CANDIDATES: &[&str] = &[
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Inter",
];

const SERIF_CANDIDATES: &[&str] = &["Noto Serif", "DejaVu Serif", "Liberation Serif", "Inter"];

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

pub(super) fn global_settings() -> (u64, FontSettings) {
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

/// The attributes `font` is shaped with, given the configured `style`. The default font gives
/// exactly `style.attrs()`, so labels that ask for nothing look as before.
pub(super) fn label_attrs<'a>(style: &'a TextStyle, font: &'a TextFont) -> Attrs<'a> {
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
pub(super) fn build_font_system(settings: &FontSettings) -> (FontSystem, TextStyle) {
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

fn build_embedded_font_system() -> FontSystem {
    let mut db = Database::new();
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_FONT_BYTES)));
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_BOLD_FONT_BYTES)));
    db.set_sans_serif_family("Inter");
    db.set_serif_family("Inter");
    db.set_monospace_family("Inter");
    FontSystem::new_with_locale_and_db("en-US".to_string(), db)
}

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

/// The family, weight and style labels are shaped with, owned so `Attrs` can borrow it.
#[derive(Debug, Clone, PartialEq)]
enum FamilyChoice {
    SansSerif,
    Serif,
    Monospace,
    Named(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct TextStyle {
    family: FamilyChoice,
    weight: u16,
    style: FontStyle,
    /// Configured size in logical pixels, if the description gave one.
    pub(super) size_px: Option<f32>,
}

impl TextStyle {
    pub(super) const EMBEDDED_DEFAULT: Self = Self {
        family: FamilyChoice::SansSerif,
        weight: 400,
        style: FontStyle::Normal,
        size_px: None,
    };

    pub(super) fn attrs(&self) -> Attrs<'_> {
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

/// `(generation, settings)` every atlas built with [`GlyphAtlas::new`] follows.
static GLOBAL_SETTINGS: Mutex<(u64, Option<FontSettings>)> = Mutex::new((0, None));

/// The generation in [`GLOBAL_SETTINGS`], readable without the lock on every label drawn.
pub(super) static GLOBAL_GENERATION: AtomicU64 = AtomicU64::new(0);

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
