//! `ext_image_capture_source_v1` and `ext_image_copy_capture_v1`: sessions that follow a screen or a
//! window.

use wayland_server::protocol::wl_shm::Format;
use wayland_server::{DataInit, Resource, WEnum};

use super::{
    CaptureFormats, CaptureId, CaptureSource, Captures, PictureFailure, PictureId, PictureWhen,
    Waiting,
};
use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, OfWindow, Plain, wire};
use crate::{CaptureEvent, ClientEvent, Clients};

/// Only what `wl_shm` itself says: an app cannot make a buffer of another format.
const SHARED_MEMORY: [Format; 2] = [Format::Xrgb8888, Format::Argb8888];

#[derive(Debug)]
pub(super) struct Session {
    object: wire::ExtImageCopyCaptureSessionV1,
    size: Option<(u32, u32)>,
    ended: bool,
    /// It has a frame, and may have only one.
    has_frame: bool,
}

impl Session {
    pub(super) fn tell(&mut self, size: (u32, u32), formats: Option<&CaptureFormats>) {
        if self.ended || self.size == Some(size) {
            return;
        }
        self.size = Some(size);
        self.object.buffer_size(size.0, size.1);
        for format in SHARED_MEMORY {
            self.object.shm_format(format);
        }
        if let Some(card) = formats {
            let device = card.device.to_ne_bytes().to_vec();
            self.object.dmabuf_device(device);
            for (code, modifiers) in &card.formats {
                let modifiers = modifiers.iter().flat_map(|m| m.to_ne_bytes());
                self.object.dmabuf_format(*code, modifiers.collect());
            }
        }
        self.object.done();
    }

    pub(super) fn end(&mut self) {
        if !self.ended {
            self.object.stopped();
        }
        self.ended = true;
    }
}

impl Captures {
    fn add_session(&mut self, id: CaptureId, object: wire::ExtImageCopyCaptureSessionV1) {
        let session = Session {
            object,
            size: None,
            ended: false,
            has_frame: false,
        };
        self.sessions.insert(id, session);
    }
}

pub(super) fn fail(frame: &wire::ExtImageCopyCaptureFrameV1, why: PictureFailure) {
    use wire::ext_image_copy_capture_frame_v1::FailureReason;
    frame.failed(match why {
        PictureFailure::Ended => FailureReason::Stopped,
        PictureFailure::WrongBuffer | PictureFailure::OldSize => FailureReason::BufferConstraints,
        PictureFailure::Unknown => FailureReason::Unknown,
    });
}

// An app in a sandbox sees none of these: it gets its pictures from the portal, which asks the user.

impl Global for wire::ExtOutputImageCaptureSourceManagerV1 {
    const VERSION: u32 = 1;
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Global for wire::ExtForeignToplevelImageCaptureSourceManagerV1 {
    const VERSION: u32 = 1;
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Global for wire::ExtImageCopyCaptureManagerV1 {
    const VERSION: u32 = 1;
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ExtOutputImageCaptureSourceManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_output_image_capture_source_manager_v1::Request;
        if let Request::CreateSource { source, output } = request {
            let screen = *output.data::<OfScreen>().expect("made here");
            new.init(source, CaptureSource::Screen(screen));
        }
        None
    }
}

impl Interface for wire::ExtForeignToplevelImageCaptureSourceManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_foreign_toplevel_image_capture_source_manager_v1::Request;
        if let Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let window = *toplevel_handle.data::<OfWindow>().expect("made here");
            new.init(source, CaptureSource::Window(window));
        }
        None
    }
}

impl Interface for wire::ExtImageCaptureSourceV1 {
    type Data = CaptureSource;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }
}

impl Interface for wire::ExtImageCopyCaptureManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_image_copy_capture_manager_v1::{Error, Options, Request};
        match request {
            Request::CreateSession {
                session,
                source,
                options,
            } => {
                let WEnum::Value(options) = options else {
                    let error = Error::InvalidOption;
                    call.object.post_error(error, "there is no such option");
                    return None;
                };
                let captures = &mut call.clients.captures;
                let capture = CaptureId(captures.next());
                captures.add_session(capture, new.init(session, capture));
                let started = CaptureEvent::Started {
                    capture,
                    client: call.client.clone(),
                    source: *source.data::<CaptureSource>().expect("made here"),
                    part: None,
                    pointer: options.contains(Options::PaintCursors),
                    follows: true,
                };
                Some(started.into())
            }
            Request::CreatePointerCursorSession { session, .. } => {
                new.init(session, ());
                None
            }
            _ => None,
        }
    }
}

impl Interface for wire::ExtImageCopyCaptureCursorSessionV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_image_copy_capture_cursor_session_v1::{Error, Request};
        let Request::GetCaptureSession { session } = request else {
            return None;
        };
        let captures = &mut call.clients.captures;
        if !captures.pointers.insert(call.object.id()) {
            let error = Error::DuplicateSession;
            call.object.post_error(error, "it has a session already");
            return None;
        }
        // Poise gives no pictures of the pointer alone: the session has ended before it began.
        let capture = CaptureId(captures.next());
        captures.add_session(capture, new.init(session, capture));
        call.clients.end_capture(capture);
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.captures.pointers.remove(&object.id());
        None
    }
}

impl Interface for wire::ExtImageCopyCaptureSessionV1 {
    type Data = CaptureId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_image_copy_capture_session_v1::{Error, Request};
        let Request::CreateFrame { frame } = request else {
            return None;
        };
        let captures = &mut call.clients.captures;
        let picture = PictureId(captures.next());
        let session = captures.sessions.get_mut(call.data)?;
        if std::mem::replace(&mut session.has_frame, true) {
            let error = Error::DuplicateFrame;
            call.object.post_error(error, "it has a frame already");
            return None;
        }
        new.init(frame, (*call.data, picture));
        captures.open.insert(picture, None);
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        capture: &CaptureId,
    ) -> Option<ClientEvent> {
        let session = clients.captures.sessions.remove(capture)?;
        let capture = *capture;
        (!session.ended).then(|| CaptureEvent::Ended { capture }.into())
    }
}

/// The data of a frame: of which session it is, and its picture.
pub type OfSession = (CaptureId, PictureId);

impl Interface for wire::ExtImageCopyCaptureFrameV1 {
    type Data = OfSession;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_image_copy_capture_frame_v1::{Error, Request};
        if matches!(request, Request::Destroy) {
            return None;
        }
        let (capture, picture) = *call.data;
        let captures = &mut call.clients.captures;
        let Some(has) = captures.open.get_mut(&picture) else {
            let error = Error::AlreadyCaptured;
            call.object.post_error(error, "it was captured already");
            return None;
        };
        match request {
            Request::AttachBuffer { buffer } => *has = Some(buffer),
            // A picture always fills its whole buffer, so this changes nothing.
            Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    let error = Error::InvalidBufferDamage;
                    call.object.post_error(error, "no such part of a buffer");
                }
            }
            Request::Capture => {
                let Some(buffer) = has.take() else {
                    let error = Error::NoBuffer;
                    call.object.post_error(error, "it has no buffer");
                    return None;
                };
                captures.open.remove(&picture);
                let session = captures.sessions.get(&capture);
                if session.is_none_or(|s| s.ended) {
                    fail(call.object, PictureFailure::Ended);
                    return None;
                }
                let waiting = Waiting::Ext(call.object.clone());
                captures.waiting.insert(picture, waiting);
                let asked = CaptureEvent::PictureAsked {
                    capture,
                    picture,
                    buffer,
                    when: PictureWhen::Changed,
                };
                return Some(asked.into());
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        &(capture, picture): &OfSession,
    ) -> Option<ClientEvent> {
        let captures = &mut clients.captures;
        if let Some(session) = captures.sessions.get_mut(&capture) {
            session.has_frame = false;
        }
        captures.open.remove(&picture);
        let waited = captures.waiting.remove(&picture);
        waited.map(|_| CaptureEvent::PictureGivenUp { picture }.into())
    }
}
