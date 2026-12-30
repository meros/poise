//! What a frame waits for while other programs use the GPU and the processor. By hand only.
//!
//! `POISE_LOAD=probe` draws as a screen does, 60 times a second, and prints for each step how long
//! it took, how much of that ran, waited for a processor, and slept. `POISE_LOAD=gpu` is a program
//! that keeps the GPU busy and makes and frees memory, as the GPU tests do. `POISE_LOAD_SECS` ends
//! both.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::time::{Duration, Instant};

use poise_buffer::{Fourcc, Modifier};
use poise_math::{Rect, Squircle, YuvCoding};
use poise_render::{
    DmabufDesc, DmabufPlane, RenderGraph, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::{BufferHandle, CrossfadeParams, SceneGraph, SceneNodeKind};
use poise_types::WindowBlur;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _};

struct Shared {
    buffer: GbmBuffer,
    fds: Vec<OwnedFd>,
}

impl Shared {
    fn desc(&self) -> DmabufDesc<'_> {
        let b = &self.buffer;
        DmabufDesc {
            width: b.size().w as u32,
            height: b.size().h as u32,
            fourcc: b.format().code as u32,
            modifier: b.format().modifier.into(),
            planes: self
                .fds
                .iter()
                .enumerate()
                .map(|(i, fd)| DmabufPlane {
                    fd: fd.as_fd(),
                    offset: b.offset(i as i32),
                    stride: b.stride_for_plane(i as i32),
                })
                .collect(),
            y_inverted: false,
            coding: YuvCoding::default(),
        }
    }
}

struct Maker {
    gbm: GbmAllocator<std::fs::File>,
    modifiers: Vec<Modifier>,
}

impl Maker {
    fn new(vk: &VulkanRenderBackend) -> Self {
        let node = std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/dri/renderD128")
            .expect("a render node");
        let gbm = GbmAllocator::new(GbmDevice::new(node).unwrap(), GbmBufferFlags::RENDERING);
        let modifiers = vk
            .dmabuf_formats()
            .iter()
            .filter(|f| f.fourcc == Fourcc::Xrgb8888 as u32 && f.sampled && f.target)
            .map(|f| Modifier::from(f.modifier))
            .collect();
        Self { gbm, modifiers }
    }

    fn make(&mut self, w: u32, h: u32) -> Shared {
        let buffer = self
            .gbm
            .create_buffer(w, h, Fourcc::Xrgb8888, &self.modifiers)
            .expect("a GBM buffer");
        let planes = buffer.plane_count() as i32;
        let fds = (0..planes)
            .map(|i| buffer.fd_for_plane(i).unwrap())
            .collect();
        Shared { buffer, fds }
    }
}

fn handle(id: u64, w: u32, h: u32) -> BufferHandle {
    BufferHandle {
        id,
        width: w,
        height: h,
        opaque: true,
        generation: id,
    }
}

/// A blurred window over a background; with `old`, on its way from that buffer.
fn graph(size: (u32, u32), front: BufferHandle, old: Option<BufferHandle>) -> RenderGraph {
    let out = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    let mut scene = SceneGraph::new();
    let surface = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(surface, Some(front), vec![]);
    let rect = Rect::new(100.0, 100.0, out.w - 200.0, out.h - 200.0);
    let blur = SceneNodeKind::BackdropBlur {
        surface,
        blur: WindowBlur {
            enabled: true,
            ..WindowBlur::default()
        },
        xray: false,
    };
    let node = scene.add_node(scene.root, blur, rect);
    scene.get_mut(node).unwrap().clip = Some(Squircle::smooth(14.0));
    let kind = match old {
        Some(old_buffer) => SceneNodeKind::CrossfadeSurface {
            surface,
            window: None,
            params: Box::new(CrossfadeParams {
                old_buffer,
                old_src_rect: None,
                old_logical_size: (old_buffer.width as f32, old_buffer.height as f32),
                blend: 0.5,
            }),
        },
        None => SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        },
    };
    let window = scene.add_node(scene.root, kind, rect);
    scene.get_mut(window).unwrap().opacity = 0.9;
    RenderGraph::compile(&scene, out, vec![out])
}

/// Nanoseconds this thread ran and waited for a processor.
fn sched() -> (u64, u64) {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    let mut n = text.split_whitespace().map(|v| v.parse().unwrap());
    (n.next().unwrap(), n.next().unwrap())
}

#[derive(Default)]
struct Step {
    name: &'static str,
    /// Total, run, waited for a processor, slept; in ms.
    took: Vec<[f64; 4]>,
}

impl Step {
    fn time<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let (at, before) = (Instant::now(), sched());
        let out = f();
        let (total, after) = (at.elapsed().as_nanos() as u64, sched());
        let (run, queue) = (after.0 - before.0, after.1 - before.1);
        let ms = |ns: u64| ns as f64 / 1e6;
        let slept = total.saturating_sub(run + queue);
        self.took.push([ms(total), ms(run), ms(queue), ms(slept)]);
        out
    }

    fn print(&mut self) {
        if self.took.is_empty() {
            return;
        }
        self.took.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let n = self.took.len();
        let at = |q: f64| self.took[((n - 1) as f64 * q) as usize][0];
        let over = |ms: f64| self.took.iter().filter(|t| t[0] > ms).count();
        let [total, run, queue, slept] = self.took[n - 1];
        eprintln!(
            "{:8} n={n:4} p50={:6.2} p95={:6.2} p99={:7.2} >16ms={:3} >100ms={:3} | worst {total:.1} = run {run:.1} + cpu queue {queue:.1} + slept {slept:.1}",
            self.name,
            at(0.5),
            at(0.95),
            at(0.99),
            over(16.0),
            over(100.0),
        );
    }
}

fn wait(fence: &OwnedFd) {
    let mut poll = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut poll, 1, 10_000) };
}

fn probe(until: Instant) {
    const SIZE: (u32, u32) = (2880, 1800);
    let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
    let mut maker = Maker::new(&vk);
    let screens: Vec<_> = (0..3).map(|_| maker.make(SIZE.0, SIZE.1)).collect();
    let step = |name| Step {
        name,
        ..Step::default()
    };
    let (mut import, mut draw) = (step("import"), step("draw"));
    let (mut sample, mut gpu) = (step("sample"), step("gpu"));
    let mut kept: Vec<(u64, Shared)> = Vec::new();
    for frame in 0u64.. {
        let started = Instant::now();
        if started > until {
            break;
        }
        // A client that brings a new buffer now and then, as one that is resized does.
        if frame % 4 == 0 {
            let client = maker.make(1600, 1000);
            let id = 100 + frame;
            import.time(|| vk.import_dmabuf(id, &client.desc(), true).unwrap());
            kept.push((id, client));
            if kept.len() > 6 {
                let (old, _) = kept.remove(0);
                vk.remove_texture(old);
            }
        }
        let newest = kept.last().unwrap().0;
        let samples = frame % 4 == 0 && kept.len() > 1;
        let old = samples.then(|| handle(kept[kept.len() - 2].0, 1600, 1000));
        let graph = graph(SIZE, handle(newest, 1600, 1000), old);
        let screen = &screens[frame as usize % 3];
        let step = if samples { &mut sample } else { &mut draw };
        let (_, fence) = step.time(|| {
            vk.render_to_dmabuf(&graph, &screen.desc(), 0, Vec::new())
                .unwrap()
        });
        if let Some(fence) = fence {
            gpu.time(|| wait(&fence));
        }
        std::thread::sleep(Duration::from_micros(16_666).saturating_sub(started.elapsed()));
    }
    for step in [&mut import, &mut draw, &mut sample, &mut gpu] {
        step.print();
    }
}

fn load(until: Instant) {
    const SIZE: (u32, u32) = (3840, 2160);
    while Instant::now() < until {
        // As each test does: a device of its own, some frames, and all memory given back.
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
        let pixels = vec![90; 1600 * 1000 * 4];
        for frame in 0..60 {
            if Instant::now() > until {
                break;
            }
            vk.import_rgba8(100 + frame, 1600, 1000, &pixels, true)
                .unwrap();
            if frame > 4 {
                vk.remove_texture(96 + frame);
            }
            let graph = graph(SIZE, handle(100 + frame, 1600, 1000), None);
            vk.render_unread(&graph).unwrap();
        }
    }
}

#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn frames_beside_a_busy_gpu() {
    let secs = std::env::var("POISE_LOAD_SECS").map_or(10, |s| s.parse().unwrap());
    let until = Instant::now() + Duration::from_secs(secs);
    match std::env::var("POISE_LOAD").as_deref() {
        Ok("gpu") => load(until),
        _ => probe(until),
    }
}

fn on_the_first_processor() {
    // SAFETY: a valid set, for this thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(0, &mut set);
        let size = std::mem::size_of_val(&set);
        assert_eq!(libc::sched_setaffinity(0, size, &raw const set), 0);
    }
}

/// What the buffers of windows that no frame shows cost: how long a frame's submission takes with
/// them and without, alone and beside their program, which locks them for its own submissions. And
/// what it takes to import them again when the windows come back.
#[test]
#[ignore = "a measurement, for a machine with a GPU"]
fn frames_with_buffers_nobody_sees() {
    const SIZE: (u32, u32) = (2880, 1800);
    const HIDDEN: u64 = 45;
    /// Buffers of the other program that only it uses, so that its submissions hold locks longer.
    const ITS_OWN: u64 = 300;
    const FRAMES: usize = 1200;
    let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Auto).expect("Vulkan");
    let mut maker = Maker::new(&vk);
    let hidden: Vec<_> = (0..HIDDEN).map(|_| maker.make(1600, 1000)).collect();
    let own: Vec<_> = (0..ITS_OWN).map(|_| maker.make(16, 16)).collect();
    let front = maker.make(1600, 1000);
    vk.import_dmabuf(1, &front.desc(), true).unwrap();
    let graph = graph(SIZE, handle(1, 1600, 1000), None);
    let frames = |vk: &mut VulkanRenderBackend, name| {
        let mut step = Step {
            name,
            ..Step::default()
        };
        for _ in 0..FRAMES {
            step.time(|| vk.render_unread(&graph).unwrap());
            std::thread::sleep(Duration::from_millis(4));
        }
        step.print();
        // Asleep in the driver: what other programs cost, without the wait for a processor.
        step.took.sort_by(|a, b| a[3].total_cmp(&b[3]));
        let at = |q: f64| step.took[((FRAMES - 1) as f64 * q) as usize][3];
        eprintln!(
            "         slept p50={:.2} p95={:.2} p99={:.2} worst={:.2}",
            at(0.5),
            at(0.95),
            at(0.99),
            at(1.0)
        );
    };
    let import = |vk: &mut VulkanRenderBackend| {
        let mut step = Step {
            name: "import",
            ..Step::default()
        };
        for (id, buffer) in (100..).zip(&hidden) {
            step.time(|| vk.import_dmabuf(id, &buffer.desc(), true).unwrap());
        }
        step.print();
    };
    let forget = |vk: &mut VulkanRenderBackend| {
        assert_eq!(
            vk.forget_unshown_dmabufs(Duration::ZERO, &[1]).len(),
            hidden.len()
        );
        vk.trim(Duration::ZERO).unwrap();
        vk.import_dmabuf(1, &front.desc(), true).unwrap();
    };
    frames(&mut vk, "none");
    import(&mut vk);
    frames(&mut vk, "hidden");
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Of the lowest priority, on a processor that something else keeps busy: it is pushed off
        // while it holds the locks, as under a build.
        scope.spawn(|| {
            on_the_first_processor();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        });
        scope.spawn(|| {
            on_the_first_processor();
            // SAFETY: a valid parameter, for this thread.
            unsafe {
                let param: libc::sched_param = std::mem::zeroed();
                assert_eq!(
                    libc::sched_setscheduler(0, libc::SCHED_IDLE, &raw const param),
                    0
                );
            }
            let mut its = VulkanRenderBackend::new(VulkanDevicePreference::Auto).unwrap();
            for (id, buffer) in (100..).zip(hidden.iter().chain(&own)) {
                its.import_dmabuf(id, &buffer.desc(), true).unwrap();
            }
            let small = self::graph((256, 256), handle(100, 1600, 1000), None);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                its.render_unread(&small).unwrap();
            }
        });
        std::thread::sleep(Duration::from_secs(8));
        frames(&mut vk, "beside");
        forget(&mut vk);
        frames(&mut vk, "let go");
        import(&mut vk);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}
