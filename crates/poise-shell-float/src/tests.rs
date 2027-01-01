//! The floating shell against a fake engine: a `World` and a scene, nothing else.

use poise_input::{SceneHit, hit_test_scene};
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::{
    Effect, Effects, Engine, Event, Focus, Frame, Handled, HitTarget, KeyId, KeyReading,
    KeyReadings, Modifiers, OutputInfo, Shell, SizeRule, WindowInfo, World,
};
use poise_types::{SurfaceId, WindowId};

use super::{FloatShell, Part, TITLE_HEIGHT};

struct FakeEngine {
    world: World,
    scene: SceneGraph,
    surfaces: std::collections::BTreeMap<WindowId, SurfaceId>,
}

impl Engine for FakeEngine {
    fn world(&self) -> &World {
        &self.world
    }
    fn scene(&self) -> &SceneGraph {
        &self.scene
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn window_surface(&self, window: WindowId) -> Option<SurfaceId> {
        self.surfaces.get(&window).copied()
    }
}

struct Rig {
    eng: FakeEngine,
    shell: FloatShell,
    fx: Effects,
    held: std::collections::BTreeSet<WindowId>,
}

impl Rig {
    fn new() -> Self {
        let mut world = World::new();
        world.add_output(OutputInfo {
            name: "HEADLESS-1".into(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
            usable: Rect::new(0.0, 0.0, 1280.0, 720.0),
            scale: 1.0,
            refresh_mhz: 60_000,
        });
        let mut rig = Self {
            eng: FakeEngine {
                world,
                scene: SceneGraph::new(),
                surfaces: Default::default(),
            },
            shell: FloatShell::new(Default::default(), "foot"),
            fx: Effects::new(),
            held: Default::default(),
        };
        rig.shell.start(&mut rig.eng, &mut rig.fx);
        assert_eq!(rig.effects(), vec![Effect::Redraw], "start draws once");
        rig
    }

    fn send(&mut self, ev: &Event) -> Handled {
        self.shell.event(&mut self.eng, ev, &mut self.fx)
    }

    fn open(&mut self, size: (i32, i32)) -> WindowId {
        let window = self.eng.world.open_window(WindowInfo {
            size,
            ..WindowInfo::default()
        });
        let surface = self.eng.scene.surfaces.create_surface();
        self.eng.surfaces.insert(window, surface);
        let _ = self.send(&Event::WindowOpened { window });
        window
    }

    fn draw(&mut self) -> bool {
        let surfaces = |w| self.eng.surfaces.get(&w).copied();
        let frame = Frame {
            world: &self.eng.world,
            held: &self.held,
            surfaces: &surfaces,
            now_ms: 0,
        };
        self.shell.draw(&frame, &mut self.eng.scene)
    }

    fn hit(&self, at: Point) -> Option<HitTarget> {
        match hit_test_scene(&self.eng.scene, at)? {
            SceneHit::Shell { tag, .. } => Some(HitTarget::Shell(tag)),
            SceneHit::Surface(h) => h.window_id.map(HitTarget::Window),
        }
    }

    fn click(&mut self, at: Point, pressed: bool) -> Handled {
        let hit = self.hit(at);
        self.send(&Event::PointerButton {
            button: 0x110,
            pressed,
            at,
            hit,
            modifiers: Modifiers::NONE,
            time_ms: 0,
            from_device: true,
        })
    }

    fn key(&mut self, modifiers: Modifiers, key: &str) -> Handled {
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
            pressed: true,
            time_ms: 0,
            inhibitor: poise_shell::Inhibitor::default(),
            from_device: true,
            held: false,
        })
    }

    fn effects(&mut self) -> Vec<Effect> {
        self.fx.drain().collect()
    }

    fn title_of(&self, window: WindowId) -> Point {
        let frame = self
            .shell
            .windows()
            .iter()
            .find(|p| p.window == window)
            .unwrap()
            .frame;
        Point::new(frame.x + 40.0, frame.y + TITLE_HEIGHT / 2.0)
    }
}

#[test]
fn windows_open_cascaded_with_their_size_and_focus() {
    let mut rig = Rig::new();
    let a = rig.open((300, 200));
    let b = rig.open((0, 0));
    let plan = rig.shell.plan(&rig.eng.world, 0).clone();
    assert_eq!(plan.focus, Focus::Window(b));
    let size = |w| match plan.windows[&w].size {
        SizeRule::Exact(s) => (s.w, s.h),
        SizeRule::ClientChooses { .. } => panic!("exact sizes"),
    };
    assert_eq!(size(a), (300.0, 200.0), "the client's own size");
    assert_eq!(size(b), (640.0, 400.0), "the default size");
    assert!(plan.windows[&b].states.activated && !plan.windows[&a].states.activated);
    let [pa, pb] = rig.shell.windows() else {
        panic!("two windows")
    };
    assert!(
        pb.frame.x > pa.frame.x && pb.frame.y > pa.frame.y,
        "cascaded"
    );
    assert!(rig.effects().contains(&Effect::Redraw));
}

#[test]
fn the_look_tags_title_and_close_box_for_the_shell() {
    let mut rig = Rig::new();
    let a = rig.open((300, 200));
    assert!(rig.draw());
    assert!(!rig.draw(), "nothing changed: nothing is written");
    let title = rig.title_of(a);
    assert_eq!(rig.hit(title), Some(HitTarget::Shell(Part::Title.tag(a))));
    let content = rig.shell.windows()[0].content();
    let inside = Point::new(content.x + 10.0, content.y + 10.0);
    assert_eq!(rig.hit(inside), Some(HitTarget::Window(a)));
    let frame = rig.shell.windows()[0].frame;
    let close = Point::new(frame.x + frame.w - 12.0, frame.y + TITLE_HEIGHT / 2.0);
    assert_eq!(rig.hit(close), Some(HitTarget::Shell(Part::Close.tag(a))));
}

#[test]
fn a_click_focuses_and_raises_and_the_client_still_gets_it() {
    let mut rig = Rig::new();
    let a = rig.open((300, 200));
    let b = rig.open((300, 200));
    rig.draw();
    let content = rig.shell.windows()[0].content();
    // Below b's frame, inside a's content.
    let at = Point::new(content.x + 5.0, content.y + 5.0);
    assert_eq!(rig.hit(at), Some(HitTarget::Window(a)));
    assert_eq!(
        rig.click(at, true),
        Handled::No,
        "the client gets the click"
    );
    assert_eq!(rig.shell.focus(), Some(a));
    assert_eq!(rig.shell.windows().last().unwrap().window, a, "raised");
    assert_eq!(rig.click(at, false), Handled::No);
    let _ = b;
}

#[test]
fn the_title_bar_drags_and_the_close_box_closes() {
    let mut rig = Rig::new();
    let a = rig.open((300, 200));
    rig.draw();
    let before = rig.shell.windows()[0].frame;
    let grab = rig.title_of(a);
    assert_eq!(rig.click(grab, true), Handled::Yes);
    assert!(rig.effects().contains(&Effect::CapturePointer));
    let to = Point::new(grab.x + 100.0, grab.y + 50.0);
    assert_eq!(
        rig.send(&Event::PointerMotion {
            at: to,
            hit: None,
            time_ms: 1,
            to_focus: false,
        }),
        Handled::Yes
    );
    assert_eq!(rig.click(to, false), Handled::Yes);
    assert!(rig.effects().contains(&Effect::ReleasePointer));
    let after = rig.shell.windows()[0].frame;
    assert_eq!((after.x - before.x, after.y - before.y), (100.0, 50.0));
    assert_eq!(
        (after.w, after.h),
        (before.w, before.h),
        "a move keeps the size"
    );
    rig.draw();
    let frame = after;
    let close = Point::new(frame.x + frame.w - 12.0, frame.y + TITLE_HEIGHT / 2.0);
    assert_eq!(rig.click(close, true), Handled::Yes);
    assert_eq!(rig.effects(), vec![Effect::Close(a)]);
    let last = Box::new(rig.eng.world.close_window(a).unwrap());
    let _ = rig.send(&Event::WindowClosed { window: a, last });
    assert!(rig.shell.windows().is_empty());
    assert_eq!(rig.shell.plan(&rig.eng.world, 0).focus, Focus::None);
    rig.draw();
    assert_eq!(rig.hit(close), None, "its nodes are gone");
}

#[test]
fn keys_spawn_close_cycle_and_quit() {
    let mut rig = Rig::new();
    assert_eq!(rig.key(Modifiers::SUPER, "return"), Handled::Yes);
    assert_eq!(rig.effects(), vec![Effect::Spawn("foot".into())]);
    let a = rig.open((300, 200));
    let b = rig.open((300, 200));
    rig.effects();
    assert_eq!(
        rig.key(
            Modifiers {
                alt: true,
                ..Modifiers::NONE
            },
            "tab"
        ),
        Handled::Yes
    );
    assert_eq!(rig.shell.focus(), Some(a));
    rig.effects();
    assert_eq!(rig.key(Modifiers::SUPER, "q"), Handled::Yes);
    assert_eq!(rig.effects(), vec![Effect::Close(a)]);
    assert_eq!(rig.key(Modifiers::SUPER_SHIFT, "e"), Handled::Yes);
    assert_eq!(rig.effects(), vec![Effect::Quit]);
    assert_eq!(
        rig.key(Modifiers::NONE, "a"),
        Handled::No,
        "typing goes to the client"
    );
    let _ = b;
}

#[test]
fn a_snapshot_restores_frames_stacking_and_focus() {
    let mut rig = Rig::new();
    let a = rig.open((300, 200));
    let b = rig.open((400, 300));
    rig.draw();
    let grab = rig.title_of(a);
    let _ = rig.click(grab, true);
    let _ = rig.send(&Event::PointerMotion {
        at: Point::new(grab.x + 70.0, grab.y + 30.0),
        hit: None,
        time_ms: 1,
        to_focus: false,
    });
    let _ = rig.click(grab, false);
    let bytes = rig.shell.snapshot();
    let windows = rig.shell.windows().to_vec();

    let mut next = FloatShell::new(Default::default(), "foot");
    let mut fx = Effects::new();
    next.restore(&mut rig.eng, &bytes, &mut fx);
    assert_eq!(next.windows(), windows.as_slice());
    assert_eq!(next.focus(), Some(a));
    assert!(fx.as_slice().contains(&Effect::Redraw));
    let _ = b;
}
