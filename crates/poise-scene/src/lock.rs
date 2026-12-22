//! What a locked session shows: the scene overrides of `ext-session-lock-v1`.
//!
//! As in the owner's SwayFX (`swayfx-liquid-glass.patch`, `swayfx-lock-live-wallpaper.patch`),
//! the lock tree is the wallpaper, a glass node and the lock surface on top. The lock client
//! (swaypplet's locker) draws a transparent surface with its cards and tells the compositor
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

use poise_math::{LinearRgba, Mat4, Rect};

use crate::graph::{SceneNodeId, SceneNodeKind, SceneOverride};
use crate::surface::SurfaceId;

/// The `layer_effects` namespace whose material the lock surfaces take.
pub const SESSION_LOCK_NAMESPACE: &str = "session-lock";

/// Paint order of the lock surfaces: above everything else the lock shows.
const LOCK_Z: i32 = 10_000;
/// Paint order of the wallpaper surfaces under the lock.
const BACKDROP_Z: i32 = 9_000;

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
        overrides.push(SceneOverride::InjectNode {
            id: SceneNodeId(u64::MAX - 60_000 - idx as u64),
            kind: SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            },
            local_rect: rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            clip: None,
            z_index: BACKDROP_Z + i32::try_from(idx).unwrap_or(0).min(999),
        });
    }
    for (idx, &(surface, rect)) in locks.iter().enumerate() {
        overrides.push(SceneOverride::InjectNode {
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
        });
    }
    overrides
}
