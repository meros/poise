//! What a locked session shows: the scene overrides of `ext-session-lock-v1`.
//!
//! As in the owner's SwayFX (`swayfx-liquid-glass.patch`, `swayfx-lock-live-wallpaper.patch`),
//! the lock tree is the wallpaper, a glass node and the lock surface on top. The lock client
//! (posture's locker) draws a transparent surface with its cards and tells the compositor
//! where they are (`wlrfx_background_effect_shape_v1`); the material comes from the reserved
//! `layer_effects "session-lock"` block, which no layer surface uses on a real session.
//!
//! # What the glass may see
//!
//! Nothing of the desktop. The base layer (every window, decoration, panel and popup) is hidden
//! with a transparent backdrop, so what is drawn beneath the lock is only what the renderer
//! draws before the paint order — its clear colour (black on a locked DRM output) and the
//! compositor's own wallpaper (`output * bg`) — and the background-plane layer surfaces
//! (a moving wallpaper such as mpvpaper) put back explicitly here. The glass samples the scene
//! as drawn so far in this frame, so that is all it can bend.
//!
//! The exception is a lock that fades in or out ([`session_lock_fade_overrides`]): the desktop is
//! then still on screen, before the lock is confirmed or after the user authenticated.

use poise_math::{LinearRgba, Mat4, Rect};

use crate::graph::{SceneNodeId, SceneNodeKind, SceneOverride};
use crate::surface::SurfaceId;

/// The `layer_effects` namespace whose material the lock surfaces take.
pub const SESSION_LOCK_NAMESPACE: &str = "session-lock";

/// Paint order of the lock surfaces: above everything else the lock shows.
const LOCK_Z: i32 = 10_000;
/// Paint order of the wallpaper surfaces under the lock.
const BACKDROP_Z: i32 = 9_000;
/// Paint order of the compositor's wallpaper while the lock fades over the desktop.
const WALLPAPER_Z: i32 = BACKDROP_Z - 1;

/// The scene overrides of a locked session: the desktop hidden, the `backdrops` (background-plane
/// layer surfaces, with their rects) put back over the compositor's wallpaper, and every lock
/// surface on top with the `session-lock` glass.
#[must_use]
pub fn session_lock_overrides(
    locks: &[(SurfaceId, Rect)],
    backdrops: &[(SurfaceId, Rect)],
) -> Vec<SceneOverride> {
    let mut overrides = Vec::with_capacity(1 + locks.len() + backdrops.len());
    // Transparent, not black: the renderer's clear and the compositor wallpaper are beneath the
    // paint order and are the lock's backdrop, as SwayFX draws the background layer's buffer
    // in its lock tree. Neither can hold a window.
    overrides.push(SceneOverride::HideBaseLayer {
        backdrop_color: LinearRgba::new(0.0, 0.0, 0.0, 0.0),
    });
    for (idx, &(surface, rect)) in backdrops.iter().enumerate() {
        overrides.push(backdrop_node(idx, surface, rect, 1.0));
    }
    for (idx, &(surface, rect)) in locks.iter().enumerate() {
        overrides.push(lock_node(idx, surface, rect));
    }
    overrides
}

/// The overrides while the lock fades over the desktop, which stays in the scene: over each
/// output what [`session_lock_overrides`] shows there, at the alpha of its lock surface (the
/// client's `wp_alpha_modifier_v1` multiplier, in `locks`). The lock surface and its glass take
/// that alpha themselves. At 1 the picture is that of the locked session, at 0 the desktop's.
#[must_use]
pub fn session_lock_fade_overrides(
    locks: &[(SurfaceId, Rect, f32)],
    backdrops: &[(SurfaceId, Rect)],
) -> Vec<SceneOverride> {
    let mut overrides = Vec::with_capacity(2 * locks.len() + backdrops.len());
    for (idx, &(surface, rect, alpha)) in locks.iter().enumerate() {
        if alpha > 0.0 {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 70_000 - idx as u64),
                kind: SceneNodeKind::Wallpaper {
                    plain: LinearRgba::BLACK,
                },
                local_rect: rect,
                transform: Mat4::IDENTITY,
                opacity: alpha,
                clip: None,
                z_index: WALLPAPER_Z,
            });
        }
        overrides.push(lock_node(idx, surface, rect));
    }
    for (idx, &(surface, rect)) in backdrops.iter().enumerate() {
        let alpha = locks
            .iter()
            .find(|(_, output, _)| output.intersects(rect))
            .map_or(0.0, |&(.., alpha)| alpha);
        if alpha > 0.0 {
            overrides.push(backdrop_node(idx, surface, rect, alpha));
        }
    }
    overrides
}

fn backdrop_node(idx: usize, surface: SurfaceId, rect: Rect, opacity: f32) -> SceneOverride {
    SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 60_000 - idx as u64),
        kind: SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
        local_rect: rect,
        transform: Mat4::IDENTITY,
        opacity,
        clip: None,
        z_index: BACKDROP_Z + i32::try_from(idx).unwrap_or(0).min(999),
    }
}

fn lock_node(idx: usize, surface: SurfaceId, rect: Rect) -> SceneOverride {
    SceneOverride::InjectNode {
        id: SceneNodeId(u64::MAX - 50_000 - idx as u64),
        kind: SceneNodeKind::LayerSurface {
            surface,
            namespace: SESSION_LOCK_NAMESPACE.to_owned(),
        },
        local_rect: rect,
        transform: Mat4::IDENTITY,
        opacity: 1.0,
        clip: None,
        z_index: LOCK_Z,
    }
}
