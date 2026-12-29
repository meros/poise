//! Minimal screen-capture client for Tier 3 tests: `zwlr_screencopy_manager_v1` and
//! `ext-image-copy-capture-v1` (output and foreign-toplevel sources) into `wl_shm` buffers.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use poise_render::RgbaFrame;
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

/// Events of the most recent capture frame / session.
#[derive(Debug, Default, Clone)]
pub struct CaptureEvents {
    /// `(wl_shm format, width, height, stride)` from `zwlr_screencopy_frame_v1.buffer`.
    pub wlr_buffer: Option<(u32, u32, u32, u32)>,
    /// `(fourcc, width, height)` from `zwlr_screencopy_frame_v1.linux_dmabuf`.
    pub wlr_dmabuf: Option<(u32, u32, u32)>,
    pub buffer_done: bool,
    pub ready: bool,
    pub failed: bool,
    /// `ext_image_copy_capture_frame_v1.failed` reason.
    pub failure_reason: Option<u32>,
    pub damage: Vec<(i32, i32, i32, i32)>,
    pub session_size: Option<(u32, u32)>,
    pub session_shm_formats: Vec<u32>,
    pub session_done: bool,
    pub session_stopped: bool,
}

#[derive(Default)]
pub struct CaptureState {
    pub shm: Option<wl_shm::WlShm>,
    /// The one that is captured: the first, unless a test puts another one of `outputs` here.
    pub output: Option<wl_output::WlOutput>,
    pub outputs: Vec<wl_output::WlOutput>,
    pub wlr_mgr: Option<ZwlrScreencopyManagerV1>,
    pub output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    pub toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    pub copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
    pub toplevel_list: Option<ExtForeignToplevelListV1>,
    /// Foreign toplevel handles with their latest titles.
    pub toplevels: Vec<(ExtForeignToplevelHandleV1, String)>,
    /// The identifier each of `toplevels` was announced with, by handle.
    pub identifiers: Vec<(ExtForeignToplevelHandleV1, String)>,
    /// How often the list was told to be `finished`.
    pub list_finished: usize,
    pub events: CaptureEvents,
}

/// An SHM buffer whose pixels can be read back after a capture.
pub struct ShmTarget {
    file: tempfile::NamedTempFile,
    pub buffer: wl_buffer::WlBuffer,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: wl_shm::Format,
}

impl ShmTarget {
    /// Decode the buffer contents (any of the four 32-bit RGB formats) to top-down RGBA8.
    pub fn read_frame(&self) -> RgbaFrame {
        let bytes = std::fs::read(self.file.path()).expect("read shm capture file");
        let (w, h, stride) = (
            self.width as usize,
            self.height as usize,
            self.stride as usize,
        );
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for px in bytes[y * stride..y * stride + w * 4].chunks_exact(4) {
                let (r, g, b, a) = match self.format {
                    wl_shm::Format::Argb8888 => (px[2], px[1], px[0], px[3]),
                    wl_shm::Format::Xrgb8888 => (px[2], px[1], px[0], 255),
                    wl_shm::Format::Abgr8888 => (px[0], px[1], px[2], px[3]),
                    _ => (px[0], px[1], px[2], 255),
                };
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }
        RgbaFrame::from_rgba(self.width, self.height, rgba).expect("rgba frame")
    }
}

pub struct CaptureClient {
    pub conn: Connection,
    pub queue: EventQueue<CaptureState>,
    pub state: CaptureState,
}

impl CaptureClient {
    pub fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).expect("connect wayland socket");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue::<CaptureState>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = CaptureState::default();
        queue.roundtrip(&mut state).expect("registry roundtrip");
        queue.roundtrip(&mut state).expect("second roundtrip");
        Self { conn, queue, state }
    }

    /// Roundtrip until `done(events)` holds; false only once the hang guard
    /// ([`crate::wait::guard`]) runs out.
    pub fn wait_until(&mut self, done: impl Fn(&CaptureEvents) -> bool) -> bool {
        let mut patience = crate::wait::Patience::new();
        loop {
            let _ = self.queue.roundtrip(&mut self.state);
            if done(&self.state.events) {
                return true;
            }
            if patience.exhausted() {
                return false;
            }
            std::thread::sleep(crate::wait::POLL);
        }
    }

    /// Roundtrip for at least `duration` and [`crate::wait::min_roundtrips`] times; whether
    /// `done(events)` held at some point. For checks that something does not happen yet.
    pub fn holds_within(
        &mut self,
        duration: Duration,
        done: impl Fn(&CaptureEvents) -> bool,
    ) -> bool {
        let deadline = Instant::now() + duration;
        let mut left = crate::wait::min_roundtrips(duration);
        while left > 0 || Instant::now() < deadline {
            left = left.saturating_sub(1);
            let _ = self.queue.roundtrip(&mut self.state);
            if done(&self.state.events) {
                return true;
            }
            std::thread::sleep(crate::wait::POLL);
        }
        false
    }

    pub fn create_shm_target(
        &mut self,
        width: u32,
        height: u32,
        format: wl_shm::Format,
    ) -> ShmTarget {
        let stride = width * 4;
        let len = (stride * height) as u64;
        let file = tempfile::NamedTempFile::new().expect("shm tempfile");
        file.as_file().set_len(len).expect("size shm file");
        let qh = self.queue.handle();
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let pool = shm.create_pool(file.as_file().as_fd(), len as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            &qh,
            (),
        );
        pool.destroy();
        ShmTarget {
            file,
            buffer,
            width,
            height,
            stride,
            format,
        }
    }

    /// Ask `zwlr_screencopy_manager_v1` for a frame and wait for its buffer constraints.
    pub fn wlr_request(
        &mut self,
        overlay_cursor: bool,
        region: Option<(i32, i32, i32, i32)>,
    ) -> ZwlrScreencopyFrameV1 {
        self.state.events = CaptureEvents::default();
        let qh = self.queue.handle();
        let mgr = self
            .state
            .wlr_mgr
            .as_ref()
            .expect("zwlr_screencopy_manager_v1");
        let output = self.state.output.as_ref().expect("wl_output");
        let frame = match region {
            Some((x, y, w, h)) => {
                mgr.capture_output_region(i32::from(overlay_cursor), output, x, y, w, h, &qh, ())
            }
            None => mgr.capture_output(i32::from(overlay_cursor), output, &qh, ()),
        };
        assert!(
            self.wait_until(|e| e.buffer_done || e.failed),
            "screencopy frame never sent buffer_done"
        );
        frame
    }

    /// Full `zwlr_screencopy` shm capture of the first output (or a logical region of it).
    pub fn capture_wlr(
        &mut self,
        region: Option<(i32, i32, i32, i32)>,
    ) -> Result<RgbaFrame, String> {
        self.capture_wlr_frame(false, region)
    }

    /// The same of the whole output, with the pointer.
    pub fn capture_wlr_with_pointer(&mut self) -> Result<RgbaFrame, String> {
        self.capture_wlr_frame(true, None)
    }

    fn capture_wlr_frame(
        &mut self,
        pointer: bool,
        region: Option<(i32, i32, i32, i32)>,
    ) -> Result<RgbaFrame, String> {
        let frame = self.wlr_request(pointer, region);
        let Some((format, w, h, _stride)) = self.state.events.wlr_buffer else {
            return Err("no buffer event".into());
        };
        let format = wl_shm::Format::try_from(format).map_err(|_| "bad shm format")?;
        let target = self.create_shm_target(w, h, format);
        frame.copy(&target.buffer);
        let ok = self.wait_until(|e| e.ready || e.failed);
        frame.destroy();
        if !ok {
            return Err("timed out waiting for ready".into());
        }
        if self.state.events.failed {
            return Err("frame failed".into());
        }
        Ok(target.read_frame())
    }

    fn create_ext_session(
        &mut self,
        source: &ExtImageCaptureSourceV1,
    ) -> ExtImageCopyCaptureSessionV1 {
        self.state.events = CaptureEvents::default();
        let qh = self.queue.handle();
        let mgr = self
            .state
            .copy_mgr
            .as_ref()
            .expect("ext_image_copy_capture_manager_v1");
        let session = mgr.create_session(
            source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            (),
        );
        assert!(
            self.wait_until(|e| e.session_done || e.session_stopped),
            "ext session never sent done"
        );
        session
    }

    /// Open an `ext-image-copy-capture` session on the first output.
    pub fn ext_output_session(&mut self) -> ExtImageCopyCaptureSessionV1 {
        let qh = self.queue.handle();
        let mgr = self
            .state
            .output_source_mgr
            .as_ref()
            .expect("ext_output_image_capture_source_manager_v1");
        let output = self.state.output.as_ref().expect("wl_output");
        let source = mgr.create_source(output, &qh, ());
        self.create_ext_session(&source)
    }

    /// Open an `ext-image-copy-capture` session on the foreign toplevel titled `title`.
    pub fn ext_toplevel_session(&mut self, title: &str) -> ExtImageCopyCaptureSessionV1 {
        let handle = crate::wait::wait_for_some(&format!("toplevel {title} listed"), || {
            let _ = self.queue.roundtrip(&mut self.state);
            self.state
                .toplevels
                .iter()
                .find(|(_, t)| t == title)
                .map(|(h, _)| h.clone())
        });
        self.toplevel_session(&handle)
    }

    /// The same for the toplevel announced with `identifier`, as a client that has it from the
    /// Sway tree does.
    pub fn ext_window_session(&mut self, identifier: &str) -> ExtImageCopyCaptureSessionV1 {
        let handle = crate::wait::wait_for_some(&format!("toplevel {identifier} listed"), || {
            let _ = self.queue.roundtrip(&mut self.state);
            self.state
                .identifiers
                .iter()
                .find(|(_, i)| i == identifier)
                .map(|(h, _)| h.clone())
        });
        self.toplevel_session(&handle)
    }

    /// The identifier of every listed toplevel, with its title.
    pub fn listed(&mut self) -> std::collections::BTreeMap<String, String> {
        let _ = self.queue.roundtrip(&mut self.state);
        let title = |h: &ExtForeignToplevelHandleV1| {
            let of = self.state.toplevels.iter().find(|(t, _)| t == h);
            of.map(|(_, title)| title.clone()).unwrap_or_default()
        };
        (self.state.identifiers.iter())
            .map(|(h, identifier)| (identifier.clone(), title(h)))
            .collect()
    }

    /// Ask `session` for a frame without waiting for it.
    pub fn ask_ext(
        &mut self,
        session: &ExtImageCopyCaptureSessionV1,
    ) -> (ExtImageCopyCaptureFrameV1, ShmTarget) {
        let (w, h) = self.state.events.session_size.expect("session size");
        let target = self.create_shm_target(w, h, wl_shm::Format::Argb8888);
        self.state.events.ready = false;
        self.state.events.failed = false;
        self.state.events.damage.clear();
        let frame = session.create_frame(&self.queue.handle(), ());
        frame.attach_buffer(&target.buffer);
        frame.damage_buffer(0, 0, w as i32, h as i32);
        frame.capture();
        let _ = self.queue.roundtrip(&mut self.state);
        (frame, target)
    }

    fn toplevel_session(
        &mut self,
        handle: &ExtForeignToplevelHandleV1,
    ) -> ExtImageCopyCaptureSessionV1 {
        let qh = self.queue.handle();
        let mgr = self
            .state
            .toplevel_source_mgr
            .as_ref()
            .expect("ext_foreign_toplevel_image_capture_source_manager_v1");
        let source = mgr.create_source(handle, &qh, ());
        self.create_ext_session(&source)
    }

    /// Capture one `ext-image-copy-capture` frame of `session` into a fresh shm buffer.
    pub fn capture_ext(
        &mut self,
        session: &ExtImageCopyCaptureSessionV1,
        format: wl_shm::Format,
    ) -> Result<(RgbaFrame, CaptureEvents), String> {
        let Some((w, h)) = self.state.events.session_size else {
            return Err("session sent no buffer_size".into());
        };
        let target = self.create_shm_target(w, h, format);
        let sticky = self.state.events.clone();
        self.state.events = CaptureEvents {
            session_size: sticky.session_size,
            session_shm_formats: sticky.session_shm_formats,
            session_done: sticky.session_done,
            ..CaptureEvents::default()
        };
        let qh = self.queue.handle();
        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&target.buffer);
        frame.damage_buffer(0, 0, w as i32, h as i32);
        frame.capture();
        let ok = self.wait_until(|e| e.ready || e.failed);
        frame.destroy();
        if !ok {
            return Err("timed out waiting for ext frame".into());
        }
        if self.state.events.failed {
            return Err(format!(
                "ext frame failed: {:?}",
                self.state.events.failure_reason
            ));
        }
        Ok((target.read_frame(), self.state.events.clone()))
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_output" => {
                    let output: wl_output::WlOutput = registry.bind(name, version.min(4), qh, ());
                    state.output.get_or_insert_with(|| output.clone());
                    state.outputs.push(output);
                }
                "zwlr_screencopy_manager_v1" => {
                    state.wlr_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.output_source_mgr = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.toplevel_source_mgr = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.copy_mgr = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    state.toplevel_list = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(CaptureState: ignore wl_shm::WlShm);
delegate_noop!(CaptureState: ignore wl_output::WlOutput);
delegate_noop!(CaptureState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(CaptureState: ignore wl_buffer::WlBuffer);
delegate_noop!(CaptureState: ZwlrScreencopyManagerV1);
delegate_noop!(CaptureState: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(CaptureState: ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(CaptureState: ExtImageCaptureSourceV1);
delegate_noop!(CaptureState: ExtImageCopyCaptureManagerV1);

impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                state.toplevels.push((toplevel, String::new()));
            }
            ext_foreign_toplevel_list_v1::Event::Finished => state.list_finished += 1,
            _ => {}
        }
    }

    wayland_client::event_created_child!(CaptureState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                if let Some(entry) = state.toplevels.iter_mut().find(|(h, _)| h == handle) {
                    entry.1 = title;
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                state.identifiers.push((handle.clone(), identifier));
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                state.identifiers.retain(|(h, _)| h != handle);
                state.toplevels.retain(|(h, _)| h != handle);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let e = &mut state.events;
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let format = match format {
                    WEnum::Value(f) => f.into(),
                    WEnum::Unknown(raw) => raw,
                };
                e.wlr_buffer = Some((format, width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::LinuxDmabuf {
                format,
                width,
                height,
            } => e.wlr_dmabuf = Some((format, width, height)),
            zwlr_screencopy_frame_v1::Event::BufferDone => e.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => e
                .damage
                .push((x as i32, y as i32, width as i32, height as i32)),
            zwlr_screencopy_frame_v1::Event::Ready { .. } => e.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => e.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let e = &mut state.events;
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                e.session_size = Some((width, height));
                e.session_shm_formats.clear();
                e.session_done = false;
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                let raw = match format {
                    WEnum::Value(f) => f.into(),
                    WEnum::Unknown(raw) => raw,
                };
                e.session_shm_formats.push(raw);
            }
            ext_image_copy_capture_session_v1::Event::Done => e.session_done = true,
            ext_image_copy_capture_session_v1::Event::Stopped => e.session_stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let e = &mut state.events;
        match event {
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => e.damage.push((x, y, width, height)),
            ext_image_copy_capture_frame_v1::Event::Ready => e.ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                e.failed = true;
                e.failure_reason = Some(match reason {
                    WEnum::Value(r) => r.into(),
                    WEnum::Unknown(raw) => raw,
                });
            }
            _ => {}
        }
    }
}
