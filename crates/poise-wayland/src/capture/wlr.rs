//! `zwlr_screencopy_manager_v1`: one picture at a time, of a screen or a part of it.

use poise_math::Rect;
use wayland_server::protocol::wl_shm::Format;
use wayland_server::{DataInit, Resource};

use super::{CaptureFormats, CaptureId, CaptureSource, PictureFailure, PictureId, PictureWhen};
use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, Plain, wire};
use crate::{CaptureEvent, ClientEvent, Clients};

/// `DRM_FORMAT_XRGB8888`, which every app can read.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

#[derive(Debug)]
pub(super) struct Frame {
    object: wire::ZwlrScreencopyFrameV1,
    told: bool,
    ended: bool,
    asked: Option<PictureId>,
}

impl Frame {
    pub(super) fn tell(&mut self, (w, h): (u32, u32), formats: Option<&CaptureFormats>) {
        if self.told || self.ended {
            return;
        }
        self.told = true;
        self.object.buffer(Format::Xrgb8888, w, h, w * 4);
        if self.object.version() < 3 {
            return;
        }
        // The protocol has room for one format.
        let codes = || {
            formats
                .iter()
                .flat_map(|f| &f.formats)
                .map(|(code, _)| *code)
        };
        if let Some(code) = codes().find(|c| *c == XRGB8888).or_else(|| codes().next()) {
            self.object.linux_dmabuf(code, w, h);
        }
        self.object.buffer_done();
    }

    pub(super) fn end(&mut self) {
        if !self.ended && self.asked.is_none() {
            self.object.failed();
        }
        self.ended = true;
    }
}

pub(super) fn fail(frame: &wire::ZwlrScreencopyFrameV1, why: PictureFailure) {
    use wire::zwlr_screencopy_frame_v1::Error;
    match why {
        PictureFailure::WrongBuffer => frame.post_error(
            Error::InvalidBuffer,
            "the buffer does not have the size or the format that was told",
        ),
        PictureFailure::Ended | PictureFailure::OldSize | PictureFailure::Unknown => frame.failed(),
    }
}

impl Global for wire::ZwlrScreencopyManagerV1 {
    const VERSION: u32 = 3;
    /// An app in a sandbox gets its pictures from the portal, which asks the user.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwlrScreencopyManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_screencopy_manager_v1::Request;
        let (frame, pointer, output, part) = match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let part = part(x, y, width, height);
                (frame, overlay_cursor, output, Some(part))
            }
            _ => return None,
        };
        let captures = &mut call.clients.captures;
        let capture = CaptureId(captures.next());
        let frame = Frame {
            object: new.init(frame, capture),
            told: false,
            ended: false,
            asked: None,
        };
        captures.frames.insert(capture, frame);
        let screen = *output.data::<OfScreen>().expect("made here");
        let started = CaptureEvent::Started {
            capture,
            client: call.client.clone(),
            source: CaptureSource::Screen(screen),
            part,
            pointer: pointer != 0,
            follows: false,
        };
        Some(started.into())
    }
}

/// The part of a screen that an app means. A negative size goes the other way, as in wlroots.
fn part(x: i32, y: i32, width: i32, height: i32) -> Rect {
    let side = |at: i32, size: i32| {
        let start = at.saturating_add(size.min(0));
        (start as f32, size.unsigned_abs() as f32)
    };
    let ((x, w), (y, h)) = (side(x, width), side(y, height));
    Rect::new(x, y, w, h)
}

impl Interface for wire::ZwlrScreencopyFrameV1 {
    type Data = CaptureId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_screencopy_frame_v1::{Error, Request};
        let (buffer, when) = match request {
            Request::Copy { buffer } => (buffer, PictureWhen::Now),
            Request::CopyWithDamage { buffer } => (buffer, PictureWhen::Changed),
            _ => return None,
        };
        let captures = &mut call.clients.captures;
        let picture = PictureId(captures.next());
        let frame = captures.frames.get_mut(call.data)?;
        if frame.asked.is_some() {
            let error = Error::AlreadyUsed;
            call.object.post_error(error, "this frame was used before");
            return None;
        }
        frame.asked = Some(picture);
        if frame.ended {
            call.object.failed();
            return None;
        }
        let waiting = super::Waiting::Wlr {
            frame: call.object.clone(),
            says_changed: when == PictureWhen::Changed,
        };
        captures.waiting.insert(picture, waiting);
        let asked = CaptureEvent::PictureAsked {
            capture: *call.data,
            picture,
            buffer,
            when,
        };
        Some(asked.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        capture: &CaptureId,
    ) -> Option<ClientEvent> {
        let frame = clients.captures.frames.remove(capture)?;
        if let Some(picture) = frame.asked {
            clients.captures.waiting.remove(&picture);
        }
        let capture = *capture;
        (!frame.ended).then(|| CaptureEvent::Ended { capture }.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_may_be_named_from_any_corner() {
        let is = Rect::new(10.0, 20.0, 30.0, 40.0);
        assert_eq!(part(10, 20, 30, 40), is);
        assert_eq!(part(40, 60, -30, -40), is);
        let end = part(i32::MIN, 0, i32::MIN, 1);
        assert!(end.w > 0.0 && end.x.is_finite());
    }
}
