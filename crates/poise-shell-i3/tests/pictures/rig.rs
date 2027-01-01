//! The whole i3 shell with a made-up engine, and a desk to look at: windows with pictures of their
//! own on a few workspaces. The clock is the test's, so a picture never depends on when it is taken.

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{LookKind, PoiseConfig};
use poise_math::{Mat4, Point, Rect, Size};
use poise_render::{RenderGraph, RgbaFrame, VulkanDevicePreference, VulkanRenderBackend};
use poise_scene::{BufferHandle, RoundedRect, SceneGraph, SceneNodeKind, ViewCut};
use poise_shell::{
    Effect, Effects, Engine, Event, Frame, Gesture, GestureKind, GesturePhase, Inhibitor, KeyId,
    KeyReading, KeyReadings, Modifiers, OutputInfo, Shell, ShellView, SizeRule, WindowInfo, World,
};
use poise_shell_i3::ShellI3;
use poise_types::{OutputId, OutputTransform, SurfaceId, WindowId};

pub const SCREEN: Rect = Rect::new(0.0, 0.0, 960.0, 540.0);
const LEFT: u32 = 0x110;
const SUPER: Modifiers = Modifiers {
    super_key: true,
    ..Modifiers::NONE
};

/// Spelled out, so that a new default changes no picture.
const CONFIG: &str = "
gaps inner 8
gaps outer 4
default_border pixel 2
default_floating_border pixel 2
corner_radius 12
animation_duration_ms 250
blur enable
shadows enable
focus_follows_mouse no
floating_modifier Mod4 normal
";

/// What the tests say with keys, each on one of [`KEYS`].
const COMMANDS: [&str; 15] = [
    "workspace number 1",
    "workspace number 2",
    "workspace number 3",
    "splitv",
    "floating enable, resize set 300 200, move absolute position 560 250",
    "layout tabbed",
    "move scratchpad",
    "poise_overview",
    "poise_workspace_switcher next",
    "poise_window_switcher next stay",
    "poise_window_switcher next",
    "poise_pin",
    "poise_pin region 0.0 0.0 0.5 0.5",
    "poise_window_menu",
    "focus left",
];
const KEYS: &str = "abcdefghijklmnopqrstuvwxyz";

struct Fake {
    world: World,
    scene: SceneGraph,
    surfaces: BTreeMap<WindowId, SurfaceId>,
    now: u64,
}

impl Fake {
    fn with_frame<T>(&self, draw: impl FnOnce(&Frame<'_>) -> T) -> T {
        draw(&Frame {
            world: &self.world,
            held: &BTreeSet::new(),
            surfaces: &|w| self.surfaces.get(&w).copied(),
            now_ms: self.now,
        })
    }
}

impl Engine for Fake {
    fn world(&self) -> &World {
        &self.world
    }
    fn scene(&self) -> &SceneGraph {
        &self.scene
    }
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn window_surface(&self, window: WindowId) -> Option<SurfaceId> {
        self.surfaces.get(&window).copied()
    }
    fn settle(&mut self, shell: &mut dyn Shell, _fx: &mut Effects) {
        shell.plan(&self.world, self.now);
        let mut scene = std::mem::take(&mut self.scene);
        self.with_frame(|frame| shell.draw(frame, &mut scene));
        self.scene = scene;
    }
}

pub struct Rig {
    eng: Fake,
    pub shell: ShellI3,
    /// What the shell waits for: when, and its token.
    timers: Vec<(u64, u64)>,
    names: BTreeMap<SurfaceId, String>,
}

impl Rig {
    /// An empty screen. `more`: lines of the config beside those that every test has.
    pub fn new(look: LookKind, more: &str) -> Self {
        let keys = COMMANDS.iter().zip(KEYS.chars());
        let keys = keys.map(|(command, key)| format!("bindsym Mod4+{key} {command}\n"));
        let look = match look {
            LookKind::Edge => "poise_look edge\n",
            LookKind::Retro => "poise_look retro\n",
        };
        let text = keys.collect::<String>() + CONFIG + look + more;
        Self::with(PoiseConfig::from_sway_config(&text))
    }

    pub fn with(config: PoiseConfig) -> Self {
        let mut rig = Self {
            eng: Fake {
                world: World::new(),
                scene: SceneGraph::new(),
                surfaces: BTreeMap::new(),
                now: 1_000,
            },
            shell: ShellI3::new(config, None, true),
            timers: Vec::new(),
            names: BTreeMap::new(),
        };
        let output = rig.eng.world.add_output(OutputInfo {
            name: "A".into(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            rect: SCREEN,
            usable: SCREEN,
            scale: 1.0,
            refresh_mhz: 60_000,
        });
        rig.send(&Event::OutputAdded { output });
        rig
    }

    /// Three windows on workspace 1, one in front of them, two tabs on workspace 2, and the
    /// user is on 1.
    pub fn desk(look: LookKind) -> Self {
        let mut rig = Self::new(look, "");
        rig.furnish();
        rig
    }

    pub fn furnish(&mut self) {
        self.command("workspace number 3");
        self.open("mail", "letters");
        self.command("workspace number 2");
        self.open("report", "writer");
        self.command("layout tabbed");
        self.open("numbers", "sheets");
        self.command("workspace number 1");
        self.open("main.rs", "editor");
        self.open("shell", "term");
        self.command("splitv");
        self.open("log of the last build, which is long", "term");
        self.rest();
    }

    pub fn send(&mut self, event: &Event) {
        let mut fx = Effects::new();
        let _ = self.shell.event(&mut self.eng, event, &mut fx);
        self.shell.poll(&mut self.eng, &mut fx);
        for effect in fx.drain().collect::<Vec<_>>() {
            if let Effect::Timer { token, after_ms } = effect {
                self.timers.push((self.eng.now + after_ms, token));
            }
        }
        self.eng.settle(&mut self.shell, &mut fx);
    }

    /// A window with a picture of the size that it is told.
    pub fn open(&mut self, title: &str, app: &str) -> WindowId {
        let window = self.eng.world.open_window(WindowInfo {
            title: title.into(),
            app_id: app.into(),
            size: (400, 300),
            has_content: true,
            ..WindowInfo::default()
        });
        let surface = self.eng.scene.surfaces.create_surface();
        self.eng.surfaces.insert(window, surface);
        self.names.insert(surface, title.into());
        self.shell.look.bind_surface(window, surface);
        self.send(&Event::WindowOpened { window });
        // Long enough for it to count as used.
        self.rest();
        window
    }

    /// Time goes by until nothing moves, and each window draws at the size that it has then.
    pub fn rest(&mut self) {
        for _ in 0..4 {
            self.draw_windows();
            self.frame(1_000);
        }
    }

    fn draw_windows(&mut self) {
        let plan = self.shell.plan(&self.eng.world, self.eng.now);
        for (window, plan) in &plan.windows {
            let size = match plan.size {
                SizeRule::Exact(size) => size,
                _ => Size::new(400.0, 300.0),
            };
            let surface = self.eng.surfaces[window];
            let (width, height) = (size.w.round() as u32, size.h.round() as u32);
            let old = self.eng.scene.surfaces.get(surface).expect("made");
            if (old.live_buffer).is_some_and(|b| (b.width, b.height) == (width, height)) {
                continue;
            }
            let buffer = BufferHandle {
                id: surface.raw(),
                width,
                height,
                opaque: true,
                generation: self.eng.now,
                turn: OutputTransform::Normal,
            };
            (self.eng.scene.surfaces).commit_buffer(surface, Some(buffer), vec![]);
        }
    }

    pub fn frame(&mut self, ms: u64) {
        self.eng.now += ms;
        self.eng.world.set_now_ms(self.eng.now);
        self.eng.scene.tick(ms as f32 / 1000.0);
        let now = self.eng.now;
        let (due, waits) = std::mem::take(&mut self.timers)
            .into_iter()
            .partition(|t| t.0 <= now);
        self.timers = waits;
        let due: Vec<(u64, u64)> = due;
        for (_, token) in due {
            self.send(&Event::Timer(token));
        }
        self.send(&Event::Frame {
            output: OutputId(1),
            time_ms: now as u32,
        });
    }

    pub fn key(&mut self, modifiers: Modifiers, key: &str) {
        for pressed in [true, false] {
            let reading = KeyReading {
                modifiers,
                key: key.into(),
            };
            self.send(&Event::Key {
                key: KeyId::seat(36),
                readings: KeyReadings {
                    binding: vec![reading.clone()],
                    text: reading,
                },
                pressed,
                time_ms: self.eng.now as u32,
                inhibitor: Inhibitor::default(),
                from_device: true,
                held: false,
            });
        }
    }

    pub fn command(&mut self, command: &str) {
        let at = COMMANDS.iter().position(|c| *c == command);
        let key = KEYS.chars().nth(at.expect("one of COMMANDS"));
        self.key(SUPER, &key.expect("a key for each").to_string());
    }

    pub fn hold_super(&mut self) {
        self.eng.world.set_modifiers(KeyId::SEAT, SUPER);
        self.send(&Event::ModifiersChanged);
    }

    pub fn point(&mut self, x: f32, y: f32) {
        let at = Point::new(x, y);
        self.eng.world.set_pointer(at);
        self.send(&Event::PointerMotion {
            at,
            hit: None,
            time_ms: self.eng.now as u32,
            to_focus: false,
        });
    }

    /// The left button goes down. `with_super`: to carry the tile below it.
    pub fn press(&mut self, with_super: bool) {
        self.send(&Event::PointerButton {
            button: LEFT,
            pressed: true,
            at: self.eng.world.seat().pointer,
            hit: None,
            modifiers: if with_super { SUPER } else { Modifiers::NONE },
            time_ms: self.eng.now as u32,
            from_device: true,
        });
    }

    /// Four fingers go `dx` to the side and stay down.
    pub fn swipe(&mut self, dx: f32) {
        let step = GesturePhase::Update {
            delta: Point::new(dx / 10.0, 0.0),
            scale: 1.0,
            rotation: 0.0,
        };
        let begin = GesturePhase::Begin { fingers: 4 };
        for phase in std::iter::once(begin).chain([step; 10]) {
            self.eng.now += 10;
            self.send(&Event::Gesture(Gesture {
                kind: GestureKind::Swipe,
                phase,
                time_ms: self.eng.now as u32,
            }));
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.eng.now
    }

    /// Where `window` is on the screen, by its middle.
    pub fn middle_of(&self, window: WindowId) -> Point {
        let surface = self.eng.surfaces[&window];
        let paint = self.eng.scene.collect_paint_order();
        let node = paint.iter().rev().find(|n| n.surface_id() == Some(surface));
        node.expect("in sight").world_bounds.center()
    }

    /// The scene with all that the shell adds to it on the way to the renderer.
    pub fn scene(mut self) -> Shown {
        let nodes = self.eng.with_frame(|frame| self.shell.overrides(frame));
        for view in self.shell.window_views() {
            put_view(&mut self.eng, view);
        }
        self.eng.scene.set_overrides(nodes);
        Shown {
            scene: self.eng.scene,
            names: self.names,
        }
    }
}

/// A view of a window as the engine makes it (`poise-backend/src/state/window_views.rs`), for a
/// window without parts of its own.
fn put_view(eng: &mut Fake, view: &ShellView) {
    let source = eng.surfaces[&view.window];
    let buffer = eng.scene.surfaces.get(source).and_then(|s| s.live_buffer);
    let buffer = buffer.expect("a picture");
    let whole = Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32);
    let from = view.source.unwrap_or(whole);
    let scale = (view.to.w / from.w).max(view.to.h / from.h);
    let cut = Rect::new(from.x, from.y, view.to.w / scale, view.to.h / scale);
    let host = eng.scene.get(view.host).expect("drawn").local_rect;
    let shown = cut.intersection(whole).expect("a part of the window");
    let kind = SceneNodeKind::CloneNode {
        source,
        window: Some(view.window),
        prefer_mipmapped: true,
        cut: Some(Box::new(ViewCut {
            full: whole,
            rounded: Some(RoundedRect {
                rect: cut,
                radii: view.radii.map(|r| r / scale),
            }),
        })),
    };
    let node = eng.scene.add_node(view.host, kind, shown);
    eng.scene.get_mut(node).expect("just made").transform =
        Mat4::translation(host.x + view.to.x, host.y + view.to.y, 0.0)
            * Mat4::scale(scale, scale, 1.0)
            * Mat4::translation(-from.x, -from.y, 0.0);
}

/// What a frame would show.
pub struct Shown {
    pub scene: SceneGraph,
    /// Whose each surface is.
    pub names: BTreeMap<SurfaceId, String>,
}

impl Shown {
    /// Drawn in software by Vulkan, with the validation layer watching.
    pub fn draw(&self) -> RgbaFrame {
        let mut gpu = VulkanRenderBackend::new_validated(VulkanDevicePreference::Software)
            .expect("Lavapipe with the validation layer");
        gpu.set_wallpaper_rgba(Some((1, 1, &[96, 120, 136, 255])))
            .expect("a wallpaper");
        for (at, &surface) in (0..).zip(self.names.keys()) {
            let source = self.scene.surfaces.get(surface);
            if let Some(b) = source.and_then(|s| s.live_buffer) {
                let picture = content(at, b.width, b.height);
                gpu.import_rgba8(b.id, b.width, b.height, &picture, false)
                    .expect("upload");
            }
        }
        let graph = RenderGraph::compile(&self.scene, SCREEN, vec![SCREEN]);
        let (_, frame) = gpu.render_rgba_with_age(&graph, 0).expect("drawn");
        assert_eq!(gpu.validation_messages(), Some(0), "see the log above");
        frame
    }
}

/// Another colour for each window, lines as of text, and a corner that says which way is up.
fn content(at: usize, w: u32, h: u32) -> Vec<u8> {
    const PAPER: [[u8; 3]; 6] = [
        [44, 52, 74],
        [236, 232, 220],
        [52, 74, 60],
        [34, 36, 42],
        [22, 40, 52],
        [70, 48, 62],
    ];
    let paper = PAPER[at % PAPER.len()];
    let ink = paper.map(|c| if c > 128 { c - 110 } else { c + 110 });
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let line = y / 16;
            let long = 40 + (line * 67 + at as u32 * 31) % (w / 2).max(1);
            let text = (4..9).contains(&(y % 16)) && (20..long).contains(&x);
            let corner = x < 12 && y < 12;
            let [r, g, b] = match (corner, text) {
                (true, _) => [230, 120, 60],
                (_, true) => ink,
                _ => paper,
            };
            out.extend([r, g, b, 255]);
        }
    }
    out
}
