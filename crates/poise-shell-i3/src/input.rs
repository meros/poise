//! Input through the shell's modes: keys, and pointer events that no part of the look took.

use poise_config::Keymap;
use poise_scene::SceneGraph;
use poise_wm::WmState;

use crate::ShellI3;
use crate::mode::{InputEvent, ModeOutcome};
use crate::pointer::ShellAction;
use crate::system_menu::MenuCommand;

/// What the shell made of one input event.
#[derive(Debug)]
pub struct Routed {
    /// What the active mode decided.
    pub outcome: ModeOutcome,
    /// The label of a layout preview that this event closed.
    pub preview_closed: Option<String>,
    /// What the engine should do besides, for the shell's own overlays.
    pub actions: Vec<ShellAction>,
}

impl ShellI3 {
    /// Route `event` through the system menu, when it is open, and the active mode.
    pub fn route_input(
        &mut self,
        event: &InputEvent,
        wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> Routed {
        if let InputEvent::Key { key, pressed, .. } = event
            && let Some(actions) = self.menu_key(key, *pressed)
        {
            return Routed {
                outcome: ModeOutcome::Consumed,
                preview_closed: None,
                actions,
            };
        }
        let prev_preview = self
            .mode_stack
            .active_layout_preview()
            .map(|p| p.label.clone());
        let outcome = self.mode_stack.handle_event(event, wm, scene, keymap);
        let preview_closed = prev_preview.filter(|_| !self.mode_stack.is_layout_preview_active());
        Routed {
            outcome,
            preview_closed,
            actions: Vec::new(),
        }
    }

    /// The keyboard of an open system menu: Escape closes it, Up and Down move the highlight
    /// over the entries that can act, Return chooses one. Other keys go on, so bindings work.
    fn menu_key(&mut self, key: &str, pressed: bool) -> Option<Vec<ShellAction>> {
        let menu = self.system_menu.as_mut()?;
        if !matches!(key, "Escape" | "Up" | "Down" | "Return" | "KP_Enter") {
            return None;
        }
        if !pressed {
            return Some(Vec::new());
        }
        let usable: Vec<usize> = (0..MenuCommand::ENTRIES.len())
            .filter(|&i| menu.command(i).is_some())
            .collect();
        let at = menu
            .highlighted
            .and_then(|h| usable.iter().position(|&i| i == h));
        match key {
            "Escape" => {
                self.system_menu = None;
            }
            "Up" | "Down" if !usable.is_empty() => {
                let n = usable.len();
                let next = match (key, at) {
                    ("Down", Some(p)) => (p + 1) % n,
                    ("Up", Some(p)) => (p + n - 1) % n,
                    ("Down", None) => 0,
                    _ => n - 1,
                };
                menu.highlighted = Some(usable[next]);
            }
            "Return" | "KP_Enter" => {
                let window = menu.window;
                let command = menu.highlighted.and_then(|h| menu.command(h));
                self.system_menu = None;
                let mut actions = command.map_or_else(Vec::new, |c| c.actions(window));
                actions.push(ShellAction::Redraw);
                return Some(actions);
            }
            _ => return Some(Vec::new()),
        }
        Some(vec![ShellAction::Redraw])
    }
}
