//! The i3 shell: Poise's i3 WM and its look, on the engine's contract 1
//! (see `docs/ENGINE_AND_SHELL.md`, Crates and Step 6).
//!
//! Step 6.0 moved two things here from `poise-backend`: the seam where `World` events reach the
//! WM ([`ShellI3::event`], which runs the semantic rules first) and the look half (the one place
//! that names a look, and the downcast to the FX look). The WM itself, bindings, IPC, the AI
//! tools and the modes are still in the backend; the step 6 branches move them here.
//!
//! Step 6b moved Sway IPC here ([`ipc`]): the socket server, the routing of requests, the
//! subscriptions and the queued events.

pub mod ipc;

use poise_config::{LookKind, PoiseConfig};
use poise_desktop::Look;
use poise_look_fx::{ReconcilerConfig, SceneReconciler};
use poise_look_win31::Win31Look;
#[cfg(feature = "ai")]
use poise_shell::WindowChanges;
use poise_shell::{Event, World};
use poise_wm::{WmEvent, WmState};

#[cfg(feature = "ai")]
pub use poise_ai::SemanticRuleEngine;

/// The i3 shell, as much of it as has moved out of the backend.
pub struct ShellI3 {
    /// The look the config chose, made once at start.
    pub look: Box<dyn Look>,
    /// Pure-Rust semantic auto-routing and focus-isolation rules, run before the WM sees an
    /// opened window or a new title or app id.
    #[cfg(feature = "ai")]
    pub semantic_rules: SemanticRuleEngine,
    /// Sway IPC: `SWAYSOCK` and the events not yet sent to subscribers.
    pub ipc: ipc::ShellIpc,
}

impl ShellI3 {
    /// The shell for `config`. `animate_layout` is the FX look's, which the backend decides.
    #[must_use]
    pub fn new(config: &PoiseConfig, animate_layout: bool) -> Self {
        Self {
            look: make_look(config, animate_layout),
            #[cfg(feature = "ai")]
            semantic_rules: SemanticRuleEngine::new(),
            ipc: ipc::ShellIpc::default(),
        }
    }

    /// The FX look, when it is the one chosen: for its own settings and diagnostics.
    #[must_use]
    pub fn fx(&self) -> Option<&SceneReconciler> {
        self.look.as_any().downcast_ref()
    }

    pub fn fx_mut(&mut self) -> Option<&mut SceneReconciler> {
        self.look.as_any_mut().downcast_mut()
    }

    /// One event, after `World` shows it: the semantic rules, then the WM.
    #[cfg(feature = "ai")]
    pub fn event(&mut self, wm: &mut WmState, world: &World, event: &Event) -> Vec<WmEvent> {
        match event {
            Event::WindowOpened { window } => self.semantic_rules.window_opened(wm, world, *window),
            Event::WindowChanged { window, changes } if changes.title || changes.app_id => {
                let info = world.window(*window);
                let mut events = self.semantic_rules.update_window_metadata(
                    wm,
                    *window,
                    info.filter(|_| changes.title).map(|w| w.title.clone()),
                    info.filter(|_| changes.app_id).map(|w| w.app_id.clone()),
                );
                let rest = WindowChanges {
                    title: false,
                    app_id: false,
                    ..*changes
                };
                events.extend(wm.event(
                    world,
                    &Event::WindowChanged {
                        window: *window,
                        changes: rest,
                    },
                ));
                events
            }
            _ => wm.event(world, event),
        }
    }

    /// One event, after `World` shows it. Without the `ai` feature there are no semantic rules.
    #[cfg(not(feature = "ai"))]
    #[inline]
    pub fn event(&mut self, wm: &mut WmState, world: &World, event: &Event) -> Vec<WmEvent> {
        wm.event(world, event)
    }
}

/// The look the config asks for. The only place that names a look.
fn make_look(config: &PoiseConfig, animate_layout: bool) -> Box<dyn Look> {
    match config.appearance.look {
        LookKind::Fx => Box::new(SceneReconciler::new(ReconcilerConfig {
            spring: config.appearance.spring_config(),
            border_width: config.appearance.border_width,
            tab_bar_height: config.appearance.tab_bar_height,
            corner_radius: config.appearance.corner_radius,
            corner_exponent: config.appearance.corner_exponent,
            focused_border: config.appearance.focused_border,
            unfocused_border: config.appearance.unfocused_border,
            blur: config.appearance.blur,
            shadow: config.appearance.shadow,
            animate_layout,
            animation_duration_ms: config.appearance.animation_duration_ms,
            open_scale: config.appearance.open_scale,
            ..ReconcilerConfig::default()
        })),
        LookKind::Win31 => Box::new(
            Win31Look::default().with_measure(Box::new(poise_render::font::measure_text_width)),
        ),
    }
}
