//! A workspace drawn smaller, moved or see-through (`workspace_transform`), in the same layout.

use serde::{Deserialize, Serialize};

/// Target workspace for `workspace_transform <name|current> <scale> <alpha> [<dx> <dy>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkspaceTransformTarget {
    Current,
    Name(String),
}

/// Compositor-side presentation transform for a workspace (`workspace_transform` command).
///
/// Layout coordinates in `poise-wm` stay untouched. `poise-scene` animates and renders the
/// workspace's windows scaled about their output's center, translated by `(dx, dy)` logical
/// pixels, and faded by `alpha`.
///
/// A hidden workspace given `alpha == 0.0` stays hidden and remembers `(scale, dx, dy)` in
/// [`staged`](Self::staged) so its next appearance (`alpha > 0.0`) enters from there rather than
/// fading in where it lands.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceTransform {
    /// Target scale around the output center (`1.0` = identity).
    pub scale: f32,
    /// Target opacity in `[0.0, 1.0]` (`1.0` = identity).
    pub alpha: f32,
    /// Target horizontal offset in output logical pixels (`0.0` = identity).
    pub dx: f32,
    /// Target vertical offset in output logical pixels (`0.0` = identity).
    pub dy: f32,
    /// Remembered `(scale, dx, dy)` for a hidden workspace that was staged at `alpha == 0.0` or
    /// faded out to `alpha == 0.0`.
    pub staged: Option<(f32, f32, f32)>,
    /// Starting `(scale, dx, dy)` at `alpha = 0.0` for the current hidden -> peeking entry.
    pub entry_origin: Option<(f32, f32, f32)>,
    /// Incremented only on a hidden -> peeking transition so the reconciler initializes its
    /// animation from `entry_origin` once and ignores duplicate commands.
    pub entry_id: u64,
    /// Whether this workspace has an active transform (non-identity, peeking, or animating back
    /// to identity / fading out).
    pub active: bool,
    /// Monotonic revision bumped on every applied `workspace_transform` command.
    pub revision: u64,
}

impl Default for WorkspaceTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl WorkspaceTransform {
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            scale: 1.0,
            alpha: 1.0,
            dx: 0.0,
            dy: 0.0,
            staged: None,
            entry_origin: None,
            entry_id: 0,
            active: false,
            revision: 0,
        }
    }

    #[must_use]
    pub fn is_identity_target(&self) -> bool {
        (self.scale - 1.0).abs() <= 1e-4
            && (self.alpha - 1.0).abs() <= 1e-4
            && self.dx.abs() <= 1e-3
            && self.dy.abs() <= 1e-3
    }

    #[must_use]
    pub fn same_target(&self, scale: f32, alpha: f32, dx: f32, dy: f32) -> bool {
        (self.scale - scale).abs() <= 1e-4
            && (self.alpha - alpha).abs() <= 1e-4
            && (self.dx - dx).abs() <= 1e-3
            && (self.dy - dy).abs() <= 1e-3
    }

    /// The workspace is now the shown one of its output, by a switch to it and not by this
    /// command (also when it was shown already). A transform that faded it out is done with:
    /// the workspace is shown plainly, as in sway. posture's switcher leaves every workspace it
    /// did not pick faded out, the one it came from included, and a later `workspace N` from a
    /// binding must show its windows. A transform that still shows the workspace stays, so the
    /// switcher can grow the one it picked back to full size after the switch.
    pub fn on_shown(&mut self) {
        self.staged = None;
        if self.active && self.alpha <= 0.001 {
            *self = Self {
                entry_id: self.entry_id,
                revision: self.revision,
                ..Self::identity()
            };
        }
    }

    /// Apply a new `workspace_transform` request for a workspace that is currently `shown` (or
    /// hidden when `!shown`).
    ///
    /// Returns `true` if any visible transform state changed and the scene should re-reconcile.
    pub fn apply(
        &mut self,
        shown: bool,
        scale: f32,
        alpha: f32,
        dx: f32,
        dy: f32,
        revision: u64,
    ) -> bool {
        let was_peeking = !shown && self.active && self.alpha > 0.0;

        // Hidden and asked to stay hidden (not currently peeking): only stage its future entry.
        if !shown && !was_peeking && alpha <= 0.0 {
            self.staged = Some((scale, dx, dy));
            self.scale = 1.0;
            self.alpha = 1.0;
            self.dx = 0.0;
            self.dy = 0.0;
            self.entry_origin = None;
            self.active = false;
            self.revision = revision;
            return false;
        }

        // Shown and already at identity, asked for identity again: nothing to animate.
        if shown
            && !self.active
            && (scale - 1.0).abs() <= 1e-4
            && (alpha - 1.0).abs() <= 1e-4
            && dx.abs() <= 1e-3
            && dy.abs() <= 1e-3
        {
            self.staged = None;
            return false;
        }

        // Duplicate command for an already-active transform with the same target: preserve
        // entry_origin and entry_id so an in-flight entry isn't clobbered before first render.
        if self.active && self.same_target(scale, alpha, dx, dy) {
            return false;
        }

        if !shown && !was_peeking {
            // Hidden -> peeking: start at staged position (or target position) with alpha = 0.
            let origin = self.staged.take().unwrap_or((scale, dx, dy));
            self.entry_origin = Some(origin);
            self.entry_id = self.entry_id.wrapping_add(1).max(1);
        } else if !shown && alpha <= 0.0 {
            // Peeking -> fading out: remember where it goes so re-entering can slide back from it.
            self.staged = Some((scale, dx, dy));
        }

        self.scale = scale;
        self.alpha = alpha;
        self.dx = dx;
        self.dy = dy;
        self.active = true;
        self.revision = revision;
        true
    }
}
