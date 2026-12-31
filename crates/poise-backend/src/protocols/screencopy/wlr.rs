//! `zwlr_screencopy_manager_v1`: one frame at a time, of an output or a part of one.

use std::sync::Mutex;

use poise_buffer::Fourcc;
use poise_math::Rect;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self as wlr_frame, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self as wlr_mgr, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
};
use wayland_server::Resource;

use super::{CaptureSource, PendingCapture, PendingTarget, source_geometry, validate_buffer};
use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

pub(super) const WLR_SCREENCOPY_VERSION: u32 = 3;

pub struct WlrFrameData {
    inner: Mutex<WlrFrameInner>,
}

struct WlrFrameInner {
    source: Option<CaptureSource>,
    region: Option<Rect>,
    size: (u32, u32),
    overlay_cursor: bool,
    used: bool,
}

fn start_wlr_frame(
    state: &mut PoiseState,
    frame: New<ZwlrScreencopyFrameV1>,
    overlay_cursor: bool,
    output: &WlOutput,
    local_region: Option<Rect>,
    data_init: &mut DataInit<'_, PoiseState>,
) {
    let output_id = state.output_id_for_wl_output(output);
    let region = match (output_id, local_region) {
        (Some(id), Some(r)) => state
            .output_rect_for(id)
            .map(|out| Rect::new(out.x + r.x, out.y + r.y, r.w, r.h)),
        _ => None,
    };
    let source = output_id.map(CaptureSource::Output);
    let geo = source.and_then(|src| source_geometry(state, src, region));
    let frame = data_init.init(
        frame,
        WlrFrameData {
            inner: Mutex::new(WlrFrameInner {
                source,
                region,
                size: geo.map_or((0, 0), |g| g.size),
                overlay_cursor,
                used: false,
            }),
        },
    );
    let Some(geo) = geo else {
        frame.failed();
        return;
    };
    let (w, h) = geo.size;
    frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
    if frame.version() >= 3 {
        if let Some(info) = &state.screencopy.dmabuf {
            let code = info
                .formats
                .iter()
                .map(|(c, _)| *c)
                .find(|c| *c == Fourcc::Xrgb8888)
                .or_else(|| info.formats.first().map(|(c, _)| *c));
            if let Some(code) = code {
                frame.linux_dmabuf(code as u32, w, h);
            }
        }
        frame.buffer_done();
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: wlr_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, overlay_cursor, output, region) = match request {
            wlr_mgr::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            wlr_mgr::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                // Normalize negative extents as wlroots does.
                let extent = |at: i32, size: i32| {
                    let start = at.saturating_add(size.min(0));
                    (start, size.unsigned_abs())
                };
                let (x, w) = extent(x, width);
                let (y, h) = extent(y, height);
                (
                    frame,
                    overlay_cursor,
                    output,
                    Some(Rect::new(x as f32, y as f32, w as f32, h as f32)),
                )
            }
            wlr_mgr::Request::Destroy => return,
            _ => return,
        };
        start_wlr_frame(
            state,
            frame,
            overlay_cursor != 0,
            &output,
            region,
            data_init,
        );
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, WlrFrameData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: wlr_frame::Request,
        data: &WlrFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            wlr_frame::Request::Copy { buffer } => (buffer, false),
            wlr_frame::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let Ok(mut inner) = data.inner.lock() else {
            return;
        };
        if inner.used {
            resource.post_error(wlr_frame::Error::AlreadyUsed, "frame already used");
            return;
        }
        inner.used = true;
        let Some(source) = inner.source else {
            resource.failed();
            return;
        };
        if validate_buffer(&buffer, inner.size).is_none() {
            resource.post_error(
                wlr_frame::Error::InvalidBuffer,
                "buffer does not match the advertised size or format",
            );
            return;
        }
        state.screencopy.ask(PendingCapture {
            target: PendingTarget::Wlr {
                frame: resource.clone(),
                with_damage,
            },
            source,
            region: inner.region,
            paint_cursor: inner.overlay_cursor,
            buffer,
            damage: Vec::new(),
        });
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrScreencopyFrameV1,
        _data: &WlrFrameData,
    ) {
        let of = |p: &PendingCapture| matches!(&p.target, PendingTarget::Wlr { frame, .. } if frame == resource);
        let pending = &mut state.screencopy.pending;
        let Some(p) = pending.iter().position(of).map(|i| pending.remove(i)) else {
            return;
        };
        // The client gave up waiting. What it has not seen counts for its next one.
        if p.is_stream() {
            let damage = p.damage.clone();
            state.screencopy.count_since(&p, damage, 0);
        }
    }
}
