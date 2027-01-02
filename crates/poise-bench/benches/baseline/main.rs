//! Performance baselines: what the compositor thread spends on typical scenes, how long input takes
//! to have an effect, and how often an idle compositor wakes up. See docs/internals/PERFORMANCE.md.
//!
//! The real headless compositor runs on its own thread and serves real Wayland clients. With the
//! recording renderer it does all the CPU work of a frame up to the render graph and sends nothing
//! to a GPU. With `--renderer gles` it also draws every frame with the GLES renderer (on the GPU,
//! or on llvmpipe with `--device software`), at most once per refresh as DRM does. `--renderer
//! compare` draws with GLES and with Vulkan and prints the two beside each other (docs/internals/RENDERING.md).

mod client;
mod gpu;
mod probe;
mod row;
mod tiny;
mod window_view;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use poise_backend::counters::{FRAMES, SCENE_SYNCS};
use poise_backend::headless::run_headless_with_ready;
use poise_backend::{HeadlessConfig, RendererPreference};
use poise_bench as bench_save;
use poise_bench::{Metrics, attempt, fail, summarise};
use poise_config::sway::parse_sway_config;
use poise_ipc::IpcClient;
use serde_json::{Value, json};
use tempfile::TempDir;

use client::{App, Input};
use gpu::Gpu;
use probe::{CountingAllocator, Probe, Usage};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// `--size`: the screen, for a scene by hand. The baselines are for the usual one.
static SIZE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

pub fn screen() -> (u32, u32) {
    SIZE.get().copied().unwrap_or((1920, 1080))
}

/// Spelled out, so that a new default does not move the baselines.
const CONFIG: &str = r#"
poise_look edge
xwayland disable
gaps inner 8
gaps outer 4
default_border pixel 2
corner_radius 12
animation_duration_ms 250
blur enable
shadows enable
focus_follows_mouse yes
floating_modifier Mod4 normal
bindsym Mod4+1 workspace number 1
bindsym Mod4+2 workspace number 2
bindsym Mod4+f fullscreen toggle
bindsym Mod4+g resize grow width 10 px
bindsym Mod4+s resize shrink width 10 px
bindsym Mod4+Left focus left
bindsym Mod4+Right focus right
bindsym Mod4+o poise_overview
bindsym Mod1+Tab poise_window_switcher next
bindsym Mod4+Tab poise_workspace_switcher next
"#;

// evdev key codes
const KEY_1: u32 = 2;
const KEY_2: u32 = 3;
const KEY_TAB: u32 = 15;
const KEY_W: u32 = 17;
const KEY_O: u32 = 24;
const KEY_S: u32 = 31;
const KEY_F: u32 = 33;
const KEY_G: u32 = 34;
const KEY_X: u32 = 45;
const KEY_ALT: u32 = 56;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_SUPER: u32 = 125;
const KEY_ESC: u32 = 1;

const BTN_LEFT: u32 = 0x110;

/// Windows on workspace 1, all visible, as columns x rows.
const GRIDS: [(usize, usize); 3] = [(1, 1), (5, 2), (8, 5)];
/// Only with `--windows 30`: as many as somebody may find by typing.
const THIRTY: (usize, usize) = (6, 5);
const STEADY: f64 = 0.05;
/// The gate compares the median of this many runs or more: one run can hit a stall of the machine.
const GATE_RUNS: usize = 3;
const MEMORY_LIMIT: u64 = 3 << 30;
const FRAME: Duration = Duration::from_micros(16_667);

/// More than this above the baseline is a regression.
const TOLERANCE: f64 = 0.10;
/// The metrics that decide, with an absolute slack for values close to zero. They are counts, so
/// clock speed and other load on the machine do not move them, unless the compositor cannot keep
/// up and handles several events at once. A metric that varied more than [`STEADY`] between the
/// runs of the baseline is shown but does not decide.
const GATES: [(&str, f64); 8] = [
    ("instructions", 0.0),
    ("allocations", 0.5),
    ("scene_syncs", 0.05),
    ("configures", 0.05),
    ("wakeups_per_30s", 3.0),
    // Memory, in bytes: what the compositor holds at rest with its windows open.
    ("heap_bytes", 256.0 * 1024.0),
    ("heap_end_bytes", 256.0 * 1024.0),
    ("gpu_bytes", 0.0),
];

/// Which renderer draws the frames.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Renderer {
    /// `RecordingBackend`: the render graph is built and recorded, nothing is drawn.
    Recording,
    /// The GLES renderer on llvmpipe, paced at 60 Hz. Its metrics are prefixed `gles_`.
    Gles,
    /// The Vulkan renderer, as the GLES one. Its metrics are prefixed `vulkan_`; `both`
    /// does not measure them.
    Vulkan,
}

impl Renderer {
    fn prefix(self) -> &'static str {
        match self {
            Self::Recording => "",
            Self::Gles => "gles_",
            Self::Vulkan => "vulkan_",
        }
    }

    fn draws(self) -> bool {
        self != Self::Recording
    }
}

/// The renderer a metric was measured with, and its name without the prefix.
fn split(name: &str) -> (Renderer, &str) {
    [Renderer::Gles, Renderer::Vulkan]
        .into_iter()
        .find_map(|r| Some((r, name.strip_prefix(r.prefix())?)))
        .unwrap_or((Renderer::Recording, name))
}

/// The GL renderer the GLES run drew with (a GPU, or llvmpipe), for the results file.
static GL_RENDERER: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// The device the Vulkan run drew with.
static VULKAN_DEVICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[derive(Clone, Copy)]
struct Options {
    /// Where the compositor thread runs.
    cpu: Option<usize>,
    idle: Duration,
    /// With `--rest`: how long after a scene the memory at rest is read; its peak is read too.
    rest: Option<Duration>,
    quick: bool,
    /// Only the grid with this many windows.
    windows: Option<usize>,
    renderers: &'static [Renderer],
    /// The drawing runs use the GPU (`true`), or llvmpipe and Lavapipe.
    gles_hardware: bool,
}

impl Options {
    fn grids(self) -> impl Iterator<Item = (usize, usize)> {
        let wanted = move |(columns, rows): &(usize, usize)| {
            self.windows.is_none_or(|windows| windows == columns * rows)
        };
        let more = (self.windows == Some(THIRTY.0 * THIRTY.1)).then_some(THIRTY);
        GRIDS.into_iter().filter(wanted).chain(more)
    }
}

struct Compositor {
    dir: TempDir,
    probe: Probe,
    /// `None` once it has ended.
    thread: Option<JoinHandle<()>>,
    /// From the start of its thread until it served clients.
    start: Duration,
    /// GPU memory the process had before: a driver may hold on to an earlier compositor's.
    gpu_base: u64,
}

/// `--wallpaper`: a picture behind the windows, for a comparison by hand. The scenes have none.
static WALLPAPER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn config_text() -> String {
    let mut text = CONFIG.to_owned();
    if let Some(picture) = WALLPAPER.get() {
        text += &format!("output * bg {picture} fill\n");
    }
    text
}

impl Compositor {
    fn start(options: Options, renderer: Renderer) -> Self {
        let (cpu, gles_hardware) = (options.cpu, options.gles_hardware);
        let dir = TempDir::new().expect("temp dir");
        // No stop flag: with one, the headless loop polls it every 20 ms.
        let cfg = HeadlessConfig {
            width: screen().0,
            height: screen().1,
            shell: poise_shell_i3::ShellI3::factory(parse_sway_config(&config_text()), None),
            wayland_socket_path: Some(dir.path().join("wayland")),
            ipc_socket: dir.path().join("sway.sock"),
            ai_socket: Some(dir.path().join("ai.sock")),
            render_gles: renderer.draws(),
            gles_hardware,
            renderer: match renderer {
                Renderer::Vulkan => RendererPreference::Vulkan,
                Renderer::Recording | Renderer::Gles => RendererPreference::Gles,
            },
            ..HeadlessConfig::default()
        };
        let gpu_base = Gpu::read().map_or(0, |g| g.bytes);
        let started = Instant::now();
        let (ready, is_ready) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            if let Some(cpu) = cpu {
                probe::pin_to(cpu);
            }
            let allocations = probe::count_allocations();
            run_headless_with_ready(cfg, |_, _| {
                let _ = ready.send((probe::gettid(), allocations));
            })
            .expect("headless compositor");
        });
        let (tid, allocations) = is_ready
            .recv_timeout(Duration::from_secs(10))
            .expect("compositor did not start");
        let comp = Self {
            dir,
            probe: Probe::new(tid, allocations),
            thread: Some(thread),
            start: started.elapsed(),
            gpu_base,
        };
        if renderer == Renderer::Vulkan {
            comp.expect_vulkan(gles_hardware);
        }
        comp
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("wayland")
    }

    fn command(&self, command: &str) {
        let mut ipc = IpcClient::connect(self.dir.path().join("sway.sock")).expect("SWAYSOCK");
        let reply = ipc.run_command(command).expect("run_command");
        assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
    }

    fn dump(&self) -> Value {
        self.inspect("dump")
    }

    fn inspect(&self, what: &str) -> Value {
        let mut ipc = IpcClient::connect(self.dir.path().join("sway.sock")).expect("SWAYSOCK");
        let reply = ipc.inspect(what).expect(what);
        serde_json::from_str(&reply).expect("json")
    }

    /// The name of each window for other clients, by its title.
    fn identifiers(&self) -> BTreeMap<String, String> {
        fn walk(node: &Value, found: &mut BTreeMap<String, String>) {
            let title = node["name"].as_str();
            if let (Some(id), Some(title)) = (node["foreign_toplevel_identifier"].as_str(), title) {
                found.insert(title.to_owned(), id.to_owned());
            }
            for list in ["nodes", "floating_nodes"] {
                for child in node[list].as_array().into_iter().flatten() {
                    walk(child, found);
                }
            }
        }
        let mut ipc = IpcClient::connect(self.dir.path().join("sway.sock")).expect("SWAYSOCK");
        let tree = ipc.get_tree_json().expect("get_tree");
        let mut found = BTreeMap::new();
        walk(&serde_json::from_str(&tree).expect("tree json"), &mut found);
        found
    }

    /// Poise goes on with GLES when Vulkan does not start, and this would compare GLES with GLES.
    fn expect_vulkan(&self, hardware: bool) {
        let renderer = &self.dump()["backend"]["renderer"];
        let device = renderer["device"].as_str().unwrap_or_default();
        assert_eq!(renderer["active"], "vulkan", "no Vulkan: {renderer}");
        assert!(
            !(hardware && device.contains("llvmpipe")),
            "no GPU for Vulkan, only {device}; pass --device software to measure that"
        );
        let mut seen = VULKAN_DEVICE.lock().expect("vulkan device");
        seen.get_or_insert_with(|| device.to_string());
    }

    /// What the renderer holds on the GPU, and Poise's own client textures, in bytes; `None` with
    /// the recording renderer.
    fn gpu_memory(&self) -> Option<(f64, f64)> {
        let dump = self.dump();
        if let Some(name) = dump["backend"]["gl_renderer"].as_str() {
            let mut seen = GL_RENDERER.lock().expect("gl renderer");
            seen.get_or_insert_with(|| name.to_string());
        }
        let memory = &dump["backend"]["gpu_memory"];
        if ONLY.get().is_some() {
            // One scene by hand: also by kind.
            eprintln!("gpu memory: {memory}");
        }
        let renderer = memory["renderer"]["total"].as_f64()?;
        let clients = memory["client_textures"]["uploaded"].as_f64()?;
        Some((renderer, clients))
    }

    /// Tile `columns * rows` windows on workspace 1 and one window on workspace 2.
    fn open_grid(&self, (columns, rows): (usize, usize)) -> App {
        let mut app = App::connect(&self.socket());
        for _ in 0..columns {
            app.open();
        }
        for column in 0..columns {
            if rows > 1 {
                self.command(&format!("[title=\"^w{column}$\"] focus"));
                self.command("splitv");
            }
            for _ in 1..rows {
                app.open();
            }
        }
        self.command("workspace number 2");
        app.open();
        self.command("workspace number 1");
        self.command("[title=\"^w0$\"] focus");
        settle(&mut app);
        app
    }

    fn stop(mut self) {
        self.end().expect("compositor");
    }

    fn end(&mut self) -> Result<(), String> {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // The loop ends without a reply.
        if let Ok(mut ipc) = IpcClient::connect(self.dir.path().join("sway.sock")) {
            let _ = ipc.run_command("exit");
        }
        let asked = Instant::now();
        while !thread.is_finished() {
            if asked.elapsed() > TIMEOUT {
                return Err("it does not stop".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        thread.join().map_err(|_| "its thread panicked".into())
    }
}

/// Also after a scene that panicked: the compositor must not run on beside the next scenes.
impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// Serve the windows until nothing has been drawn or rebuilt for `quiet`.
fn wait_quiet(app: &mut App, quiet: Duration) {
    let work = || FRAMES.load(Ordering::Relaxed) + SCENE_SYNCS.load(Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut before = work();
    loop {
        app.pump_to(Instant::now() + quiet);
        let now = work();
        if now == before {
            return;
        }
        before = now;
        assert!(
            Instant::now() < deadline,
            "the compositor does not come to rest"
        );
    }
}

fn settle(app: &mut App) {
    wait_quiet(app, Duration::from_millis(300));
}

/// The value below which `q` of the samples lie.
fn quantile(samples: &mut [f64], q: f64) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[((samples.len() - 1) as f64 * q).round() as usize]
}

/// Only the scenes whose name starts with this run (`--scene`, for profiling one scene).
static ONLY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn wanted(scene: &str) -> bool {
    ONLY.get().is_none_or(|only| asks_for(only, scene))
}

/// Whether `--scene only` runs `scene`: by the start of its name, or because `only` names one of
/// the results the scene gives (`floating_drag` also gives `floating_drag_1000hz`, `open_close`
/// gives `window_open`).
fn asks_for(only: &str, scene: &str) -> bool {
    scene.starts_with(only) || only.starts_with(scene) || measured_by(only) == scene
}

/// The scene that measures the result `name` (without renderer and look prefixes):
/// `open_close` gives `window_open` and `window_close`.
fn measured_by(name: &str) -> &str {
    if name.starts_with("window_open") || name.starts_with("window_close") {
        "open_close"
    } else {
        name
    }
}

struct Scene<'a> {
    comp: &'a Compositor,
    app: &'a mut App,
    input: &'a mut Input,
    metrics: &'a mut Metrics,
    windows: usize,
    renderer: Renderer,
    /// The scene that runs, which a panic is reported under.
    current: &'a mut String,
}

impl Scene<'_> {
    fn put(&mut self, scene: &str, metric: &str, value: f64) {
        let prefix = self.renderer.prefix();
        self.metrics
            .insert(format!("{prefix}{scene}/{}/{metric}", self.windows), value);
    }

    fn enter(&mut self, scene: &str) {
        scene.clone_into(self.current);
        eprintln!("{}{scene}/{}", self.renderer.prefix(), self.windows);
    }

    /// `scene` did not do what it measures: its numbers do not count, and the next scene goes on.
    fn fail(&mut self, scene: &str, why: &str) {
        let scene = format!("{}{scene}/{}", self.renderer.prefix(), self.windows);
        fail(self.metrics, &scene, why);
    }

    /// A drag with windows around it must take the drag shortcut: a shortcut that never fires
    /// on the real look (as when x-ray tiles turned it off) measures as no change at all.
    fn expect_shortcut(&mut self, scene: &str) {
        if self.windows < 10 {
            return;
        }
        let prefix = self.renderer.prefix();
        let share = |metric: &str| {
            let key = format!("{prefix}{scene}/{}/{metric}", self.windows);
            self.metrics.get(&key).copied().unwrap_or(0.0)
        };
        let paint = share("paint_patched");
        let graph = share("graph_patched");
        if paint <= 0.5 {
            let why = format!("{paint:.2} paint-order patches for each frame");
            self.fail(scene, &why);
        } else if self.renderer == Renderer::Recording && graph <= 0.5 {
            let why = format!("{graph:.2} render-graph patches for each frame");
            self.fail(scene, &why);
        }
    }

    fn put_usage(&mut self, scene: &str, usage: Usage, configures: u64, steps: usize) {
        let per_step = |total: u64| total as f64 / steps as f64;
        if self.comp.probe.counts_instructions() {
            self.put(scene, "instructions", per_step(usage.instructions));
        }
        self.put(scene, "allocations", per_step(usage.allocations));
        self.put(scene, "scene_syncs", per_step(usage.scene_syncs));
        self.put(scene, "frames", per_step(usage.frames));
        self.put(scene, "configures", per_step(configures));
        self.put(scene, "cpu_us_mean", per_step(usage.cpu_ns) / 1e3);
    }

    /// How long the GPU worked, for `steps` steps with `frames` frames.
    fn put_gpu(&mut self, scene: &str, before: Option<&Gpu>, steps: usize, frames: u64) {
        let (Some(before), Some(now)) = (before, self.read_gpu()) else {
            return;
        };
        let us = now.busy_us_since(before);
        self.put(scene, "gpu_us_mean", us / steps as f64);
        if frames > 0 {
            self.put(scene, "gpu_us_per_frame", us / frames as f64);
        }
    }

    fn read_gpu(&self) -> Option<Gpu> {
        self.renderer.draws().then(Gpu::read).flatten()
    }

    /// Open one window into the focused column and close it again, `cycles` times, and record
    /// what one open and one close cost (map, first configure, the neighbours' configures and
    /// acks, the open transition and the frames) and how long an open takes to show.
    fn open_close(&mut self, cycles: usize) {
        const TIMEOUT: Duration = Duration::from_secs(2);
        if !wanted("open_close") {
            return;
        }
        let rest = Duration::from_millis(300);
        self.enter("open_close");
        settle(self.app);
        let (mut open, mut close) = (Usage::default(), Usage::default());
        let (mut open_configures, mut close_configures) = (0, 0);
        let mut shown_us = Vec::with_capacity(cycles);
        let gpu = self.read_gpu();
        for _ in 0..cycles {
            wait_quiet(self.app, Duration::from_millis(100));
            let configures = self.app.state.configures;
            let before = self.comp.probe.read();
            let start = Instant::now();
            self.app.open();
            // The frame may be counted after its last message to the client, which would then
            // sleep until the timeout: look again every millisecond.
            while !self.app.pump_until(Duration::from_millis(1), |_| {
                FRAMES.load(Ordering::Relaxed) > before.frames
            }) {
                assert!(start.elapsed() < TIMEOUT, "no frame after a window opened");
            }
            shown_us.push(start.elapsed().as_nanos() as f64 / 1e3);
            wait_quiet(self.app, rest);
            open = open.plus(self.comp.probe.read().since(before));
            open_configures += self.app.state.configures - configures;

            let configures = self.app.state.configures;
            let before = self.comp.probe.read();
            self.app.close_last();
            wait_quiet(self.app, rest);
            close = close.plus(self.comp.probe.read().since(before));
            close_configures += self.app.state.configures - configures;
        }
        self.put_usage("window_open", open, open_configures, cycles);
        self.put_usage("window_close", close, close_configures, cycles);
        let frames = open.frames + close.frames;
        self.put_gpu("window_open_close", gpu.as_ref(), cycles, frames);
        self.put(
            "latency_open_to_frame",
            "us_median",
            quantile(&mut shown_us, 0.5),
        );
    }

    /// Pick up the tile in the middle and carry it round and round over the others, so that the
    /// place where it would land changes a few times in each turn. Then give it back. The same
    /// path and rates as [`Self::floating_drag`].
    fn tiled_drag(&mut self, quick: bool) {
        if !wanted("tiled_drag") {
            return;
        }
        let scale = if quick { 1 } else { 2 };
        "tiled_drag".clone_into(self.current);
        settle(self.app);
        // Inside a tile of every grid: the path itself starts between two rows of the second.
        let (x, y) = (1300, 480);
        self.input.motion(x, y);
        self.input.sync();
        self.comp.command(&format!("poise_key {KEY_SUPER} 1"));
        self.comp.command(&format!("poise_button {BTN_LEFT} 1"));
        self.comp.command(&format!("poise_key {KEY_SUPER} 0"));
        self.cost("tiled_drag", 120 * scale, FRAME, |_, input, i| {
            let (x, y) = circle(i + 1, 120.0);
            input.motion(x, y);
        });
        self.expect_shortcut("tiled_drag");
        let ms = Duration::from_millis(1);
        self.cost("tiled_drag_1000hz", 1000 * scale, ms, |_, input, i| {
            let (x, y) = circle(i + 1, 1000.0);
            input.motion(x, y);
        });
        self.input.sync();
        self.comp.command(&format!("poise_key {KEY_ESC} 1"));
        self.comp.command(&format!("poise_key {KEY_ESC} 0"));
        self.comp.command(&format!("poise_button {BTN_LEFT} 0"));
        settle(self.app);
    }

    /// Float the first window over the others and drag it round and round with the pointer:
    /// `floating_drag` moves the mouse once a frame, `floating_drag_1000hz` as a fast mouse does.
    /// Runs last: the window that floated does not go back to its old column.
    fn floating_drag(&mut self, quick: bool) {
        if !wanted("floating_drag") {
            return;
        }
        let scale = if quick { 1 } else { 2 };
        "floating_drag".clone_into(self.current);
        self.comp.command("[title=\"^w0$\"] focus");
        self.comp
            .command("floating enable, resize set 800 500, move position 810 290");
        settle(self.app);
        let (x, y) = circle(0, 1.0);
        self.input.motion(x, y);
        self.input.sync();
        self.comp.command(&format!("poise_key {KEY_SUPER} 1"));
        self.comp.command(&format!("poise_button {BTN_LEFT} 1"));
        self.comp.command(&format!("poise_key {KEY_SUPER} 0"));
        self.cost("floating_drag", 120 * scale, FRAME, |_, input, i| {
            let (x, y) = circle(i + 1, 120.0);
            input.motion(x, y);
        });
        self.expect_shortcut("floating_drag");
        let ms = Duration::from_millis(1);
        self.cost("floating_drag_1000hz", 1000 * scale, ms, |_, input, i| {
            let (x, y) = circle(i + 1, 1000.0);
            input.motion(x, y);
        });
        self.input.sync();
        self.comp.command(&format!("poise_button {BTN_LEFT} 0"));
    }

    /// Videos on a workspace that does not show: one, then ten, shown by a panel and by a pin of
    /// Poise's own. All have a new picture for each frame, as videos at the pace of the screen do.
    fn pins(&mut self, quick: bool) {
        const VIDEOS: usize = 10;
        let scenes = ["pin_video", "pin_videos", "pinned", "pinned_ten"];
        if !scenes.into_iter().any(wanted) {
            return;
        }
        "pin_video".clone_into(self.current);
        let steps = if quick { 60 } else { 120 };
        // The one fills its workspace; the ten share theirs, as a pinned workspace has them.
        self.comp.command("workspace number 3");
        let mut videos = vec![self.app.open()];
        self.comp.command("workspace number 4");
        videos.extend((0..VIDEOS).map(|_| self.app.open()));
        let names = self.comp.identifiers();
        let names: Vec<_> = videos
            .iter()
            .map(|i| names[&format!("w{i}")].clone())
            .collect();
        self.comp.command("workspace number 1");
        for (scene, panel, shown) in [
            ("pin_video", Some((1, (480, 270))), 0..1),
            ("pin_videos", Some((10, (96, 540))), 1..1 + VIDEOS),
            ("pinned", None, 0..1),
            ("pinned_ten", None, 1..1 + VIDEOS),
        ] {
            if !wanted(scene) {
                continue;
            }
            settle(self.app);
            let workspace = if shown.len() == 1 { 3 } else { 4 };
            let panel = panel
                .map(|(columns, size)| self.app.open_panel(columns, size, &names[shown.clone()]));
            if panel.is_none() {
                self.comp.command(&format!("poise_pin on {workspace}"));
                // Until it is not new any more: that draws the desktop once.
                let new = Instant::now() + Duration::from_secs(2);
                self.app.pump_to(new);
            }
            let pinned = &videos[shown];
            self.cost(scene, steps, FRAME, |app, _, _| {
                pinned.iter().for_each(|&index| app.commit(index));
            });
            let key = format!("{}{scene}/{}/frames", self.renderer.prefix(), self.windows);
            let frames = self.metrics.get(&key).copied().unwrap_or(0.0);
            if frames <= 0.5 {
                self.fail(scene, &format!("{frames:.2} frames: the pin does not play"));
            }
            match panel {
                Some(panel) => self.app.close_panel(panel),
                None => self.comp.command(&format!("poise_pin off {workspace}")),
            }
        }
        for _ in videos {
            self.app.close_last();
        }
        settle(self.app);
    }

    /// Heap and GPU memory of the compositor with its windows open. `heap_base` is the heap
    /// before the compositor started.
    fn memory(&mut self, metric: &str, heap_base: i64) {
        self.put("memory", metric, (probe::heap_live() - heap_base) as f64);
        if let Some((gpu, clients)) = self.comp.gpu_memory() {
            let suffix = metric.strip_prefix("heap").unwrap_or(metric);
            self.put("memory", &format!("gpu{suffix}"), gpu);
            self.put("memory", &format!("client_textures{suffix}"), clients);
            // All that the driver has allocated for it, clients' textures and its own needs too.
            if let Some(gpu) = self.read_gpu() {
                let bytes = gpu.bytes as f64 - self.comp.gpu_base as f64;
                self.put("memory", &format!("kernel_gpu{suffix}"), bytes);
            }
        }
    }

    /// Do `step` once every `period` and record what each step costs.
    fn cost(
        &mut self,
        scene: &str,
        steps: usize,
        period: Duration,
        mut step: impl FnMut(&mut App, &Input, usize),
    ) {
        if !wanted(scene) {
            return;
        }
        self.enter(scene);
        settle(self.app);
        let configures = self.app.state.configures;
        let gpu = self.read_gpu();
        let first = self.comp.probe.read();
        let mut last = first;
        let mut cpu_us = Vec::with_capacity(steps);
        let mut deadline = Instant::now();
        for i in 0..steps {
            step(self.app, self.input, i);
            deadline += period;
            self.app.pump_to(deadline);
            let now = self.comp.probe.read();
            cpu_us.push(now.since(last).cpu_ns as f64 / 1e3);
            last = now;
        }
        let Usage {
            cpu_ns,
            instructions,
            allocations,
            frames,
            scene_syncs,
            paint_patches,
            graph_patches,
        } = last.since(first);
        self.put_gpu(scene, gpu.as_ref(), steps, frames);
        let configures = self.app.state.configures - configures;
        let per_step = |total: u64| total as f64 / steps as f64;
        self.put(scene, "cpu_us_median", quantile(&mut cpu_us, 0.5));
        self.put(scene, "cpu_us_p95", quantile(&mut cpu_us, 0.95));
        if frames > 0 {
            self.put(
                scene,
                "cpu_us_per_frame",
                cpu_ns as f64 / 1e3 / frames as f64,
            );
            // Patches of last frame's paint order and render graph for each frame (the drag
            // shortcut): a frame may resolve its paint order more than once, and 0 means the
            // shortcut never fired.
            self.put(scene, "paint_patched", paint_patches as f64 / frames as f64);
            self.put(scene, "graph_patched", graph_patches as f64 / frames as f64);
        }
        if self.comp.probe.counts_instructions() {
            self.put(scene, "instructions", per_step(instructions));
        }
        self.put(scene, "allocations", per_step(allocations));
        self.put(scene, "scene_syncs", per_step(scene_syncs));
        self.put(scene, "frames", per_step(frames));
        self.put(scene, "configures", per_step(configures));
    }

    /// Let the compositor rest, do `step`, which waits for the result, and record the time it took.
    fn latency(
        &mut self,
        name: &str,
        samples: usize,
        rest: Duration,
        mut step: impl FnMut(&mut App, &Input, usize) -> bool,
    ) {
        if !wanted(&format!("latency_{name}")) {
            return;
        }
        let scene = format!("latency_{name}");
        self.enter(&scene);
        settle(self.app);
        let mut us = Vec::with_capacity(samples);
        for i in 0..samples {
            wait_quiet(self.app, rest);
            let start = Instant::now();
            if !step(self.app, self.input, i) {
                self.fail(&scene, &format!("no result for sample {i}"));
                return;
            }
            us.push(start.elapsed().as_nanos() as f64 / 1e3);
        }
        self.put(&scene, "us_median", quantile(&mut us, 0.5));
        self.put(&scene, "us_p95", quantile(&mut us, 0.95));
    }

    /// Open and close the overview of the two workspaces, and stay in it while every window has a
    /// new picture for each frame, and while one has.
    fn overview(&mut self, quick: bool) {
        let scale = if quick { 1 } else { 2 };
        let rest = Duration::from_millis(800);
        self.cost("overview", 4 * scale, rest, |_, input, _| {
            input.binding(KEY_O);
        });
        self.overview_to_frame(4 * scale);
        if ![
            "overview_live",
            "overview_video",
            "overview_typed_live",
            "overview_typed_video",
        ]
        .into_iter()
        .any(wanted)
        {
            return;
        }
        self.input.binding(KEY_O);
        // Every window, with the one on workspace 2.
        let windows = 0..=self.windows;
        self.cost("overview_live", 60 * scale, FRAME, |app, _, _| {
            windows.clone().for_each(|index| app.commit(index));
        });
        // One of them alone: what the others cost while they only stand there.
        self.cost("overview_video", 60 * scale, FRAME, |app, _, _| {
            app.commit(0)
        });
        // Every window is called `w` and a number, so all of them are found and have a name.
        let tap = |comp: &Compositor, key: u32| {
            comp.command(&format!("poise_key {key} 1"));
            comp.command(&format!("poise_key {key} 0"));
        };
        tap(self.comp, KEY_W);
        self.cost("overview_typed_live", 60 * scale, FRAME, |app, _, _| {
            windows.clone().for_each(|index| app.commit(index));
        });
        self.cost("overview_typed_video", 60 * scale, FRAME, |app, _, _| {
            app.commit(0)
        });
        tap(self.comp, KEY_ESC);
        self.input.binding(KEY_O);
        settle(self.app);
    }

    /// Take a tile in the overview and carry it round and round over the pictures, as
    /// [`Self::tiled_drag`] does on the screen itself.
    fn overview_drag(&mut self, quick: bool) {
        if !wanted("overview_drag") {
            return;
        }
        let scale = if quick { 1 } else { 2 };
        self.input.binding(KEY_O);
        settle(self.app);
        let state = self.comp.inspect("overview");
        let first = state["tiles"][0].as_u64().expect("a window in a picture");
        let windows = state["windows"].as_array().expect("windows");
        let window = windows.iter().find(|w| w["id"].as_u64() == Some(first));
        let side = |i: usize| window.expect("drawn")["drawn"][i].as_f64().expect("a side");
        let middle = (side(0) + side(2) / 2.0, side(1) + side(3) / 2.0);
        self.input.motion(middle.0 as u32, middle.1 as u32);
        self.input.sync();
        self.comp.command(&format!("poise_button {BTN_LEFT} 1"));
        self.cost("overview_drag", 120 * scale, FRAME, |_, input, i| {
            let (x, y) = circle(i + 1, 120.0);
            input.motion(x, y);
        });
        self.input.sync();
        let previews = &self.comp.inspect("overview")["previews"];
        let previews = previews.as_array().expect("previews");
        if previews.is_empty() {
            self.fail("overview_drag", "the tile was not carried");
        }
        self.comp.command(&format!("poise_key {KEY_ESC} 1"));
        self.comp.command(&format!("poise_key {KEY_ESC} 0"));
        self.comp.command(&format!("poise_button {BTN_LEFT} 0"));
        self.input.binding(KEY_O);
        settle(self.app);
    }

    /// Four fingers move the workspaces to the side and back, one step for each frame. They never go
    /// far enough to reach the next one, and lift without a switch.
    fn workspace_swipe(&mut self, quick: bool) {
        if self.windows < 10 || !wanted("workspace_swipe") {
            return;
        }
        let scale = if quick { 1 } else { 2 };
        "workspace_swipe".clone_into(self.current);
        settle(self.app);
        self.comp.command("poise_gesture_begin swipe 4");
        // Until the shell knows that it is its own.
        self.comp.command("poise_gesture_update -60 0");
        // One connection for all steps: a new one for each would be a part of what is counted.
        let socket = self.comp.dir.path().join("sway.sock");
        let mut ipc = IpcClient::connect(socket).expect("SWAYSOCK");
        self.cost("workspace_swipe", 60 * scale, FRAME, |_, _, i| {
            let dx = if i / 15 % 2 == 0 { -8 } else { 8 };
            ipc.run_command(&format!("poise_gesture_update {dx} 0"))
                .expect("run_command");
        });
        self.expect_frames("workspace_swipe");
        self.comp.command("poise_gesture_end cancel");
        settle(self.app);
    }

    /// Each step opens the switcher, or leaves it with nothing chosen, and waits until all is at rest.
    fn workspace_switcher(&mut self, quick: bool) {
        self.row_of("workspace_switcher", KEY_SUPER, quick);
    }

    /// The same with the row of windows, which has those that somebody worked in: all of them.
    fn window_row(&mut self, quick: bool) {
        if self.windows < 10 || !wanted("window_row_open") {
            return;
        }
        for i in (0..self.windows).rev() {
            self.comp.command(&format!("[title=\"^w{i}$\"] focus"));
            self.input.key(KEY_X);
            self.input.sync();
        }
        self.row_of("window_row_open", KEY_ALT, quick);
    }

    fn row_of(&mut self, scene: &str, modifier: u32, quick: bool) {
        if self.windows < 10 {
            return;
        }
        let comp = self.comp;
        let scale = if quick { 1 } else { 2 };
        let rest = Duration::from_millis(800);
        let key = |key: u32, down: u8| comp.command(&format!("poise_key {key} {down}"));
        self.cost(scene, 4 * scale, rest, |_, _, i| {
            if i % 2 == 0 {
                key(modifier, 1);
                key(KEY_TAB, 1);
                key(KEY_TAB, 0);
            } else {
                key(KEY_ESC, 1);
                key(KEY_ESC, 0);
                key(modifier, 0);
            }
        });
        self.expect_frames(scene);
        settle(self.app);
    }

    /// `scene` moved: without, as when a key is not bound, it would measure as very cheap.
    /// A busy computer drops frames, but not nearly all.
    fn expect_frames(&mut self, scene: &str) {
        let key = format!("{}{scene}/{}/frames", self.renderer.prefix(), self.windows);
        let frames = self.metrics.get(&key).copied();
        if let Some(frames) = frames.filter(|f| *f <= 0.1) {
            self.fail(scene, &format!("{frames:.2} frames: nothing moved"));
        }
    }

    /// From the key to the first frame of the overview, which has every window in sight.
    fn overview_to_frame(&mut self, samples: usize) {
        const TIMEOUT: Duration = Duration::from_secs(2);
        if !wanted("latency_overview_to_frame") {
            return;
        }
        self.enter("latency_overview_to_frame");
        let mut us = Vec::with_capacity(samples);
        for _ in 0..samples {
            settle(self.app);
            let seen = FRAMES.load(Ordering::Relaxed);
            let start = Instant::now();
            self.input.binding(KEY_O);
            while FRAMES.load(Ordering::Relaxed) == seen {
                assert!(start.elapsed() < TIMEOUT, "no frame of the overview");
                std::hint::spin_loop();
            }
            us.push(start.elapsed().as_nanos() as f64 / 1e3);
            settle(self.app);
            self.input.binding(KEY_O);
        }
        settle(self.app);
        let scene = "latency_overview_to_frame";
        self.put(scene, "us_median", quantile(&mut us, 0.5));
        self.put(scene, "us_p95", quantile(&mut us, 0.95));
    }

    fn run(&mut self, quick: bool) {
        const TIMEOUT: Duration = Duration::from_secs(2);
        let scale = if quick { 1 } else { 2 };
        let tiled = self.windows > 1;

        // A closed curve over all windows, 1000 steps long. It draws almost nothing, so the runs
        // that draw skip it.
        if self.renderer == Renderer::Recording {
            self.cost(
                "pointer_1000hz",
                1000 * scale,
                Duration::from_millis(1),
                |_, input, i| {
                    let t = i as f64 / 1000.0 * std::f64::consts::TAU;
                    let x = (0.5 + 0.48 * (2.0 * t).sin()) * f64::from(screen().0);
                    let y = (0.5 + 0.48 * (3.0 * t).sin()) * f64::from(screen().1);
                    input.motion(x as u32, y as u32);
                },
            );
        }
        self.input.sync();
        self.comp.command("[title=\"^w0$\"] focus");

        // Poise resizes tiles with bindings, which repeat at 40 Hz when held. One window has
        // nothing to resize against.
        if tiled {
            let repeat = Duration::from_millis(25);
            self.cost("tiled_resize_40hz", 40 * scale, repeat, |_, input, i| {
                input.binding(if i / 20 % 2 == 0 { KEY_G } else { KEY_S });
            });
        }
        // Long enough between two switches for everything to come to rest.
        self.cost(
            "workspace_switch",
            4 * scale,
            Duration::from_millis(800),
            |_, input, i| {
                input.binding(if i % 2 == 0 { KEY_2 } else { KEY_1 });
            },
        );
        // The focused window to fullscreen and back (the transition, the configures of it and of
        // the windows it covers, the frames), with time to come to rest after each.
        self.cost(
            "fullscreen_in_out",
            4 * scale,
            Duration::from_millis(800),
            |_, input, _| input.binding(KEY_F),
        );
        self.cost("client_commit_60hz", 60 * scale, FRAME, |app, _, _| {
            app.commit(0)
        });
        self.comp.command("[title=\"^w0$\"] focus");
        self.overview(quick);
        self.overview_drag(quick);
        self.workspace_swipe(quick);
        self.workspace_switcher(quick);
        self.window_row(quick);
        self.comp.command("[title=\"^w0$\"] focus");
        self.open_close(3 * scale);
        // The renderer adds nothing to input latency that the recording run does not measure.
        if self.renderer.draws() {
            return;
        }

        let samples = 50 * scale;
        // Into the first window: entering it is not a motion event.
        self.input.motion(110, 100);
        self.latency(
            "motion_to_client",
            samples * 2,
            Duration::from_millis(2),
            |app, input, i| {
                let seen = app.state.motions;
                input.motion(100 + (i % 2) as u32 * 10, 100);
                app.pump_until(TIMEOUT, |s| s.motions > seen)
            },
        );
        self.latency(
            "key_to_client",
            samples * 2,
            Duration::from_millis(2),
            |app, input, _| {
                let seen = app.state.presses.len();
                input.key(KEY_X);
                app.pump_until(TIMEOUT, |s| s.presses.len() > seen)
            },
        );
        if !tiled {
            return;
        }
        let rest = Duration::from_millis(40);
        self.latency("resize_key_to_configure", samples, rest, |app, input, i| {
            let seen = app.state.configures;
            input.binding(if i % 2 == 0 { KEY_G } else { KEY_S });
            app.pump_until(TIMEOUT, |s| s.configures > seen)
        });
        self.latency("focus_key_to_frame", samples, rest, |_, input, i| {
            let seen = FRAMES.load(Ordering::Relaxed);
            let start = Instant::now();
            input.binding(if i % 2 == 0 { KEY_RIGHT } else { KEY_LEFT });
            while FRAMES.load(Ordering::Relaxed) == seen {
                if start.elapsed() > TIMEOUT {
                    return false;
                }
                std::hint::spin_loop();
            }
            true
        });
        self.latency("focus_key_to_next_key", samples, rest, |app, input, i| {
            let seen = app.state.presses.len();
            let old = app.state.focused();
            input.binding_then_key(if i % 2 == 0 { KEY_RIGHT } else { KEY_LEFT }, KEY_X);
            app.pump_until(TIMEOUT, |s| s.presses.len() > seen)
                && app.state.presses[seen].0 == KEY_X
                && app.state.presses[seen].1.is_some_and(|w| Some(w) != old)
        });
    }
}

/// One compositor for each grid, all idle at the same time.
fn idle(options: Options, metrics: &mut Metrics) {
    let mut sessions: Vec<_> = options
        .grids()
        .map(|grid| {
            let comp = Compositor::start(options, Renderer::Recording);
            let app = comp.open_grid(grid);
            (grid, comp, app)
        })
        .collect();
    for (_, _, app) in &mut sessions {
        settle(app);
    }
    // Once quiet, the loop wakes once more to give freed heap back to the system, then sleeps
    // until something happens. Count that apart, so the window below sees the loop at rest.
    let settling: Vec<_> = sessions.iter().map(|(_, c, _)| c.probe.sleeps()).collect();
    std::thread::sleep(poise_backend::runtime::HEAP_TRIM_AFTER + Duration::from_secs(1));
    for (((columns, rows), comp, _), sleeps) in sessions.iter().zip(settling) {
        metrics.insert(
            format!("idle/{}/wakeups_settling", columns * rows),
            (comp.probe.sleeps() - sleeps) as f64,
        );
    }
    let before: Vec<_> = sessions
        .iter()
        .map(|(_, c, _)| (c.probe.sleeps(), c.probe.read()))
        .collect();
    std::thread::sleep(options.idle);
    for (((columns, rows), comp, _), (sleeps, usage)) in sessions.iter().zip(before) {
        let used = comp.probe.read().since(usage);
        let scene = format!("idle/{}", columns * rows);
        let per_30s = 30.0 / options.idle.as_secs_f64();
        let wakeups = comp.probe.sleeps() - sleeps;
        metrics.insert(format!("{scene}/wakeups_per_30s"), wakeups as f64 * per_30s);
        metrics.insert(
            format!("{scene}/cpu_us_per_30s"),
            used.cpu_ns as f64 / 1e3 * per_30s,
        );
    }
    for (_, comp, app) in sessions {
        drop(app);
        comp.stop();
    }
}

fn measure_once(options: Options) -> Metrics {
    let mut metrics = Metrics::new();
    let recording = options.renderers.contains(&Renderer::Recording);
    if ONLY.get().is_some_and(|only| only == row::NAME) {
        for &renderer in options.renderers {
            if let Err(why) = attempt(|| row::measure(options, renderer, &mut metrics)) {
                fail(&mut metrics, row::NAME, &why);
            }
        }
        return metrics;
    }
    if recording && options.windows.is_none_or(|windows| windows == 1) {
        // On a thread of its own, as the counts are of a thread.
        let counted = std::thread::spawn(|| {
            let mut counts = Metrics::new();
            let done = attempt(|| tiny::measure(&mut counts));
            (counts, done)
        });
        let (counts, done) = counted.join().expect("it catches what fails");
        metrics.extend(counts);
        if let Err(why) = done {
            fail(&mut metrics, tiny::NAME, &why);
        }
        if ONLY.get().is_some_and(|only| only.starts_with(tiny::NAME)) {
            return metrics;
        }
    }
    for &renderer in options.renderers {
        for grid in options.grids() {
            let heap_base = probe::heap_live();
            probe::reset_heap_peak();
            with_scene(options, renderer, grid, &mut metrics, |scene| {
                settle(scene.app);
                if renderer.draws() {
                    let start_ms = scene.comp.start.as_secs_f64() * 1e3;
                    scene.put("start", "ms", start_ms);
                }
                scene.memory("heap_bytes", heap_base);
                let peak = options.rest.map(|_| gpu::Peak::watch());
                scene.run(options.quick);
                if let Some(peak) = peak {
                    let bytes = peak.stop().saturating_sub(scene.comp.gpu_base);
                    scene.put("memory", "kernel_gpu_peak_bytes", bytes as f64);
                }
                settle(scene.app);
                scene.memory("heap_end_bytes", heap_base);
                if let Some(rest) = options.rest {
                    // What an upload or a cache still held just after the scene is gone by then.
                    scene.app.pump_to(Instant::now() + rest);
                    scene.memory("heap_rest_bytes", heap_base);
                }
                let peak = (probe::heap_peak() - heap_base) as f64;
                scene.put("memory", "heap_peak_bytes", peak);
                scene.tiled_drag(options.quick);
                scene.floating_drag(options.quick);
                scene.pins(options.quick);
            });
        }
    }
    if recording && wanted("idle") {
        // The three compositors rest at the same time: one that fails takes the others with it.
        if let Err(why) = attempt(|| idle(options, &mut metrics)) {
            for (columns, rows) in options.grids() {
                fail(&mut metrics, &format!("idle/{}", columns * rows), &why);
            }
        }
    }
    metrics
}

/// Where the pointer of a drag is at step `i` of `turn`: on a path around the middle of the
/// output, far from the edges so that nothing snaps.
fn circle(i: usize, turn: f64) -> (u32, u32) {
    let (sin, cos) = (i as f64 / turn * std::f64::consts::TAU).sin_cos();
    ((960.0 + 250.0 * cos) as u32, (540.0 + 150.0 * sin) as u32)
}

/// Run `scenes` on a compositor of their own with `grid` windows open. A panic ends these scenes
/// only, and is a failure of the scene that ran.
fn with_scene(
    options: Options,
    renderer: Renderer,
    grid: (usize, usize),
    metrics: &mut Metrics,
    scenes: impl FnOnce(&mut Scene),
) {
    let windows = grid.0 * grid.1;
    let mut current = "start".to_owned();
    let done = attempt(|| {
        let comp = Compositor::start(options, renderer);
        let mut app = comp.open_grid(grid);
        let mut input = Input::connect(&comp.socket());
        scenes(&mut Scene {
            comp: &comp,
            app: &mut app,
            input: &mut input,
            metrics,
            windows,
            renderer,
            current: &mut current,
        });
        drop((app, input));
        comp.stop();
    });
    if let Err(why) = done {
        let scene = format!("{}{current}/{windows}", renderer.prefix());
        fail(metrics, &scene, &why);
    }
}

/// An hour (or `minutes`) of mixed use on one GLES (or, with `--renderer vulkan`, Vulkan) compositor with 10 windows: commits, resizes,
/// workspace switches, and windows that open and close. Heap and GPU memory are read each minute;
/// it fails when the second half grows more than 5 %.
fn soak(options: Options, minutes: u64) -> bool {
    let renderer = match options.renderers {
        [Renderer::Vulkan] => Renderer::Vulkan,
        _ => Renderer::Gles,
    };
    let heap_base = probe::heap_live();
    let comp = Compositor::start(options, renderer);
    let mut app = comp.open_grid((5, 2));
    let input = Input::connect(&comp.socket());
    let mut samples: Vec<(f64, f64)> = Vec::new();
    let start = Instant::now();
    let mut next_sample = start;
    let mut i = 0usize;
    while start.elapsed() < Duration::from_secs(minutes * 60) {
        match i % 8 {
            0 | 1 => {
                for _ in 0..30 {
                    app.commit(0);
                    app.pump_to(Instant::now() + FRAME);
                }
            }
            2 => {
                for k in 0..20 {
                    input.binding(if k < 10 { KEY_G } else { KEY_S });
                    app.pump_to(Instant::now() + Duration::from_millis(25));
                }
            }
            3 | 4 => {
                input.binding(if i % 2 == 0 { KEY_2 } else { KEY_1 });
                app.pump_to(Instant::now() + Duration::from_millis(400));
            }
            5 => {
                comp.command("[title=\"^w0$\"] focus");
                app.open();
                app.pump_to(Instant::now() + Duration::from_millis(300));
                app.close_last();
                app.pump_to(Instant::now() + Duration::from_millis(300));
            }
            _ => app.pump_to(Instant::now() + Duration::from_millis(200)),
        }
        i += 1;
        if Instant::now() >= next_sample {
            settle(&mut app);
            let heap = (probe::heap_live() - heap_base) as f64;
            let gpu = comp.gpu_memory().map_or(0.0, |(g, c)| g + c);
            println!(
                "soak {:>3} min: heap {:>8.1} MiB, gpu {:>8.1} MiB",
                start.elapsed().as_secs() / 60,
                heap / 1048576.0,
                gpu / 1048576.0
            );
            samples.push((heap, gpu));
            next_sample += Duration::from_secs(60);
        }
    }
    drop((app, input));
    comp.stop();
    let half = samples.len() / 2;
    let (Some(mid), Some(end)) = (samples.get(half), samples.last()) else {
        return true;
    };
    let grew = |a: f64, b: f64| b > a * 1.05 + 256.0 * 1024.0;
    let ok = !grew(mid.0, end.0) && !grew(mid.1, end.1);
    if !ok {
        println!("soak: memory grew more than 5% in the second half: {mid:?} -> {end:?}");
    }
    ok
}

fn gate_slack(name: &str) -> Option<f64> {
    let metric = name.rsplit('/').next()?;
    GATES
        .iter()
        .find(|(gate, _)| *gate == metric)
        .map(|(_, slack)| *slack)
}

/// Print the results beside the baseline, and return the gated metrics that got worse or are gone.
fn report(
    results: &BTreeMap<String, (f64, f64)>,
    runs: &[Metrics],
    baseline: Option<&Value>,
    gl_renderer: Option<&str>,
) -> Vec<String> {
    let old = |name: &str| baseline?["metrics"][name]["value"].as_f64();
    // GLES counts depend on the driver: they gate only against a baseline drawn by the same one.
    let same_gl = baseline.is_some_and(|b| b["machine"]["gl_renderer"].as_str() == gl_renderer);
    if baseline.is_some() && gl_renderer.is_some() && !same_gl {
        println!("The baseline's GLES run used another renderer: gles_ metrics do not gate.");
    }
    let steady = |name: &str| {
        let spread = baseline.and_then(|b| b["metrics"][name]["spread"].as_f64());
        let comparable = same_gl || split(name).0 != Renderer::Gles;
        gate_slack(name).filter(|_| {
            comparable && spread.is_some_and(|s| s <= STEADY) && !bench_save::known_noisy(name)
        })
    };
    let mut failed = Vec::new();
    println!(
        "\n{:<48} {:>12} {:>8} {:>12} {:>8}",
        "metric", "median", "spread", "baseline", "change"
    );
    for (name, &(value, spread)) in results {
        if bench_save::is_failure(name) {
            println!("{name:<48} in {value} of {} runs", runs.len());
            continue;
        }
        print!("{name:<48} {value:>12.2} {:>7.1}%", spread * 100.0);
        if let Some(old) = old(name) {
            print!(" {old:>12.2}");
            if old != 0.0 {
                print!(" {:>+7.1}%", (value / old - 1.0) * 100.0);
            }
            match steady(name) {
                Some(slack) if value > old * (1.0 + TOLERANCE) + slack => {
                    print!("  WORSE");
                    failed.push(name.clone());
                }
                None if gate_slack(name).is_some() && !bench_save::two_states(name) => {
                    print!("  (noisy, not gated)");
                }
                _ => {}
            }
        } else if baseline.is_some() && gate_slack(name).is_some() {
            print!("  (not in the baseline)");
        }
        if bench_save::two_states(name) {
            let values: Vec<_> = runs.iter().filter_map(|r| r.get(name)).collect();
            print!("  (not gated, two states; runs: {values:?})");
        }
        println!();
    }
    let recorded = baseline.and_then(|b| b["metrics"].as_object());
    for name in recorded.into_iter().flat_map(|m| m.keys()) {
        // `--windows` measures one grid only, `--renderer` one renderer.
        let run = |name: &str| {
            let windows = name.split('/').nth(1).map(str::to_string);
            (windows, split(name).0)
        };
        let grid_measured = results.keys().any(|r| run(r) == run(name));
        if steady(name).is_some() && grid_measured && !results.contains_key(name) {
            println!("{name}: in the baseline, but not measured");
            failed.push(name.clone());
        }
    }
    failed
}

/// The GLES and the Vulkan run beside each other: what the threads and the GPU spent, and memory.
fn compare(results: &BTreeMap<String, (f64, f64)>) {
    let shown = |metric: &str| {
        let name = metric.rsplit('/').next().unwrap_or(metric);
        name.contains("_us")
            || name.ends_with("bytes")
            || matches!(name, "ms" | "instructions" | "frames")
    };
    let mut heading = Some(());
    for (name, &(vulkan, spread)) in results {
        let (Renderer::Vulkan, metric) = split(name) else {
            continue;
        };
        let gles = results.get(&format!("{}{metric}", Renderer::Gles.prefix()));
        let Some(&(gles, gles_spread)) = gles.filter(|_| shown(metric)) else {
            continue;
        };
        if heading.take().is_some() {
            println!(
                "\n{:<44} {:>13} {:>7} {:>13} {:>7} {:>8}",
                "GLES beside Vulkan", "gles", "spread", "vulkan", "spread", "change"
            );
        }
        print!(
            "{metric:<44} {gles:>13.1} {:>6.1}% {vulkan:>13.1} {:>6.1}%",
            gles_spread * 100.0,
            spread * 100.0
        );
        if gles != 0.0 {
            print!(" {:>+7.1}%", (vulkan / gles - 1.0) * 100.0);
        }
        println!();
    }
}

fn first_line(command: &str, args: &[&str]) -> String {
    let out = std::process::Command::new(command).args(args).output();
    let text = out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    text.lines().next().unwrap_or("unknown").to_string()
}

fn machine() -> Value {
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let cpuinfo = read("/proc/cpuinfo");
    let cpu = cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("model name")?.split_once(": "));
    json!({
        "cpu": cpu.map_or("unknown", |(_, name)| name),
        "cores": std::thread::available_parallelism().map_or(0, usize::from),
        "governor": read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "kernel": read("/proc/sys/kernel/osrelease"),
        "load_average": read("/proc/loadavg"),
        "rustc": first_line("rustc", &["--version"]),
        "commit": first_line("git", &["describe", "--always", "--dirty", "--abbrev=12"]),
    })
}

/// Two fast cores: one for the compositor, one for the clients. `None` leaves it to the kernel.
fn pick_cores() -> (Option<usize>, Option<usize>) {
    // Only there on CPUs with two kinds of cores.
    let fast = std::fs::read_to_string("/sys/devices/cpu_core/cpus").unwrap_or_default();
    let range = fast
        .trim()
        .split(',')
        .next()
        .and_then(|r| r.split_once('-'));
    match range.map(|(a, b)| (a.parse::<usize>(), b.parse::<usize>())) {
        Some((Ok(first), Ok(last))) if last >= first + 2 => (Some(last), Some(last - 1)),
        _ => (None, None),
    }
}

fn main() -> ExitCode {
    // As Poise's own `main` does.
    // SAFETY: no other thread runs yet, and nothing has loaded Vulkan.
    unsafe { poise_backend::driver_env::apply() };
    let mut runs = 5;
    let mut idle_secs = 30;
    let mut quick = false;
    let mut windows = None;
    let mut renderers: &'static [Renderer] = &[Renderer::Recording, Renderer::Gles];
    let mut save = None;
    let mut allow_noisy = false;
    let mut rest = None;
    let mut merge = false;
    let mut against = None;
    let mut soak_minutes = None;
    let mut gles_hardware = true;
    let mut without_instructions = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| panic!("{arg} needs a value"));
        match arg.as_str() {
            // Cargo passes it to every benchmark.
            "--bench" => {}
            "--runs" => runs = value().parse().expect("--runs: a number"),
            "--quick" => (runs, idle_secs, quick) = (1, 3, true),
            "--windows" => windows = Some(value().parse().expect("--windows: a number")),
            "--scene" => ONLY.set(value()).expect("--scene once"),
            "--size" => {
                let (w, h) = value()
                    .split_once('x')
                    .map(|(w, h)| (w.parse(), h.parse()))
                    .expect("--size: WxH");
                SIZE.set((w.expect("a width"), h.expect("a height")))
                    .expect("--size once");
            }
            "--wallpaper" => WALLPAPER.set(value()).expect("--wallpaper once"),
            "--rest" => rest = Some(value().parse().expect("--rest: seconds")),
            "--without-instructions" => without_instructions = true,
            "--allow-noisy" => allow_noisy = true,
            "--merge" => merge = true,
            "--renderer" => {
                renderers = match value().as_str() {
                    "recording" => &[Renderer::Recording],
                    "gles" => &[Renderer::Gles],
                    "both" => &[Renderer::Recording, Renderer::Gles],
                    "vulkan" => &[Renderer::Vulkan],
                    "compare" => &[Renderer::Gles, Renderer::Vulkan],
                    other => {
                        panic!("--renderer: recording, gles, both, vulkan or compare, not {other}")
                    }
                }
            }
            "--save" => save = Some(bench_save::resolve(Path::new(&value()))),
            "--gles-device" | "--device" => {
                gles_hardware = match value().as_str() {
                    "gpu" => true,
                    "software" => false,
                    other => panic!("--device: gpu or software, not {other}"),
                }
            }
            "--soak" => soak_minutes = Some(value().parse().expect("--soak: minutes")),
            "--against" => against = Some(bench_save::resolve(Path::new(&value()))),
            other => {
                eprintln!("unknown argument {other}");
                eprintln!(
                    "usage: baseline [--runs N] [--quick] [--windows 1|10|30|40] [--renderer recording|gles|both|vulkan|compare] [--size WxH] [--wallpaper FILE] [--device gpu|software] [--save FILE [--merge] [--allow-noisy]] [--against FILE] [--soak MINUTES]"
                );
                return ExitCode::FAILURE;
            }
        }
    }
    assert!(runs > 0, "--runs: at least 1");
    // Fail now, not after the runs.
    if let Some(path) = &save
        && let Err(e) = bench_save::check_writable(path)
    {
        eprintln!("error: --save cannot write {e}");
        return ExitCode::FAILURE;
    }
    if merge && !save.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("error: --merge needs --save with a file that exists");
        return ExitCode::FAILURE;
    }
    if gles_hardware && renderers.iter().any(|r| r.draws()) {
        if let Some(code) = with_system_gl() {
            return code;
        }
    }
    let baseline = against.map(|path: PathBuf| load(&path));
    if let Some(Err(e)) = baseline.as_ref().map(bench_save::check_look) {
        eprintln!("error: --against: {e}");
        return ExitCode::FAILURE;
    }

    // Wake up on time instead of up to 50 us late.
    // SAFETY: changes only this thread's timer slack.
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1) };
    // Headless keeps every frame it has drawn, and a leak must not take the machine down.
    let limit = libc::rlimit {
        rlim_cur: MEMORY_LIMIT,
        rlim_max: MEMORY_LIMIT,
    };
    // SAFETY: a valid pointer to the new limit.
    unsafe { libc::setrlimit(libc::RLIMIT_DATA, &raw const limit) };
    // Instructions are the main gated count: a run that cannot read them must say so, not leave
    // their lines out.
    static UNUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let can_count = Probe::new(probe::gettid(), &UNUSED).counts_instructions();
    if !can_count && !without_instructions {
        let paranoid =
            std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid").unwrap_or_default();
        eprintln!(
            "error: the kernel refuses an instruction counter (perf_event_paranoid = {}). \
             It needs 2 or lower for user-space counts of this process. Or pass \
             --without-instructions to gate on allocations, configures and scene syncs only.",
            paranoid.trim()
        );
        return ExitCode::FAILURE;
    }
    let (compositor_cpu, client_cpu) = pick_cores();
    let options = Options {
        cpu: compositor_cpu,
        idle: Duration::from_secs(idle_secs),
        rest: rest.map(Duration::from_secs),
        quick,
        windows,
        renderers,
        gles_hardware,
    };
    let mut machine = machine();
    println!("machine: {machine}");
    // The clients run here; each compositor thread moves itself to its own core.
    if let Some(cpu) = client_cpu {
        probe::pin_to(cpu);
    }
    if let Some(minutes) = soak_minutes {
        return if soak(options, minutes) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let mut measured = Vec::new();
    for run in 1..=runs {
        println!("run {run} of {runs}");
        measured.push(measure_once(options));
    }
    let results = summarise(&measured);
    if let Some(name) = GL_RENDERER.lock().expect("gl renderer").clone() {
        println!("GLES run drew with: {name}");
        machine["gl_renderer"] = json!(name);
    }
    if let Some(name) = VULKAN_DEVICE.lock().expect("vulkan device").clone() {
        println!("Vulkan run drew with: {name}");
        machine["vulkan_device"] = json!(name);
    }
    let file = results_json(&results, &machine, &measured);
    // Kept before the gate and the save, so that a late failure does not lose the runs.
    let last = last_results_path();
    match std::fs::write(&last, &file) {
        Ok(()) => println!("results in {}", last.display()),
        Err(e) => eprintln!("warning: {}: {e}", last.display()),
    }
    // One scene is a look, not a gate: the other scenes' metrics are missing.
    let gate = if ONLY.get().is_some() {
        None
    } else {
        baseline.as_ref()
    };
    let broken = bench_save::failures(&results);
    let failed = report(&results, &measured, gate, machine["gl_renderer"].as_str());
    compare(&results);
    let of_row = results.iter().map(|(name, &(ms, _))| (name.clone(), ms));
    let too_long = row::too_long(of_row);
    if !too_long.is_empty() {
        println!(
            "\nFrames that miss a refresh at 120 Hz:\n{}",
            too_long.join("\n")
        );
        return ExitCode::FAILURE;
    }

    if !broken.is_empty() {
        // Before the save: what is left of a run with a failed scene is no standard.
        println!(
            "\n{} scenes failed (the reasons are above, where they ran): {}",
            broken.len(),
            broken.join(", ")
        );
        if !failed.is_empty() {
            println!("Also worse or missing: {}", failed.join(", "));
        }
        if save.is_some() {
            eprintln!("error: not saved. The results are in {}.", last.display());
        }
        return ExitCode::FAILURE;
    }

    if let Some(path) = save {
        let noisy = bench_save::noisy(
            results
                .iter()
                .map(|(name, &(_, spread))| (name.as_str(), spread)),
            // Frames too: a busy machine drops them, and the work per step then looks smaller.
            |name| gate_slack(name).is_some() || name.ends_with("/frames"),
            STEADY,
        );
        if !noisy.is_empty() && !allow_noisy {
            eprintln!(
                "error: not saved: {} gated metrics varied more than {:.0} % between the runs, so \
                 the machine was too busy for a standard: {}. Run again when it is calm, or pass \
                 --allow-noisy. The results are in {}.",
                noisy.len(),
                STEADY * 100.0,
                noisy.join(", "),
                last.display()
            );
            return ExitCode::FAILURE;
        }
        // Only this run's metrics change; the rest of the file stays (a scene measured again).
        let file = if merge {
            let mut old = load(&path);
            if let Err(e) = bench_save::check_look(&old) {
                eprintln!("error: --merge: {e}");
                return ExitCode::FAILURE;
            }
            let new: Value = serde_json::from_str(&file).expect("json");
            let (Some(metrics), Some(add)) =
                (old["metrics"].as_object_mut(), new["metrics"].as_object())
            else {
                eprintln!("error: {} has no metrics to merge into", path.display());
                return ExitCode::FAILURE;
            };
            // Only the scene measured again: a run of one scene also measures memory and idle,
            // which then say what one scene leaves behind, not the whole run.
            let only = ONLY.get();
            for (name, value) in add {
                let (_, scene) = split(name);
                if only.is_none_or(|o| {
                    scene.starts_with(o.as_str()) || asks_for(o, measured_by(scene))
                }) {
                    metrics.insert(name.clone(), value.clone());
                }
            }
            serde_json::to_string_pretty(&old).expect("json") + "\n"
        } else {
            file
        };
        if let Err(e) = std::fs::write(&path, &file) {
            eprintln!(
                "error: {}: {e}; the results are in {}",
                path.display(),
                last.display()
            );
            return ExitCode::FAILURE;
        }
        println!("\nsaved {}", path.display());
    }
    if !failed.is_empty() {
        println!(
            "\n{} gated metrics are more than 10% worse: {}",
            failed.len(),
            failed.join(", ")
        );
        if runs < GATE_RUNS {
            println!(
                "Not a gate: one run can be an outlier; the gate needs {GATE_RUNS} runs or more."
            );
            return ExitCode::SUCCESS;
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// On NixOS, a GPU is driven by the system's Mesa under /run/opengl-driver; the Mesa of the dev
/// shell next to the system's GBM backend crashes (nix/system-gl.sh). The library path must be set
/// before the process starts, so run this bench again with it, as the `poise` package's wrapper
/// does, and return its exit code. `None` when already done or not on NixOS.
fn with_system_gl() -> Option<ExitCode> {
    const MARK: &str = "POISE_BENCH_SYSTEM_GL";
    let root = Path::new("/run/opengl-driver");
    if std::env::var_os(MARK).is_some() || !root.join("lib").is_dir() {
        return None;
    }
    let lib = root.join("lib");
    let library_path = match std::env::var("LD_LIBRARY_PATH") {
        Ok(old) if !old.is_empty() => format!("{}:{old}", lib.display()),
        _ => lib.display().to_string(),
    };
    let mut command = std::process::Command::new(std::env::current_exe().ok()?);
    command
        .args(std::env::args_os().skip(1))
        .env(MARK, "1")
        .env("LD_LIBRARY_PATH", library_path);
    let vendor = root.join("share/glvnd/egl_vendor.d/50_mesa.json");
    if vendor.exists() {
        command.env("__EGL_VENDOR_LIBRARY_FILENAMES", vendor);
    }
    if lib.join("gbm").is_dir() {
        command.env("GBM_BACKENDS_PATH", lib.join("gbm"));
    }
    if lib.join("dri").is_dir() {
        command.env("LIBGL_DRIVERS_PATH", lib.join("dri"));
    }
    let status = command.status().ok()?;
    Some(ExitCode::from(status.code().unwrap_or(1) as u8))
}

/// The results as `--save` writes them.
fn results_json(
    results: &BTreeMap<String, (f64, f64)>,
    machine: &Value,
    runs: &[Metrics],
) -> String {
    let metrics: serde_json::Map<String, Value> = results
        .iter()
        .map(|(name, (value, spread))| {
            let round = |v: f64| (v * 1000.0).round() / 1000.0;
            let mut metric = json!({ "value": round(*value), "spread": round(*spread) });
            if bench_save::two_states(name) {
                metric["runs"] = runs
                    .iter()
                    .filter_map(|r| r.get(name))
                    .map(|&v| round(v))
                    .collect();
            }
            (name.clone(), metric)
        })
        .collect();
    let file = json!({
        "machine": machine,
        "look": bench_save::LOOK,
        "runs": runs.len(),
        "metrics": metrics,
    });
    serde_json::to_string_pretty(&file).expect("json") + "\n"
}

/// Where every run leaves its results: `baseline-last.json` next to the bench's own profile
/// folder (`target/release`).
fn last_results_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| bench_save::workspace_root().join("target"))
        .join("baseline-last.json")
}

fn load(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("baseline json")
}
