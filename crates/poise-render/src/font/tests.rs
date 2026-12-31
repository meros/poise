//! Fonts that are there or not, and text that fits or not.

use cosmic_text::{Family, Weight};
use poise_types::{FontDescription, FontFamily};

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

    let (glyphs_1x, w_1x, h_1x) = atlas.layout_text_line_default("Poise Compositor", 400.0, 14.0);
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
    let (glyphs_2x, w_2x, h_2x) = atlas.layout_text_line_default("Poise Compositor", 800.0, 28.0);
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
    let (glyphs, width, _) = atlas.layout_text_line_default("ÅÄÖ åäö Øø Éé — – … •", 500.0, 16.0);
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
    let text = "Program Overview";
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

/// A line that is kept from another frame is the one that would be shaped now: each way of drawing
/// a text has its own, and there is an end to how many are kept.
#[test]
fn a_kept_line_is_as_one_shaped_now() {
    let fonts = system_settings(None);
    let mut atlas = GlyphAtlas::with_fonts(&fonts);
    let bold = TextFont::default().with_weight(700);
    let plain = TextFont::default();
    let ways = [
        (&plain, 80.0, 14.0),
        (&plain, 400.0, 14.0),
        (&bold, 400.0, 14.0),
        (&plain, 400.0, 21.0),
    ];
    let place = |glyphs: Vec<PositionedGlyph>| -> Vec<(f32, f32, f32)> {
        glyphs.iter().map(|g| (g.x, g.y, g.w)).collect()
    };
    for _ in 0..2 {
        for (font, wide, size) in ways {
            let kept = atlas.layout_text_line("A letter to the tax office", font, wide, size);
            let now = GlyphAtlas::with_fonts(&fonts).layout_text_line(
                "A letter to the tax office",
                font,
                wide,
                size,
            );
            assert_eq!((kept.1, kept.2), (now.1, now.2));
            assert_eq!(place(kept.0), place(now.0));
        }
    }
    assert_eq!(atlas.lines.len(), 1);
    for i in 0..2 * MAX_LINES {
        let _ = atlas.layout_text_line(&format!("{i}"), &plain, 100.0 + i as f32, 14.0);
        let _ = atlas.layout_text_line("one", &plain, 100.0 + i as f32, 14.0);
        assert!(atlas.lines.len() <= MAX_LINES);
        assert!(atlas.lines["one"].len() <= MAX_WAYS);
    }
}
