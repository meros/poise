//! Apps that draw with the GPU and explicit sync (`linux-drm-syncobj-v1`), as browsers do, over a
//! crash and a live switch.
//!
//! Needs a DRM render node with syncobj eventfd support; without one the tests say that they did not
//! run.

use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::time::Duration;

use poise_buffer::{Fourcc, Modifier};
use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::raw_client::{A, RawClient, Window};
use poise_harness::wait::Patience;
use smithay::backend::allocator::Allocator;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::{Device as _, syncobj};
use smithay::utils::DeviceFd;
use smithay::wayland::drm_syncobj::supports_syncobj_eventfd;

const NODE: &str = "/dev/dri/renderD128";

fn render_node() -> Option<DrmDeviceFd> {
    let open = OpenOptions::new().read(true).write(true).open(NODE);
    let device = open
        .ok()
        .map(|f| DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(f))))
        .filter(supports_syncobj_eventfd);
    if device.is_none() {
        eprintln!("NOT RUN: no render node with syncobj eventfd support");
    }
    device
}

/// A window whose frames have an acquire and a release point, and a viewport.
struct GpuApp {
    app: RawClient,
    window: Window,
    viewport: u32,
    sync: u32,
    device: DrmDeviceFd,
    /// Signalled by the app: its GPU has finished the frame.
    acquire: Timeline,
    /// Signalled by Poise: it does not need the frame any more.
    release: Timeline,
    allocator: GbmAllocator<DrmDeviceFd>,
    /// How many frames were drawn; each has its number as its point on both timelines.
    frames: u32,
}

struct Timeline {
    id: u32,
    syncobj: syncobj::Handle,
}

impl Timeline {
    fn new(app: &mut RawClient, device: &DrmDeviceFd) -> Self {
        let syncobj = device.create_syncobj(false).expect("syncobj");
        let fd = device.syncobj_to_fd(syncobj, false).expect("syncobj fd");
        let manager = app.global("wp_linux_drm_syncobj_manager_v1");
        let id = app.call(manager, "import_timeline", vec![A::Fd(fd)]);
        Self { id, syncobj }
    }
}

impl GpuApp {
    fn start(desk: &HostedDesk, device: DrmDeviceFd) -> Self {
        let mut app = RawClient::connect(&desk.wayland_socket);
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_toplevel", vec![]);
        app.call(role, "set_title", vec![A::S("gpu")]);
        app.call(surface, "commit", vec![]);
        app.expect(xdg, "configure");
        let viewporter = app.global("wp_viewporter");
        let viewport = app.call(viewporter, "get_viewport", vec![A::O(surface)]);
        let manager = app.global("wp_linux_drm_syncobj_manager_v1");
        let sync = app.call(manager, "get_surface", vec![A::O(surface)]);
        let acquire = Timeline::new(&mut app, &device);
        let release = Timeline::new(&mut app, &device);
        let gbm = GbmDevice::new(device.clone()).expect("gbm");
        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR;
        Self {
            app,
            window: Window { surface, xdg, role },
            viewport,
            sync,
            device,
            acquire,
            release,
            allocator: GbmAllocator::new(gbm, flags),
            frames: 0,
        }
    }

    fn buffer(&mut self, w: u32, h: u32) -> u32 {
        let dmabuf = self
            .allocator
            .create_buffer(w, h, Fourcc::Argb8888, &[Modifier::Linear])
            .expect("gbm buffer")
            .export()
            .expect("dmabuf");
        let manager = self.app.global("zwp_linux_dmabuf_v1");
        let params = self.app.call(manager, "create_params", vec![]);
        let planes = dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides());
        for (i, ((fd, offset), stride)) in planes.enumerate() {
            let fd = fd.try_clone_to_owned().expect("plane");
            let args = vec![
                A::Fd(fd),
                A::U(i as u32),
                A::U(offset),
                A::U(stride),
                A::U(0),
                A::U(0),
            ];
            self.app.call(params, "add", args);
        }
        let args = vec![
            A::I(w as i32),
            A::I(h as i32),
            A::U(Fourcc::Argb8888 as u32),
            A::U(0),
        ];
        self.app.call(params, "create_immed", args)
    }

    /// Show a new buffer of this size, cropped to the whole of it. The GPU is done with it at once.
    fn draw(&mut self, (w, h): (u32, u32)) {
        let buffer = self.buffer(w, h);
        self.frames += 1;
        let source = [0.0, 0.0, f64::from(w), f64::from(h)].map(A::F);
        self.app.call(self.viewport, "set_source", source.into());
        let size = vec![A::I(w as i32), A::I(h as i32)];
        self.app.call(self.viewport, "set_destination", size);
        let surface = self.window.surface;
        let args = vec![A::O(buffer), A::I(0), A::I(0)];
        self.app.call(surface, "attach", args);
        let all = vec![A::I(0), A::I(0), A::I(w as i32), A::I(h as i32)];
        self.app.call(surface, "damage_buffer", all);
        for (request, timeline) in [
            ("set_acquire_point", self.acquire.id),
            ("set_release_point", self.release.id),
        ] {
            let args = vec![A::O(timeline), A::U(0), A::U(self.frames)];
            self.app.call(self.sync, request, args);
        }
        self.app.call(surface, "commit", vec![]);
        self.app.flush();
        let frame = [u64::from(self.frames)];
        let done = self
            .device
            .syncobj_timeline_signal(&[self.acquire.syncobj], &frame);
        done.expect("signal");
    }

    /// The last frame whose buffer Poise has given back.
    fn released(&self) -> u32 {
        let mut points = [0];
        let query = self
            .device
            .syncobj_timeline_query(&[self.release.syncobj], &mut points, false);
        query.expect("query");
        points[0] as u32
    }

    /// Still connected and on the screen, and able to draw.
    fn goes_on(&mut self, desk: &HostedDesk, what: &str) {
        self.app.roundtrip();
        assert!(self.app.error.is_none(), "{what}: {:?}", self.app.error);
        let names: Vec<String> = desk.windows().into_iter().map(|w| w.0).collect();
        assert_eq!(names, ["gpu"], "{what}");
    }
}

fn desk() -> HostedDesk {
    HostedDesk::start_with(&["--probation", "0"], &["--render-node", NODE])
}

/// The host keeps the last few pictures, as Poise may owe their release. After the window has grown
/// the crop of the newest one does not fit into them.
#[test]
fn a_window_that_has_grown_stays() {
    let Some(device) = render_node() else { return };
    let desk = desk();
    let mut app = GpuApp::start(&desk, device);
    for crash in [true, false] {
        for (before, after) in [((200, 100), (400, 300)), ((300, 300), (320, 200))] {
            let what = format!("crash {crash}, {before:?} to {after:?}");
            app.draw(before);
            app.draw(before);
            app.draw(after);
            app.app.roundtrip();
            if crash {
                desk.kill_and_wait();
            } else {
                let (done, reply) = desk.ctl(&["switch"]);
                assert!(done, "{what}: {reply}");
            }
            app.goes_on(&desk, &what);
        }
    }
}

/// Poise dies before it has seen the frames of a resize. The next one gives back what it does not
/// show: an app waits for that before it draws into a buffer again.
#[test]
fn buffers_from_before_a_resize_are_given_back() {
    let Some(device) = render_node() else { return };
    let desk = desk();
    let mut app = GpuApp::start(&desk, device);
    app.draw((200, 100));
    app.app.roundtrip();
    assert_eq!(app.released(), 0, "it is on the screen");
    let next = desk.generation() + 1;
    let pid = desk.poise_pid();
    signal(pid, libc::SIGSTOP);
    for size in [(200, 100), (210, 110), (400, 300)] {
        app.draw(size);
    }
    // The host has read them.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(app.released(), 0, "Poise stands still");
    signal(pid, libc::SIGKILL);
    desk.wait_for(next);
    app.goes_on(&desk, "killed in a resize");
    let mut patience = Patience::new();
    while app.released() < 3 && !patience.exhausted() {
        app.app.idle(Duration::from_millis(10));
    }
    assert_eq!(app.released(), 3, "all but the newest are given back");
}

/// The object that the points were set on is gone, so the host replays the older buffers without
/// points.
#[test]
fn a_window_that_has_stopped_explicit_sync_stays() {
    let Some(device) = render_node() else { return };
    let desk = desk();
    let mut app = GpuApp::start(&desk, device);
    for size in [(200, 100), (210, 110), (400, 300)] {
        app.draw(size);
    }
    app.app.call(app.sync, "destroy", vec![]);
    app.app.roundtrip();
    desk.kill_and_wait();
    app.goes_on(&desk, "without its sync object");
}
