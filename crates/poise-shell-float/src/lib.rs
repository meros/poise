//! A small floating shell on Poise's engine: the second shell that the tests run
//! (`docs/internals/ENGINE_AND_SHELL.md`).
//!
//! It knows contract 1 and nothing else: no `poise-wm`, no `poise-desktop`, no look of the i3
//! shell. Windows float where they open, cascaded; a click focuses and raises one; its title bar
//! drags it and its close box closes it. `Super+Return` starts the terminal, `Super+Q` closes
//! the focused window, `Alt+Tab` cycles, `Super+Shift+E` ends the session. Its look ([`look`])
//! draws a flat background, title bars, close boxes, a one-pixel border and the windows.
//!
//! What it proves: a second shell runs on the engine, with lock and live switch still working,
//! because those are the engine's.

pub mod look;

use std::any::Any;

use poise_math::{Point, Rect, Size};
use poise_scene::{SceneGraph, SceneNodeId};
use poise_shell::{
    Decoration, Drawn, Effect, Effects, Engine, EngineConfig, Event, Focus, Frame, Handled,
    HitTarget, Modifiers, Plan, Request, Shell, SizeRule, WindowPlan, WindowStates, World,
};
use poise_types::{OutputId, WindowId};
use serde::{Deserialize, Serialize};

pub use look::{BORDER, TITLE_HEIGHT};

/// The size of a window whose client has not chosen one.
const DEFAULT_SIZE: Size = Size::new(640.0, 400.0);
/// How far each new window opens from the one before.
const CASCADE: f32 = 32.0;
/// The evdev code of the left button.
const BTN_LEFT: u32 = 0x110;

/// A part of a window's frame, as its hit tag says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Title,
    Close,
}

impl Part {
    /// The hit tag of this part of `window`.
    #[must_use]
    pub const fn tag(self, window: WindowId) -> u64 {
        window.raw() * 4
            + match self {
                Self::Title => 0,
                Self::Close => 1,
            }
    }

    /// The window and part a hit tag names.
    #[must_use]
    pub const fn from_tag(tag: u64) -> Option<(WindowId, Self)> {
        let part = match tag % 4 {
            0 => Self::Title,
            1 => Self::Close,
            _ => return None,
        };
        Some((WindowId(tag / 4), part))
    }
}

/// One window: where its frame is, title bar and border included.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    pub window: WindowId,
    pub frame: Rect,
}

impl Placed {
    /// Where the client's content goes inside the frame.
    #[must_use]
    pub fn content(&self) -> Rect {
        content_of(self.frame)
    }
}

/// The content rect inside a frame.
#[must_use]
pub fn content_of(frame: Rect) -> Rect {
    Rect::new(
        frame.x + BORDER,
        frame.y + BORDER + TITLE_HEIGHT,
        (frame.w - 2.0 * BORDER).max(1.0),
        (frame.h - 2.0 * BORDER - TITLE_HEIGHT).max(1.0),
    )
}

/// The frame around a content size, with its top-left corner at `at`.
#[must_use]
pub fn frame_around(at: Point, content: Size) -> Rect {
    Rect::new(
        at.x,
        at.y,
        content.w + 2.0 * BORDER,
        content.h + 2.0 * BORDER + TITLE_HEIGHT,
    )
}

/// A title bar held by the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    window: WindowId,
    /// The pointer's offset from the frame's top-left corner.
    grab: Point,
}

/// What a snapshot holds: the frames bottom to top, and the focus. Under one key of its own,
/// beside the engine's keys of the host's snapshot.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Snapshot {
    #[serde(default)]
    float: Saved,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    windows: Vec<Placed>,
    focus: Option<WindowId>,
}

/// The floating shell.
pub struct FloatShell {
    config: EngineConfig,
    terminal: String,
    /// Bottom to top.
    windows: Vec<Placed>,
    focus: Option<WindowId>,
    drag: Option<Drag>,
    opened: u32,
    plan: Plan,
    plan_stale: bool,
    look: look::FloatLook,
}

impl FloatShell {
    /// Makes a floating shell with `config` and `terminal` in each Poise process.
    #[must_use]
    pub fn factory(config: EngineConfig, terminal: impl Into<String>) -> poise_shell::ShellFactory {
        let terminal = terminal.into();
        poise_shell::ShellFactory::new(move |_| {
            Box::new(Self::new(config.clone(), terminal.clone()))
        })
    }

    /// A shell that hands the engine `config` and starts `terminal` on `Super+Return`.
    #[must_use]
    pub fn new(config: EngineConfig, terminal: impl Into<String>) -> Self {
        Self {
            config,
            terminal: terminal.into(),
            windows: Vec::new(),
            focus: None,
            drag: None,
            opened: 0,
            plan: Plan::default(),
            plan_stale: true,
            look: look::FloatLook::default(),
        }
    }

    /// The windows, bottom to top.
    #[must_use]
    pub fn windows(&self) -> &[Placed] {
        &self.windows
    }

    #[must_use]
    pub const fn focus(&self) -> Option<WindowId> {
        self.focus
    }

    fn index(&self, window: WindowId) -> Option<usize> {
        self.windows.iter().position(|p| p.window == window)
    }

    fn changed(&mut self, fx: &mut Effects) {
        self.plan_stale = true;
        self.look.invalidate();
        fx.push(Effect::Redraw);
    }

    /// Focus `window` and put it on top.
    fn raise(&mut self, window: WindowId, fx: &mut Effects) {
        let Some(i) = self.index(window) else { return };
        let placed = self.windows.remove(i);
        self.windows.push(placed);
        self.focus = Some(window);
        self.changed(fx);
    }

    /// Alt+Tab: raise the bottom window. Pressed again and again, it goes through them all.
    fn cycle(&mut self, fx: &mut Effects) {
        if self.windows.len() > 1 {
            let bottom = self.windows[0].window;
            self.raise(bottom, fx);
        }
    }

    fn place(&mut self, world: &World, window: WindowId) -> Placed {
        let area = world
            .seat()
            .focused_output
            .and_then(|o| world.output(o))
            .or_else(|| world.outputs().next().map(|(_, o)| o))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect);
        let content = world
            .window(window)
            .map(|w| w.size)
            .filter(|&(w, h)| w > 0 && h > 0)
            .map_or(DEFAULT_SIZE, |(w, h)| Size::new(w as f32, h as f32));
        let content = Size::new(
            content.w.min(area.w - 2.0 * BORDER),
            content.h.min(area.h - 2.0 * BORDER - TITLE_HEIGHT),
        );
        let step = (self.opened % 8) as f32 * CASCADE;
        self.opened += 1;
        let at = Point::new(area.x + CASCADE + step, area.y + CASCADE + step);
        Placed {
            window,
            frame: frame_around(at, content),
        }
    }

    fn open(&mut self, world: &World, window: WindowId, fx: &mut Effects) {
        if self.index(window).is_none() {
            let placed = self.place(world, window);
            self.windows.push(placed);
        }
        self.raise(window, fx);
    }

    fn close(&mut self, window: WindowId, fx: &mut Effects) {
        let Some(i) = self.index(window) else { return };
        self.windows.remove(i);
        if self.drag.is_some_and(|d| d.window == window) {
            self.drag = None;
            fx.push(Effect::ReleasePointer);
        }
        if self.focus == Some(window) {
            self.focus = self.windows.last().map(|p| p.window);
        }
        self.changed(fx);
    }

    fn key(
        &mut self,
        readings: &poise_shell::KeyReadings,
        pressed: bool,
        fx: &mut Effects,
    ) -> Handled {
        let alt = Modifiers {
            alt: true,
            ..Modifiers::NONE
        };
        let effect = if readings.matches(Modifiers::SUPER, "return") {
            Some(Effect::Spawn(self.terminal.clone()))
        } else if readings.matches(Modifiers::SUPER, "q") {
            self.focus.map(Effect::Close)
        } else if readings.matches(Modifiers::SUPER_SHIFT, "e") {
            Some(Effect::Quit)
        } else if readings.matches(alt, "tab") {
            if pressed {
                self.cycle(fx);
            }
            return Handled::Yes;
        } else {
            return Handled::No;
        };
        if pressed && let Some(effect) = effect {
            fx.push(effect);
        }
        Handled::Yes
    }

    fn button(
        &mut self,
        button: u32,
        pressed: bool,
        at: Point,
        hit: Option<HitTarget>,
        fx: &mut Effects,
    ) -> Handled {
        if !pressed {
            if self.drag.take().is_some() {
                fx.push(Effect::ReleasePointer);
                return Handled::Yes;
            }
            return Handled::No;
        }
        match hit {
            Some(HitTarget::Shell(tag)) => {
                let Some((window, part)) = Part::from_tag(tag) else {
                    return Handled::Yes;
                };
                match part {
                    Part::Close => fx.push(Effect::Close(window)),
                    Part::Title => {
                        self.raise(window, fx);
                        if button == BTN_LEFT
                            && let Some(i) = self.index(window)
                        {
                            let frame = self.windows[i].frame;
                            self.drag = Some(Drag {
                                window,
                                grab: Point::new(at.x - frame.x, at.y - frame.y),
                            });
                            fx.push(Effect::CapturePointer);
                        }
                    }
                }
                Handled::Yes
            }
            Some(HitTarget::Window(window)) => {
                if self.focus != Some(window)
                    || self.windows.last().map(|p| p.window) != Some(window)
                {
                    self.raise(window, fx);
                }
                Handled::No
            }
            Some(HitTarget::Layer) | None => Handled::No,
        }
    }

    fn motion(&mut self, at: Point, fx: &mut Effects) -> Handled {
        let Some(drag) = self.drag else {
            return Handled::No;
        };
        if let Some(i) = self.index(drag.window) {
            let frame = &mut self.windows[i].frame;
            frame.x = at.x - drag.grab.x;
            frame.y = at.y - drag.grab.y;
            self.look.invalidate();
            fx.push(Effect::Redraw);
        }
        Handled::Yes
    }

    fn request(&mut self, eng: &dyn Engine, window: WindowId, request: Request, fx: &mut Effects) {
        match request {
            Request::Activate { by_user: true } => self.raise(window, fx),
            Request::Move => {
                if let Some(i) = self.index(window) {
                    let at = eng.world().seat().pointer;
                    let frame = self.windows[i].frame;
                    self.raise(window, fx);
                    self.drag = Some(Drag {
                        window,
                        grab: Point::new(at.x - frame.x, at.y - frame.y),
                    });
                    fx.push(Effect::CapturePointer);
                }
            }
            // A floating fixture: no fullscreen, maximise or minimise. The engine still answers
            // the client with a configure from the plan.
            _ => self.plan_stale = true,
        }
    }

    /// Windows of a removed output go to the first output that is left.
    fn output_removed(&mut self, world: &World, fx: &mut Effects) {
        let Some(area) = world.outputs().next().map(|(_, o)| o.rect) else {
            return;
        };
        for placed in &mut self.windows {
            let inside = world
                .outputs()
                .any(|(_, o)| o.rect.contains(Point::new(placed.frame.x, placed.frame.y)));
            if !inside {
                placed.frame.x = area.x + CASCADE;
                placed.frame.y = area.y + CASCADE;
            }
        }
        self.changed(fx);
    }

    fn output_of(world: &World, frame: Rect) -> Option<OutputId> {
        let center = Point::new(frame.x + frame.w / 2.0, frame.y + frame.h / 2.0);
        world
            .outputs()
            .find(|(_, o)| o.rect.contains(center))
            .or_else(|| world.outputs().next())
            .map(|(id, _)| id)
    }
}

impl Shell for FloatShell {
    fn engine_config(&self) -> &EngineConfig {
        &self.config
    }

    fn start(&mut self, _eng: &mut dyn Engine, fx: &mut Effects) {
        self.changed(fx);
    }

    fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled {
        match ev {
            Event::WindowOpened { window } | Event::WindowReturned { window } => {
                self.open(eng.world(), *window, fx);
            }
            Event::WindowClosed { window, .. } => self.close(*window, fx),
            Event::WindowChanged { changes, .. } => {
                if changes.has_content || changes.title {
                    self.look.invalidate();
                    fx.push(Effect::Redraw);
                }
            }
            Event::Request { window, request } => self.request(eng, *window, *request, fx),
            Event::OutputAdded { .. } | Event::OutputChanged { .. } => self.changed(fx),
            Event::OutputRemoved { .. } => self.output_removed(eng.world(), fx),
            Event::Key {
                readings, pressed, ..
            } => return self.key(readings, *pressed, fx),
            Event::PointerButton {
                button,
                pressed,
                at,
                hit,
                ..
            } => return self.button(*button, *pressed, *at, *hit, fx),
            Event::PointerMotion { at, .. } => return self.motion(*at, fx),
            Event::LockChanged => self.changed(fx),
            Event::Restored => {
                let world = eng.world();
                self.windows.retain(|p| world.window(p.window).is_some());
                if self.focus.is_some_and(|f| self.index(f).is_none()) {
                    self.focus = self.windows.last().map(|p| p.window);
                }
                self.changed(fx);
            }
            _ => {}
        }
        Handled::No
    }

    fn plan(&mut self, world: &World, _now_ms: u64) -> &Plan {
        if self.plan_stale {
            self.plan_stale = false;
            self.plan.windows.clear();
            for placed in &self.windows {
                let content = placed.content();
                self.plan.windows.insert(
                    placed.window,
                    WindowPlan {
                        size: SizeRule::Exact(Size::new(content.w, content.h)),
                        output: Self::output_of(world, placed.frame),
                        states: WindowStates {
                            activated: self.focus == Some(placed.window),
                            ..WindowStates::default()
                        },
                        decoration: Decoration::Server,
                        live: true,
                        serial: 0,
                        frame: placed.frame,
                        shown_scale: 1.0,
                        private: Default::default(),
                        keeps_awake: false,
                    },
                );
            }
            self.plan.focus = self.focus.map_or(Focus::None, Focus::Window);
        }
        self.plan.dragging = self.drag.is_some();
        &self.plan
    }

    fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool {
        self.look.draw(frame, &self.windows, self.focus, scene)
    }

    fn drawn(&self, _scene: &SceneGraph, _now_ms: u64) -> Drawn {
        Drawn::default()
    }

    fn surface_facts(&self, _scene: &SceneGraph) -> u64 {
        self.look.revision()
    }

    fn anchor(&self, window: WindowId) -> Option<SceneNodeId> {
        self.look.anchors().get(&window).copied()
    }

    fn snapshot(&self) -> Vec<u8> {
        serde_json::to_vec(&Snapshot {
            float: Saved {
                windows: self.windows.clone(),
                focus: self.focus,
            },
        })
        .unwrap_or_default()
    }

    /// The windows of the last session keep their places: they come back one by one
    /// (`Event::WindowReturned`), and those that did not are dropped at `Event::Restored`.
    fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects) {
        let saved = serde_json::from_slice::<Snapshot>(bytes)
            .unwrap_or_default()
            .float;
        let world = eng.world();
        // Windows that are open already (a restore without a host in tests) stay.
        let open: Vec<Placed> = std::mem::take(&mut self.windows);
        self.windows = saved.windows;
        for placed in open {
            if self.index(placed.window).is_none() && world.window(placed.window).is_some() {
                self.windows.push(placed);
            }
        }
        self.focus = saved
            .focus
            .or_else(|| self.windows.last().map(|p| p.window));
        self.changed(fx);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests;
