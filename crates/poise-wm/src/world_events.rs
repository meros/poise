//! Contract 1 for the i3 WM: the engine's events, read against its `World`.
//!
//! The backend calls [`WmState::event`] inline in the protocol handler, after `World` shows the
//! change. Ids come from the engine; the WM only keeps them.

use poise_math::{Point, Size};
use poise_shell::{Event, OutputInfo, Request, WindowChanges, World};

use crate::id::{OutputId, WindowId};
use crate::placement::{WindowHints, initial_placement};
use crate::state::{OpenWindowOptions, WmEvent, WmState};
use crate::tree::WindowShell;

impl WmState {
    /// Apply one event of the engine.
    pub fn event(&mut self, world: &World, event: &Event) -> Vec<WmEvent> {
        match event {
            Event::WindowOpened { window } => {
                self.window_opened(world, *window, OpenWindowOptions::default())
            }
            Event::WindowChanged { window, changes } => {
                self.window_changed(world, *window, *changes)
            }
            Event::WindowClosed { window, .. } => self.close_window(*window),
            Event::Request { window, request } => self.window_request(*window, *request),
            Event::OutputAdded { output } => self.output_added(world, *output),
            Event::OutputChanged { output } => world
                .output(*output)
                .map(|o| self.output_changed(*output, o))
                .unwrap_or_default(),
            Event::OutputRemoved {
                output,
                last,
                disabled,
            } => {
                let events = self.remove_output(*output);
                if *disabled {
                    // Enabling it again lights it (a lid that opens must show the panel).
                    self.output_powered_off.retain(|o| o.port != last.name);
                }
                events
            }
            Event::OutputHeadsChanged => {
                self.output_heads_changed(world);
                Vec::new()
            }
            // Input, timers, frames and the lock are the shell's: it turns them into commands.
            _ => Vec::new(),
        }
    }

    /// Take what the displays offer from `World`, for IPC `get_outputs`.
    pub fn output_heads_changed(&mut self, world: &World) {
        for (&id, out) in &mut self.outputs {
            let Some(head) = world.output_head(id) else {
                continue;
            };
            out.make.clone_from(&head.make);
            out.model.clone_from(&head.model);
            out.serial.clone_from(&head.serial);
            out.modes.clone_from(&head.modes);
            out.transform = head.transform;
            out.adaptive_sync = head.adaptive_sync;
            if let Some(size) = head.mode_size {
                out.mode_size = size;
            }
        }
        self.disabled_outputs = world.disabled_outputs().to_vec();
    }

    /// Put a window that the engine has just opened into the tree, with `options` from rules
    /// outside the WM, and place it as its hints say: float dialogs and fixed sizes. It goes to
    /// the workspace where its app was started, unless `options` names another.
    pub fn window_opened(
        &mut self,
        world: &World,
        window: WindowId,
        mut options: OpenWindowOptions,
    ) -> Vec<WmEvent> {
        let Some(info) = world.window(window) else {
            return Vec::new();
        };
        if options.started_at.is_none() {
            options.started_at.clone_from(&info.started_at);
        }
        options.decoration = info.decoration;
        options.carried = (info.carried).map(|(x, y)| Point::new(x as f32, y as f32));
        let own = info.fixed_size().or(nonzero(info.size));
        options.size = own.map(|(w, h)| Size::new(w as f32, h as f32));
        let (title, app_id) = (info.title.clone(), info.app_id.clone());
        let (mut events, waits) = self.put_new_window(window, title, app_id, options);
        events.extend(self.place_opened_window(world, window));
        if waits {
            self.focus_unless_told_not_to(window, &mut events);
        }
        events
    }

    /// Whether `window`, which has opened in this copy and has no size yet, is as large as its app
    /// wants: a dialog, on a floating desktop and in the hand, unless a rule made it something
    /// else.
    #[must_use]
    pub fn app_chooses_size(&self, world: &World, window: WindowId) -> bool {
        let Some(info) = world.window(window) else {
            return false;
        };
        let unknown = nonzero(info.size).is_none() && info.fixed_size().is_none();
        let id = self.window_to_node.get(&window);
        let free = id
            .and_then(|id| self.containers.get(id))
            .is_some_and(|c| c.floating && !c.maximised && !c.fullscreen.is_fullscreen());
        let floats = (self.window_workspace(window))
            .and_then(|ws| self.workspaces.get(&ws))
            .is_some_and(|ws| ws.floats);
        let dialog = info.has_parent || info.modal;
        unknown && free && (floats || dialog || info.carried.is_some())
    }

    /// The second half of [`Self::window_opened`], for callers that open the window themselves:
    /// its pid, its shell, floating for dialogs and fixed sizes, and its parent.
    pub fn place_opened_window(&mut self, world: &World, window: WindowId) -> Vec<WmEvent> {
        let Some(info) = world.window(window) else {
            return Vec::new();
        };
        self.set_window_identifier(window, world.window_identifier(window));
        let mut events = Vec::new();
        if info.pid.is_some() {
            self.set_window_pid(window, info.pid);
        }
        let hints = WindowHints {
            shell: if info.x11.is_some() {
                WindowShell::Xwayland
            } else {
                WindowShell::XdgShell
            },
            has_parent: info.has_parent,
            min_size: nonzero(info.min_size),
            max_size: nonzero(info.max_size),
            modal: info.modal,
        };
        let placement = initial_placement(&hints);
        events.extend(self.set_window_shell(window, hints.shell));
        // Only what floats has a size of its own.
        let own = hints.fixed_size().or(nonzero(info.size));
        let size = own.map(|(w, h)| (w as f32, h as f32));
        events.extend(self.set_transient_for(window, info.parent));
        events.extend(self.apply_initial_placement(window, placement, size));
        events
    }

    /// Title and app id go to the window's meta; a parent named after the window opened floats
    /// it, like a new dialog.
    pub fn window_changed(
        &mut self,
        world: &World,
        window: WindowId,
        changes: WindowChanges,
    ) -> Vec<WmEvent> {
        let Some(info) = world.window(window) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if changes.title || changes.app_id {
            events = self.update_window_metadata(
                window,
                changes.title.then(|| info.title.clone()),
                changes.app_id.then(|| info.app_id.clone()),
            );
        }
        if changes.decoration {
            self.set_window_decoration(window, info.decoration);
            self.finish_changes(&mut events);
        }
        if changes.resized_itself {
            events.extend(self.follow_app_size(window, info.size));
        }
        if changes.parent {
            events.extend(self.set_transient_for(window, info.parent));
            if info.has_parent {
                events.extend(self.apply_initial_placement(
                    window,
                    crate::placement::Placement::Floating,
                    None,
                ));
            }
        }
        // Sway floats dialogs: a modal dialog floats if it has the focus (it never takes it).
        if changes.modal && info.modal && self.focused_window() == Some(window) {
            events.extend(self.apply(crate::WmCommand::SetFloating(true)));
        }
        events
    }

    /// A floating window is maximised when its app or a taskbar asks, and minimised into the
    /// scratchpad. A tile, as in sway, never is; the engine answers with the state it has. Moves
    /// and resizes with the pointer are still started by the backend (`begin_floating_drag`) until
    /// the shell captures the pointer.
    fn window_request(&mut self, window: WindowId, request: Request) -> Vec<WmEvent> {
        match request {
            Request::Fullscreen {
                output,
                before_open,
            } => {
                // As in sway, a window that opens on another output does not take the focus there.
                let follow = !before_open;
                match output {
                    Some(output) => self.set_window_fullscreen_on(window, output, follow),
                    None => self.set_window_fullscreen(window, true),
                }
            }
            Request::Unfullscreen => self.set_window_fullscreen(window, false),
            // A click in a taskbar.
            Request::Focus => {
                let mut events = self.bring_forward(window);
                events.push(WmEvent::POINTER_FOLLOWS);
                events
            }
            Request::Maximise { .. } | Request::Unmaximise => {
                let mut events = Vec::new();
                if let Some(&id) = self.window_to_node.get(&window)
                    && self.may_fill(id)
                    && !self.is_scratchpad_hidden(id)
                {
                    self.set_maximised(id, request != Request::Unmaximise);
                    if request == (Request::Maximise { before_open: true }) {
                        self.forget_filling_size(id);
                    }
                    self.finish_changes(&mut events);
                }
                events
            }
            Request::Minimise => {
                let mut events = Vec::new();
                if let Some(&id) = self.window_to_node.get(&window)
                    && self.may_minimise(id)
                    && !self.is_scratchpad_hidden(id)
                {
                    self.hide_in_scratchpad(self.toplevel(id), &mut events);
                    self.finish_changes(&mut events);
                }
                events
            }
            Request::Unminimise => {
                let hidden = (self.window_to_node.get(&window))
                    .is_some_and(|id| self.is_scratchpad_hidden(*id));
                if hidden {
                    self.bring_forward(window)
                } else {
                    Vec::new()
                }
            }
            Request::Move
            | Request::Resize { .. }
            | Request::Carry { .. }
            | Request::CarryEnd { .. }
            | Request::Activate { .. }
            | Request::WindowMenu { .. } => Vec::new(),
        }
    }

    /// An output moved, was resized or scaled (laid out again also when nothing in that
    /// changed, as it always was), or its usable area changed (laid out where that changed).
    fn output_changed(&mut self, output: OutputId, info: &OutputInfo) -> Vec<WmEvent> {
        let moved = self.outputs.get(&output).is_none_or(|o| {
            o.rect != info.rect
                || o.scale != info.scale.clamp(0.25, 8.0)
                || o.refresh_mhz != info.refresh_mhz
        });
        let usable_only = !moved
            && self
                .outputs
                .get(&output)
                .is_some_and(|o| o.usable_area != info.usable);
        let mut events = if usable_only {
            Vec::new()
        } else {
            self.configure_output(output, info.rect, info.scale, info.refresh_mhz)
        };
        events.extend(self.set_output_usable_area(output, info.usable));
        events
    }

    fn output_added(&mut self, world: &World, output: OutputId) -> Vec<WmEvent> {
        let Some(info) = world.output(output) else {
            return Vec::new();
        };
        self.add_output_as(
            output,
            info.name.clone(),
            [info.make.clone(), info.model.clone(), info.serial.clone()],
            info.rect,
            info.scale,
            info.refresh_mhz,
        )
    }
}

fn nonzero(size: (i32, i32)) -> Option<(i32, i32)> {
    (size.0 > 0 || size.1 > 0).then_some(size)
}
