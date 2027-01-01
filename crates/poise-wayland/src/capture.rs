//! Pictures of screens and windows, for a screenshot (`grim`), a recorder (OBS) or the portal.
//!
//! ```text
//!   Started ──► set_capture_size ──► PictureAsked ──► picture_ready ──► … ──► Ended
//!                 or end_capture                       or picture_failed
//! ```
//!
//! An app says what it wants pictures of, hears how large a buffer has to be, and hands one over for
//! each picture. There are two protocols for that, in [`wlr`] and [`ext`], and the host hears the
//! same of both. What is in a picture, and when there is a new one, is for the host to say.

mod ext;
mod wlr;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use poise_types::{OutputId, WindowId};
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_buffer::WlBuffer;
use wayland_server::protocol::wl_output::Transform;

use crate::Clients;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1::{
            self, ExtForeignToplevelImageCaptureSourceManagerV1,
        },
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
    };
    pub use wayland_protocols::ext::image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    };
    pub use wayland_protocols_wlr::screencopy::v1::server::{
        zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
        zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
    };
}

/// Something that an app takes pictures of: a session, or the one picture of a frame of wlroots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CaptureId(pub u64);

/// One picture that an app waits for, or is about to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PictureId(pub u64);

/// What a picture shows. It may be gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    Screen(OutputId),
    Window(WindowId),
}

/// When an app wants a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureWhen {
    Now,
    /// When something is different from the picture before. In a session that is the session's own
    /// last one, and the first comes at once. Without a session it is the last one that the app got
    /// of the same, and without any the next change.
    Changed,
}

/// A picture is in the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureDone {
    /// What is different from the picture before, in pixels: x, y, width and height.
    pub changed: Vec<(i32, i32, i32, i32)>,
    /// `CLOCK_MONOTONIC`.
    pub at: Duration,
}

/// There is no picture, and the buffer holds nothing of use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFailure {
    /// The screen or the window is gone, or the app may not see it any more.
    Ended,
    /// The buffer is not as the app was told.
    WrongBuffer,
    /// It was right, but the size has changed since.
    OldSize,
    Unknown,
}

/// The buffers of the graphics card that a picture can be drawn into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFormats {
    /// `dev_t` of the card.
    pub device: u64,
    /// Each format (its DRM code) and its modifiers, the best first.
    pub formats: Vec<(u32, Vec<u64>)>,
}

/// All captures of the apps.
#[derive(Debug, Default)]
pub(crate) struct Captures {
    formats: Option<CaptureFormats>,
    frames: BTreeMap<CaptureId, wlr::Frame>,
    sessions: BTreeMap<CaptureId, ext::Session>,
    /// The frames of sessions that did not ask yet, and the buffer that each has so far.
    open: BTreeMap<PictureId, Option<WlBuffer>>,
    waiting: BTreeMap<PictureId, Waiting>,
    /// The captures of a pointer that gave their one session.
    pointers: HashSet<ObjectId>,
    /// No number comes twice.
    last: u64,
}

/// Who hears of a picture.
#[derive(Debug)]
enum Waiting {
    Wlr {
        frame: wire::ZwlrScreencopyFrameV1,
        says_changed: bool,
    },
    Ext(wire::ExtImageCopyCaptureFrameV1),
}

impl Captures {
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }
}

impl<H> Clients<H> {
    /// Pictures can be drawn into these buffers from now on. `None`: only into shared memory.
    pub fn set_capture_formats(&mut self, formats: Option<CaptureFormats>) {
        self.captures.formats = formats;
    }

    /// A picture of `capture` is this large, in pixels. It is told when it is different.
    pub fn set_capture_size(&mut self, capture: CaptureId, size: (u32, u32)) {
        let captures = &mut self.captures;
        let formats = captures.formats.as_ref();
        if let Some(frame) = captures.frames.get_mut(&capture) {
            frame.tell(size, formats);
        } else if let Some(session) = captures.sessions.get_mut(&capture) {
            session.tell(size, formats);
        }
    }

    /// There are no pictures of `capture`, or no more. Its end is not told any more. Pictures that
    /// somebody waits for have to be answered all the same.
    pub fn end_capture(&mut self, capture: CaptureId) {
        if let Some(frame) = self.captures.frames.get_mut(&capture) {
            frame.end();
        } else if let Some(session) = self.captures.sessions.get_mut(&capture) {
            session.end();
        }
    }

    /// `picture` is in its buffer.
    pub fn picture_ready(&mut self, picture: PictureId, done: &PictureDone) {
        let Some(waiting) = self.captures.waiting.remove(&picture) else {
            return;
        };
        let secs = done.at.as_secs();
        let (high, low, nanos) = ((secs >> 32) as u32, secs as u32, done.at.subsec_nanos());
        match waiting {
            Waiting::Wlr {
                frame,
                says_changed,
            } => {
                frame.flags(wire::zwlr_screencopy_frame_v1::Flags::empty());
                if says_changed && frame.version() >= 2 {
                    for &(x, y, w, h) in &done.changed {
                        frame.damage(x as u32, y as u32, w as u32, h as u32);
                    }
                }
                frame.ready(high, low, nanos);
            }
            Waiting::Ext(frame) => {
                frame.transform(Transform::Normal);
                for &(x, y, w, h) in &done.changed {
                    frame.damage(x, y, w, h);
                }
                frame.presentation_time(high, low, nanos);
                frame.ready();
            }
        }
    }

    /// There is no `picture`.
    pub fn picture_failed(&mut self, picture: PictureId, why: PictureFailure) {
        match self.captures.waiting.remove(&picture) {
            Some(Waiting::Wlr { frame, .. }) => wlr::fail(&frame, why),
            Some(Waiting::Ext(frame)) => ext::fail(&frame, why),
            None => {}
        }
    }
}
