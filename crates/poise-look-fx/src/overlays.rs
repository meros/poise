//! Spotlight, spatial callouts and the walkthrough HUD: the AI overlays the look draws above
//! windows. Their data, [`OverlayState`], lives in `poise-scene`.

use std::collections::BTreeMap;

use poise_math::{LinearRgba, Oklch, Rect, Squircle};
use poise_scene::{
    CalloutAccent, CalloutKind, OverlayState, SceneGraph, SceneNodeId, SceneNodeKind,
    SpatialCallout, project_local_rect,
};
use poise_types::WindowId;
use poise_wm::WmState;

use crate::reconciler::ReconcilerConfig;

/// The scene nodes drawn for the overlays last time, so the next draw can remove them.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverlayNodes {
    spotlight: Vec<SceneNodeId>,
    callouts: BTreeMap<String, Vec<SceneNodeId>>,
    walkthrough: Vec<SceneNodeId>,
}

impl OverlayNodes {
    pub(crate) fn spotlight(&self) -> &[SceneNodeId] {
        &self.spotlight
    }

    pub(crate) fn callout(&self, id: &str) -> Option<&[SceneNodeId]> {
        self.callouts.get(id).map(Vec::as_slice)
    }

    pub(crate) fn walkthrough(&self) -> &[SceneNodeId] {
        &self.walkthrough
    }

    pub(crate) fn count(&self) -> usize {
        self.spotlight.len()
            + self.callouts.values().map(Vec::len).sum::<usize>()
            + self.walkthrough.len()
    }

    fn clear(&mut self, scene: &mut SceneGraph) {
        for id in self.spotlight.drain(..) {
            scene.remove_node(id);
        }
        for ids in std::mem::take(&mut self.callouts).into_values() {
            for id in ids {
                scene.remove_node(id);
            }
        }
        for id in self.walkthrough.drain(..) {
            scene.remove_node(id);
        }
    }

    /// Redraw the overlays in `overlays` above `wm`, or do nothing when none is drawn or due.
    pub(crate) fn reconcile(
        &mut self,
        overlays: &OverlayState,
        config: &ReconcilerConfig,
        wm: &WmState,
        scene: &mut SceneGraph,
        output_rect: Rect,
        now_ms: u64,
    ) {
        let had_nodes =
            !self.spotlight.is_empty() || !self.callouts.is_empty() || !self.walkthrough.is_empty();
        if !had_nodes && !overlays.has_active_overlays(now_ms) {
            return;
        }
        self.clear(scene);

        let scrim_color = LinearRgba::new(0.0008, 0.0012, 0.0024, 1.0);

        // 1. Spotlight Focus Dimming scrims + focus rims.
        if overlays.spotlight.is_active() {
            let dim_opacity = overlays.spotlight.clamped_opacity();
            // Full-output dimming scrim behind elevated spotlight-focused windows (`z = 250`).
            let scrim_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect { color: scrim_color },
                output_rect,
            );
            if let Some(n) = scene.get_mut(scrim_id) {
                n.z_index = 250;
                n.opacity = dim_opacity;
            }
            self.spotlight.push(scrim_id);

            // Luminous cool-cyan Oklch focus rim around each whole-window spotlight target.
            let rim_color = Oklch::new(0.88, 0.11, 215.0, 0.94).to_linear_rgba();
            let focus_windows = overlays.spotlight.focus_windows.clone();
            for win in focus_windows {
                if !wm.is_window_visible(win) {
                    continue;
                }
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                let clip = if config.corner_radius > 0.0 {
                    Some(config.window_corner(config.corner_radius))
                } else {
                    Some(Squircle::smooth(6.0))
                };
                let rim_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::HaloOutline {
                        color: rim_color,
                        thickness: 2.5,
                        rim_highlight: 0.38,
                    },
                    win_rect,
                );
                if let Some(n) = scene.get_mut(rim_id) {
                    n.z_index = 400;
                    n.opacity = 0.96;
                    n.clip = clip;
                }
                self.spotlight.push(rim_id);
            }

            // Region-level spotlight cutouts inside partially focused windows.
            let mut regions_by_win: BTreeMap<WindowId, Vec<Rect>> = BTreeMap::new();
            for &(win, local_region) in &overlays.spotlight.focus_regions {
                if overlays.spotlight.focuses_whole_window(win) || !wm.is_window_visible(win) {
                    continue;
                }
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                if let Some(out_rect) = project_local_rect(local_region, win_rect) {
                    regions_by_win.entry(win).or_default().push(out_rect);
                }
            }

            let region_rim_color = Oklch::new(0.86, 0.14, 210.0, 0.96).to_linear_rgba();
            for (win, rects) in regions_by_win {
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                let mut hole = rects[0];
                for r in &rects[1..] {
                    hole = hole.union(*r);
                }
                // 4-strip rectangular cutout dimming the non-focused portion of `win_rect`.
                let strips = [
                    // Top strip
                    Rect::new(
                        win_rect.x,
                        win_rect.y,
                        win_rect.w,
                        (hole.y - win_rect.y).max(0.0),
                    ),
                    // Bottom strip
                    Rect::new(
                        win_rect.x,
                        hole.bottom(),
                        win_rect.w,
                        (win_rect.bottom() - hole.bottom()).max(0.0),
                    ),
                    // Left strip
                    Rect::new(win_rect.x, hole.y, (hole.x - win_rect.x).max(0.0), hole.h),
                    // Right strip
                    Rect::new(
                        hole.right(),
                        hole.y,
                        (win_rect.right() - hole.right()).max(0.0),
                        hole.h,
                    ),
                ];
                for strip in strips {
                    if strip.w <= 0.5 || strip.h <= 0.5 {
                        continue;
                    }
                    let sid = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect { color: scrim_color },
                        strip,
                    );
                    if let Some(n) = scene.get_mut(sid) {
                        n.z_index = 390;
                        n.opacity = dim_opacity;
                    }
                    self.spotlight.push(sid);
                }

                for r in rects {
                    let rid = scene.add_node(
                        scene.root,
                        SceneNodeKind::HaloOutline {
                            color: region_rim_color,
                            thickness: 2.2,
                            rim_highlight: 0.40,
                        },
                        r,
                    );
                    if let Some(n) = scene.get_mut(rid) {
                        n.z_index = 400;
                        n.opacity = 0.96;
                        n.clip = Some(Squircle::smooth(6.0));
                    }
                    self.spotlight.push(rid);
                }
            }
        }

        // 2. Active Spatial Callouts (`Highlight`, `BoundingBox`, `PointerBeacon`, `CalloutCard`).
        let callouts = overlays.callouts.clone();
        for callout in &callouts {
            if callout.is_expired(now_ms) || !wm.is_window_visible(callout.window_id) {
                continue;
            }
            let Some(win_rect) = wm.window_rect(callout.window_id) else {
                continue;
            };
            let Some(projected) = callout.project_to_output(win_rect) else {
                continue;
            };
            let ids = project_callout_nodes(scene, callout, projected, output_rect, now_ms);
            if !ids.is_empty() {
                self.callouts.insert(callout.id.clone(), ids);
            }
        }

        // 3. Guided Walkthrough Progress HUD Pill (bottom-center frosted Liquid Glass bar).
        if let Some(guide) = &overlays.walkthrough
            && !guide.steps.is_empty()
        {
            let hud_nodes = project_walkthrough_hud(
                scene,
                output_rect,
                guide.active_step,
                guide.steps.len(),
                guide.current_step().map_or(0, |s| s.caption.len()),
                now_ms,
            );
            self.walkthrough = hud_nodes;
        }
    }
}

fn project_callout_nodes(
    scene: &mut SceneGraph,
    callout: &SpatialCallout,
    projected: Rect,
    output_rect: Rect,
    now_ms: u64,
) -> Vec<SceneNodeId> {
    let mut ids = Vec::new();
    let accent = callout.accent;
    let primary_oklch = accent.primary_oklch(now_ms, callout.kind.is_animated());
    let primary_color = primary_oklch.to_linear_rgba();
    let core_color = accent.core_oklch(now_ms).to_linear_rgba();

    match callout.kind {
        CalloutKind::Highlight => {
            let radius = 6.0_f32.min(projected.w * 0.25).min(projected.h * 0.25);
            let clip = if radius > 1.0 {
                Some(Squircle::smooth(radius))
            } else {
                None
            };
            let fill_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect {
                    color: accent.highlight_fill(),
                },
                projected,
            );
            if let Some(n) = scene.get_mut(fill_id) {
                n.z_index = 420;
                n.opacity = 0.24;
                n.clip = clip;
            }
            ids.push(fill_id);

            let rim_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.2,
                    rim_highlight: 0.32,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(rim_id) {
                n.z_index = 421;
                n.opacity = 0.94;
                n.clip = clip;
            }
            ids.push(rim_id);
        }
        CalloutKind::BoundingBox => {
            let radius = 6.0_f32.min(projected.w * 0.25).min(projected.h * 0.25);
            let clip = if radius > 1.0 {
                Some(Squircle::smooth(radius))
            } else {
                None
            };
            let glow_rect = projected.expand(2.0);
            let glow_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.8,
                    rim_highlight: 0.20,
                },
                glow_rect,
            );
            if let Some(n) = scene.get_mut(glow_id) {
                n.z_index = 422;
                n.opacity = 0.42;
                n.clip = Some(Squircle::smooth((radius + 2.0).max(4.0)));
            }
            ids.push(glow_id);

            let box_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.4,
                    rim_highlight: 0.44,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(box_id) {
                n.z_index = 423;
                n.opacity = 0.98;
                n.clip = clip;
            }
            ids.push(box_id);

            // Optional frosted Liquid Glass micro-tag pill for labeled or step-indexed boxes.
            if (callout.label.is_some() || callout.step_index.is_some())
                && projected.w >= 44.0
                && projected.h >= 24.0
            {
                let label_chars = callout.label.as_deref().map_or(3, str::len);
                let tag_h = 18.0_f32;
                let tag_w = (34.0 + (label_chars.min(14) as f32) * 4.2)
                    .clamp(48.0, 108.0)
                    .min((output_rect.w - 16.0).max(44.0));
                let tag_x = projected.x.clamp(
                    output_rect.x + 4.0,
                    (output_rect.right() - tag_w - 4.0).max(output_rect.x),
                );
                let tag_y = if projected.y >= output_rect.y + tag_h + 6.0 {
                    projected.y - tag_h - 4.0
                } else {
                    projected.y + 4.0
                };
                let tag_rect = Rect::new(tag_x, tag_y, tag_w, tag_h);
                let tag_r = tag_h * 0.5;
                let glass_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::LiquidGlassRect {
                        material: Box::new(accent.card_glass_material()),
                        radii: [tag_r; 4],
                        feather: 1.0,
                    },
                    tag_rect,
                );
                if let Some(n) = scene.get_mut(glass_id) {
                    n.z_index = 424;
                    n.opacity = 0.96;
                }
                ids.push(glass_id);

                let tag_rim_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::HaloOutline {
                        color: primary_color,
                        thickness: 1.4,
                        rim_highlight: 0.30,
                    },
                    tag_rect,
                );
                if let Some(n) = scene.get_mut(tag_rim_id) {
                    n.z_index = 425;
                    n.opacity = 0.92;
                    n.clip = Some(Squircle::new(tag_r, 2.2));
                }
                ids.push(tag_rim_id);

                let dot_sz = 6.5_f32;
                let dot_rect = Rect::new(
                    tag_rect.x + 6.0,
                    tag_rect.y + (tag_h - dot_sz) * 0.5,
                    dot_sz,
                    dot_sz,
                );
                let dot_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: core_color },
                    dot_rect,
                );
                if let Some(n) = scene.get_mut(dot_id) {
                    n.z_index = 426;
                    n.opacity = 1.0;
                    n.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                }
                ids.push(dot_id);

                let bar_w = (tag_w - 24.0).max(12.0);
                let bar_h = 4.0_f32;
                let bar_rect = Rect::new(
                    dot_rect.right() + 5.0,
                    tag_rect.y + (tag_h - bar_h) * 0.5,
                    bar_w,
                    bar_h,
                );
                let bar_color = Oklch::new(0.93, 0.03, primary_oklch.h, 0.90).to_linear_rgba();
                let bar_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: bar_color },
                    bar_rect,
                );
                if let Some(n) = scene.get_mut(bar_id) {
                    n.z_index = 426;
                    n.opacity = 0.92;
                    n.clip = Some(Squircle::new(bar_h * 0.5, 2.0));
                }
                ids.push(bar_id);
            }
        }
        CalloutKind::PointerBeacon => {
            let center = projected.center();
            let phase = CalloutAccent::pulse_phase(now_ms);
            let base_r = (projected.w.min(projected.h) * 0.5).clamp(10.0, 26.0);

            // Outer pulsing beacon ring.
            let outer_r = base_r * (1.0 + 0.20 * phase);
            let outer_rect = Rect::new(
                center.x - outer_r,
                center.y - outer_r,
                outer_r * 2.0,
                outer_r * 2.0,
            );
            let outer_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.2,
                    rim_highlight: 0.34,
                },
                outer_rect,
            );
            if let Some(n) = scene.get_mut(outer_id) {
                n.z_index = 430;
                n.opacity = (0.48 + 0.38 * (1.0 - phase)).clamp(0.25, 0.95);
                n.clip = Some(Squircle::new(outer_r, 2.0));
            }
            ids.push(outer_id);

            // Inner high-contrast focus ring.
            let inner_r = (base_r * 0.62).max(6.5);
            let inner_rect = Rect::new(
                center.x - inner_r,
                center.y - inner_r,
                inner_r * 2.0,
                inner_r * 2.0,
            );
            let inner_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: core_color,
                    thickness: 2.2,
                    rim_highlight: 0.48,
                },
                inner_rect,
            );
            if let Some(n) = scene.get_mut(inner_id) {
                n.z_index = 431;
                n.opacity = 0.96;
                n.clip = Some(Squircle::new(inner_r, 2.0));
            }
            ids.push(inner_id);

            // Luminous center dot.
            let core_r = (base_r * 0.26).clamp(3.5, 6.0);
            let core_rect = Rect::new(
                center.x - core_r,
                center.y - core_r,
                core_r * 2.0,
                core_r * 2.0,
            );
            let core_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect { color: core_color },
                core_rect,
            );
            if let Some(n) = scene.get_mut(core_id) {
                n.z_index = 432;
                n.opacity = 1.0;
                n.clip = Some(Squircle::new(core_r, 2.0));
            }
            ids.push(core_id);

            scene.damage.add_rect(outer_rect);
        }
        CalloutKind::CalloutCard => {
            let card_r = 10.0_f32.min(projected.w * 0.35).min(projected.h * 0.35);
            let glass_id = scene.add_node(
                scene.root,
                SceneNodeKind::LiquidGlassRect {
                    material: Box::new(accent.card_glass_material()),
                    radii: [card_r; 4],
                    feather: 1.0,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(glass_id) {
                n.z_index = 440;
                n.opacity = 0.96;
            }
            ids.push(glass_id);

            let rim_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 1.8,
                    rim_highlight: 0.38,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(rim_id) {
                n.z_index = 441;
                n.opacity = 0.94;
                n.clip = Some(Squircle::smooth(card_r.max(2.0)));
            }
            ids.push(rim_id);

            // Inner accent dot + micro-typography header & caption lines when space permits.
            if projected.w >= 36.0 && projected.h >= 22.0 {
                let pad = if projected.h >= 40.0 { 10.0 } else { 6.0 };
                let dot_sz = 8.0_f32.min(projected.h * 0.35);
                let dot_rect = Rect::new(projected.x + pad, projected.y + pad, dot_sz, dot_sz);
                let dot_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: core_color },
                    dot_rect,
                );
                if let Some(n) = scene.get_mut(dot_id) {
                    n.z_index = 442;
                    n.opacity = 1.0;
                    n.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                }
                ids.push(dot_id);

                let avail_w = (projected.w - pad * 2.0 - dot_sz - 6.0).max(8.0);
                let label_chars = callout.label.as_deref().map_or(8, str::len);
                let title_w = (avail_w * (0.45 + (label_chars.min(20) as f32) * 0.025))
                    .min(avail_w)
                    .max(10.0);
                let title_h = 5.0_f32.min(dot_sz);
                let title_rect = Rect::new(
                    dot_rect.right() + 6.0,
                    dot_rect.y + (dot_sz - title_h) * 0.5,
                    title_w,
                    title_h,
                );
                let title_color = Oklch::new(0.94, 0.03, primary_oklch.h, 0.92).to_linear_rgba();
                let title_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: title_color },
                    title_rect,
                );
                if let Some(n) = scene.get_mut(title_id) {
                    n.z_index = 443;
                    n.opacity = 0.94;
                    n.clip = Some(Squircle::new(title_h * 0.5, 2.0));
                }
                ids.push(title_id);

                if projected.h >= 40.0 {
                    let sub_w = ((projected.w - pad * 2.0) * 0.78).max(16.0);
                    let sub_h = 4.0_f32;
                    let sub_rect =
                        Rect::new(projected.x + pad, dot_rect.bottom() + 8.0, sub_w, sub_h);
                    let sub_color = Oklch::new(0.82, 0.04, primary_oklch.h, 0.68).to_linear_rgba();
                    let sub_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect { color: sub_color },
                        sub_rect,
                    );
                    if let Some(n) = scene.get_mut(sub_id) {
                        n.z_index = 443;
                        n.opacity = 0.80;
                        n.clip = Some(Squircle::new(sub_h * 0.5, 2.0));
                    }
                    ids.push(sub_id);
                }

                // Optional step progress micro-bar along bottom edge of card.
                if let Some(step_idx) = callout.step_index
                    && projected.h >= 54.0
                {
                    let pill_w = ((step_idx + 1).min(6) as f32 * 14.0)
                        .min((projected.w - pad * 2.0).max(12.0));
                    let pill_h = 4.0_f32;
                    let pill_rect = Rect::new(
                        projected.x + pad,
                        projected.bottom() - pad - pill_h,
                        pill_w,
                        pill_h,
                    );
                    let pill_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect {
                            color: primary_color,
                        },
                        pill_rect,
                    );
                    if let Some(n) = scene.get_mut(pill_id) {
                        n.z_index = 443;
                        n.opacity = 0.88;
                        n.clip = Some(Squircle::new(pill_h * 0.5, 2.0));
                    }
                    ids.push(pill_id);
                }
            }
        }
    }

    ids
}

fn project_walkthrough_hud(
    scene: &mut SceneGraph,
    output_rect: Rect,
    active_step: usize,
    total_steps: usize,
    caption_len: usize,
    now_ms: u64,
) -> Vec<SceneNodeId> {
    let mut ids = Vec::new();
    let hud_h = 30.0_f32;
    let pips = total_steps.min(10);
    let pip_span = (pips as f32) * 14.0;
    let caption_span = (48.0 + (caption_len.min(36) as f32) * 3.0).clamp(64.0, 168.0);
    let hud_w = (36.0 + pip_span + caption_span).min((output_rect.w - 32.0).max(120.0));
    let hud_rect = Rect::new(
        output_rect.x + (output_rect.w - hud_w) * 0.5,
        output_rect.bottom() - hud_h - 14.0,
        hud_w,
        hud_h,
    );
    let hud_r = hud_h * 0.5;
    let accent = CalloutAccent::Info;
    let rim_color = accent.primary_oklch(now_ms, false).to_linear_rgba();

    let glass_id = scene.add_node(
        scene.root,
        SceneNodeKind::LiquidGlassRect {
            material: Box::new(accent.card_glass_material()),
            radii: [hud_r; 4],
            feather: 1.0,
        },
        hud_rect,
    );
    if let Some(n) = scene.get_mut(glass_id) {
        n.z_index = 470;
        n.opacity = 0.96;
    }
    ids.push(glass_id);

    let rim_id = scene.add_node(
        scene.root,
        SceneNodeKind::HaloOutline {
            color: rim_color,
            thickness: 1.5,
            rim_highlight: 0.34,
        },
        hud_rect,
    );
    if let Some(n) = scene.get_mut(rim_id) {
        n.z_index = 471;
        n.opacity = 0.92;
        n.clip = Some(Squircle::new(hud_r, 2.2));
    }
    ids.push(rim_id);

    // Step indicator pips on the left.
    let mut cursor_x = hud_rect.x + 14.0;
    for i in 0..pips {
        let is_active = i == active_step;
        let pip_w = if is_active { 14.0 } else { 7.0 };
        let pip_h = 7.0_f32;
        let pip_rect = Rect::new(cursor_x, hud_rect.y + (hud_h - pip_h) * 0.5, pip_w, pip_h);
        let pip_color = if is_active {
            CalloutAccent::Info.core_oklch(now_ms).to_linear_rgba()
        } else if i < active_step {
            CalloutAccent::Success
                .primary_oklch(now_ms, false)
                .to_linear_rgba()
        } else {
            Oklch::new(0.68, 0.03, 225.0, 0.55).to_linear_rgba()
        };
        let pip_id = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect { color: pip_color },
            pip_rect,
        );
        if let Some(n) = scene.get_mut(pip_id) {
            n.z_index = 472;
            n.opacity = if is_active { 1.0 } else { 0.85 };
            n.clip = Some(Squircle::new(pip_h * 0.5, 2.0));
        }
        ids.push(pip_id);
        cursor_x += pip_w + 5.0;
    }

    // Caption bar on the right side of the walkthrough HUD pill.
    let bar_w = (hud_rect.right() - cursor_x - 14.0).max(16.0);
    let bar_h = 5.0_f32;
    let bar_rect = Rect::new(
        cursor_x + 4.0,
        hud_rect.y + (hud_h - bar_h) * 0.5,
        bar_w,
        bar_h,
    );
    let bar_color = Oklch::new(0.93, 0.03, 215.0, 0.88).to_linear_rgba();
    let bar_id = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect { color: bar_color },
        bar_rect,
    );
    if let Some(n) = scene.get_mut(bar_id) {
        n.z_index = 472;
        n.opacity = 0.90;
        n.clip = Some(Squircle::new(bar_h * 0.5, 2.0));
    }
    ids.push(bar_id);

    ids
}
