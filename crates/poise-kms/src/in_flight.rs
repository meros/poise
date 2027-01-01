//! The frames of one screen: the one it shows, the one on its way, and all that waits for each.
//!
//! A buffer that a screen reads belongs to nobody else. So a frame keeps its buffers (an app's own, or
//! one of the screen's) until the result of a later commit says that the screen has left it. Each
//! commit is settled here once: [`InFlight::shown`], [`InFlight::lose`] or [`InFlight::gone`].

use std::time::Instant;

use crate::CommitId;
use poise_buffer::Fence;

/// How the last frame was put on the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    /// An app's own buffer fills the screen.
    pub direct: bool,
    /// The pointer is on a plane of its own.
    pub hardware_cursor: bool,
    /// The pointer is a part of the picture.
    pub drawn_cursor: bool,
    /// Windows on a plane of their own.
    pub overlays: usize,
    /// It was shown in the middle of a refresh.
    pub async_flip: bool,
}

/// A frame that the kernel took. `B` holds its buffers and lets them go when it is dropped.
#[derive(Debug)]
pub struct Frame<B> {
    pub buffers: B,
    /// When its drawing began, so that a session lock can tell frames from before and after it.
    pub rendered: Instant,
    pub look: Look,
    /// Signals when its picture is finished. `None`: it was when it was sent.
    pub ready: Option<Fence>,
}

#[derive(Debug)]
struct Coming<B> {
    commit: CommitId,
    /// `None`: the picture stays, and only the pointer or the colours change.
    frame: Option<Held<B>>,
    direct: bool,
    ready: Option<Fence>,
    gpu_free: Option<Fence>,
}

#[derive(Debug)]
struct Held<B> {
    buffers: B,
    rendered: Instant,
}

/// A commit that the screen shows now.
#[derive(Debug)]
pub struct Shown {
    pub direct: bool,
    /// See [`Frame::ready`].
    pub ready: Option<Fence>,
    /// See [`InFlight::drawn_after`].
    pub gpu_free: Option<Fence>,
}

/// See the [module](self).
#[derive(Debug)]
pub struct InFlight<B> {
    on_screen: Option<Held<B>>,
    /// Its flip was never heard of. The screen may show this one as well.
    lost: Option<Held<B>>,
    coming: Option<Coming<B>>,
    look: Look,
}

impl<B> Default for InFlight<B> {
    fn default() -> Self {
        Self {
            on_screen: None,
            lost: None,
            coming: None,
            look: Look::default(),
        }
    }
}

impl<B> InFlight<B> {
    /// The kernel took `frame`.
    pub fn sent(&mut self, commit: CommitId, frame: Frame<B>) {
        self.look = frame.look;
        self.coming = Some(Coming {
            commit,
            frame: Some(Held {
                buffers: frame.buffers,
                rendered: frame.rendered,
            }),
            direct: frame.look.direct,
            ready: frame.ready,
            gpu_free: None,
        });
    }

    /// The kernel took a commit that leaves the picture as it is.
    pub fn sent_without_picture(&mut self, commit: CommitId, hardware_cursor: bool) {
        self.look.hardware_cursor = hardware_cursor;
        self.coming = Some(Coming {
            commit,
            frame: None,
            direct: self.look.direct,
            ready: None,
            gpu_free: None,
        });
    }

    /// The GPU got the frame on its way right after one of another screen, which was done at `fence`.
    pub fn drawn_after(&mut self, fence: Option<Fence>) {
        if let Some(coming) = &mut self.coming {
            coming.gpu_free = fence;
        }
    }

    /// The commit that the screen does not show yet.
    #[must_use]
    pub const fn coming(&self) -> Option<CommitId> {
        match &self.coming {
            Some(coming) => Some(coming.commit),
            None => None,
        }
    }

    /// When the picture on its way is finished.
    #[must_use]
    pub fn ready(&self) -> Option<&Fence> {
        self.coming.as_ref()?.ready.as_ref()
    }

    /// The screen shows `commit`, and what it showed before is free. `None`: that is not the one on its
    /// way, so it says nothing.
    pub fn shown(&mut self, commit: CommitId) -> Option<Shown> {
        let coming = self.coming.take_if(|c| c.commit == commit)?;
        // The kernel took this one, so the one that was lost had its turn.
        let lost = self.lost.take();
        if let Some(frame) = coming.frame.or(lost) {
            self.on_screen = Some(frame);
        }
        Some(Shown {
            direct: coming.direct,
            ready: coming.ready,
            gpu_free: coming.gpu_free,
        })
    }

    /// Nobody will hear of the commit on its way. The screen may show it or not, so neither frame is free
    /// before the next one shows.
    pub fn lose(&mut self) {
        let Some(frame) = self.coming.take().and_then(|c| c.frame) else {
            return;
        };
        // One that was lost before is on the screen: the kernel takes no new one until it is.
        if let Some(earlier) = self.lost.replace(frame) {
            self.on_screen = Some(earlier);
        }
    }

    /// The buffers of the last picture that the kernel took. They come back only after one more.
    #[must_use]
    pub fn newest(&self) -> Option<&B> {
        let coming = self.coming.as_ref().and_then(|c| c.frame.as_ref());
        let held = coming.or(self.lost.as_ref()).or(self.on_screen.as_ref());
        held.map(|frame| &frame.buffers)
    }

    /// The screen shows nothing of this any more: it is dark, or another program has it.
    pub fn gone(&mut self) {
        *self = Self::default();
    }

    /// Whether the screen shows a picture of Poise.
    #[must_use]
    pub const fn has_picture(&self) -> bool {
        self.on_screen.is_some()
    }

    /// When the drawing of the picture on the screen began. Of two that it may be, the older.
    #[must_use]
    pub fn rendered(&self) -> Option<Instant> {
        self.on_screen.as_ref().map(|frame| frame.rendered)
    }

    /// Of the last commit, on its way or shown.
    #[must_use]
    pub const fn look(&self) -> Look {
        self.look
    }
}

#[cfg(test)]
mod tests;
