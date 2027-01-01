//! Shows finished pictures on a screen, and keeps their buffers as long as the screen reads them.
//!
//! [`Showing`] gets pictures: what fills the screen, windows that have a plane of their own, and where
//! the pointer is. Who drew them and why they are where they are is not known here. One commit brings a
//! [`NewFrame`]; what the card refuses changes nothing, and the caller still has the frame.
//!
//! `B` is a buffer's owner. Dropping it gives the buffer back: an app's own to the app, and one of the
//! screen's to its swapchain.

use std::time::Instant;

use poise_buffer::format::is_yuv;
use poise_buffer::{Dmabuf, Fence};
use poise_kms::{Card, CommitId, Crop, Framebuffer, Place, Refusal};
use poise_math::YuvCoding;
use poise_types::OutputTransform;
use smithay::reexports::drm::control::plane;

use super::in_flight::{Frame, InFlight, Look, Shown};
use super::screen::{Picture, Pointer, Screen};

/// A window's buffer, as its app gave it.
pub struct Window<'a, B> {
    pub picture: &'a Dmabuf,
    /// Its alpha says nothing.
    pub opaque: bool,
    pub coding: YuvCoding,
    /// Signals when the app has finished it.
    pub ready: Option<Fence>,
    pub buffer: B,
}

/// Why a window's buffer cannot be on a plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotShown {
    /// The plane would read its video in other colours than Poise draws.
    Coding,
    /// The card does not read such a buffer.
    Buffer(String),
}

/// A picture for a plane, with all that the card needs of it.
#[derive(Debug)]
pub struct Layered<B> {
    pub picture: Framebuffer,
    pub crop: Crop,
    pub place: Place,
    pub transform: OutputTransform,
    pub alpha: u16,
    pub coding: YuvCoding,
    /// Signals when it is finished. `None`: it is, or the kernel knows.
    pub ready: Option<Fence>,
    pub buffer: B,
}

impl<B> Layered<B> {
    fn with_damage<'a>(&'a self, damage: &'a [[i32; 4]]) -> Picture<'a> {
        Picture {
            picture: self.picture.clone(),
            crop: self.crop,
            place: self.place,
            transform: self.transform,
            alpha: self.alpha,
            coding: self.coding,
            ready: self.ready.as_ref(),
            damage,
        }
    }
}

/// All that a screen is to show from its next refresh on.
#[derive(Debug)]
pub struct NewFrame<B> {
    /// Fills the screen.
    pub main: Layered<B>,
    /// Which pixels of it changed: left, top, right, bottom. Empty: all of them.
    pub damage: Vec<[i32; 4]>,
    /// In front of it, the lowest first.
    pub windows: Vec<Layered<B>>,
    /// Where the pointer's own plane is. `None`: it is off.
    pub pointer: Option<(i32, i32)>,
    /// The pointer is a part of `main`.
    pub drawn_pointer: bool,
    /// `main` is an app's own buffer.
    pub direct: bool,
    /// It may come in the middle of a refresh, where the card can do that.
    pub tears: bool,
    /// When the work on it began.
    pub began: Instant,
}

/// The card took a frame, which [`Showing::keep`] gets now.
#[derive(Debug)]
#[must_use = "the card reads the frame's buffers"]
pub struct Sent {
    commit: CommitId,
    torn: bool,
}

impl Sent {
    /// Whether it comes in the middle of a refresh.
    #[must_use]
    pub const fn torn(&self) -> bool {
        self.torn
    }
}

/// See the [module](self).
pub struct Showing<B> {
    /// Its mode, its planes, and how a frame gets there.
    pub screen: Screen,
    frames: InFlight<(B, Vec<B>)>,
    /// What the pointer's plane shows, when it is on.
    pointer: Option<(Framebuffer, (u32, u32))>,
}

impl<B> Showing<B> {
    #[must_use]
    pub fn new(screen: Screen) -> Self {
        Self {
            screen,
            frames: InFlight::default(),
            pointer: None,
        }
    }

    /// How the last frame was shown, and what is on its way.
    #[must_use]
    pub const fn frames(&self) -> &InFlight<(B, Vec<B>)> {
        &self.frames
    }

    /// `window` for a plane of this screen: `crop` of it at `place`.
    pub fn window(
        &self,
        card: &mut Card,
        plane: plane::Handle,
        window: Window<'_, B>,
        (crop, place, alpha): (Crop, Place, u16),
    ) -> Result<Layered<B>, NotShown> {
        if is_yuv(window.picture.format().code) && !card.reads(plane, window.coding) {
            return Err(NotShown::Coding);
        }
        let picture = card.framebuffer(window.picture, window.opaque);
        Ok(Layered {
            picture: picture.map_err(|e| NotShown::Buffer(e.to_string()))?,
            crop,
            place,
            transform: OutputTransform::Normal,
            alpha,
            coding: window.coding,
            ready: window.ready,
            buffer: window.buffer,
        })
    }

    /// The pointer's plane shows `picture` from the next commit on.
    pub fn set_pointer(&mut self, card: &mut Card, picture: &Dmabuf) -> Result<(), String> {
        let shown = card
            .framebuffer(picture, false)
            .map_err(|e| format!("the card does not show the cursor's buffer: {e}"))?;
        self.pointer = Some((shown, picture.size()));
        Ok(())
    }

    #[must_use]
    pub const fn has_pointer(&self) -> bool {
        self.pointer.is_some()
    }

    fn pointer_at(&self, at: Option<(i32, i32)>) -> Option<Pointer> {
        let (at, (picture, size)) = (at?, self.pointer.clone()?);
        Some(Pointer { picture, size, at })
    }

    /// Asks the card once to show `frame`.
    ///
    /// # Errors
    ///
    /// The screen goes on with the frame before.
    pub fn show(&mut self, card: &mut Card, frame: &NewFrame<B>) -> Result<Sent, Refusal> {
        let main = frame.main.with_damage(&frame.damage);
        if frame.tears
            && let Ok(commit) = self.screen.tear(card, &main)
        {
            return Ok(Sent { commit, torn: true });
        }
        let windows: Vec<_> = frame.windows.iter().map(|w| w.with_damage(&[])).collect();
        let pointer = self.pointer_at(frame.pointer);
        let commit = self.screen.show(card, &main, &windows, pointer.as_ref())?;
        Ok(Sent {
            commit,
            torn: false,
        })
    }

    /// Keeps the buffers of the frame that the card took, until the screen has left it.
    pub fn keep(&mut self, sent: Sent, frame: NewFrame<B>) {
        let look = Look {
            direct: frame.direct,
            hardware_cursor: frame.pointer.is_some(),
            drawn_cursor: frame.drawn_pointer,
            overlays: frame.windows.len(),
            async_flip: sent.torn,
        };
        let windows = frame.windows.into_iter().map(|w| w.buffer).collect();
        self.frames.sent(
            sent.commit,
            Frame {
                buffers: (frame.main.buffer, windows),
                rendered: frame.began,
                look,
                ready: frame.main.ready,
            },
        );
    }

    /// Moves the pointer's plane to `at`, or turns it off. The picture stays.
    pub fn point(&mut self, card: &mut Card, at: Option<(i32, i32)>) -> Result<(), Refusal> {
        let commit = self.screen.point(card, self.pointer_at(at).as_ref())?;
        self.frames.sent_without_picture(commit, at.is_some());
        Ok(())
    }

    /// Brings the colour ramp that waits. The picture stays.
    pub fn recolor(&mut self, card: &mut Card) -> Result<(), Refusal> {
        let commit = self.screen.recolor(card)?;
        let pointer = self.frames.look().hardware_cursor;
        self.frames.sent_without_picture(commit, pointer);
        Ok(())
    }

    /// The screen shows `commit`. `None`: it is not the one on its way.
    pub fn shown(&mut self, commit: CommitId) -> Option<Shown> {
        self.frames.shown(commit)
    }

    /// Nobody will hear of the commit on its way.
    pub fn give_up(&mut self, card: &mut Card) {
        card.give_up(self.screen.crtc);
        self.frames.lose();
    }

    /// The screen shows nothing of this any more: it is dark, or another program has it.
    pub fn gone(&mut self) {
        self.frames.gone();
    }

    /// See [`InFlight::drawn_after`]. Gives the fence of the frame on its way.
    pub fn drawn_after(&mut self, last: Option<Fence>) -> Option<Fence> {
        let own = self.frames.ready().and_then(|f| f.try_clone().ok());
        self.frames.drawn_after(last);
        own
    }
}

#[cfg(test)]
mod tests;
