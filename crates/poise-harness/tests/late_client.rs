//! Tier 3: a client that commits a dmabuf its GPU work still writes, without explicit sync. The
//! picture must wait for that work: taken at once, the whole screen's next frame would wait for it,
//! and with it every other window. And a client that nobody sees: its buffers are let go of, as it
//! could hold up the screen through them too.
//!
//! Needs a GPU with Vulkan and a DRM render node; skipped without one (CI, sandboxes).

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ash::{khr, vk};
use poise_backend::renderer::TEST_UNSHOWN_KEPT_MS;
use poise_buffer::{Fourcc, Modifier};
use poise_harness::HeadlessCompositor;
use poise_harness::common::render_node;
use poise_render::{VulkanDevicePreference, VulkanRenderBackend};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _};
use smithay::backend::drm::DrmDeviceFd;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{Flags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// How long the slow client's GPU work lasts, when nothing else ends it.
const DRAWS_FOR: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    /// Frame callbacks that came, for the slow window and the other one.
    frames: [u32; 2],
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 4, qh, ())),
                "zwp_linux_dmabuf_v1" => state.dmabuf = Some(registry.bind(name, 3, qh, ())),
                "xdg_wm_base" => state.wm_base = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, usize> for Client {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        window: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frames[*window] += 1;
    }
}

delegate_noop!(Client: ignore xdg_wm_base::XdgWmBase);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore ZwpLinuxDmabufV1);
delegate_noop!(Client: ignore ZwpLinuxBufferParamsV1);

struct Shared {
    buffer: GbmBuffer,
    fds: Vec<OwnedFd>,
}

impl Shared {
    fn new(gbm: &mut GbmAllocator<DrmDeviceFd>, modifiers: &[Modifier], size: (u32, u32)) -> Self {
        let buffer = gbm
            .create_buffer(size.0, size.1, Fourcc::Xrgb8888, modifiers)
            .expect("a GBM buffer");
        let fds = (0..buffer.plane_count() as i32)
            .map(|i| buffer.fd_for_plane(i).unwrap())
            .collect();
        Self { buffer, fds }
    }

    fn wl_buffer(&self, client: &Client, qh: &QueueHandle<Client>) -> wl_buffer::WlBuffer {
        let params = client.dmabuf.as_ref().unwrap().create_params(qh, ());
        let b = &self.buffer;
        let modifier = u64::from(b.format().modifier);
        for (i, fd) in self.fds.iter().enumerate() {
            let (offset, stride) = (b.offset(i as i32), b.stride_for_plane(i as i32));
            params.add(
                fd.as_fd(),
                i as u32,
                offset,
                stride,
                (modifier >> 32) as u32,
                modifier as u32,
            );
        }
        let (w, h) = (b.size().w, b.size().h);
        params.create_immed(w, h, b.format().code as u32, Flags::empty(), qh, ())
    }

    /// Whether nobody writes it any more.
    fn is_drawn(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.fds[0].as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&raw mut poll, 1, 0) > 0 }
    }

    /// Lets `fence` stand for a program that writes it, as a driver does without explicit sync.
    fn written_until(&self, fence: &OwnedFd) {
        #[repr(C)]
        struct ImportSyncFile {
            flags: u32,
            fd: i32,
        }
        const DMA_BUF_SYNC_WRITE: u32 = 2;
        const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::Ioctl = 0x4008_6203;
        let arg = ImportSyncFile {
            flags: DMA_BUF_SYNC_WRITE,
            fd: fence.as_raw_fd(),
        };
        // SAFETY: the kernel only reads `arg`, whose layout is `struct dma_buf_import_sync_file`.
        let done = unsafe {
            libc::ioctl(
                self.fds[0].as_raw_fd(),
                DMA_BUF_IOCTL_IMPORT_SYNC_FILE,
                &raw const arg,
            )
        };
        assert_eq!(done, 0, "{}", std::io::Error::last_os_error());
    }
}

/// GPU work that ends when told to. It waits for an event, so the GPU stays free for others: a
/// client that kept the GPU busy would delay every window whatever the compositor does.
struct SlowWork {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    pool: vk::CommandPool,
    event: vk::Event,
    semaphore: vk::Semaphore,
}

impl SlowWork {
    fn start() -> (Self, OwnedFd) {
        // SAFETY: plain Vulkan calls on objects made here, in the order the API asks for; `Drop`
        // ends the work before it destroys them.
        unsafe {
            let entry = ash::Entry::load().expect("libvulkan");
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let info = vk::InstanceCreateInfo::default().application_info(&app);
            let instance = entry.create_instance(&info, None).expect("an instance");
            let gpu = instance
                .enumerate_physical_devices()
                .unwrap()
                .into_iter()
                .find(|gpu| {
                    instance.get_physical_device_properties(*gpu).device_type
                        != vk::PhysicalDeviceType::CPU
                })
                .expect("a GPU");
            let queues = [vk::DeviceQueueCreateInfo::default().queue_priorities(&[1.0])];
            let extensions = [khr::external_semaphore_fd::NAME.as_ptr()];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&extensions);
            let device = instance.create_device(gpu, &info, None).expect("a device");

            let event = device.create_event(&vk::EventCreateInfo::default(), None);
            let event = event.unwrap();
            let sync_file = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;
            let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(sync_file);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
            let semaphore = device.create_semaphore(&info, None).unwrap();
            let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default(), None);
            let pool = pool.unwrap();
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .command_buffer_count(1);
            let commands = device.allocate_command_buffers(&info).unwrap();
            let begin = vk::CommandBufferBeginInfo::default();
            device.begin_command_buffer(commands[0], &begin).unwrap();
            device.cmd_wait_events(
                commands[0],
                &[event],
                vk::PipelineStageFlags::HOST,
                vk::PipelineStageFlags::ALL_COMMANDS,
                &[],
                &[],
                &[],
            );
            device.end_command_buffer(commands[0]).unwrap();
            let signals = [semaphore];
            let submit = vk::SubmitInfo::default()
                .command_buffers(&commands)
                .signal_semaphores(&signals);
            device
                .queue_submit(device.get_device_queue(0, 0), &[submit], vk::Fence::null())
                .unwrap();
            let info = vk::SemaphoreGetFdInfoKHR::default()
                .semaphore(semaphore)
                .handle_type(sync_file);
            let fence = khr::external_semaphore_fd::Device::new(&instance, &device)
                .get_semaphore_fd(&info)
                .expect("a fence");
            let work = Self {
                _entry: entry,
                instance,
                device,
                pool,
                event,
                semaphore,
            };
            (work, OwnedFd::from_raw_fd(fence))
        }
    }

    fn finish(&self) {
        // SAFETY: the event lives as long as `self`.
        unsafe { self.device.set_event(self.event).unwrap() };
    }
}

impl Drop for SlowWork {
    fn drop(&mut self) {
        self.finish();
        // SAFETY: the work has ended before anything it uses is destroyed.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_semaphore(self.semaphore, None);
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_event(self.event, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Two buffers that windows can show; `None`, and says so, where the test cannot run.
fn two_buffers() -> Option<[Shared; 2]> {
    let (Some(device), Ok(renderer)) = (
        render_node(),
        VulkanRenderBackend::new(VulkanDevicePreference::HardwareOnly),
    ) else {
        eprintln!("skipping: no render node or no GPU with Vulkan");
        return None;
    };
    let modifiers: Vec<_> = renderer
        .dmabuf_formats()
        .iter()
        .filter(|f| f.fourcc == Fourcc::Xrgb8888 as u32 && f.sampled && f.target)
        .map(|f| Modifier::from(f.modifier))
        .collect();
    let gbm = GbmDevice::new(device).expect("gbm");
    let mut gbm = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
    Some([(); 2].map(|()| Shared::new(&mut gbm, &modifiers, (64, 64))))
}

/// The windows of a client, each with its one buffer.
struct Windows {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    windows: Vec<(wl_surface::WlSurface, wl_buffer::WlBuffer)>,
}

impl Windows {
    fn new(comp: &HeadlessCompositor) -> Self {
        let socket = UnixStream::connect(&comp.wayland_socket).unwrap();
        let conn = Connection::from_socket(socket).unwrap();
        let mut queue = conn.new_event_queue::<Client>();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut client = Client::default();
        queue.roundtrip(&mut client).unwrap();
        Self {
            conn,
            queue,
            client,
            windows: Vec::new(),
        }
    }

    /// Opens a window that shows `shared`, and waits until it is drawn.
    fn open(&mut self, shared: &Shared) {
        let qh = self.queue.handle();
        let compositor = self.client.compositor.as_ref().unwrap();
        let surface = compositor.create_surface(&qh, ());
        let wm_base = self.client.wm_base.as_ref().unwrap();
        let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        surface.commit();
        let buffer = shared.wl_buffer(&self.client, &qh);
        self.windows.push((surface, buffer));
        self.queue.roundtrip(&mut self.client).unwrap();
        self.show_again(self.windows.len() - 1);
    }

    /// Its frame callback comes once the commit is taken and a frame has been drawn.
    fn commit(&self, window: usize) {
        let (surface, buffer) = &self.windows[window];
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.frame(&self.queue.handle(), window);
        surface.commit();
        self.conn.flush().unwrap();
    }

    fn show_again(&mut self, window: usize) {
        let had = self.client.frames[window];
        self.commit(window);
        while self.client.frames[window] == had {
            self.queue.blocking_dispatch(&mut self.client).unwrap();
        }
    }
}

#[test]
fn a_window_nobody_sees_gives_its_buffers_back_and_shows_again() {
    let Some([hidden, other]) = two_buffers() else {
        return;
    };
    TEST_UNSHOWN_KEPT_MS.store(500, Ordering::Relaxed);
    let comp = HeadlessCompositor::start_drawing_on_the_gpu_with_vulkan(1280, 800);
    let imported = || {
        let dump: serde_json::Value = serde_json::from_str(&comp.inspect("dump")).unwrap();
        let textures = &dump["backend"]["gpu_memory"]["client_textures"];
        textures["imported_count"].as_u64().expect("a count")
    };
    let mut windows = Windows::new(&comp);
    windows.open(&hidden);
    let before = comp.capture();
    comp.run_command("workspace 2");
    let empty = comp.capture();
    assert_ne!(empty.data, before.data);
    windows.open(&other);

    // The driver's part goes 10 s after it came, with a frame.
    let started = Instant::now();
    while imported() > 1 {
        assert!(started.elapsed() < Duration::from_secs(30), "still there");
        windows.show_again(1);
        std::thread::sleep(Duration::from_millis(50));
    }
    windows.show_again(1);
    assert_eq!(imported(), 1, "a buffer that is shown stays");

    comp.run_command("workspace 3");
    assert_eq!(comp.capture().data, empty.data);
    comp.run_command("workspace 1");
    // Without a new picture from its program.
    assert_eq!(comp.capture().data, before.data);
}

#[test]
fn a_slow_client_holds_back_only_its_own_window() {
    let Some([slow, other]) = two_buffers() else {
        return;
    };
    let comp = HeadlessCompositor::start_drawing_on_the_gpu_with_vulkan(1280, 800);
    let mut windows = Windows::new(&comp);
    windows.open(&slow);
    windows.open(&other);

    windows.client.frames = [0, 0];
    let (work, fence) = SlowWork::start();
    slow.written_until(&fence);
    assert!(!slow.is_drawn(), "the fence does not hold the buffer");
    windows.commit(0);
    // The work ends by itself, so a compositor that waits for it is slow here, not stuck.
    let (enough, wait) = mpsc::channel::<()>();
    let work = &work;
    let meanwhile = std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = wait.recv_timeout(DRAWS_FOR);
            work.finish();
        });
        let mut meanwhile = 0;
        while meanwhile < 10 {
            windows.show_again(1);
            if slow.is_drawn() {
                break;
            }
            meanwhile += 1;
            assert_eq!(
                windows.client.frames[0], 0,
                "taken while the client still draws it"
            );
        }
        drop(enough);
        meanwhile
    });
    assert_eq!(meanwhile, 10, "the other window waited for the slow client");
    while windows.client.frames[0] == 0 {
        let Windows { queue, client, .. } = &mut windows;
        queue.blocking_dispatch(client).unwrap();
    }
    assert!(slow.is_drawn());
}
