//! What the command palette draws, one function per piece.
//!
//! Pieces of equal `z_index` paint in the order they are pushed, so the order of the calls matters.

use std::collections::BTreeMap;

use poise_math::{LinearRgba, Mat4, Oklch, Rect, Squircle};
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride};
use poise_wm::{GlassSurfaceKind, LayerEffects, LayoutDiff, WindowId, WmState};

use super::{CommandPaletteMode, PaletteSuggestion, Surfaces};

impl CommandPaletteMode {
    pub(super) fn draw(
        &self,
        wm: &WmState,
        surfaces: Surfaces<'_>,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let mut overrides = Vec::new();
        push_veil(&mut overrides, output_rect);
        if let Some(diff) = &self.preview_diff {
            for (i, ghost) in ghosts(wm, diff, output_rect).into_iter().enumerate() {
                push_ghost(&mut overrides, surfaces, i, ghost, output_rect);
            }
        }
        if output_rect.w >= 260.0 && output_rect.h >= 180.0 {
            self.push_palette(&mut overrides, Self::palette_card_rect(output_rect));
        }
        overrides
    }

    /// The palette card and all that is on it.
    fn push_palette(&self, overrides: &mut Vec<SceneOverride>, card_rect: Rect) {
        self.push_card(overrides, card_rect);
        let input_rect = Rect::new(
            card_rect.x + 16.0,
            card_rect.y + 14.0,
            (card_rect.w - 32.0).max(120.0),
            36.0,
        );
        self.push_input_well(overrides, input_rect);
        let badge_rect = self.push_preview_badge(overrides, input_rect);
        self.push_query(overrides, input_rect, badge_rect.x - 12.0);
        push_divider(overrides, card_rect);
        self.push_chips(overrides, card_rect);
        push_legend(overrides, card_rect);
    }

    /// The rim turns greener while a preview is attached.
    fn focus_rim(&self) -> LinearRgba {
        if self.preview_diff.is_some() {
            Oklch::new(0.84, 0.17, 178.0, 0.96).to_linear_rgba()
        } else {
            Oklch::new(0.82, 0.16, 214.0, 0.95).to_linear_rgba()
        }
    }

    /// The card's glow, glass and pulsing rim.
    fn push_card(&self, overrides: &mut Vec<SceneOverride>, card_rect: Rect) {
        let card_radius = 20.0_f32;
        let phase_rad = (self.phase_ms as f32) * 0.004;
        let rim_pulse = 0.38 + 0.06 * phase_rad.sin();

        let card_material = LayerEffects {
            blur: true,
            liquid_glass: true,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.52,
            reflection: 0.46,
            frost_radius: 16.0,
            frost: 0.54,
            absorb: 0.16,
            bezel: 11.0,
            thickness: 33.0,
            fill_color: "#0b1526".to_string(),
            fill_alpha: 0.50,
            ..LayerEffects::default()
        };

        // Outer ambient Oklch glow behind the floating palette card
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_010),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.70, 0.16, 206.0, 0.24).to_linear_rgba(),
            },
            local_rect: card_rect.expand(4.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(card_radius + 4.0)),
            z_index: 739,
        });

        // Main frosted linear F16 Liquid Glass palette surface
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_011),
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(card_material),
                radii: [card_radius; 4],
                feather: 1.2,
            },
            local_rect: card_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: None,
            z_index: 740,
        });

        // Active Oklch C^2 squircle focus border around palette card
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_012),
            kind: SceneNodeKind::HaloOutline {
                color: self.focus_rim(),
                thickness: 2.0,
                rim_highlight: rim_pulse,
            },
            local_rect: card_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: Some(Squircle::smooth(card_radius)),
            z_index: 741,
        });
    }

    /// The field for the query, with the prompt orb on its left.
    fn push_input_well(&self, overrides: &mut Vec<SceneOverride>, input_rect: Rect) {
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_013),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.16, 0.028, 232.0, 0.72).to_linear_rgba(),
            },
            local_rect: input_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(10.0)),
            z_index: 742,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_014),
            kind: SceneNodeKind::HaloOutline {
                color: Oklch::new(0.78, 0.14, 198.0, 0.78).to_linear_rgba(),
                thickness: 1.4,
                rim_highlight: 0.30,
            },
            local_rect: input_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(10.0)),
            z_index: 743,
        });

        // Left glowing AI intent prompt orb inside input well
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_015),
            kind: SceneNodeKind::SolidRect {
                color: self.focus_rim(),
            },
            local_rect: Rect::new(input_rect.x + 12.0, input_rect.y + 12.0, 12.0, 12.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(6.0, 2.0)),
            z_index: 744,
        });
    }

    /// Pill on the right of the input well: is a preview attached, and how sure is it?
    /// Returns its place.
    fn push_preview_badge(&self, overrides: &mut Vec<SceneOverride>, input_rect: Rect) -> Rect {
        // Right confidence / preview status pill inside input well
        let badge_w = if self.preview_diff.is_some() {
            64.0
        } else {
            42.0
        };
        let badge_rect = Rect::new(
            input_rect.right() - badge_w - 8.0,
            input_rect.y + 8.0,
            badge_w,
            20.0,
        );
        let badge_color = if self.preview_diff.is_some() {
            Oklch::new(0.80, 0.17, 158.0, 0.28).to_linear_rgba()
        } else {
            Oklch::new(0.68, 0.10, 224.0, 0.22).to_linear_rgba()
        };
        let badge_rim = if self.preview_diff.is_some() {
            Oklch::new(0.84, 0.17, 158.0, 0.94).to_linear_rgba()
        } else {
            Oklch::new(0.76, 0.10, 224.0, 0.72).to_linear_rgba()
        };
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_016),
            kind: SceneNodeKind::SolidRect { color: badge_color },
            local_rect: badge_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(6.0)),
            z_index: 744,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_017),
            kind: SceneNodeKind::HaloOutline {
                color: badge_rim,
                thickness: 1.2,
                rim_highlight: 0.28,
            },
            local_rect: badge_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(6.0)),
            z_index: 745,
        });
        let conf_fill = self.preview_confidence.unwrap_or(0.65).clamp(0.25, 1.0);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_018),
            kind: SceneNodeKind::SolidRect { color: badge_rim },
            local_rect: Rect::new(
                badge_rect.x + 7.0,
                badge_rect.y + 7.5,
                (badge_rect.w - 14.0) * conf_fill,
                5.0,
            ),
            transform: Mat4::IDENTITY,
            opacity: 0.94,
            clip: Some(Squircle::new(2.5, 2.0)),
            z_index: 745,
        });

        badge_rect
    }

    /// The query as one capsule per word, then the caret. Nothing goes right of `max_token_right`.
    fn push_query(
        &self,
        overrides: &mut Vec<SceneOverride>,
        input_rect: Rect,
        max_token_right: f32,
    ) {
        let mut cursor_x = input_rect.x + 32.0;
        let token_y = input_rect.y + 14.5;
        if self.query.trim().is_empty() {
            // Subtle placeholder bar when query is empty
            let ph_w = (max_token_right - cursor_x).clamp(24.0, 140.0);
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_020),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.64, 0.04, 224.0, 0.42).to_linear_rgba(),
                },
                local_rect: Rect::new(cursor_x, token_y, ph_w, 7.0),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(3.5, 2.0)),
                z_index: 744,
            });
        } else {
            for (tok_i, word) in self.query.split_whitespace().take(12).enumerate() {
                let w = ((word.len() as f32) * 6.0 + 8.0).clamp(14.0, 64.0);
                if cursor_x + w > max_token_right {
                    break;
                }
                let is_highlight = word.ends_with('%')
                    || matches!(
                        word.to_ascii_lowercase().as_str(),
                        "left" | "right" | "top" | "bottom" | "put" | "tile" | "pin"
                    );
                let tok_color = if is_highlight {
                    Oklch::new(0.86, 0.16, 184.0, 0.94).to_linear_rgba()
                } else {
                    Oklch::new(0.94, 0.03, 215.0, 0.90).to_linear_rgba()
                };
                overrides.push(SceneOverride::InjectNode {
                    id: SceneNodeId(u64::MAX - 70_020 - (tok_i as u64)),
                    kind: SceneNodeKind::SolidRect { color: tok_color },
                    local_rect: Rect::new(cursor_x, token_y, w, 7.0),
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    clip: Some(Squircle::new(3.5, 2.0)),
                    z_index: 744,
                });
                cursor_x += w + 5.0;
            }
        }

        // Luminous vertical typing caret inside input well
        let caret_x = cursor_x.min(max_token_right);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 70_035),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.95, 0.08, 182.0, 0.98).to_linear_rgba(),
            },
            local_rect: Rect::new(caret_x, input_rect.y + 9.0, 2.5, 18.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(1.2, 2.0)),
            z_index: 745,
        });
    }

    /// One chip per suggestion; the selected one is raised.
    fn push_chips(&self, overrides: &mut Vec<SceneOverride>, card_rect: Rect) {
        let chip_rects = Self::chip_rects(card_rect, self.suggestions.len());
        for (i, (chip_rect, sug)) in chip_rects.into_iter().zip(&self.suggestions).enumerate() {
            push_chip(overrides, i, chip_rect, sug, i == self.selected_index);
        }
    }
}

/// Where a window would be after the previewed change.
#[derive(Clone, Copy)]
struct Ghost {
    win: WindowId,
    target_rect: Rect,
    changed: bool,
    is_primary: bool,
}

/// Darkens the desktop, so that the palette and the previewed tiles stand out.
fn push_veil(overrides: &mut Vec<SceneOverride>, output_rect: Rect) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 70_000),
        kind: SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.005, 0.009, 0.018, 0.56),
        },
        local_rect: output_rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: None,
        z_index: 640,
    });
}

/// The windows of the workspace that the preview is for, the changed and the largest ones last (on top).
fn ghosts(wm: &WmState, diff: &LayoutDiff, output_rect: Rect) -> Vec<Ghost> {
    let target_ws = diff
        .window_changes
        .iter()
        .find_map(|wc| wc.after_workspace)
        .or_else(|| wm.active_workspace_id());

    let mut tile_map: BTreeMap<WindowId, (Rect, bool)> = BTreeMap::new();
    for wc in &diff.window_changes {
        if wc.after.is_empty() {
            continue;
        }
        if target_ws.is_some() && wc.after_workspace != target_ws {
            continue;
        }
        tile_map.insert(wc.window, (wc.after, true));
    }
    if let Some(ws_id) = target_ws {
        for (&win, &nid) in &wm.window_to_node {
            if tile_map.contains_key(&win) || diff.closed_windows.contains(&win) {
                continue;
            }
            if diff.window_changes.iter().any(|wc| wc.window == win) {
                continue;
            }
            let Some(c) = wm.containers.get(&nid) else {
                continue;
            };
            if c.workspace == ws_id && !wm.scratchpad.contains(&nid) && !c.rect.is_empty() {
                tile_map.insert(win, (c.rect, false));
            }
        }
    }

    let mut ghosts: Vec<Ghost> = tile_map
        .into_iter()
        .map(|(win, (target_rect, changed))| {
            let is_primary = diff.focus_after == Some(win) || target_rect.w >= output_rect.w * 0.50;
            Ghost {
                win,
                target_rect,
                changed,
                is_primary,
            }
        })
        .collect();
    ghosts.sort_by_key(|g| (g.is_primary, g.changed, g.win.raw()));

    ghosts
}

/// One previewed window: aura, live clone, ring, and a beacon with the width it gets.
fn push_ghost(
    overrides: &mut Vec<SceneOverride>,
    surfaces: Surfaces<'_>,
    i: usize,
    ghost: Ghost,
    output_rect: Rect,
) {
    let Ghost {
        win,
        target_rect,
        changed,
        is_primary,
    } = ghost;
    let base_id = u64::MAX - 70_200 - (i as u64) * 6;
    let z_off = (i as i32) * 4;
    let (outline_color, glow_color) = if is_primary && changed {
        (
            Oklch::new(0.84, 0.17, 174.0, 0.98).to_linear_rgba(),
            Oklch::new(0.76, 0.15, 174.0, 0.24).to_linear_rgba(),
        )
    } else if changed {
        (
            Oklch::new(0.78, 0.18, 258.0, 0.96).to_linear_rgba(),
            Oklch::new(0.72, 0.16, 258.0, 0.20).to_linear_rgba(),
        )
    } else {
        (
            Oklch::new(0.64, 0.07, 232.0, 0.72).to_linear_rgba(),
            Oklch::new(0.55, 0.05, 232.0, 0.10).to_linear_rgba(),
        )
    };

    // Outer Oklch target aura
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(base_id),
        kind: SceneNodeKind::SolidRect { color: glow_color },
        local_rect: target_rect.expand(2.5),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::smooth(13.0)),
        z_index: 650 + z_off,
    });

    // Translucent zero-copy CloneNode at the target layout rectangle
    if let Some(surface) = surfaces(win) {
        let ghost_rect = target_rect.inset(3.0);
        if !ghost_rect.is_empty() {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 1),
                kind: SceneNodeKind::CloneNode {
                    source: surface,
                    window: Some(win),
                    prefer_mipmapped: true,
                },
                local_rect: ghost_rect,
                transform: Mat4::IDENTITY,
                opacity: if changed { 0.80 } else { 0.62 },
                clip: Some(Squircle::smooth(9.0)),
                z_index: 651 + z_off,
            });
        }
    }

    // Crisp hollow Oklch C^2 squircle target ring
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(base_id + 2),
        kind: SceneNodeKind::HaloOutline {
            color: outline_color,
            thickness: if changed { 3.0 } else { 1.8 },
            rim_highlight: if is_primary {
                0.38
            } else if changed {
                0.28
            } else {
                0.14
            },
        },
        local_rect: target_rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::smooth(11.0)),
        z_index: 652 + z_off,
    });

    // Top-left spatial target beacon dot + proportional width ratio pill
    if changed && target_rect.w >= 88.0 && target_rect.h >= 48.0 {
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 3),
            kind: SceneNodeKind::SolidRect {
                color: outline_color,
            },
            local_rect: Rect::new(target_rect.x + 12.0, target_rect.y + 12.0, 8.0, 8.0),
            transform: Mat4::IDENTITY,
            opacity: 0.96,
            clip: Some(Squircle::new(4.0, 2.0)),
            z_index: 653 + z_off,
        });
        let ratio_w = ((target_rect.w / output_rect.w.max(1.0)) * 72.0).clamp(16.0, 72.0);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 4),
            kind: SceneNodeKind::SolidRect {
                color: outline_color,
            },
            local_rect: Rect::new(target_rect.x + 26.0, target_rect.y + 13.5, ratio_w, 5.0),
            transform: Mat4::IDENTITY,
            opacity: 0.88,
            clip: Some(Squircle::new(2.5, 2.0)),
            z_index: 653 + z_off,
        });
    }
}

/// Thin line between the input well and the chips.
fn push_divider(overrides: &mut Vec<SceneOverride>, card_rect: Rect) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 70_036),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.72, 0.06, 224.0, 0.24).to_linear_rgba(),
        },
        local_rect: Rect::new(
            card_rect.x + 16.0,
            card_rect.y + 57.0,
            (card_rect.w - 32.0).max(40.0),
            1.5,
        ),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: None,
        z_index: 744,
    });
}

/// Glass of the selected chip.
fn chip_glass() -> LayerEffects {
    LayerEffects {
        blur: true,
        liquid_glass: true,
        surface: GlassSurfaceKind::ConvexSquircle,
        refraction: 1.44,
        reflection: 0.34,
        frost_radius: 10.0,
        frost: 0.44,
        absorb: 0.12,
        bezel: 6.0,
        thickness: 18.0,
        fill_color: "#122138".to_string(),
        fill_alpha: 0.46,
        ..LayerEffects::default()
    }
}

/// One chip: body and ring, category dot, label.
fn push_chip(
    overrides: &mut Vec<SceneOverride>,
    i: usize,
    chip_rect: Rect,
    sug: &PaletteSuggestion,
    is_selected: bool,
) {
    let cat_color = CommandPaletteMode::category_color(&sug.category);
    let chip_base = u64::MAX - 70_050 - (i as u64) * 5;

    // Selected chip gets frosted LiquidGlassRect elevation + luminous Oklch HaloOutline;
    // unselected chips get sleek translucent dark-glass pills with category dot + label bar.
    if is_selected {
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(chip_base),
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(chip_glass()),
                radii: [10.0; 4],
                feather: 1.0,
            },
            local_rect: chip_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: None,
            z_index: 745,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(chip_base + 1),
            kind: SceneNodeKind::HaloOutline {
                color: cat_color,
                thickness: 2.0,
                rim_highlight: 0.40,
            },
            local_rect: chip_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: Some(Squircle::smooth(10.0)),
            z_index: 746,
        });
    } else {
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(chip_base),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.20, 0.03, 232.0, 0.62).to_linear_rgba(),
            },
            local_rect: chip_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(10.0)),
            z_index: 745,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(chip_base + 1),
            kind: SceneNodeKind::HaloOutline {
                color: Oklch::new(0.58, 0.05, 228.0, 0.44).to_linear_rgba(),
                thickness: 1.0,
                rim_highlight: 0.16,
            },
            local_rect: chip_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.90,
            clip: Some(Squircle::smooth(10.0)),
            z_index: 746,
        });
    }

    // Category-colored Oklch dot on left side of chip
    let dot_y = chip_rect.y + (chip_rect.h - 8.0) * 0.5;
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(chip_base + 2),
        kind: SceneNodeKind::SolidRect { color: cat_color },
        local_rect: Rect::new(chip_rect.x + 10.0, dot_y, 8.0, 8.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(4.0, 2.0)),
        z_index: 747,
    });

    // Proportional suggestion label capsule bar
    let bar_max = (chip_rect.w - 34.0).max(18.0);
    let bar_w = ((sug.label.len() as f32) * 5.8).clamp(24.0, bar_max);
    let bar_y = chip_rect.y + (chip_rect.h - 5.0) * 0.5;
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(chip_base + 3),
        kind: SceneNodeKind::SolidRect {
            color: if is_selected {
                Oklch::new(0.95, 0.03, 210.0, 0.96).to_linear_rgba()
            } else {
                Oklch::new(0.78, 0.03, 224.0, 0.72).to_linear_rgba()
            },
        },
        local_rect: Rect::new(chip_rect.x + 24.0, bar_y, bar_w, 5.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(2.5, 2.0)),
        z_index: 747,
    });
}

/// Hints at the bottom: Enter, Tab, Escape.
fn push_legend(overrides: &mut Vec<SceneOverride>, card_rect: Rect) {
    let legend_y = card_rect.bottom() - 15.0;
    let legend_specs = [
        (
            card_rect.x + 22.0,
            Oklch::new(0.82, 0.17, 152.0, 1.0).to_linear_rgba(),
            34.0_f32,
        ),
        (
            card_rect.x + 76.0,
            Oklch::new(0.80, 0.15, 206.0, 1.0).to_linear_rgba(),
            30.0_f32,
        ),
        (
            card_rect.right() - 62.0,
            Oklch::new(0.72, 0.19, 28.0, 1.0).to_linear_rgba(),
            28.0_f32,
        ),
    ];
    for (i, (lx, color, lw)) in legend_specs.into_iter().enumerate() {
        let lid = u64::MAX - 70_090 - (i as u64) * 2;
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(lid),
            kind: SceneNodeKind::SolidRect { color },
            local_rect: Rect::new(lx, legend_y, 7.0, 7.0),
            transform: Mat4::IDENTITY,
            opacity: 0.96,
            clip: Some(Squircle::new(3.5, 2.0)),
            z_index: 748,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(lid + 1),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.74, 0.03, 224.0, 0.56).to_linear_rgba(),
            },
            local_rect: Rect::new(lx + 11.0, legend_y + 1.5, lw, 4.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(2.0, 2.0)),
            z_index: 748,
        });
    }
}
