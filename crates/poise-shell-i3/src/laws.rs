//! The laws of docs/internals/LAYOUT_ENGINE.md that are about input, on random input: the hand holds
//! nothing that is gone (9), a window is hit where it is drawn (6), and a drop does the same from
//! the desktop and the overview (3).

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{LookKind, PoiseConfig};
use poise_desktop::{Camera, Shown};
use poise_input::Modifiers;
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::{
    DecorationWish, Effect, Effects, Engine, Event, Frame, Gesture, GestureKind, GesturePhase,
    Inhibitor, KeyId, KeyReading, KeyReadings, OutputInfo, Request, Shell, WindowInfo, World,
};
use poise_types::{OutputId, SurfaceId, WindowId};
use poise_wm::{TiledDrag, WmSnapshot, WmState, WorkspaceId};
use proptest::prelude::*;

use crate::ShellI3;
use crate::hold::{Owner, Why};
use crate::overview::Target;

mod cards;
mod front;
mod mouse_bindings;
mod reduced_motion;
mod sight;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const SCREEN: Rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
const SUPER: Modifiers = Modifiers {
    super_key: true,
    ..Modifiers::NONE
};
const TOGGLE: &str = "poise_overview";
const STEP: &str = "poise_workspace_switcher next";
const STEP_WINDOWS: &str = "poise_window_switcher next";
const STAY: &str = "poise_window_switcher next stay";

/// What the user can say with keys, each on one of [`KEYS`].
const COMMANDS: [&str; 36] = [
    TOGGLE,
    "workspace 1",
    "workspace 2",
    "move container to workspace 2",
    "move left",
    "move right",
    "move down",
    "focus left",
    "focus right",
    "floating toggle",
    "fullscreen toggle",
    "layout tabbed",
    "layout splitv",
    "poise_engine master-stack",
    "poise_engine dwindle",
    "poise_engine scrolling",
    "poise_engine manual",
    "resize grow width 80 px",
    "move scratchpad",
    "scratchpad show",
    "kill",
    "reload",
    "poise_engine floating",
    "poise_maximize toggle",
    "border toggle",
    "focus mode_toggle",
    STEP,
    "poise_workspace_switcher prev",
    "poise_pin",
    "poise_pin region 0.0 0.0 0.5 0.5",
    "poise_pin tuck",
    "workspace 3",
    "workspace 4",
    STEP_WINDOWS,
    "poise_window_switcher prev",
    STAY,
];
const KEYS: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
/// More than the strip around a floating window that resizes it.
const STRIP: f32 = 8.0;

pub(crate) struct Fake {
    world: World,
    scene: SceneGraph,
    surfaces: BTreeMap<WindowId, SurfaceId>,
    now: u64,
}

impl Fake {
    pub(crate) fn new() -> Self {
        Self {
            world: World::new(),
            scene: SceneGraph::new(),
            surfaces: BTreeMap::new(),
            now: 0,
        }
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
        let surfaces = |w| self.surfaces.get(&w).copied();
        let frame = Frame {
            world: &self.world,
            held: &BTreeSet::new(),
            surfaces: &surfaces,
            now_ms: self.now,
        };
        shell.draw(&frame, &mut self.scene);
    }
}

/// The shell with an engine that has a world and a scene, and nothing else.
struct Rig {
    eng: Fake,
    shell: ShellI3,
    /// The shell has the pointer to itself.
    captured: bool,
    /// The buttons that are down, and whether the shell took the press.
    down: BTreeMap<u32, bool>,
    /// The fingers of a gesture that began.
    fingers: Option<u32>,
    /// An app has a menu open.
    menu: bool,
    /// The window that a drag of its app carries.
    app_drag: Option<WindowId>,
}

impl Rig {
    fn new() -> Self {
        Self::with(LookKind::default())
    }

    fn with(look: LookKind) -> Self {
        let keys = COMMANDS.iter().zip(KEYS.chars());
        let mut config = PoiseConfig::from_sway_config(
            &keys
                .map(|(command, key)| format!("bindsym Mod4+{key} {command}\n"))
                .collect::<String>(),
        );
        assert!(
            config.parse_warnings.is_empty(),
            "{:?}",
            config.parse_warnings
        );
        config.appearance.border_width = 0.0;
        config.appearance.look = look;
        let mut rig = Self {
            eng: Fake::new(),
            shell: ShellI3::new(config, None, true),
            captured: false,
            down: BTreeMap::new(),
            fingers: None,
            menu: false,
            app_drag: None,
        };
        rig.plug_in("A", SCREEN);
        rig
    }

    fn plug_in(&mut self, name: &str, rect: Rect) {
        let output = self.eng.world.add_output(OutputInfo {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            rect,
            usable: rect,
            scale: 1.0,
            refresh_mhz: 60_000,
        });
        self.send(&Event::OutputAdded { output });
    }

    /// One event, and the frame after it.
    fn send(&mut self, event: &Event) -> bool {
        let mut fx = Effects::new();
        let handled = self.shell.event(&mut self.eng, event, &mut fx);
        self.shell.poll(&mut self.eng, &mut fx);
        let effects: Vec<_> = fx.drain().collect();
        for effect in &effects {
            match effect {
                Effect::CapturePointer => self.captured = true,
                Effect::ReleasePointer => self.captured = false,
                _ => {}
            }
        }
        self.eng.settle(&mut self.shell, &mut fx);
        // A window that is told to close does.
        for effect in effects {
            if let Effect::Close(window) = effect {
                self.close(window);
            }
        }
        handled == poise_shell::Handled::Yes
    }

    fn close(&mut self, window: WindowId) {
        if let Some(last) = self.eng.world.close_window(window) {
            let last = Box::new(last);
            self.send(&Event::WindowClosed { window, last });
        }
    }

    fn open(&mut self) -> WindowId {
        self.open_held(None)
    }

    /// An app drags a tab out: a new window, or one that is there already.
    fn drag_out(&mut self, new: bool) {
        if self.app_drag.is_some() || (new && self.eng.surfaces.len() >= 8) {
            return;
        }
        let there = self.eng.world.windows().next().map(|(w, _)| w);
        let held = (60, 10);
        let window = if new {
            Some(self.open_held(Some(held)))
        } else {
            there
        };
        self.app_drag = window;
        self.see_grab();
        if let Some(window) = window {
            let held = Point::new(held.0 as f32, held.1 as f32);
            let request = Request::Carry { held };
            self.send(&Event::Request { window, request });
        }
    }

    fn end_app_drag(&mut self, dropped: bool) {
        if let Some(window) = self.app_drag.take() {
            let request = Request::CarryEnd { dropped };
            self.send(&Event::Request { window, request });
            assert!(!self.shell.owner.is_app_drag());
            self.see_grab();
        }
    }

    fn open_held(&mut self, carried: Option<(i32, i32)>) -> WindowId {
        // Two of three leave their title bar to the look.
        let decoration = match self.eng.surfaces.len() % 3 {
            2 => DecorationWish::Client,
            _ => DecorationWish::Server,
        };
        let window = self.eng.world.open_window(WindowInfo {
            size: (400, 300),
            has_content: true,
            decoration,
            carried,
            ..WindowInfo::default()
        });
        let surface = self.eng.scene.surfaces.create_surface();
        self.eng.surfaces.insert(window, surface);
        self.send(&Event::WindowOpened { window });
        window
    }

    /// Time goes by, until nothing moves.
    fn rest(&mut self) {
        for _ in 0..4 {
            self.frame(1.0);
        }
    }

    fn frame(&mut self, secs: f32) {
        self.eng.now += (secs * 1000.0) as u64;
        self.eng.world.set_now_ms(self.eng.now);
        self.eng.scene.tick(secs);
        self.send(&Event::Frame {
            output: OutputId(1),
            time_ms: 0,
        });
    }

    fn point(&mut self, at: Point) {
        self.eng.world.set_pointer(at);
        self.send(&Event::PointerMotion {
            at,
            hit: None,
            time_ms: self.eng.now as u32,
            to_focus: false,
        });
    }

    fn button(&mut self, button: u32, pressed: bool, modifiers: Modifiers) {
        // The engine sends a button that is down no second press.
        if self.down.contains_key(&button) == pressed {
            return;
        }
        self.eng.now += 1000;
        let holds_seam = self.shell.holds_seam();
        let handled = self.send(&Event::PointerButton {
            button,
            pressed,
            at: self.eng.world.seat().pointer,
            hit: None,
            modifiers,
            time_ms: self.eng.now as u32,
            from_device: true,
        });
        if pressed {
            self.down.insert(button, handled);
        } else {
            self.down.remove(&button);
        }
        let takes_seam = self.shell.holds_seam() && !holds_seam;
        assert!(!(self.menu && takes_seam && modifiers == Modifiers::NONE));
        // As the engine does it: a click outside of a menu closes it, and so does the shell.
        self.menu &= !(pressed && handled);
        self.see_grab();
    }

    /// The client has the pointer while a button is down in it, or it has a menu open.
    fn see_grab(&mut self) {
        let grabbed =
            self.menu || self.app_drag.is_some() || self.down.values().any(|shells| !shells);
        self.eng.world.set_pointer_grabbed(grabbed);
    }

    fn key(&mut self, modifiers: Modifiers, key: &str) {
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
                time_ms: 0,
                inhibitor: Inhibitor::default(),
                from_device: true,
                held: false,
            });
        }
    }

    fn command(&mut self, command: &str) {
        let at = COMMANDS.iter().position(|c| *c == command).expect("known");
        let key = KEYS.chars().nth(at).expect("a key for each");
        self.key(SUPER, &key.to_string());
    }

    /// The modifier goes down and stays down, or comes up.
    fn hold_super(&mut self, down: bool) {
        let held = if down { SUPER } else { Modifiers::NONE };
        self.eng.world.set_modifiers(KeyId::SEAT, held);
        // The shell is told as little of a release behind the lock as it is in Poise.
        if !self.eng.world.locked() {
            self.send(&Event::ModifiersChanged);
        }
    }

    /// The overview and the two switchers are never up together, and a switcher is up only while the
    /// user holds it there, or asked it to stay, and can see it.
    fn check_modes(&self) {
        let stage = &self.shell.stage;
        if stage.shows_row() {
            assert!(stage.overview().is_none(), "one at a time");
            assert!(stage.window_switcher().is_none(), "one at a time");
        }
        if stage.window_switcher().is_some() {
            assert!(stage.overview().is_none(), "one at a time");
        }
        if stage.shows_row() || stage.window_switcher().is_some() {
            let stays = stage.window_switcher().is_some_and(|s| s.stays());
            assert!(stays || self.eng.world.modifiers(KeyId::SEAT).has(SUPER));
            assert!(!self.eng.world.locked());
        }
        if stage.shows_windows() {
            assert!(!stage.on_desktop(), "the pointer is the row's");
        }
    }

    fn gesture(&mut self, phase: GesturePhase) {
        self.eng.now += 10;
        self.send(&Event::Gesture(Gesture {
            kind: GestureKind::Swipe,
            phase,
            time_ms: self.eng.now as u32,
        }));
    }

    fn lift_fingers(&mut self, cancelled: bool) {
        if self.fingers.take().is_some() {
            self.gesture(GesturePhase::End { cancelled });
        }
    }

    /// As the engine does it: it takes the pointer and the gesture back after the shell knows.
    fn lock(&mut self, on: bool) {
        if self.eng.world.locked() == on {
            return;
        }
        self.eng.world.set_locked(on);
        self.send(&Event::LockChanged);
        if on {
            assert!(!self.captured, "the pointer is given back");
            self.down.clear();
            self.menu = false;
            self.end_app_drag(false);
            self.see_grab();
            self.lift_fingers(true);
        }
    }

    fn step(&mut self, step: &Step) {
        // Behind the lock the shell gets no input.
        let locked = self.eng.world.locked();
        match *step {
            Step::Open if self.eng.surfaces.len() < 8 => {
                self.open();
            }
            Step::Open => {}
            Step::Close(which) => {
                let windows: Vec<_> = self.eng.world.windows().map(|(w, _)| w).collect();
                if let Some(window) = windows.get(which % windows.len().max(1)) {
                    self.close(*window);
                }
            }
            Step::Lock(on) => self.lock(on),
            Step::Hold(down) => self.hold_super(down),
            Step::Screen(true) if self.eng.world.output_named("B").is_none() => {
                self.plug_in("B", SCREEN.translate(SCREEN.w, 0.0));
            }
            Step::Screen(false) => {
                if let Some(output) = self.eng.world.output_named("B")
                    && let Some(last) = self.eng.world.remove_output(output)
                {
                    self.send(&Event::OutputRemoved {
                        output,
                        last: Box::new(last),
                        disabled: false,
                    });
                }
            }
            Step::Screen(true) => {}
            _ if locked => {}
            Step::Point(x, y) => self.point(Point::new(x, y)),
            Step::Button(button, pressed, modifiers) => {
                let modifiers = if modifiers { SUPER } else { Modifiers::NONE };
                self.button(button, pressed, modifiers);
            }
            Step::Command(at) => self.command(COMMANDS[at]),
            Step::Escape => {
                self.key(Modifiers::NONE, "escape");
                self.end_app_drag(false);
            }
            Step::Fingers(down) => {
                self.lift_fingers(!down);
                if down {
                    self.fingers = Some(4);
                    self.gesture(GesturePhase::Begin { fingers: 4 });
                }
            }
            Step::Swipe(x, y) if self.fingers.is_some() => {
                self.gesture(GesturePhase::Update {
                    delta: Point::new(x, y),
                    scale: 1.0,
                    rotation: 0.0,
                });
            }
            Step::Swipe(..) => {}
            Step::Menu(open) => {
                self.menu = open;
                self.see_grab();
            }
            Step::DragOut(new) => self.drag_out(new),
            Step::DragEnd(dropped) => self.end_app_drag(dropped),
            Step::Frame => self.frame(0.02),
            Step::Rest => self.rest(),
        }
    }

    /// Law 9: what the pointer holds is there, and its button is down.
    fn check_hand(&self) {
        let owner = self.shell.owner;
        assert_eq!(self.captured, owner.captures(), "{owner:?}");
        match owner {
            Owner::Free | Owner::ClientGrab => {}
            Owner::Press { button, .. } | Owner::Seam { button, .. } => {
                assert!(self.down.contains_key(&button), "{owner:?}");
            }
            Owner::Carry(carry) => {
                assert!(carry.button.is_none_or(|b| self.down.contains_key(&b)));
                let there = self.shell.wm.window_to_node.contains_key(&carry.window);
                assert!(there, "{owner:?}");
            }
            Owner::Pin { key, button } => {
                assert!(self.down.contains_key(&button), "{owner:?}");
                assert!(self.shell.has_pin_card(key), "{owner:?}");
            }
        }
        let copy = self.shell.wm.tiled_drag().map(TiledDrag::window);
        let carried = match owner {
            Owner::Carry(carry) => Some(carry.window),
            _ => None,
        };
        assert!(copy.is_none() || copy == carried, "{owner:?}");
        assert!(!self.shell.holds_seam() || self.shell.wm.has_seams());
    }

    /// Law 6: the middle of a window that is drawn and that no other covers hits it, and so does
    /// the middle of its title bar.
    fn check_hits(&mut self) {
        let half_open = self
            .shell
            .stage
            .overview()
            .is_some_and(|o| o.progress != 1.0);
        let carries = matches!(self.shell.owner, Owner::Carry(_));
        // The row of windows lies over them, and has the pointer.
        let covered = self.shell.stage.shows_windows();
        if carries || half_open || covered || self.eng.world.locked() {
            return;
        }
        let mut bars = BTreeMap::new();
        // Each window with the part of the screen that it can be seen in.
        let places: Vec<(WindowId, Rect, Option<Rect>)> =
            if let Some(overview) = self.shell.stage.overview() {
                let tiles = overview.arranged.tiles.iter();
                tiles
                    .filter_map(|t| Some((t.target.window()?, t.rect, None)))
                    .collect()
            } else if self.shell.stage.at_rest() {
                let desktop = self.shell.current_desktop(&self.eng.world);
                bars = (desktop.placements())
                    .map(|p| (p.window, p.content.y - p.outer.y))
                    .filter(|(_, high)| *high > 0.0)
                    .collect();
                let drawn = desktop.placements().filter(|p| p.shown == Shown::Normal);
                drawn
                    .filter_map(|p| {
                        let space = desktop.space(p.space?)?;
                        let rect = space.camera().rect_to_screen(p.place());
                        let visible = space.view.is_visible();
                        visible.then_some((p.window, rect, Some(space.clip)))
                    })
                    .collect()
            } else {
                return;
            };
        let screens: Vec<Rect> = self.eng.world.outputs().map(|(_, o)| o.rect).collect();
        for (window, rect, clip) in &places {
            let at = rect.center();
            // A strip goes on past its screen, but is not drawn there.
            let covers =
                |(w, r, _): &(WindowId, Rect, _), at| w != window && r.expand(STRIP).contains(at);
            let free = |at: Point| {
                clip.is_none_or(|clip| clip.contains(at))
                    && !places.iter().any(|p| covers(p, at))
                    && screens.iter().any(|s| s.contains(at))
                    && !self.shell.is_on_pin(&self.eng.scene, at)
            };
            if free(at) {
                let hit = match self.shell.stage.overview() {
                    Some(overview) => overview.at(&self.eng.scene, at).and_then(Target::window),
                    // Also by the title that a look draws around a small one.
                    None => self.shell.window_at(&self.eng.scene, at),
                };
                assert_eq!(hit, Some(*window), "{places:?}");
            }
            let Some(high) = bars.get(window) else {
                continue;
            };
            let at = Point::new(at.x, rect.y + high * 0.5);
            if free(at) {
                let on = self.shell.window_at(&self.eng.scene, at);
                assert_eq!(on, Some(*window), "its title bar: {places:?}");
                let below = poise_input::hit_test(&self.eng.scene, at);
                assert!(below.is_none(), "nothing falls through");
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Step {
    Open,
    Close(usize),
    Point(f32, f32),
    Button(u32, bool, bool),
    Command(usize),
    Escape,
    Fingers(bool),
    Swipe(f32, f32),
    Lock(bool),
    Screen(bool),
    Menu(bool),
    /// An app drags a new window, or else one that is there.
    DragOut(bool),
    /// That ends, with a drop or without.
    DragEnd(bool),
    /// The modifier of the switcher.
    Hold(bool),
    /// One frame: what moves is on its way.
    Frame,
    Rest,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let button = || prop_oneof![4 => Just(LEFT), 2 => Just(RIGHT)];
    // Also right on the edge between two halves.
    let point = || {
        prop_oneof![
            3 => (0.0f32..1300.0, 0.0f32..720.0).prop_map(|(x, y)| Step::Point(x, y)),
            1 => (100.0f32..620.0).prop_map(|y| Step::Point(640.0, y)),
        ]
    };
    let one = prop_oneof![
        2 => Just(Step::Open),
        1 => (0usize..8).prop_map(Step::Close),
        8 => point(),
        8 => (button(), any::<bool>(), any::<bool>()).prop_map(|(b, p, m)| Step::Button(b, p, m)),
        5 => (0..COMMANDS.len()).prop_map(Step::Command),
        3 => Just(Step::Command(0)),
        1 => Just(Step::Escape),
        3 => any::<bool>().prop_map(Step::Fingers),
        5 => (-900.0f32..900.0, -40.0f32..40.0).prop_map(|(x, y)| Step::Swipe(x, y)),
        1 => (-40.0f32..40.0, -400.0f32..400.0).prop_map(|(x, y)| Step::Swipe(x, y)),
        1 => any::<bool>().prop_map(Step::Lock),
        1 => any::<bool>().prop_map(Step::Screen),
        1 => any::<bool>().prop_map(Step::Menu),
        1 => any::<bool>().prop_map(Step::Hold),
        1 => any::<bool>().prop_map(Step::DragOut),
        1 => any::<bool>().prop_map(Step::DragEnd),
        2 => Just(Step::Frame),
        2 => Just(Step::Rest),
    ];
    // What one meets seldom by single steps: a hold that begins and goes on, a swipe, and the
    // overview on its way back.
    let hold = (point(), button(), any::<bool>(), point())
        .prop_map(|(from, b, m, to)| vec![from, Step::Button(b, true, m), to]);
    // The one with the focus floats, and is taken near its middle, if that is on the screen.
    let dragged = (any::<bool>(), point(), point())
        .prop_map(|(new, from, to)| vec![from, Step::DragOut(new), to]);
    let float = (400.0f32..1100.0, button(), point()).prop_map(|(x, b, to)| {
        let floats = COMMANDS.iter().position(|c| *c == "floating toggle");
        let from = Step::Point(x, 360.0);
        vec![
            Step::Command(floats.expect("known")),
            from,
            Step::Button(b, true, true),
            to,
        ]
    });
    let swipe = (-900.0f32..900.0).prop_map(|x| {
        vec![
            Step::Fingers(false),
            Step::Fingers(true),
            Step::Swipe(x, 0.0),
        ]
    });
    let there_and_back = Just(vec![
        Step::Command(0),
        Step::Rest,
        Step::Command(0),
        Step::Frame,
    ]);
    let command =
        |name: &str| Step::Command(COMMANDS.iter().position(|c| *c == name).expect("known"));
    // The switcher comes up, also over the overview on its way in or out, and stays.
    let switcher = (any::<[bool; 3]>()).prop_map(move |[overview, moves, windows]| {
        let mut steps = vec![Step::Hold(true)];
        steps.extend(overview.then(|| command(TOGGLE)));
        steps.extend(moves.then_some(Step::Frame));
        steps.push(command(if windows { STEP_WINDOWS } else { STEP }));
        steps
    });
    let some = prop_oneof![
        2 => switcher,
        8 => one.prop_map(|step| vec![step]),
        2 => hold,
        1 => float,
        1 => dragged,
        1 => swipe,
        1 => there_and_back,
    ];
    prop::collection::vec(some, 1..40).prop_map(|steps| steps.concat())
}

/// Each window with its workspace and its place there.
type Places = Vec<(WindowId, WorkspaceId, Rect)>;

fn places(wm: &WmState) -> Places {
    let place = |(w, n): (&WindowId, &poise_wm::NodeId)| {
        (*w, wm.containers[n].workspace, wm.containers[n].rect)
    };
    wm.window_to_node.iter().map(place).collect()
}

/// The edge between tiles that the pointer has: the places and how much there was to undo when it
/// was taken.
#[derive(Default)]
enum Resize {
    #[default]
    None,
    Since(Places, usize),
    /// Something else changed the layout meanwhile.
    Mixed,
}

impl Resize {
    /// Law 9: a resize that ends is one step to undo, or none when it is given back or did nothing.
    fn check(&mut self, rig: &Rig, step: &Step) {
        let wm = &rig.shell.wm;
        let holds = rig.shell.holds_seam();
        let layout_kept = match step {
            Step::Command(at) => COMMANDS[*at] == TOGGLE,
            Step::Open | Step::Close(_) | Step::Screen(_) => false,
            // An app's window comes, goes or moves with its drag.
            Step::DragOut(_) | Step::DragEnd(_) => false,
            _ => true,
        };
        let next = match self {
            _ if !layout_kept => {
                if holds {
                    Self::Mixed
                } else {
                    Self::None
                }
            }
            // Holding a strip still is no change.
            Self::None if holds => Self::Since(places(wm), wm.history.undo_depth()),
            Self::Since(before, depth) if !holds => {
                let given_back = matches!(step, Step::Escape | Step::Lock(_));
                let changed = *before != places(wm);
                assert!(!(given_back && changed), "given back");
                let steps = wm.history.undo_depth() - *depth;
                assert!(steps == 1 || (steps == 0 && !changed), "one step to undo");
                if changed {
                    let mut wm = wm.clone();
                    wm.undo();
                    assert_eq!(*before, places(&wm), "undone");
                }
                Self::None
            }
            Self::Mixed if !holds => Self::None,
            Self::None | Self::Since(..) | Self::Mixed => return,
        };
        *self = next;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_hand_holds_what_is_there_and_hits_what_is_drawn(
        steps in steps(),
        look in prop_oneof![3 => Just(LookKind::Edge), 1 => Just(LookKind::Retro)],
    ) {
        let mut rig = Rig::with(look);
        for _ in 0..3 {
            rig.open();
        }
        rig.rest();
        let mut resize = Resize::default();
        for step in &steps {
            rig.step(step);
            rig.check_hand();
            rig.check_modes();
            resize.check(&rig, step);
            if matches!(step, Step::Rest) {
                rig.check_hits();
            }
        }
        rig.menu = false;
        rig.end_app_drag(true);
        rig.see_grab();
        // Everything is let go: nothing is held, and the desktop is as the WM has it.
        rig.lock(false);
        rig.lift_fingers(false);
        for button in [LEFT, RIGHT] {
            rig.button(button, false, Modifiers::NONE);
        }
        rig.hold_super(false);
        prop_assert!(!rig.shell.stage.shows_row());
        if let Some(switcher) = rig.shell.stage.window_switcher() {
            prop_assert!(switcher.stays());
            rig.key(Modifiers::NONE, "escape");
            prop_assert!(rig.shell.stage.window_switcher().is_none());
        }
        if !rig.shell.stage.on_desktop() {
            rig.command(TOGGLE);
        }
        rig.rest();
        rig.check_hand();
        let owner = rig.shell.owner;
        let menu_drag = matches!(owner, Owner::Carry(c) if c.button.is_none() && !c.by_app);
        prop_assert!(matches!(owner, Owner::Free) || menu_drag, "{:?}", owner);
        prop_assert!(rig.shell.stage.at_rest());
        rig.check_hits();
    }

    /// Law 3.
    #[test]
    fn a_drop_does_the_same_from_the_desktop_and_the_overview(
        commands in prop::collection::vec((4usize..18).prop_filter("no float or fullscreen",
            |c| !matches!(COMMANDS[*c], "floating toggle" | "fullscreen toggle")), 0..8),
        windows in 2usize..6,
        which in any::<prop::sample::Index>(),
        (x, y) in (0.02f32..0.98, 0.02f32..0.98),
    ) {
        let to = Point::new(SCREEN.w * x, SCREEN.h * y);
        let desk = || {
            let mut rig = Rig::new();
            // The pointer on its way to a window would scroll a strip.
            // Also after a reload.
            for config in [&mut rig.shell.file, &mut rig.shell.config] {
                config.focus_follows_mouse = poise_config::FocusFollowsMouse::No;
            }
            for at in 0..windows {
                rig.open();
                if let Some(command) = commands.get(at) {
                    rig.command(COMMANDS[*command]);
                }
            }
            for command in commands.iter().skip(windows) {
                rig.command(COMMANDS[*command]);
            }
            rig.rest();
            rig
        };
        let mut plain = desk();
        let in_sight: Vec<(WindowId, Rect)> = {
            let desktop = plain.shell.current_desktop(&plain.eng.world);
            let shown = desktop.placements().filter(|p| p.shown == Shown::Normal);
            shown
                .filter_map(|p| {
                    let camera = desktop.space(p.space?)?.camera();
                    Some((p.window, camera.rect_to_screen(p.place())))
                })
                .filter(|(_, r)| SCREEN.contains(r.center()))
                .collect()
        };
        prop_assume!(!in_sight.is_empty());
        let (window, from) = *which.get(&in_sight);
        let start = from.center();
        // Else it is a click, sooner in the smaller picture.
        prop_assume!((to.x - start.x).hypot(to.y - start.y) > 40.0);
        plain.point(start);
        plain.button(LEFT, true, SUPER);
        plain.point(to);
        let target = |rig: &Rig| {
            let landing = rig.shell.wm.tiled_drag().and_then(TiledDrag::landing);
            landing.map(|(target, _)| *target)
        };
        prop_assert_eq!(plain.shell.wm.tiled_drag().map(TiledDrag::window), Some(window));
        let on_desktop = target(&plain);
        plain.button(LEFT, false, Modifiers::NONE);

        let mut pictures = desk();
        pictures.command(TOGGLE);
        pictures.rest();
        // The same point next to the same windows.
        let overview = pictures.shell.stage.overview().expect("open");
        let mut tiles = overview.arranged.tiles.iter();
        let tile = tiles.find(|t| t.target.window() == Some(window)).expect("its tile").rect;
        let camera = Camera::showing(from, tile, from.center());
        pictures.point(camera.to_screen(start));
        pictures.button(LEFT, true, Modifiers::NONE);
        pictures.point(camera.to_screen(to));
        prop_assert_eq!(pictures.shell.wm.tiled_drag().map(TiledDrag::window), Some(window));
        let in_overview = target(&pictures);
        pictures.button(LEFT, false, Modifiers::NONE);
        prop_assert_eq!(on_desktop, in_overview);
        prop_assert_eq!(places(&plain.shell.wm), places(&pictures.shell.wm));
    }
}

/// Each reason to end each thing that the pointer can hold, as the table in [`crate::hold`] has it.
#[test]
fn every_hold_ends_as_the_table_says() {
    let held = |what: &str| {
        let mut rig = Rig::new();
        rig.open();
        rig.open();
        rig.rest();
        match what {
            "seam" => {
                rig.point(Point::new(640.0, 300.0));
                rig.button(LEFT, true, Modifiers::NONE);
                rig.point(Point::new(700.0, 300.0));
                assert!(rig.shell.holds_seam());
            }
            "tile" => {
                rig.point(Point::new(200.0, 300.0));
                rig.button(LEFT, true, SUPER);
                rig.point(Point::new(900.0, 300.0));
                assert!(rig.shell.wm.tiled_drag().is_some());
            }
            "press" => {
                rig.point(Point::new(200.0, 300.0));
                rig.button(LEFT, true, SUPER);
            }
            _ => unreachable!(),
        }
        rig
    };
    let goes_on = |what: &str, why: Why| {
        let mut rig = held(what);
        let before = WmSnapshot::capture(&rig.shell.wm);
        rig.shell.end_hold(&mut rig.eng, why, &mut Effects::new());
        let same = before.structural_eq(&WmSnapshot::capture(&rig.shell.wm));
        let on = match rig.shell.owner {
            Owner::Press { on, .. } => on != crate::hold::On::Nothing,
            owner => !owner.is_free(),
        };
        (on, same)
    };
    use Why::{Desktop, Escape, Gone, Lock, Pictures, Swipe, Up};
    for (what, keeps, changes) in [
        ("tile", &[Swipe, Pictures, Desktop][..], &[Up][..]),
        ("press", &[Swipe, Desktop], &[]),
        ("seam", &[], &[Escape, Lock]),
    ] {
        for why in [Up, Escape, Lock, Gone, Swipe, Pictures, Desktop] {
            let (on, same) = goes_on(what, why);
            assert_eq!(on, keeps.contains(&why), "{what}: {why:?}");
            // An edge moved already: to give it back is the change.
            assert_eq!(same, !changes.contains(&why), "{what}: {why:?}");
        }
    }
}

/// Only the stage, the overview and the answers over IPC know that there is an overview. The rest
/// asks the stage whether the desktop is shown. The switchers are parts of the stage too: their words
/// are those below a picture.
#[test]
fn only_the_stage_knows_of_the_overview() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut read = 0;
    for file in std::fs::read_dir(src).expect("the sources") {
        let path = file.expect("a file").path();
        let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
        let knows = [
            "overview.rs",
            "switcher.rs",
            "window_row.rs",
            "stage.rs",
            "laws.rs",
            "sockets.rs",
            "lib.rs",
        ]
        .contains(&name);
        if knows || path.is_dir() {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("text");
        let code = text.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
        // The name of a field that agents read.
        let code = code.replace("\"overview_active\"", "").to_lowercase();
        assert!(!code.contains("overview"), "{name}");
        read += 1;
    }
    assert!(read > 10);
}

/// What random input meets too seldom, each once.
mod cases {
    use super::*;

    fn two() -> Rig {
        let mut rig = Rig::new();
        rig.open();
        rig.open();
        rig.rest();
        rig
    }

    /// Letting go where one started goes nowhere, and the window has the keyboard again at once.
    #[test]
    fn the_window_switcher_gives_the_keyboard_back() {
        let mut rig = two();
        let there = rig.shell.wm.focused_window().expect("a window");
        let focus = |rig: &mut Rig| rig.shell.plan(&rig.eng.world, rig.eng.now).focus;
        for step in ["focus left", "focus right"] {
            rig.rest();
            rig.command(step);
        }
        rig.rest();
        rig.hold_super(true);
        rig.command(STEP_WINDOWS);
        assert_eq!(focus(&mut rig), poise_shell::Focus::None);
        rig.command("poise_window_switcher prev");
        rig.eng.world.set_modifiers(KeyId::SEAT, Modifiers::NONE);
        let mut fx = Effects::new();
        let _ = (rig.shell).event(&mut rig.eng, &Event::ModifiersChanged, &mut fx);
        assert!(fx.drain().any(|effect| matches!(effect, Effect::Redraw)));
        assert_eq!(focus(&mut rig), poise_shell::Focus::Window(there));
    }

    /// The overview closed, and everything is still on its way back: the edge that is held then
    /// stays held.
    #[test]
    fn an_edge_can_be_held_while_the_workspaces_settle() {
        let mut rig = two();
        rig.command(TOGGLE);
        rig.rest();
        rig.command(TOGGLE);
        assert!(rig.shell.stage.on_desktop() && !rig.shell.stage.at_rest());
        let before = places(&rig.shell.wm);
        rig.point(Point::new(200.0, 300.0));
        rig.button(RIGHT, true, SUPER);
        assert!(rig.shell.holds_seam());
        rig.point(Point::new(300.0, 300.0));
        rig.check_hand();
        assert_ne!(before, places(&rig.shell.wm), "it goes along");
        rig.button(RIGHT, false, SUPER);
        rig.shell.wm.undo();
        assert_eq!(before, places(&rig.shell.wm));
    }

    /// A menu that opens under a still pointer has it at once, also above an edge between tiles.
    /// Fingers that scrolled an app go up with the keys of the zoom down: the app hears that they
    /// did, or it scrolls on.
    #[test]
    fn the_end_of_a_scroll_reaches_the_app_whatever_keys_are_down() {
        let mut rig = two();
        let keys = rig.shell.config.zoom_keys().expect("zoom keys");
        let at = Point::new(300.0, 300.0);
        let mut turn = |vertical| {
            rig.send(&Event::PointerAxis {
                axis: poise_shell::Axis {
                    vertical,
                    source: poise_shell::ScrollSource::Finger,
                    ..poise_shell::Axis::default()
                },
                at,
                hit: None,
                modifiers: keys,
                time_ms: 0,
            })
        };
        assert!(turn(5.0), "this zooms");
        assert!(!turn(0.0), "this is for the app");
    }

    #[test]
    fn an_edge_below_a_new_menu_is_not_taken() {
        let mut rig = two();
        rig.point(Point::new(640.0, 300.0));
        assert!(rig.shell.wm.seam_axes().is_some());
        rig.eng.world.set_pointer_grabbed(true);
        let handled = rig.send(&Event::PointerButton {
            button: LEFT,
            pressed: true,
            at: Point::new(640.0, 300.0),
            hit: None,
            modifiers: Modifiers::NONE,
            time_ms: 0,
            from_device: true,
        });
        assert!(!handled && !rig.shell.holds_seam());
    }

    /// `move left` does nothing while the mark is on the empty place, and the mark stays there.
    #[test]
    fn a_move_without_a_marked_window_leaves_the_mark() {
        let mut rig = two();
        rig.command(TOGGLE);
        rig.rest();
        let marked = |rig: &Rig| rig.shell.stage.overview().expect("open").marked;
        let place = rig
            .shell
            .stage
            .overview()
            .expect("open")
            .arranged
            .new_places[0]
            .rect;
        rig.point(place.center());
        assert!(matches!(marked(&rig), Some(Target::NewWorkspace(_))));
        let before = marked(&rig);
        rig.command("move left");
        rig.rest();
        assert_eq!(marked(&rig), before);
    }

    /// The pointer on its way over the titles of a group changes nothing in it, as in sway.
    #[test]
    fn the_pointer_over_a_hidden_tab_does_not_show_it() {
        for look in [LookKind::Edge, LookKind::Retro] {
            let mut rig = Rig::with(look);
            rig.open();
            rig.command("layout tabbed");
            rig.open();
            rig.rest();
            let focused = rig.shell.wm.focused_window();
            let bars = rig.shell.wm.visible_tab_bars();
            rig.point(Point::new(640.0, 400.0));
            for tab in &bars[0].tabs {
                rig.point(tab.rect.center());
                assert_eq!(rig.shell.wm.focused_window(), focused, "{look:?}");
            }
        }
    }
}
