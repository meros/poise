//! The pointer, as the shell sees it before any client: presses on the parts the look drew
//! (title bars, resize borders, tab slots, the system-menu box), the system menu, the hover of a
//! tab slot, and the wheel over a tab bar.
//!
//! Hits use the scene as last drawn, which is what the user saw. The shell decides and returns
//! [`ShellAction`]s; the engine runs them, because it still owns the WM and drags until step 8.

use poise_config::InputConfig;
use poise_desktop::{ItemKey, Part, ResizeEdge, window_of_frame};
use poise_input::SceneHit;
use poise_look_edge::SceneReconciler;
use poise_look_retro::Target;
use poise_math::Point;
use poise_scene::SceneGraph;
use poise_shell::CursorShape;
use poise_types::{Wallpaper, WindowId};
use poise_wm::{NodeId, WmCommand, WmEvent};

use crate::ShellI3;
use crate::system_menu::OpenMenu;

/// Two presses on the same part within this long are a double click.
pub(crate) const DOUBLE_CLICK_MS: u64 = 400;
/// The second click of a double click is at most this far from the first.
pub(crate) const DOUBLE_CLICK_PX: f32 = 4.0;
/// How far the wheel turns over a tab bar before the next tab is active.
const TAB_SCROLL_THRESHOLD: f64 = 10.0;

const BTN_LEFT: u32 = 0x110;
const BTN_MIDDLE: u32 = 0x112;

/// What the engine does for the shell after an input event or a mode change.
#[derive(Debug, Clone, PartialEq)]
pub enum ShellAction {
    /// Apply a WM command and handle what it changed.
    Wm(WmCommand),
    /// Focus a window, then drag it when it floats: move it (`edge: None`) or resize it from an
    /// edge. The drag follows the pointer until a button is released.
    FocusAndDrag {
        window: WindowId,
        edge: Option<DragEdges>,
    },
    /// Draw again: something the look shows for the shell changed.
    Redraw,
    /// Dismiss the popups that hold a grab, as for a click outside them: an overlay of the
    /// shell took the screen.
    DismissPopups,
    /// Tell the AI clients about a change of the shell's.
    Notify(Notice),
    /// Apply WM commands in order and handle what they changed together. Failures are logged;
    /// with `stop_at_list_end`, one that ends a command list stops it, as a binding's
    /// `cmd1; cmd2` does in sway.
    WmList {
        commands: Vec<WmCommand>,
        stop_at_list_end: bool,
    },
    /// Handle what the shell changed in the WM itself.
    WmEvents(Vec<WmEvent>),
    /// Start a command with the session's environment.
    Spawn(String),
    /// Switch to another VT.
    SwitchVt(i32),
    /// Read the config again (the engine calls [`ShellI3::reload_config`](crate::ShellI3::reload_config)).
    ReloadConfig,
    /// End the session.
    Quit,
    /// Match outputs against the output directives again; `changed`: the config has others now.
    ReloadOutputs { changed: bool },
    /// Fill outputs with this wallpaper.
    SetWallpaper(Option<Wallpaper>),
    /// The look's settings changed: draw every output whole.
    DamageAll,
    /// Apply these input settings to the seat and the input devices.
    ApplyInput(Box<InputConfig>),
}

/// An event for the AI clients.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub kind: &'static str,
    pub payload: serde_json::Value,
}

impl Notice {
    /// `mode.changed`.
    #[must_use]
    pub fn mode(payload: serde_json::Value) -> Self {
        Self {
            kind: "mode.changed",
            payload,
        }
    }
}

/// Which sides of a window a resize moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl From<ResizeEdge> for DragEdges {
    fn from(edge: ResizeEdge) -> Self {
        let (left, right, top, bottom) = match edge {
            ResizeEdge::Left => (true, false, false, false),
            ResizeEdge::Right => (false, true, false, false),
            ResizeEdge::Top => (false, false, true, false),
            ResizeEdge::Bottom => (false, false, false, true),
            ResizeEdge::TopLeft => (true, false, true, false),
            ResizeEdge::TopRight => (false, true, true, false),
            ResizeEdge::BottomLeft => (true, false, false, true),
            ResizeEdge::BottomRight => (false, true, false, true),
        };
        Self {
            left,
            right,
            top,
            bottom,
        }
    }
}

impl From<DragEdges> for poise_shell::Edges {
    fn from(edges: DragEdges) -> Self {
        Self {
            left: edges.left,
            right: edges.right,
            top: edges.top,
            bottom: edges.bottom,
        }
    }
}

/// The window whose content or frame is on top at `at`. All that is about the window and not
/// about its app asks this: focus that follows the mouse, `floating_modifier`, the overview.
#[must_use]
pub fn window_at(scene: &SceneGraph, at: Point) -> Option<WindowId> {
    match poise_input::hit_test_scene(scene, at)? {
        SceneHit::Surface(hit) => hit.window_id,
        SceneHit::Shell { tag, .. } => window_of_frame(tag),
    }
}

/// The cursor that says what a drag from `edge` does.
const fn edge_cursor(edge: ResizeEdge) -> CursorShape {
    match edge {
        ResizeEdge::Left => CursorShape::ResizeW,
        ResizeEdge::Right => CursorShape::ResizeE,
        ResizeEdge::Top => CursorShape::ResizeN,
        ResizeEdge::Bottom => CursorShape::ResizeS,
        ResizeEdge::TopLeft => CursorShape::ResizeNw,
        ResizeEdge::TopRight => CursorShape::ResizeNe,
        ResizeEdge::BottomLeft => CursorShape::ResizeSw,
        ResizeEdge::BottomRight => CursorShape::ResizeSe,
    }
}

/// The last press on a part of what the look drew.
#[derive(Debug, Clone, Copy)]
struct PartPress {
    item: ItemKey,
    part: Part,
    at: Point,
    ms: u64,
}

/// The shell's pointer state.
#[derive(Debug, Default)]
pub(crate) struct PointerState {
    /// The shell took the last press, so it takes its release too.
    captured: bool,
    /// The last press on a part, for double clicks.
    last_part_press: Option<PartPress>,
    /// The button of a title bar that is held down.
    pressed_button: Option<(WindowId, Part)>,
    /// The cursor of the edge of a window under the pointer.
    cursor: Option<CursorShape>,
    /// The wheel over a tab bar, until it turns far enough.
    tab_scroll: f64,
}

/// A window that floats fills the work area, or has its own size again.
fn maximise(window: WindowId) -> Vec<ShellAction> {
    vec![ShellAction::WmList {
        commands: vec![
            WmCommand::FocusWindow(window),
            WmCommand::SetMaximised(None),
        ],
        stop_at_list_end: true,
    }]
}

impl ShellI3 {
    /// A button went down or up at `pos`. `Some` when the shell took it, with what the engine
    /// should do; `None` when it goes on to layer surfaces, the modes and the client.
    pub fn pointer_button(
        &mut self,
        scene: &SceneGraph,
        pos: Point,
        button: u32,
        pressed: bool,
        now_ms: u64,
    ) -> Option<Vec<ShellAction>> {
        if !pressed {
            if !std::mem::take(&mut self.pointer.captured) {
                return None;
            }
            if let Some(held) = self.pointer.pressed_button.take() {
                return Some(self.release_on_button(scene, pos, held));
            }
            return Some(self.release_on_menu(scene, pos));
        }
        if self.stage.overview().is_some() {
            self.system_menu = None;
            if crate::overview::on_panel(scene, pos) {
                return None;
            }
            self.pointer.captured = true;
            return Some(self.overview_press(scene, pos, button));
        }
        let menu_hit = self
            .system_menu
            .as_ref()
            .and_then(|_| self.retro()?.hit_at(scene, pos));
        if let Some(menu) = &mut self.system_menu {
            match menu_hit {
                Some(Target::MenuEntry(i)) => {
                    menu.pressed = Some(i);
                    menu.highlighted = Some(i);
                    self.pointer.captured = true;
                    return Some(vec![ShellAction::Redraw]);
                }
                Some(Target::Menu) => {
                    self.pointer.captured = true;
                    return Some(Vec::new());
                }
                _ => {}
            }
        }

        let at = self.look.part_at(scene, pos);
        let double = at.is_some_and(|at| {
            self.pointer.last_part_press.is_some_and(|last| {
                last.item == at.item
                    && last.part == at.part
                    && now_ms.saturating_sub(last.ms) <= DOUBLE_CLICK_MS
                    && last.at.distance_to(pos) <= DOUBLE_CLICK_PX
            })
        });
        if let Some(at) = at {
            self.pointer.last_part_press = (!double).then_some(PartPress {
                item: at.item,
                part: at.part,
                at: pos,
                ms: now_ms,
            });
        }
        let left = button == BTN_LEFT;
        let middle = button == BTN_MIDDLE;

        // A click outside an open menu closes it and does nothing else, unless it is the second
        // click on the box.
        if let Some(menu) = self.system_menu.take() {
            self.pointer.captured = true;
            let mut actions = vec![ShellAction::Redraw];
            if let Some(at) = at
                && at.item == ItemKey::Window(menu.window)
                && matches!(at.part, Part::Menu | Part::Close)
                && left
                && double
            {
                actions.push(ShellAction::Wm(WmCommand::CloseWindow(menu.window)));
            }
            return Some(actions);
        }

        let at = at?;
        let actions = match (at.item, at.part) {
            (ItemKey::Window(win), Part::Close | Part::Maximise) if left => {
                self.pointer.pressed_button = Some((win, at.part));
                Vec::new()
            }
            (ItemKey::Window(win), Part::Menu) if left && double => {
                vec![ShellAction::Wm(WmCommand::CloseWindow(win))]
            }
            (ItemKey::Window(win), Part::Menu) if left => {
                self.system_menu = Some(OpenMenu::new(&self.wm, win));
                vec![
                    ShellAction::Wm(WmCommand::FocusWindow(win)),
                    ShellAction::Redraw,
                ]
            }
            (ItemKey::Window(win), Part::Title) if left && double && self.wm.can_fill(win) => {
                maximise(win)
            }
            (ItemKey::Window(win), Part::Title) if left => {
                vec![ShellAction::FocusAndDrag {
                    window: win,
                    edge: None,
                }]
            }
            (ItemKey::Window(win), Part::Edge(edge)) if left => {
                vec![ShellAction::FocusAndDrag {
                    window: win,
                    edge: Some(edge.into()),
                }]
            }
            (ItemKey::Group(group), Part::Slot(slot)) => {
                let container = NodeId::from(group);
                let child = match slot {
                    ItemKey::Window(w) => self.wm.window_to_node.get(&w).copied(),
                    ItemKey::Group(g) => Some(NodeId::from(g)),
                };
                match (child, slot) {
                    (_, ItemKey::Window(w)) if middle => {
                        vec![ShellAction::Wm(WmCommand::CloseWindow(w))]
                    }
                    (Some(child), _) if left => {
                        vec![ShellAction::Wm(WmCommand::ActivateTab { container, child })]
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        self.pointer.captured = true;
        Some(actions)
    }

    /// A press while the overview is up: no client and no part of the look gets it. The left
    /// button on a picture goes to that window or workspace; anywhere, it closes the overview. One
    /// on a window that can be dragged does so when it comes up ([`crate::carry`]).
    fn overview_press(&mut self, scene: &SceneGraph, pos: Point, button: u32) -> Vec<ShellAction> {
        if button != BTN_LEFT {
            return Vec::new();
        }
        let picked = self.stage.overview().and_then(|o| o.at(scene, pos));
        self.overview_pick(picked)
    }

    /// Close the overview, and go to `picked`.
    pub(crate) fn overview_pick(
        &mut self,
        picked: Option<crate::overview::Target>,
    ) -> Vec<ShellAction> {
        self.stage.close_overview();
        let mut actions = Vec::new();
        let commands = picked.map_or_else(Vec::new, |t| crate::overview::go_to(t, &self.wm));
        if !commands.is_empty() {
            actions.push(ShellAction::WmList {
                commands,
                stop_at_list_end: true,
            });
        }
        actions.push(ShellAction::Redraw);
        actions.push(ShellAction::Notify(crate::pointer::Notice::mode(
            serde_json::json!({
                "action": if picked.is_some() { "overview_pick" } else { "overview_close" },
                "composition_mode": self.stage.mode_name(),
                "overview_active": false,
                "picked_window": picked.and_then(crate::overview::Target::window).map(WindowId::raw),
            }),
        )));
        actions
    }

    /// The engine ended a drag on a release, so no press of the shell's is held any more.
    pub fn release_capture(&mut self) {
        self.pointer.captured = false;
    }

    /// The shell took a press, so it takes its release too.
    pub(crate) fn take_press(&mut self) {
        self.pointer.captured = true;
    }

    /// The release of a button of a title bar, which acts when the pointer is still on it.
    fn release_on_button(
        &self,
        scene: &SceneGraph,
        pos: Point,
        (window, part): (WindowId, Part),
    ) -> Vec<ShellAction> {
        let on = self.look.part_at(scene, pos);
        if !on.is_some_and(|on| on.item == ItemKey::Window(window) && on.part == part) {
            return Vec::new();
        }
        if part == Part::Close {
            vec![ShellAction::Wm(WmCommand::CloseWindow(window))]
        } else {
            maximise(window)
        }
    }

    /// The release of a press the shell took: an entry of the menu acts when the button comes up
    /// on the entry it went down on.
    fn release_on_menu(&mut self, scene: &SceneGraph, pos: Point) -> Vec<ShellAction> {
        let Some(pressed) = self.system_menu.as_mut().and_then(|m| m.pressed.take()) else {
            return Vec::new();
        };
        let on = self.retro().and_then(|l| l.hit_at(scene, pos));
        let Some(menu) = self.system_menu.as_ref() else {
            return Vec::new();
        };
        match (on, menu.command(pressed)) {
            (Some(Target::MenuEntry(i)), Some(command)) if i == pressed => {
                let window = menu.window;
                self.system_menu = None;
                let mut actions = command.actions(window);
                actions.push(ShellAction::Redraw);
                actions
            }
            _ => Vec::new(),
        }
    }

    /// The pointer moved to `pos`: the tab slot under it, and the entry of an open menu. Returns
    /// whether something the look shows changed.
    ///
    /// While it is over an open menu, clients get no motion: see [`Self::pointer_over_menu`].
    pub fn pointer_motion(&mut self, scene: &SceneGraph, pos: Point) -> bool {
        let hovered_tab = match poise_input::hit_test_scene(scene, pos) {
            Some(SceneHit::Shell { tag, .. }) => SceneReconciler::slot_of_tag(tag),
            _ => None,
        };
        let mut changed = false;
        if self.look.set_hovered_tab(hovered_tab) {
            self.pointer.tab_scroll = 0.0;
            changed = true;
        }
        let part = (self.stage.overview().is_none())
            .then(|| self.look.part_at(scene, pos))
            .flatten();
        let button = part.and_then(|on| match (on.item, on.part) {
            (ItemKey::Window(w), Part::Close | Part::Maximise) => Some((w, on.part)),
            _ => None,
        });
        changed |= self.look.set_hovered_button(button);
        if self.system_menu.is_some() {
            let entry = match self.retro().and_then(|l| l.hit_at(scene, pos)) {
                Some(Target::MenuEntry(i)) => Some(i),
                _ => None,
            };
            if let Some(menu) = &mut self.system_menu
                && menu.highlighted != entry
            {
                menu.highlighted = entry;
                changed = true;
            }
        }
        changed
    }

    /// The cursor for what is at `at`: that of an edge that can be dragged. `Some` when it
    /// changes; `Some(None)` gives it back to the app.
    pub(crate) fn edge_cursor_at(
        &mut self,
        scene: &SceneGraph,
        at: Option<Point>,
    ) -> Option<Option<CursorShape>> {
        let part = at.filter(|_| self.stage.overview().is_none());
        let shape = match part
            .and_then(|at| self.look.part_at(scene, at))
            .map(|p| p.part)
        {
            Some(Part::Edge(edge)) => Some(edge_cursor(edge)),
            _ => None,
        };
        let changes = self.pointer.cursor != shape;
        self.pointer.cursor = shape;
        changes.then_some(shape)
    }

    /// Whether `pos` is on the open system menu, which takes the pointer from the window below
    /// it (and from focus that follows the mouse).
    #[must_use]
    pub fn pointer_over_menu(&self, scene: &SceneGraph, pos: Point) -> bool {
        self.system_menu.is_some()
            && matches!(
                self.retro().and_then(|l| l.hit_at(scene, pos)),
                Some(Target::Menu | Target::MenuEntry(_))
            )
    }

    /// The wheel turned by `axis` (horizontal, vertical) at `pos`. Over a tab bar it cycles the
    /// tabs and the client gets nothing: `Some` with what the engine should do.
    pub fn pointer_axis(
        &mut self,
        scene: &SceneGraph,
        pos: Point,
        axis: (f64, f64),
    ) -> Option<Vec<ShellAction>> {
        let Some(SceneHit::Shell { tag, .. }) = poise_input::hit_test_scene(scene, pos) else {
            return None;
        };
        let (group, _) = SceneReconciler::slot_of_tag(tag)?;
        let (hx, vy) = axis;
        let primary = if vy.abs() >= hx.abs() { vy } else { hx };
        if primary.abs() > 0.0 {
            self.pointer.tab_scroll += primary;
            if self.pointer.tab_scroll.abs() >= TAB_SCROLL_THRESHOLD {
                let delta = if self.pointer.tab_scroll > 0.0 { 1 } else { -1 };
                self.pointer.tab_scroll = 0.0;
                return Some(vec![ShellAction::Wm(WmCommand::CycleTab {
                    container: NodeId(group.raw()),
                    delta,
                })]);
            }
        }
        Some(Vec::new())
    }
}
