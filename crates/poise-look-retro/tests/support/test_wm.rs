//! A small floating WM with what the i3 WM lacks: minimise and restore, maximise, and a system
//! menu. It exists to give the retro look a `Desktop` with minimised and maximised windows.

use poise_desktop::{
    Desktop, Frame, FrameKind, Item, ItemKey, LookMetrics, Motion, Part, PartKind, PartSet,
    Placement, Shown, Space, SpaceId, StyleOverrides, View,
};
use poise_look_retro::{MenuEntry, SystemMenu};
use poise_math::{Rect, Size};
use poise_shell::{Decoration, Edges, Focus, SizeRule, WindowPlan, WindowStates};
use poise_types::{OutputId, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction {
    Press,
    Release,
    DoubleClick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    Minimised,
    Maximised,
}

#[derive(Debug, Clone)]
pub struct Win {
    pub id: WindowId,
    pub title: String,
    /// Where it is when it is neither minimised nor maximised.
    pub rect: Rect,
    pub state: State,
}

/// The entries of the menu, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Restore,
    Move,
    Size,
    Minimise,
    Maximise,
    Close,
    SwitchTo,
}

const MENU: [Option<Command>; 9] = [
    Some(Command::Restore),
    Some(Command::Move),
    Some(Command::Size),
    Some(Command::Minimise),
    Some(Command::Maximise),
    None,
    Some(Command::Close),
    None,
    Some(Command::SwitchTo),
];

#[derive(Debug)]
pub struct TestWm {
    pub output: OutputId,
    pub area: Rect,
    /// Bottom to top.
    pub windows: Vec<Win>,
    pub focus: Option<WindowId>,
    pub menu: Option<WindowId>,
    pub highlighted: Option<usize>,
    next: u64,
}

pub const SPACE: SpaceId = SpaceId(1);

impl TestWm {
    pub fn new(output: OutputId, area: Rect) -> Self {
        Self {
            output,
            area,
            windows: Vec::new(),
            focus: None,
            menu: None,
            highlighted: None,
            next: 100,
        }
    }

    pub fn open(&mut self, title: &str, rect: Rect) -> WindowId {
        let id = WindowId(self.next);
        self.next += 1;
        self.windows.push(Win {
            id,
            title: title.to_string(),
            rect,
            state: State::Normal,
        });
        self.focus = Some(id);
        id
    }

    fn win(&mut self, id: WindowId) -> Option<&mut Win> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    pub fn state(&self, id: WindowId) -> Option<State> {
        self.windows.iter().find(|w| w.id == id).map(|w| w.state)
    }

    pub fn raise(&mut self, id: WindowId) {
        if let Some(i) = self.windows.iter().position(|w| w.id == id) {
            let w = self.windows.remove(i);
            self.windows.push(w);
            self.focus = Some(id);
        }
    }

    pub fn minimise(&mut self, id: WindowId) {
        if let Some(w) = self.win(id) {
            w.state = State::Minimised;
        }
        if self.focus == Some(id) {
            self.focus = self
                .windows
                .iter()
                .rev()
                .find(|w| w.state != State::Minimised)
                .map(|w| w.id);
        }
    }

    pub fn restore(&mut self, id: WindowId) {
        if let Some(w) = self.win(id) {
            w.state = State::Normal;
        }
        self.raise(id);
    }

    pub fn toggle_maximise(&mut self, id: WindowId) {
        if let Some(w) = self.win(id) {
            w.state = match w.state {
                State::Maximised => State::Normal,
                _ => State::Maximised,
            };
        }
        self.raise(id);
    }

    pub fn close(&mut self, id: WindowId) {
        self.windows.retain(|w| w.id != id);
        if self.focus == Some(id) {
            self.focus = self.windows.last().map(|w| w.id);
        }
        if self.menu == Some(id) {
            self.menu = None;
        }
    }

    pub fn open_menu(&mut self, id: WindowId) {
        self.menu = Some(id);
        self.highlighted = None;
        self.focus = Some(id);
    }

    /// What the WM does with a press, a release or a double click on a part.
    pub fn hit(&mut self, item: ItemKey, part: Part, action: PointerAction) {
        let ItemKey::Window(id) = item else {
            return;
        };
        match (part, action) {
            (Part::Menu, PointerAction::DoubleClick) => self.close(id),
            (Part::Menu, PointerAction::Press) => self.open_menu(id),
            (Part::Minimise, PointerAction::Release) => self.minimise(id),
            (Part::Maximise, PointerAction::Release) => self.toggle_maximise(id),
            (Part::Icon, PointerAction::DoubleClick) => self.restore(id),
            (Part::Icon, PointerAction::Press) => self.open_menu(id),
            (Part::Title, PointerAction::DoubleClick) => self.toggle_maximise(id),
            (Part::Title | Part::Edge(_), PointerAction::Press) => self.raise(id),
            _ => {}
        }
    }

    /// The commands that can act on a window in `state`.
    fn commands(state: State) -> Vec<Option<Command>> {
        let can = |c: &Option<Command>| match c {
            Some(Command::Restore) => state != State::Normal,
            Some(Command::Move) => state != State::Maximised,
            Some(Command::Size) => state == State::Normal,
            Some(Command::Minimise) => state != State::Minimised,
            Some(Command::Maximise) => state != State::Maximised,
            _ => true,
        };
        MENU.into_iter().filter(can).collect()
    }

    pub fn system_menu(&self) -> Option<SystemMenu> {
        let id = self.menu?;
        let entry = |c: Option<Command>| {
            let Some(c) = c else {
                return MenuEntry::Separator;
            };
            let (label, shortcut) = match c {
                Command::Restore => ("Restore", None),
                Command::Move => ("Move", None),
                Command::Size => ("Size", None),
                Command::Minimise => ("Minimize", None),
                Command::Maximise => ("Maximize", None),
                Command::Close => ("Close", Some("Alt+F4")),
                Command::SwitchTo => ("Switch To...", Some("Ctrl+Esc")),
            };
            MenuEntry::Command {
                label: label.to_string(),
                shortcut: shortcut.map(str::to_string),
            }
        };
        let commands = Self::commands(self.state(id)?);
        let entries = commands.into_iter().map(entry).collect();
        Some(SystemMenu {
            window: id,
            entries,
            highlighted: self.highlighted,
        })
    }

    /// The command at an index of the menu, run on the window it belongs to.
    pub fn choose(&mut self, index: usize) {
        let Some(id) = self.menu.take() else {
            return;
        };
        let commands = self.state(id).map(Self::commands).unwrap_or_default();
        match commands.get(index).copied().flatten() {
            Some(Command::Restore) => self.restore(id),
            Some(Command::Minimise) => self.minimise(id),
            Some(Command::Maximise) => self.toggle_maximise(id),
            Some(Command::Close) => self.close(id),
            _ => {}
        }
    }

    pub fn desktop(&self, metrics: &LookMetrics) -> Desktop {
        let mut icons = 0.0_f32;
        let mut items = Vec::new();
        for w in &self.windows {
            let (kind, outer, shown) = match w.state {
                State::Normal => (FrameKind::Normal, w.rect, Shown::Normal),
                State::Maximised => (FrameKind::Maximised, self.area, Shown::Normal),
                State::Minimised => {
                    let Size { w: iw, h: ih } = metrics.minimised;
                    let x = self.area.x + 4.0 + icons * (iw + 4.0);
                    icons += 1.0;
                    let rect = Rect::new(x, self.area.bottom() - ih - 4.0, iw, ih);
                    (FrameKind::Normal, rect, Shown::Minimised)
                }
            };
            let style = StyleOverrides::default();
            let normal_content = metrics.content_rect(kind, &style, w.rect, 1.0);
            let content = if w.state == State::Minimised {
                normal_content
            } else {
                metrics.content_rect(kind, &style, outer, 1.0)
            };
            let mut parts = PartSet::EMPTY
                .with(PartKind::Title)
                .with(PartKind::Menu)
                .with(PartKind::Close)
                .with(PartKind::Minimise)
                .with(PartKind::Maximise)
                .with(PartKind::Icon);
            if w.state == State::Normal {
                parts = parts.with(PartKind::Edge);
            }
            let (_, _, cw, ch) = content.to_i32_rounded();
            items.push(Item::Window(Placement {
                window: w.id,
                space: Some(SPACE),
                group: None,
                outer,
                content,
                shown,
                in_fullscreen: false,
                view: None,
                zoom: 1.0,
                carried: None,
                motion: Motion::Jump,
                in_focus: self.focus == Some(w.id),
                focused_inactive: false,
                resting_focus: false,
                opens_at: None,
                sticky: false,
                scratchpad: false,
                urgent: false,
                lifted: false,
                passing: false,
                plan: WindowPlan {
                    size: SizeRule::Exact(Size::new(cw.max(1) as f32, ch.max(1) as f32)),
                    output: Some(self.output),
                    states: WindowStates {
                        tiled: Edges::NONE,
                        maximised: w.state == State::Maximised,
                        minimised: w.state == State::Minimised,
                        activated: self.focus == Some(w.id),
                        ..WindowStates::default()
                    },
                    decoration: Decoration::Server,
                    live: true,
                    serial: 0,
                    frame: Default::default(),
                    shown_scale: 1.0,
                    private: Default::default(),
                    keeps_awake: false,
                },
                frame: Frame {
                    kind,
                    label: w.title.clone(),
                    parts,
                    style,
                },
            }));
        }
        Desktop {
            spaces: vec![Space {
                id: SPACE,
                output: Some(self.output),
                clip: self.area,
                pivot: self.area.center(),
                view: View::REST,
                enter_from: None,
                picture: None,
            }],
            items,
            focus: self.focus.map_or(Focus::None, Focus::Window),
            ..Desktop::default()
        }
    }
}
