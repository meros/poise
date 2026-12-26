//! The cross-fade of a window that gets another size: never stretched, from the old picture to
//! the new one.

use poise_math::Rect;
use poise_scene::ResizeSnapshot;

/// Direction class of a window resize transition (SwayFX PR #48 / PR #54).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeKind {
    /// Both axes shrink or stay constant (at least one shrinks).
    Shrink,
    /// Both axes grow or stay constant (at least one grows).
    Grow,
    /// One axis grows while the other shrinks (e.g. `layout toggle split`).
    Mixed,
}

impl ResizeKind {
    #[must_use]
    pub fn classify(from: Rect, to: Rect) -> Option<Self> {
        let dw = to.w - from.w;
        let dh = to.h - from.h;
        if dw.abs() <= 0.5 && dh.abs() <= 0.5 {
            return None;
        }
        if dw <= 0.5 && dh <= 0.5 {
            Some(Self::Shrink)
        } else if dw >= -0.5 && dh >= -0.5 {
            Some(Self::Grow)
        } else {
            Some(Self::Mixed)
        }
    }

    /// Asymmetric crossfade blend curve matching SwayFX PR #48 (`p^2` on shrink,
    /// `1 - (1 - e)^2` on grow, linear when one axis grows and the other shrinks).
    #[must_use]
    pub fn blend(self, progress: f32) -> f32 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            Self::Shrink => p * p,
            Self::Grow => {
                let inv = 1.0 - p;
                1.0 - inv * inv
            }
            Self::Mixed => p,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ResizeCrossfadeAnim {
    pub(super) kind: ResizeKind,
    pub(super) to_rect: Rect,
    pub(super) started_ms: u64,
    pub(super) duration_ms: f32,
    pub(super) snapshot: ResizeSnapshot,
    /// `true` when driven by incremental keyboard `resize grow|shrink` (`Alt+Super+Arrows`),
    /// running all affected siblings in lockstep on a snappy ~0.35× spring.
    pub(super) snappy_spring: bool,
    /// When the content starts to cross-fade: the client's buffer at the new size arrived, or
    /// the settle timeout passed. Until then the old snapshot shows, clipped.
    pub(super) fade_from_ms: Option<u64>,
    /// How much of the new buffer shows when that fade starts.
    pub(super) from_blend: f32,
    /// The change was called back while it faded. It holds there, until the buffer at the old
    /// size comes: then it fades from this one, which showed as the new one until now.
    pub(super) turned: Option<ResizeSnapshot>,
}

impl ResizeCrossfadeAnim {
    /// Whether the client has drawn the window again since the snapshot, at a size other than
    /// the snapshot's or at the size it is going to.
    pub(super) fn new_buffer_arrived(&self, surface: Option<&poise_scene::SurfaceSource>) -> bool {
        let Some(s) = surface else {
            return false;
        };
        let Some(buffer) = s.effective_buffer(false) else {
            return false;
        };
        let last = self.turned.unwrap_or(self.snapshot);
        if s.commit_count <= last.commit_count {
            return false;
        }
        let content = s.content_bounds(buffer);
        let (ow, oh) = last.logical_size;
        let resized = (content.w - ow).abs() > 0.5 || (content.h - oh).abs() > 0.5;
        let at_target =
            (content.w - self.to_rect.w).abs() <= 1.0 && (content.h - self.to_rect.h).abs() <= 1.0;
        resized || at_target
    }

    /// How far the content has cross-faded from the old snapshot to the new buffer, `0..=1`.
    /// The fade takes what is left of the clip's animation, and never less than half of it.
    pub(super) fn fade(&self, now_ms: u64) -> f32 {
        let Some(from) = self.fade_from_ms else {
            return 0.0;
        };
        let end = self.started_ms as f32 + self.duration_ms;
        let fade_ms = (end - from as f32).max(self.duration_ms * 0.5).max(1.0);
        ((now_ms.saturating_sub(from) as f32) / fade_ms).clamp(0.0, 1.0)
    }

    /// How much of the live buffer shows over the snapshot.
    pub(super) fn blend(&self, now_ms: u64) -> f32 {
        let faded = self.kind.blend(self.fade(now_ms));
        self.from_blend + (1.0 - self.from_blend) * faded
    }

    /// The buffer at the old size came back: what showed as the new one is the old one now.
    pub(super) fn turn(&mut self) {
        if let Some(shown) = self.turned.take() {
            self.snapshot = shown;
            self.from_blend = 1.0 - self.from_blend;
        }
    }
}
