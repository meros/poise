//! Colours, fades and the places of tags.

use poise_desktop::Resize;

use super::*;
use crate::edge::brush::{bar_glass, glass_of};
use crate::edge::fade::{ACCELERATE, DECELERATE, STANDARD, curve};
use crate::edge::palette::{DARK, LIGHT, WHITE, fill, luminance};
use crate::edge::panels::{seams, tag_place};

#[test]
fn titles_take_the_glass_of_the_bar_under_either_name() {
    // Each glass is told by its frost.
    let frost = |names: &[(&str, f32)]| {
        let config = names.iter().map(|&(name, frost)| {
            let glass = LayerEffects {
                frost,
                ..bar_glass()
            };
            (name.to_string(), glass)
        });
        glass_of(&config.collect(), &DARK, 32.0).frost
    };
    let (strip, new, old) = (
        ("tab-strip", 0.1),
        ("posture-bar", 0.2),
        ("swaypplet-bar", 0.3),
    );
    assert_eq!(frost(&[new]), 0.2);
    assert_eq!(frost(&[old]), 0.3);
    assert_eq!(frost(&[old, new]), 0.2);
    assert_eq!(frost(&[old, new, strip]), 0.1);
    assert_eq!(frost(&[]), bar_glass().frost);
}

#[test]
fn a_flat_window_casts_none_of_the_shadow_that_the_config_shapes() {
    let own = WindowShadow {
        color: Srgba::new(0.0, 0.0, 0.0, 0.6),
        inactive_color: Some(Srgba::new(0.0, 0.0, 0.0, 0.4)),
        ..WindowShadow::default()
    };
    let style = EdgeStyle {
        shadows: true,
        shadow: Some(own),
        ..EdgeStyle::default()
    };
    for (focused, full) in [(true, 0.6), (false, 0.4)] {
        for (lift, want) in [(0.0, 0.0), (1.0, full)] {
            let [main, contact] = shadows(&style, lift, focused);
            assert_eq!(
                main.color_for(focused).a,
                want,
                "lift {lift}, focused {focused}"
            );
            assert_eq!(contact.color_for(focused).a, 0.0);
        }
    }
}

#[test]
fn the_outside_line_is_in_the_other_tone() {
    // Posture's accent step 11 in light and in dark, and the accent of the dark config.
    let light = poise_math::Oklch::new(0.45, 0.08, 155.0, 1.0).to_linear_rgba();
    let dark = poise_math::Oklch::new(0.84, 0.09, 150.0, 1.0).to_linear_rgba();
    assert_eq!(outside_line(light), (WHITE.to_linear(), 0.60));
    assert_eq!(outside_line(dark), (BLACK.to_linear(), 0.45));
    assert_eq!(
        outside_line(hex(0x68_9d6a).to_linear()),
        (BLACK.to_linear(), 0.45)
    );
}

#[test]
fn the_ring_is_seen_over_every_grey() {
    // The ring against what is just outside it, as measured for the design (2.51 and 2.12).
    for (l, c, h, least) in [(0.45, 0.08, 155.0, 2.4), (0.84, 0.09, 150.0, 2.0)] {
        let ring = poise_math::Oklch::new(l, c, h, 1.0).to_linear_rgba();
        let (line, alpha) = outside_line(ring);
        for grey in 0..=255_u8 {
            let g = f32::from(grey) / 255.0;
            let over = lerp(g, line.r, alpha);
            let outside = luminance(Srgba::new(over, over, over, 1.0).to_linear());
            let ring = luminance(ring);
            let contrast = (ring.max(outside) + 0.05) / (ring.min(outside) + 0.05);
            assert!(contrast >= least, "grey {grey}: {contrast}");
        }
    }
}

#[test]
fn a_fill_looks_as_it_does_in_srgb() {
    for tone in [&LIGHT, &DARK] {
        let f = fill(tone.ink, tone.active, tone.glass_seen);
        let backdrop = tone.glass_seen.to_linear();
        let drawn = lerp(backdrop.g, f.g, f.a);
        let wanted = Srgba::new(
            0.0,
            lerp(tone.glass_seen.g, tone.ink.g, tone.active),
            0.0,
            1.0,
        )
        .to_linear()
        .g;
        assert!((drawn - wanted).abs() < 0.01, "{drawn} {wanted}");
    }
}

#[test]
fn an_urgent_ring_breathes_twice_and_then_holds_still() {
    assert!(breath(1000, 1000) > 0.99);
    assert!(breath(1000, 1550) < 0.26);
    assert!(breath(1000, 2650) < 0.26);
    assert!(breath(1000, 3200) > 0.99);
    assert!(breath(1000, 90_000) > 0.99);
}

#[test]
fn curves_start_and_end_where_they_should_and_never_turn() {
    for c in [STANDARD, DECELERATE, ACCELERATE] {
        let mut last = 0.0;
        for i in 0..=50 {
            let v = curve(c, i as f32 / 50.0);
            assert!(v >= last - 1e-3 && v <= 1.0 + 1e-3, "{c:?} {i} {v}");
            last = v;
        }
        assert!((last - 1.0).abs() < 1e-3);
    }
    assert!(curve(DECELERATE, 0.3) > 0.6 && curve(ACCELERATE, 0.5) < 0.5);
}

#[test]
fn only_what_is_loose_has_a_shadow() {
    assert!(shadow_parts(0.0).iter().all(|(alpha, ..)| *alpha == 0.0));
    assert_eq!(shadow_parts(1.0), [(0.26, 26.0, 8.0), (0.22, 3.0, 1.0)]);
    let [main, contact] = shadow_parts(2.0);
    assert!((main.0 - 0.42).abs() < 1e-6 && main.1 == 60.0 && main.2 == 22.0);
    assert!((contact.0 - 0.20).abs() < 1e-6 && contact.1 == 6.0 && contact.2 == 2.0);
}

fn resize(edges: Edges) -> Resize {
    Resize {
        space: None,
        rect: Rect::new(4.0, 4.0, 640.0, 850.0),
        edges,
        gap: 4.0,
        share: Some(0.45),
        held: true,
        serial: 0,
    }
}

#[test]
fn the_seam_lies_in_the_gap_and_the_tag_beside_it() {
    let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
    let right = resize(Edges {
        right: true,
        ..Edges::NONE
    });
    let marks = seams(&right);
    assert_eq!(marks, [Some(Rect::new(643.0, 381.0, 6.0, 96.0)), None]);
    let tag = tag_place(&right, marks, 120.0, screen);
    assert_eq!(tag, Rect::new(666.0, 415.0, 120.0, 28.0));
    // No room on the right: on the other side.
    let narrow = Rect::new(0.0, 0.0, 700.0, 900.0);
    assert!(tag_place(&right, marks, 120.0, narrow).right() < 643.0);
}

#[test]
fn a_fade_that_turns_round_starts_where_it_is() {
    let mut fade = Fade::at(0.0_f32, 100.0);
    fade.head(1.0, true, 1000);
    let half = fade.now(1030);
    assert!(half > 0.0 && half < 1.0);
    fade.head(0.0, true, 1030);
    assert!((fade.now(1030) - half).abs() < 1e-6);
    assert!(fade.draw(1100) > 0.0 && !fade.done());
    assert!(fade.draw(1130) == 0.0 && fade.done());
}

#[test]
fn a_change_of_state_shows_a_first_step_at_once() {
    let mut ring = Fade::at(0.0_f32, STATE_MS);
    ring.head_in(1.0, STATE_MS, true, 1000);
    let first = ring.draw(1000);
    assert!(first > 0.0 && first < 1.0, "{first}");
    assert!(ring.draw(1000 + STATE_MS as u64) == 1.0 && ring.done());
    // At rest it is there at once, as before.
    ring.head_in(0.0, STATE_MS, false, 2000);
    assert!(ring.draw(2000) == 0.0 && ring.done());
}

#[test]
fn what_was_hidden_joins_a_fade_where_the_others_are() {
    let mut lead = Fade::at(0.0_f32, PALETTE_MS);
    let mut seen = Fade::at(0.0_f32, STATE_MS);
    let mut hidden = seen;
    lead.head(1.0, true, 1000);
    seen.head_beside(1.0, &lead, true, 1000);
    assert_eq!(seen.now(1200), lead.now(1200));
    hidden.head_beside(1.0, &lead, true, 1200);
    assert_eq!(hidden.now(1200), lead.now(1200));
    // Shown long after, it is there at once.
    let mut late = Fade::at(0.0_f32, STATE_MS);
    late.head_beside(1.0, &lead, true, 90_000);
    assert!(late.draw(90_000) == 1.0 && late.done());
    // A change of focus is quick again.
    seen.head_in(0.0, STATE_MS, true, 2000);
    assert_eq!(seen.now(2150), 0.0);
}

#[test]
fn the_ends_of_a_palette_fade_are_exact() {
    let palette = |tone: Tone, ring: u32| {
        let c = |rgb| hex(rgb).to_linear();
        Palette::new(c(ring), c(0xa8_9984), c(0xcc_241d), c(ring), tone)
    };
    let (dark, light) = (palette(DARK, 0xa0_dcac), palette(LIGHT, 0x2f_5d3a));
    let mut fade = Fade::at(dark, PALETTE_MS);
    fade.head(light, true, 1000);
    let start = fade.draw(1000);
    assert_eq!(start.tone, dark.tone);
    assert!((start.ring.g - dark.ring.g).abs() < 1e-3);
    let half = fade.draw(1100);
    assert!(half != dark && half != light);
    assert_eq!(fade.draw(1500), light);
    assert!(fade.done());
}

#[test]
fn dimming_is_as_strong_as_its_number_says() {
    let black = Srgba::new(0.0, 0.0, 0.0, 1.0);
    for part in [0.1, 0.35, 0.8, 1.0] {
        let over = dimming(black, part);
        for content in [0.2, 0.5, 0.95, 1.0] {
            let under = Srgba::new(content, content, content, 1.0).to_linear().r;
            let seen = LinearRgba::new(under * (1.0 - over.a), 0.0, 0.0, 1.0);
            let want = content * (1.0 - part);
            assert!((seen.to_srgba().r - want).abs() < 0.03, "{part} {content}");
        }
    }
    // Red over black content is that part of the red.
    let over = dimming(hex(0x90_0000), 0.5);
    let seen = LinearRgba::new(over.r * over.a, 0.0, 0.0, 1.0).to_srgba();
    assert!((seen.r - 0.5 * f32::from(0x90_u8) / 255.0).abs() < 1e-3);
    assert_eq!(dimming(black, 0.0).a, 0.0);
}

#[test]
fn tags_speak_in_sentences() {
    assert_eq!(sentence("needs_approval"), "Needs approval");
    assert_eq!(sentence(""), "");
}

#[test]
fn the_capsules_are_at_the_pointer_and_stay_on_their_edges() {
    use crate::edge::panels::{seam_capsules, seam_tag_place};
    use poise_desktop::{SeamMark, Seams};
    use poise_math::Point;
    let mark = |rect| {
        Some(SeamMark {
            rect,
            shares: [0.6, 0.4],
        })
    };
    let mut on = Seams {
        space: poise_desktop::SpaceId(1),
        upright: mark(Rect::new(640.0, 0.0, 4.0, 800.0)),
        level: None,
        at: Point::new(641.0, 300.0),
        held: true,
    };
    let [upright, level] = seam_capsules(&on);
    assert_eq!(upright, Some(Rect::new(639.0, 252.0, 6.0, 96.0)));
    assert_eq!(level, None);
    // Near its end it stays on the edge.
    on.at.y = 790.0;
    assert_eq!(seam_capsules(&on)[0].expect("one").bottom(), 800.0);
    // The tag is beside the edge, on the other side when there is no room.
    let screen = Rect::new(0.0, 0.0, 1280.0, 800.0);
    assert_eq!(seam_tag_place(&on, 120.0, screen).x, 661.0);
    let narrow = Rect::new(0.0, 0.0, 700.0, 800.0);
    assert_eq!(seam_tag_place(&on, 120.0, narrow).right(), 623.0);
    // Where two meet they are shorter.
    on.level = mark(Rect::new(644.0, 400.0, 600.0, 4.0));
    on.at.y = 402.0;
    let [upright, level] = seam_capsules(&on);
    assert_eq!(upright.expect("one").h, 56.0);
    assert_eq!(level, Some(Rect::new(644.0, 399.0, 56.0, 6.0)));
}
