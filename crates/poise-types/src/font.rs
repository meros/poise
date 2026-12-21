//! A font description as sway's `font` directive gives it: a Pango description string.
//!
//! `font pango:Sans Medium 10`, `font pango:DejaVu Sans Mono, Noto Color Emoji 9`,
//! `font Iosevka Bold Italic 11px`. The `pango:` prefix is optional, as in sway.

/// Upright, italic or oblique.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// Families, weight, style and size from a Pango font description.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontDescription {
    /// Families in order of preference, as written (`Sans`, `Noto Sans`, `monospace`).
    /// Empty when the description named sizes or styles only.
    pub families: Vec<String>,
    /// CSS weight, 100 to 1000 (400 regular, 500 medium, 700 bold).
    pub weight: u16,
    pub style: FontStyle,
    /// Size in points at 96 dpi, as Pango reads it; `None` when the description gave none.
    pub size_pt: Option<f32>,
    /// `true` when the size was written in pixels (`11px`): then `size_pt` holds pixels.
    pub size_is_px: bool,
}

impl Default for FontDescription {
    fn default() -> Self {
        Self {
            families: Vec::new(),
            weight: 400,
            style: FontStyle::Normal,
            size_pt: None,
            size_is_px: false,
        }
    }
}

impl FontDescription {
    /// Parse a sway `font` value the way Pango's `pango_font_description_from_string` does:
    /// words are read from the end while they are a size or a style word, and what is left is the
    /// comma-separated family list. Words Pango knows but Poise does not use (stretch, variant,
    /// gravity) are consumed and ignored. Returns `None` for an empty description.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let value = value.strip_prefix("pango:").unwrap_or(value).trim();
        if value.is_empty() {
            return None;
        }
        let mut desc = Self::default();
        // Split off the family list at the last comma: style words never contain commas.
        let (family_head, tail) = match value.rfind(',') {
            Some(i) => (&value[..=i], &value[i + 1..]),
            None => ("", value),
        };
        let mut words: Vec<&str> = tail.split_whitespace().collect();
        let mut size_seen = false;
        while let Some(&last) = words.last() {
            if !size_seen && let Some((size, px)) = parse_size(last) {
                desc.size_pt = Some(size);
                desc.size_is_px = px;
                size_seen = true;
                words.pop();
                continue;
            }
            if let Some(word) = style_word(last) {
                match word {
                    StyleWord::Weight(w) => desc.weight = w,
                    StyleWord::Style(s) => desc.style = s,
                    StyleWord::Ignored => {}
                }
                // A style word after the size is still a style word; a size before it is not.
                size_seen = true;
                words.pop();
                continue;
            }
            break;
        }
        let rest = format!("{family_head}{}", words.join(" "));
        desc.families = rest
            .split(',')
            .map(|f| f.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|f| !f.is_empty())
            .collect();
        Some(desc)
    }

    /// The description as a Pango string that [`FontDescription::parse`] reads back.
    #[must_use]
    pub fn to_pango_string(&self) -> String {
        let mut out = self.families.join(", ");
        let weight = match self.weight {
            100 => Some("Thin"),
            200 => Some("Ultra-Light"),
            300 => Some("Light"),
            350 => Some("Semi-Light"),
            380 => Some("Book"),
            500 => Some("Medium"),
            600 => Some("Semi-Bold"),
            700 => Some("Bold"),
            800 => Some("Ultra-Bold"),
            900 => Some("Heavy"),
            1000 => Some("Ultra-Heavy"),
            _ => None,
        };
        let style = match self.style {
            FontStyle::Normal => None,
            FontStyle::Italic => Some("Italic"),
            FontStyle::Oblique => Some("Oblique"),
        };
        let size = self.size_pt.map(|s| {
            if self.size_is_px {
                format!("{s}px")
            } else {
                format!("{s}")
            }
        });
        for word in [weight.map(str::to_string), style.map(str::to_string), size]
            .into_iter()
            .flatten()
        {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&word);
        }
        out
    }

    /// The size in pixels at 96 dpi and scale 1 (`10` points is `13.33` pixels).
    #[must_use]
    pub fn size_px(&self) -> Option<f32> {
        self.size_pt
            .map(|s| if self.size_is_px { s } else { s * 96.0 / 72.0 })
    }
}

fn parse_size(word: &str) -> Option<(f32, bool)> {
    let (num, px) = match word.strip_suffix("px") {
        Some(n) => (n, true),
        None => (word, false),
    };
    let size: f32 = num.parse().ok()?;
    (size.is_finite() && size > 0.0).then_some((size, px))
}

enum StyleWord {
    Weight(u16),
    Style(FontStyle),
    Ignored,
}

fn style_word(word: &str) -> Option<StyleWord> {
    let w = word.to_ascii_lowercase();
    let weight = match w.as_str() {
        "thin" => 100,
        "ultra-light" | "ultralight" | "extra-light" | "extralight" => 200,
        "light" => 300,
        "semi-light" | "semilight" | "demi-light" | "demilight" => 350,
        "book" => 380,
        "regular" => 400,
        "medium" => 500,
        "semi-bold" | "semibold" | "demi-bold" | "demibold" => 600,
        "bold" => 700,
        "ultra-bold" | "ultrabold" | "extra-bold" | "extrabold" => 800,
        "heavy" | "black" => 900,
        "ultra-heavy" | "ultraheavy" | "extra-heavy" | "extraheavy" | "ultra-black"
        | "ultrablack" | "extra-black" | "extrablack" => 1000,
        _ => 0,
    };
    if weight != 0 {
        return Some(StyleWord::Weight(weight));
    }
    match w.as_str() {
        "italic" => Some(StyleWord::Style(FontStyle::Italic)),
        "oblique" => Some(StyleWord::Style(FontStyle::Oblique)),
        "roman" => Some(StyleWord::Style(FontStyle::Normal)),
        // "Normal" resets every field in Pango; for Poise the defaults already hold.
        "normal" | "small-caps" | "all-small-caps" | "petite-caps" | "all-petite-caps"
        | "unicase" | "title-caps" | "ultra-condensed" | "extra-condensed" | "condensed"
        | "semi-condensed" | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded"
        | "not-rotated" | "south" | "upside-down" | "north" | "rotated-left" | "east"
        | "rotated-right" | "west" => Some(StyleWord::Ignored),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_owners_sway_font() {
        let d = FontDescription::parse("pango:Sans Medium 10").unwrap();
        assert_eq!(d.families, vec!["Sans".to_string()]);
        assert_eq!(d.weight, 500);
        assert_eq!(d.style, FontStyle::Normal);
        assert_eq!(d.size_pt, Some(10.0));
        assert!((d.size_px().unwrap() - 13.333).abs() < 0.01);
    }

    #[test]
    fn parses_family_lists_styles_and_pixel_sizes() {
        let d = FontDescription::parse("pango:DejaVu Sans Mono, Noto Color Emoji Bold Italic 9")
            .unwrap();
        assert_eq!(d.families, vec!["DejaVu Sans Mono", "Noto Color Emoji"]);
        assert_eq!(d.weight, 700);
        assert_eq!(d.style, FontStyle::Italic);
        assert_eq!(d.size_pt, Some(9.0));

        let d = FontDescription::parse("Iosevka Term 11px").unwrap();
        assert_eq!(d.families, vec!["Iosevka Term"]);
        assert_eq!(d.size_px(), Some(11.0));

        let d = FontDescription::parse("pango:monospace 8").unwrap();
        assert_eq!(d.families, vec!["monospace"]);
        assert_eq!(d.weight, 400);
    }

    #[test]
    fn a_family_ending_in_a_number_keeps_it_when_a_size_follows() {
        let d = FontDescription::parse("Font Awesome 6 Free 10").unwrap();
        assert_eq!(d.families, vec!["Font Awesome 6 Free"]);
        assert_eq!(d.size_pt, Some(10.0));
    }

    #[test]
    fn pango_string_round_trips() {
        for src in [
            "Sans Medium 10",
            "DejaVu Sans Mono, Noto Color Emoji Bold Italic 9",
            "Iosevka Term 11px",
            "monospace",
            "Bold 12",
        ] {
            let d = FontDescription::parse(src).unwrap();
            assert_eq!(
                FontDescription::parse(&d.to_pango_string()),
                Some(d),
                "{src}"
            );
        }
    }

    #[test]
    fn sizes_and_styles_only_and_empty() {
        let d = FontDescription::parse("Bold 12").unwrap();
        assert!(d.families.is_empty());
        assert_eq!(d.weight, 700);
        assert!(FontDescription::parse("pango:").is_none());
        assert!(FontDescription::parse("   ").is_none());
    }
}
