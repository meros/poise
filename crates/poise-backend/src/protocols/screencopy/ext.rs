//! `ext-image-capture-source-v1` and `ext-image-copy-capture-v1`: sessions that follow an output
//! or a window.

use std::sync::Mutex;

use poise_math::Rect;
use poise_types::WindowId;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{
        self as toplevel_source_mgr, ExtForeignToplevelImageCaptureSourceManagerV1,
    },
    ext_image_capture_source_v1::{self as capture_source, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{
        self as output_source_mgr, ExtOutputImageCaptureSourceManagerV1,
    },
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{
        self as cursor_session, ExtImageCopyCaptureCursorSessionV1,
    },
    ext_image_copy_capture_frame_v1::{self as ext_frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self as copy_mgr, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self as ext_session, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, WEnum,
};
use wayland_server::Resource;

use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;

use super::{
    CaptureDmabufInfo, CaptureGeometry, PendingCapture, PendingTarget, damage_hits, may_have,
    source_geometry, validate_buffer,
};
use crate::desktop_compat::is_unsandboxed;
use crate::protocols::screencopy::CaptureSource;
use crate::state::PoiseState;

const ADVERTISED_SHM_FORMATS: [wl_shm::Format; 2] =
    [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888];

/// User data of an `ext_image_capture_source_v1`: `None` when the output/toplevel was unknown.
pub struct CaptureSourceData(pub Option<CaptureSource>);

pub struct ExtSessionData {
    pub(super) inner: Mutex<ExtSessionInner>,
}

pub(super) struct ExtSessionInner {
    pub(super) source: Option<CaptureSource>,
    pub(super) paint_cursors: bool,
    pub(super) size: (u32, u32),
    /// Global logical damage since the last successful capture (of an output).
    pub(super) damage: Vec<Rect>,
    /// The [`window_content`] the client has a picture of; `None` before the first one, and
    /// after a black one.
    pub(super) given: Option<u64>,
    /// The next capture must be full (first frame, resize).
    pub(super) needs_full: bool,
    frame_active: bool,
    pub(super) stopped: bool,
}

impl ExtSessionInner {
    /// Whether the client gets a new picture now. `content` is what a captured window shows.
    pub(super) fn is_due(&self, geo: &CaptureGeometry, content: Option<u64>, locked: bool) -> bool {
        match self.source {
            // Under a lock only a client without a picture gets one, and it is black.
            Some(CaptureSource::Toplevel(_)) if locked => self.needs_full,
            Some(CaptureSource::Toplevel(_)) => {
                content.is_some() && (self.needs_full || self.given != content)
            }
            _ => self.needs_full || damage_hits(geo, &self.damage),
        }
    }
}

impl ExtSessionData {
    fn new(source: Option<CaptureSource>, paint_cursors: bool, size: (u32, u32)) -> Self {
        Self {
            inner: Mutex::new(ExtSessionInner {
                source,
                paint_cursors,
                size,
                damage: Vec::new(),
                given: None,
                needs_full: true,
                frame_active: false,
                stopped: source.is_none(),
            }),
        }
    }
}

pub struct ExtFrameData {
    session: ExtImageCopyCaptureSessionV1,
    inner: Mutex<ExtFrameInner>,
}

struct ExtFrameInner {
    buffer: Option<WlBuffer>,
    captured: bool,
}

pub struct CursorSessionData {
    got_session: Mutex<bool>,
}

pub(super) fn send_ext_constraints(
    session: &ExtImageCopyCaptureSessionV1,
    size: (u32, u32),
    dmabuf: Option<&CaptureDmabufInfo>,
) {
    session.buffer_size(size.0, size.1);
    // Only what `wl_shm` itself advertises: other formats cannot be allocated by clients.
    for fmt in ADVERTISED_SHM_FORMATS {
        session.shm_format(fmt);
    }
    if let Some(info) = dmabuf {
        session.dmabuf_device(info.device.to_ne_bytes().to_vec());
        for (code, modifiers) in &info.formats {
            let bytes: Vec<u8> = modifiers.iter().flat_map(|m| m.to_ne_bytes()).collect();
            session.dmabuf_format(*code as u32, bytes);
        }
    }
    session.done();
}

fn window_for_foreign_handle(
    state: &PoiseState,
    handle: &ExtForeignToplevelHandleV1,
) -> Option<WindowId> {
    state.foreign_toplevel_list.window_of(handle)
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: output_source_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let output_source_mgr::Request::CreateSource { source, output } = request {
            let id = state.output_id_for_wl_output(&output);
            data_init.init(source, CaptureSourceData(id.map(CaptureSource::Output)));
        }
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: toplevel_source_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let toplevel_source_mgr::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let win = window_for_foreign_handle(state, &toplevel_handle);
            data_init.init(source, CaptureSourceData(win.map(CaptureSource::Toplevel)));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CaptureSourceData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: capture_source::Request,
        _data: &CaptureSourceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtImageCopyCaptureManagerV1,
        request: copy_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            copy_mgr::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let paint_cursors = match options {
                    WEnum::Value(opts) => opts.contains(copy_mgr::Options::PaintCursors),
                    WEnum::Unknown(_) => {
                        resource.post_error(copy_mgr::Error::InvalidOption, "unknown option bits");
                        return;
                    }
                };
                let src = source.data::<CaptureSourceData>().and_then(|d| d.0);
                let src = src.filter(|s| may_have(state, Some(client), *s));
                let geo = src.and_then(|s| source_geometry(state, s, None));
                let src = geo.and(src);
                let size = geo.map_or((0, 0), |g| g.size);
                let session =
                    data_init.init(session, ExtSessionData::new(src, paint_cursors, size));
                match geo {
                    Some(g) => {
                        send_ext_constraints(&session, g.size, state.screencopy.dmabuf.as_ref())
                    }
                    None => session.stopped(),
                }
                state.screencopy.sessions.push(session);
            }
            copy_mgr::Request::CreatePointerCursorSession { session, .. } => {
                data_init.init(
                    session,
                    CursorSessionData {
                        got_session: Mutex::new(false),
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureCursorSessionV1,
        request: cursor_session::Request,
        data: &CursorSessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let cursor_session::Request::GetCaptureSession { session } = request {
            let Ok(mut got) = data.got_session.lock() else {
                return;
            };
            if *got {
                resource.post_error(
                    cursor_session::Error::DuplicateSession,
                    "get_capture_session already sent",
                );
                return;
            }
            *got = true;
            // Cursor-only capture is not supported yet: hand out a stopped session.
            let session = data_init.init(session, ExtSessionData::new(None, false, (0, 0)));
            session.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ExtSessionData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_session::Request,
        data: &ExtSessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_session::Request::CreateFrame { frame } = request {
            let Ok(mut inner) = data.inner.lock() else {
                return;
            };
            if inner.frame_active {
                resource.post_error(
                    ext_session::Error::DuplicateFrame,
                    "session already has a frame",
                );
                return;
            }
            inner.frame_active = true;
            data_init.init(
                frame,
                ExtFrameData {
                    session: resource.clone(),
                    inner: Mutex::new(ExtFrameInner {
                        buffer: None,
                        captured: false,
                    }),
                },
            );
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureSessionV1,
        _data: &ExtSessionData,
    ) {
        state.screencopy.sessions.retain(|s| s != resource);
        drop_pending(
            state,
            |t| matches!(t, PendingTarget::Ext { session, .. } if session == resource),
        );
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ExtFrameData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_frame::Request,
        data: &ExtFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Ok(mut inner) = data.inner.lock() else {
            return;
        };
        match request {
            ext_frame::Request::AttachBuffer { buffer } => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                inner.buffer = Some(buffer);
            }
            ext_frame::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    resource.post_error(
                        ext_frame::Error::InvalidBufferDamage,
                        "invalid buffer damage rectangle",
                    );
                }
                // Poise always rewrites the whole buffer, so client damage needs no tracking.
            }
            ext_frame::Request::Capture => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                let Some(buffer) = inner.buffer.clone() else {
                    resource.post_error(ext_frame::Error::NoBuffer, "no buffer attached");
                    return;
                };
                inner.captured = true;
                let Some(session_data) = data.session.data::<ExtSessionData>() else {
                    resource.failed(ext_frame::FailureReason::Stopped);
                    return;
                };
                let (source, paint_cursor, size) = {
                    let Ok(s) = session_data.inner.lock() else {
                        return;
                    };
                    if s.stopped || !data.session.is_alive() {
                        resource.failed(ext_frame::FailureReason::Stopped);
                        return;
                    }
                    (s.source, s.paint_cursors, s.size)
                };
                let Some(source) = source else {
                    resource.failed(ext_frame::FailureReason::Stopped);
                    return;
                };
                if validate_buffer(&buffer, size).is_none() {
                    resource.failed(ext_frame::FailureReason::BufferConstraints);
                    return;
                }
                state.screencopy.pending.push(PendingCapture {
                    target: PendingTarget::Ext {
                        frame: resource.clone(),
                        session: data.session.clone(),
                    },
                    source,
                    region: None,
                    paint_cursor,
                    buffer,
                    damage: Vec::new(),
                });
                if let CaptureSource::Toplevel(window) = source {
                    // Out of sight it may wait for a callback that nothing answered so far.
                    state.frame_callbacks_waiting = true;
                    state.window_in_use(window);
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureFrameV1,
        data: &ExtFrameData,
    ) {
        if let Some(sd) = data.session.data::<ExtSessionData>()
            && let Ok(mut inner) = sd.inner.lock()
        {
            inner.frame_active = false;
        }
        drop_pending(
            state,
            |t| matches!(t, PendingTarget::Ext { frame, .. } if frame == resource),
        );
    }
}

/// The client gave these up. A window that nobody waits for any more may soon be told so.
fn drop_pending(state: &mut PoiseState, given_up: impl Fn(&PendingTarget) -> bool) {
    let pending = std::mem::take(&mut state.screencopy.pending);
    let (gone, kept): (Vec<_>, Vec<_>) = pending.into_iter().partition(|p| given_up(&p.target));
    state.screencopy.pending = kept;
    for p in gone {
        if let CaptureSource::Toplevel(window) = p.source {
            state.window_in_use(window);
        }
    }
}
