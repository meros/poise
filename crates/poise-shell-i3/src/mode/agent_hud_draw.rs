//! What the agent HUD draws, one function per piece.
//!
//! Pieces of equal `z_index` paint in the order they are pushed, so the order of the calls matters.

use poise_math::{LinearRgba, Mat4, Oklch, Rect, Squircle};
use poise_presence::AgentStatus;
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride};
use poise_wm::{GlassSurfaceKind, LayerEffects, WmState};

use super::{AgentHudCard, AgentHudMode, Surfaces};

/// Space between the edge of the deck and what is in it.
const PAD: f32 = 14.0;
const HEADER_H: f32 = 24.0;
const FOOTER_H: f32 = 22.0;
const APPROVAL_BAR_H: f32 = 46.0;
/// Space between the cards and the approval bar.
const APPROVAL_BAR_GAP: f32 = 10.0;

impl AgentHudMode {
    pub(super) fn draw(
        &self,
        wm: &WmState,
        surfaces: Surfaces<'_>,
        output_rect: Rect,
    ) -> Vec<SceneOverride> {
        let cards = Self::collect_cards(wm);
        let selected_idx = self.selected_index.min(cards.len().saturating_sub(1));
        let deck_rect = deck_rect(output_rect);

        let mut overrides = Vec::new();
        push_scrim(&mut overrides, output_rect);
        push_deck(&mut overrides, deck_rect);
        self.push_header(&mut overrides, deck_rect, &cards, selected_idx);
        let cards_area = self.cards_area(deck_rect);
        self.push_cards(
            &mut overrides,
            wm,
            surfaces,
            &cards,
            selected_idx,
            cards_area,
        );
        if self.pending_approvals > 0 {
            self.push_approval_bar(&mut overrides, deck_rect, cards_area);
        }
        push_control_cues(&mut overrides, deck_rect);
        overrides
    }

    /// The strip on top: title, focus guard pill, approval badge, one status dot per card.
    fn push_header(
        &self,
        overrides: &mut Vec<SceneOverride>,
        deck_rect: Rect,
        cards: &[AgentHudCard],
        selected_idx: usize,
    ) {
        let header_y = deck_rect.y + PAD;
        let title_w = push_title(overrides, deck_rect, header_y);
        let mut header_pill_x = deck_rect.x + PAD + 18.0 + title_w + 14.0;
        if self.focus_guard_active {
            header_pill_x += push_focus_guard_pill(overrides, header_pill_x, header_y) + 10.0;
        }
        if self.pending_approvals > 0 {
            self.push_approval_badge(overrides, header_pill_x, header_y);
        }
        self.push_status_dots(overrides, deck_rect, header_y, cards, selected_idx);
        push_header_divider(overrides, deck_rect, header_y);
    }

    /// Amber pill with one pip per pending approval, at most five.
    fn push_approval_badge(
        &self,
        overrides: &mut Vec<SceneOverride>,
        header_pill_x: f32,
        header_y: f32,
    ) {
        let pip_count = self.pending_approvals.min(5);
        let badge_w = (74.0 + (pip_count as f32) * 10.0).min(136.0);
        let badge_h = 18.0_f32;
        let badge_rect = Rect::new(header_pill_x, header_y, badge_w, badge_h);
        let amber_oklch = AgentStatus::NeedsApproval.border_oklch(self.phase_ms);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_080),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.28, 0.08, 72.0, 0.88).to_linear_rgba(),
            },
            local_rect: badge_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(9.0, 2.0)),
            z_index: 704,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_081),
            kind: SceneNodeKind::HaloOutline {
                color: amber_oklch.to_linear_rgba(),
                thickness: 1.8,
                rim_highlight: 0.42,
            },
            local_rect: badge_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(9.0, 2.0)),
            z_index: 705,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_082),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.92, 0.17, 78.0, 1.0).to_linear_rgba(),
            },
            local_rect: Rect::new(badge_rect.x + 6.0, badge_rect.y + 5.0, 8.0, 8.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(4.0, 2.0)),
            z_index: 706,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_083),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.95, 0.06, 78.0, 0.92).to_linear_rgba(),
            },
            local_rect: Rect::new(badge_rect.x + 19.0, badge_rect.y + 6.5, 42.0, 5.0),
            transform: Mat4::IDENTITY,
            opacity: 0.95,
            clip: Some(Squircle::new(2.5, 2.0)),
            z_index: 706,
        });
        for pi in 0..pip_count {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_084 - pi as u64),
                kind: SceneNodeKind::SolidRect {
                    color: Oklch::new(0.90, 0.18, 74.0, 1.0).to_linear_rgba(),
                },
                local_rect: Rect::new(
                    badge_rect.x + 67.0 + (pi as f32) * 10.0,
                    badge_rect.y + 6.0,
                    6.0,
                    6.0,
                ),
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::new(3.0, 2.0)),
                z_index: 706,
            });
        }
    }

    /// One status dot per card, right-aligned in the header.
    fn push_status_dots(
        &self,
        overrides: &mut Vec<SceneOverride>,
        deck_rect: Rect,
        header_y: f32,
        cards: &[AgentHudCard],
        selected_idx: usize,
    ) {
        for (i, card) in cards.iter().enumerate() {
            let rev = (cards.len() - 1 - i) as f32;
            let dot_x = deck_rect.right() - PAD - 10.0 - rev * 13.0;
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 50_020 - i as u64),
                kind: SceneNodeKind::SolidRect {
                    color: card.status.dot_oklch(self.phase_ms).to_linear_rgba(),
                },
                local_rect: Rect::new(dot_x, header_y + 5.0, 8.0, 8.0),
                transform: Mat4::IDENTITY,
                opacity: if i == selected_idx { 1.0 } else { 0.72 },
                clip: Some(Squircle::new(4.0, 2.0)),
                z_index: 704,
            });
        }
    }

    /// Where the cards go: between the header and the footer, above the approval bar if there is one.
    fn cards_area(&self, deck_rect: Rect) -> Rect {
        let approval_bar_space = if self.pending_approvals > 0 {
            (APPROVAL_BAR_H, APPROVAL_BAR_GAP)
        } else {
            (0.0, 0.0)
        };
        let header_y = deck_rect.y + PAD;
        Rect::new(
            deck_rect.x + PAD,
            header_y + HEADER_H + 6.0,
            (deck_rect.w - PAD * 2.0).max(40.0),
            (deck_rect.h
                - PAD * 2.0
                - HEADER_H
                - FOOTER_H
                - approval_bar_space.0
                - approval_bar_space.1
                - 14.0)
                .max(48.0),
        )
    }

    /// The grid of cards, at most four in a row.
    fn push_cards(
        &self,
        overrides: &mut Vec<SceneOverride>,
        wm: &WmState,
        surfaces: Surfaces<'_>,
        cards: &[AgentHudCard],
        selected_idx: usize,
        cards_area: Rect,
    ) {
        if cards.is_empty() {
            return;
        }
        let count = cards.len();
        let cols = count.min(4);
        let rows = count.div_ceil(cols).max(1);
        let card_gap = 12.0_f32;
        let cell_w =
            ((cards_area.w - card_gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(48.0);
        let cell_h =
            ((cards_area.h - card_gap * (rows.saturating_sub(1) as f32)) / (rows as f32)).max(48.0);

        for (i, card) in cards.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let card_rect = Rect::new(
                cards_area.x + (col as f32) * (cell_w + card_gap),
                cards_area.y + (row as f32) * (cell_h + card_gap),
                cell_w,
                cell_h,
            );
            let is_selected = i == selected_idx;
            let base_id = u64::MAX - 51_000 - (i as u64) * 32;
            self.push_card(
                overrides,
                wm,
                surfaces,
                card,
                CardPlace {
                    base_id,
                    card_rect,
                    is_selected,
                },
            );
        }
    }

    /// One card: aura, glass, live windows, status ring and footer.
    fn push_card(
        &self,
        overrides: &mut Vec<SceneOverride>,
        wm: &WmState,
        surfaces: Surfaces<'_>,
        card: &AgentHudCard,
        place: CardPlace,
    ) {
        let CardPlace {
            base_id,
            card_rect,
            is_selected,
        } = place;
        let status_oklch = card.status.border_oklch(self.phase_ms);
        let mut ring_oklch = status_oklch;
        if is_selected {
            ring_oklch.l = (ring_oklch.l + 0.08).min(0.95);
            ring_oklch.c = (ring_oklch.c + 0.03).min(0.24);
        }
        let ring_rgba = ring_oklch.to_linear_rgba();
        let aura_rgba = Oklch::new(
            ring_oklch.l,
            ring_oklch.c,
            ring_oklch.h,
            if is_selected { 0.34 } else { 0.14 },
        )
        .to_linear_rgba();

        // Outer Oklch status aura.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id),
            kind: SceneNodeKind::SolidRect { color: aura_rgba },
            local_rect: card_rect.expand(if is_selected { 4.0 } else { 2.0 }),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(if is_selected { 15.0 } else { 13.0 })),
            z_index: 710,
        });

        // Status-tinted frosted Liquid Glass card body.
        let mut card_mat = poise_look_edge::badge_glass_material(card.status.glass_fill());
        card_mat.frost_radius = 10.0;
        card_mat.frost = 0.48;
        card_mat.fill_alpha = if is_selected { 0.48 } else { 0.38 };
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 1),
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(card_mat),
                radii: [12.0; 4],
                feather: 1.0,
            },
            local_rect: card_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.96,
            clip: None,
            z_index: 712,
        });

        // Live thumbnail preview viewport inside the card.
        let card_footer_h = 24.0_f32.min(card_rect.h * 0.28);
        let thumb_rect = Rect::new(
            card_rect.x + 7.0,
            card_rect.y + 7.0,
            (card_rect.w - 14.0).max(16.0),
            (card_rect.h - card_footer_h - 11.0).max(16.0),
        );
        push_card_windows(overrides, wm, surfaces, card, base_id, thumb_rect);

        // Crisp hollow Oklch status halo ring around the card.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 3),
            kind: SceneNodeKind::HaloOutline {
                color: ring_rgba,
                thickness: if is_selected { 3.0 } else { 2.0 },
                rim_highlight: if is_selected { 0.42 } else { 0.24 },
            },
            local_rect: card_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(12.0)),
            z_index: 718,
        });

        // Card footer: luminous Oklch status dot + label capsule + selected underline.
        let foot_y = thumb_rect.bottom() + (card_footer_h - 8.0) * 0.5 + 1.0;
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 4),
            kind: SceneNodeKind::SolidRect {
                color: card.status.dot_oklch(self.phase_ms).to_linear_rgba(),
            },
            local_rect: Rect::new(card_rect.x + 10.0, foot_y, 8.0, 8.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(4.0, 2.0)),
            z_index: 719,
        });
        let bar_w = (card_rect.w - 34.0).clamp(24.0, 120.0);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(base_id + 5),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.92, 0.03, status_oklch.h, 0.88).to_linear_rgba(),
            },
            local_rect: Rect::new(card_rect.x + 23.0, foot_y + 1.5, bar_w, 5.0),
            transform: Mat4::IDENTITY,
            opacity: if is_selected { 0.96 } else { 0.72 },
            clip: Some(Squircle::new(2.5, 2.0)),
            z_index: 719,
        });
        if is_selected {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 6),
                kind: SceneNodeKind::SolidRect { color: ring_rgba },
                local_rect: Rect::new(
                    card_rect.x + card_rect.w * 0.22,
                    card_rect.bottom() - 3.5,
                    card_rect.w * 0.56,
                    2.5,
                ),
                transform: Mat4::IDENTITY,
                opacity: 0.96,
                clip: Some(Squircle::new(1.25, 2.0)),
                z_index: 720,
            });
        }
    }

    /// Amber bar with what waits for approval and the two buttons.
    fn push_approval_bar(
        &self,
        overrides: &mut Vec<SceneOverride>,
        deck_rect: Rect,
        cards_area: Rect,
    ) {
        let bar_rect = Rect::new(
            deck_rect.x + PAD,
            cards_area.bottom() + APPROVAL_BAR_GAP,
            (deck_rect.w - PAD * 2.0).max(160.0),
            APPROVAL_BAR_H,
        );
        let amber_ring = AgentStatus::NeedsApproval.border_oklch(self.phase_ms);
        let bar_material = LayerEffects {
            blur: true,
            liquid_glass: true,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.48,
            reflection: 0.38,
            frost_radius: 12.0,
            frost: 0.52,
            absorb: 0.16,
            bezel: 9.0,
            thickness: 27.0,
            fill_color: "#2b1d08".to_string(),
            fill_alpha: 0.58,
            ..LayerEffects::default()
        };
        // Warm amber ambient glow behind the approval bar.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_100),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(amber_ring.l, amber_ring.c, amber_ring.h, 0.24).to_linear_rgba(),
            },
            local_rect: bar_rect.expand(3.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(15.0)),
            z_index: 719,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_101),
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(bar_material),
                radii: [12.0; 4],
                feather: 1.0,
            },
            local_rect: bar_rect,
            transform: Mat4::IDENTITY,
            opacity: 0.98,
            clip: None,
            z_index: 720,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_102),
            kind: SceneNodeKind::HaloOutline {
                color: amber_ring.to_linear_rgba(),
                thickness: 2.2,
                rim_highlight: 0.42,
            },
            local_rect: bar_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::smooth(12.0)),
            z_index: 721,
        });

        // Left status beacon + summary & detail capsules.
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_103),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.92, 0.18, 76.0, 1.0).to_linear_rgba(),
            },
            local_rect: Rect::new(bar_rect.x + 14.0, bar_rect.y + 16.0, 14.0, 14.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(7.0, 2.0)),
            z_index: 722,
        });
        let summary_w = (bar_rect.w * 0.36).clamp(80.0, 240.0);
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_104),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.95, 0.05, 80.0, 0.94).to_linear_rgba(),
            },
            local_rect: Rect::new(bar_rect.x + 38.0, bar_rect.y + 13.0, summary_w, 6.0),
            transform: Mat4::IDENTITY,
            opacity: 0.96,
            clip: Some(Squircle::new(3.0, 2.0)),
            z_index: 722,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 50_105),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.84, 0.10, 74.0, 0.78).to_linear_rgba(),
            },
            local_rect: Rect::new(bar_rect.x + 38.0, bar_rect.y + 25.0, summary_w * 0.68, 4.5),
            transform: Mat4::IDENTITY,
            opacity: 0.90,
            clip: Some(Squircle::new(2.25, 2.0)),
            z_index: 722,
        });

        // Right action buttons: [a] Approve (emerald) & [x] Reject (coral).
        let btn_w = 96.0_f32;
        let btn_h = 26.0_f32;
        let btn_y = bar_rect.y + (bar_rect.h - btn_h) * 0.5;
        let reject_rect = Rect::new(bar_rect.right() - 12.0 - btn_w, btn_y, btn_w, btn_h);
        let approve_rect = Rect::new(reject_rect.x - 10.0 - btn_w, btn_y, btn_w, btn_h);

        push_approval_button(
            overrides,
            50_110,
            approve_rect,
            &ButtonColors {
                fill: Oklch::new(0.24, 0.09, 152.0, 0.92),
                ring: Oklch::new(0.82, 0.18, 152.0, 0.98),
                dot: Oklch::new(0.88, 0.18, 152.0, 1.0),
                label: Oklch::new(0.95, 0.04, 152.0, 0.94),
            },
        );
        push_approval_button(
            overrides,
            50_120,
            reject_rect,
            &ButtonColors {
                fill: Oklch::new(0.24, 0.10, 24.0, 0.92),
                ring: Oklch::new(0.76, 0.20, 24.0, 0.98),
                dot: Oklch::new(0.84, 0.20, 24.0, 1.0),
                label: Oklch::new(0.95, 0.04, 24.0, 0.94),
            },
        );
    }
}

/// The Command Deck: a glass card in the middle of the output.
fn deck_rect(output_rect: Rect) -> Rect {
    let deck_w = (output_rect.w * 0.88).clamp(280.0, 1080.0);
    let deck_h = (output_rect.h * 0.74).clamp(180.0, 560.0);
    Rect::new(
        output_rect.x + (output_rect.w - deck_w) * 0.5,
        output_rect.y + (output_rect.h - deck_h) * 0.5,
        deck_w,
        deck_h,
    )
}

/// Dims the desktop, which stays visible underneath.
fn push_scrim(overrides: &mut Vec<SceneOverride>, output_rect: Rect) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_000),
        kind: SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.006, 0.009, 0.017, 0.54),
        },
        local_rect: output_rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: None,
        z_index: 680,
    });
}

/// The deck's aura, glass and rim.
fn push_deck(overrides: &mut Vec<SceneOverride>, deck_rect: Rect) {
    let deck_radius = 18.0_f32;
    let deck_material = LayerEffects {
        blur: true,
        liquid_glass: true,
        surface: GlassSurfaceKind::ConvexSquircle,
        refraction: 1.50,
        reflection: 0.40,
        frost_radius: 14.0,
        frost: 0.56,
        absorb: 0.16,
        bezel: 11.0,
        thickness: 33.0,
        fill_color: "#0b1624".to_string(),
        fill_alpha: 0.50,
        ..LayerEffects::default()
    };

    // Soft ambient Oklch aura behind the floating Command Deck.
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_001),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.62, 0.09, 212.0, 0.18).to_linear_rgba(),
        },
        local_rect: deck_rect.expand(4.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::smooth(deck_radius + 4.0)),
        z_index: 699,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_002),
        kind: SceneNodeKind::LiquidGlassRect {
            material: Box::new(deck_material),
            radii: [deck_radius; 4],
            feather: 1.2,
        },
        local_rect: deck_rect,
        transform: Mat4::IDENTITY,
        opacity: 0.98,
        clip: None,
        z_index: 700,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_003),
        kind: SceneNodeKind::HaloOutline {
            color: Oklch::new(0.80, 0.12, 212.0, 0.90).to_linear_rgba(),
            thickness: 1.8,
            rim_highlight: 0.34,
        },
        local_rect: deck_rect,
        transform: Mat4::IDENTITY,
        opacity: 0.96,
        clip: Some(Squircle::smooth(deck_radius)),
        z_index: 701,
    });
}

/// Beacon and title. Returns the width of the title.
fn push_title(overrides: &mut Vec<SceneOverride>, deck_rect: Rect, header_y: f32) -> f32 {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_010),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.84, 0.17, 195.0, 1.0).to_linear_rgba(),
        },
        local_rect: Rect::new(deck_rect.x + PAD + 2.0, header_y + 5.0, 8.0, 8.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(4.0, 2.0)),
        z_index: 704,
    });
    let title_w = (deck_rect.w * 0.22).clamp(64.0, 140.0);
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_011),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.92, 0.03, 210.0, 0.90).to_linear_rgba(),
        },
        local_rect: Rect::new(deck_rect.x + PAD + 18.0, header_y + 6.5, title_w, 5.0),
        transform: Mat4::IDENTITY,
        opacity: 0.92,
        clip: Some(Squircle::new(2.5, 2.0)),
        z_index: 704,
    });

    title_w
}

/// Shown while the focus guard is on. Returns the width of the pill.
fn push_focus_guard_pill(
    overrides: &mut Vec<SceneOverride>,
    header_pill_x: f32,
    header_y: f32,
) -> f32 {
    let fg_w = 114.0_f32;
    let fg_h = 18.0_f32;
    let fg_rect = Rect::new(header_pill_x, header_y, fg_w, fg_h);
    let fg_oklch = Oklch::new(0.84, 0.16, 158.0, 0.96);
    let mut fg_mat = LayerEffects {
        blur: true,
        liquid_glass: true,
        surface: GlassSurfaceKind::ConvexSquircle,
        refraction: 1.42,
        frost_radius: 8.0,
        frost: 0.42,
        bezel: 6.0,
        thickness: 18.0,
        fill_color: "#0b241c".to_string(),
        fill_alpha: 0.64,
        ..LayerEffects::default()
    };
    fg_mat.reflection = 0.34;
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_070),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.76, 0.15, 158.0, 0.24).to_linear_rgba(),
        },
        local_rect: fg_rect.expand(2.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(10.0, 2.0)),
        z_index: 703,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_071),
        kind: SceneNodeKind::LiquidGlassRect {
            material: Box::new(fg_mat),
            radii: [9.0; 4],
            feather: 0.8,
        },
        local_rect: fg_rect,
        transform: Mat4::IDENTITY,
        opacity: 0.98,
        clip: None,
        z_index: 704,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_072),
        kind: SceneNodeKind::HaloOutline {
            color: fg_oklch.to_linear_rgba(),
            thickness: 1.6,
            rim_highlight: 0.38,
        },
        local_rect: fg_rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(9.0, 2.0)),
        z_index: 705,
    });
    // Emerald shield beacon dot + label capsule.
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_073),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.88, 0.17, 156.0, 1.0).to_linear_rgba(),
        },
        local_rect: Rect::new(fg_rect.x + 6.0, fg_rect.y + 5.0, 8.0, 8.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(4.0, 2.0)),
        z_index: 706,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_074),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.93, 0.05, 158.0, 0.94).to_linear_rgba(),
        },
        local_rect: Rect::new(fg_rect.x + 19.0, fg_rect.y + 6.5, fg_w - 28.0, 5.0),
        transform: Mat4::IDENTITY,
        opacity: 0.96,
        clip: Some(Squircle::new(2.5, 2.0)),
        z_index: 706,
    });
    fg_w
}

/// Thin line under the header.
fn push_header_divider(overrides: &mut Vec<SceneOverride>, deck_rect: Rect, header_y: f32) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_012),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.75, 0.05, 215.0, 0.22).to_linear_rgba(),
        },
        local_rect: Rect::new(
            deck_rect.x + PAD,
            header_y + HEADER_H - 3.0,
            deck_rect.w - PAD * 2.0,
            1.2,
        ),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: None,
        z_index: 704,
    });
}

/// The card's windows as live clones, laid out as on their workspace, at most six.
fn push_card_windows(
    overrides: &mut Vec<SceneOverride>,
    wm: &WmState,
    surfaces: Surfaces<'_>,
    card: &AgentHudCard,
    base_id: u64,
    thumb_rect: Rect,
) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(base_id + 2),
        kind: SceneNodeKind::SolidRect {
            color: Oklch::new(0.11, 0.02, 235.0, 0.92).to_linear_rgba(),
        },
        local_rect: thumb_rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::smooth(8.0)),
        z_index: 713,
    });

    // Project live zero-copy CloneNode tiles inside `thumb_rect`.
    let inner_thumb = thumb_rect.inset(3.0);
    let ws_area = wm
        .find_workspace_by_name(&card.workspace)
        .map(|ws_id| wm.workspace_area(ws_id));
    let win_count = card.windows.len();
    for (wi, &win) in card.windows.iter().take(6).enumerate() {
        let Some(surface) = surfaces(win) else {
            continue;
        };
        let tile_rect = if win_count == 1 {
            inner_thumb
        } else if let Some(src_area) = ws_area
            && let Some(wr) = wm.window_rect(win)
            && !wr.is_empty()
            && !src_area.is_empty()
        {
            let sx = inner_thumb.w / src_area.w.max(1.0);
            let sy = inner_thumb.h / src_area.h.max(1.0);
            Rect::new(
                inner_thumb.x + (wr.x - src_area.x) * sx,
                inner_thumb.y + (wr.y - src_area.y) * sy,
                (wr.w * sx).max(12.0),
                (wr.h * sy).max(12.0),
            )
            .inset(1.5)
        } else {
            let cw = inner_thumb.w / (win_count.min(6) as f32);
            Rect::new(
                inner_thumb.x + (wi as f32) * cw,
                inner_thumb.y,
                cw,
                inner_thumb.h,
            )
            .inset(1.5)
        };
        if !tile_rect.is_empty() {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(base_id + 10 + wi as u64),
                kind: SceneNodeKind::CloneNode {
                    source: surface,
                    window: Some(win),
                    prefer_mipmapped: true,
                },
                local_rect: tile_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: Some(Squircle::smooth(6.0)),
                z_index: 715,
            });
        }
    }
}

/// Where one card goes, and the first of the 32 ids kept for it.
#[derive(Clone, Copy)]
struct CardPlace {
    base_id: u64,
    card_rect: Rect,
    is_selected: bool,
}

struct ButtonColors {
    fill: Oklch,
    ring: Oklch,
    dot: Oklch,
    label: Oklch,
}

/// Approve or reject. The four pieces take the ids `u64::MAX - id` and the three below.
fn push_approval_button(
    overrides: &mut Vec<SceneOverride>,
    id: u64,
    rect: Rect,
    colors: &ButtonColors,
) {
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - id),
        kind: SceneNodeKind::SolidRect {
            color: colors.fill.to_linear_rgba(),
        },
        local_rect: rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(8.0, 2.0)),
        z_index: 722,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - id - 1),
        kind: SceneNodeKind::HaloOutline {
            color: colors.ring.to_linear_rgba(),
            thickness: 1.8,
            rim_highlight: 0.36,
        },
        local_rect: rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(8.0, 2.0)),
        z_index: 723,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - id - 2),
        kind: SceneNodeKind::SolidRect {
            color: colors.dot.to_linear_rgba(),
        },
        local_rect: Rect::new(rect.x + 10.0, rect.y + 8.0, 10.0, 10.0),
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: Some(Squircle::new(3.5, 2.0)),
        z_index: 724,
    });
    overrides.push(SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - id - 3),
        kind: SceneNodeKind::SolidRect {
            color: colors.label.to_linear_rgba(),
        },
        local_rect: Rect::new(rect.x + 26.0, rect.y + 10.5, rect.w - 38.0, 5.0),
        transform: Mat4::IDENTITY,
        opacity: 0.96,
        clip: Some(Squircle::new(2.5, 2.0)),
        z_index: 724,
    });
}

/// Hints at the bottom: navigate, peek, undo, dismiss.
fn push_control_cues(overrides: &mut Vec<SceneOverride>, deck_rect: Rect) {
    let cues = [
        Oklch::new(0.80, 0.15, 200.0, 1.0).to_linear_rgba(),
        Oklch::new(0.80, 0.16, 152.0, 1.0).to_linear_rgba(),
        Oklch::new(0.82, 0.17, 74.0, 1.0).to_linear_rgba(),
        Oklch::new(0.72, 0.19, 25.0, 1.0).to_linear_rgba(),
    ];
    let cue_w = 42.0_f32;
    let cue_gap = 12.0_f32;
    let total_cues_w = cues.len() as f32 * cue_w + (cues.len() - 1) as f32 * cue_gap;
    let cue_start_x = deck_rect.x + (deck_rect.w - total_cues_w) * 0.5;
    let cue_y = deck_rect.bottom() - PAD - 12.0;

    for (i, dot_color) in cues.into_iter().enumerate() {
        let cx = cue_start_x + (i as f32) * (cue_w + cue_gap);
        let cid = u64::MAX - 50_050 - (i as u64) * 3;
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(cid),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.22, 0.02, 230.0, 0.65).to_linear_rgba(),
            },
            local_rect: Rect::new(cx, cue_y, cue_w, 13.0),
            transform: Mat4::IDENTITY,
            opacity: 0.92,
            clip: Some(Squircle::new(6.5, 2.0)),
            z_index: 722,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(cid + 1),
            kind: SceneNodeKind::SolidRect { color: dot_color },
            local_rect: Rect::new(cx + 4.0, cue_y + 3.5, 6.0, 6.0),
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: Some(Squircle::new(3.0, 2.0)),
            z_index: 723,
        });
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(cid + 2),
            kind: SceneNodeKind::SolidRect {
                color: Oklch::new(0.86, 0.02, 220.0, 0.78).to_linear_rgba(),
            },
            local_rect: Rect::new(cx + 13.5, cue_y + 4.5, cue_w - 18.0, 4.0),
            transform: Mat4::IDENTITY,
            opacity: 0.90,
            clip: Some(Squircle::new(2.0, 2.0)),
            z_index: 723,
        });
    }
}
