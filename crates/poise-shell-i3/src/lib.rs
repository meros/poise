//! The i3 shell: Poise's i3 WM and its look, on the engine's contract 1
//! (see `docs/ENGINE_AND_SHELL.md`, Crates and Step 6).
//!
//! Step 6.0 moved two things here from `poise-backend`: the seam where `World` events reach the
//! WM ([`ShellI3::event`], which runs the semantic rules first) and the look half (the one place
//! that names a look, and the downcast to the FX look). Step 6d moved the composition modes
//! ([`mode`]), the look's overlays, the pointer on the look's parts ([`pointer`]) and the 3.1
//! system menu ([`system_menu`]). The WM itself, bindings, IPC and the AI tools are still in the
//! backend; the other step 6 branches move them here.

pub mod input;
pub mod mode;
pub mod mode_actions;
pub mod pointer;
pub mod system_menu;

pub use mode::{
    AgentHudCard, AgentHudCardKind, AgentHudMode, AgentPeekState, CommandPaletteMode,
    CompositionMode, CompositionModeStack, InputEvent, LayoutPreviewMode, ModeOutcome, NormalMode,
    OverviewMode, PaletteSuggestion, PointerButton, TimelineScrubKeyframe, TimelineScrubMode,
    tab_child_node,
};
pub use input::Routed;
pub use mode_actions::AgentStatusInfo;
pub use pointer::{DragEdges, Notice, ShellAction};
pub use poise_input::AgentPeekStyle;
pub use system_menu::{MenuCommand, OpenMenu};

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{LookKind, PoiseConfig};
use poise_desktop::{Desktop, Look, Surroundings};
use poise_look_fx::{ReconcilerConfig, SceneReconciler};
use poise_look_win31::Win31Look;
use poise_scene::{OverlayState, SceneGraph};
use poise_types::{LayerEffects, WindowId};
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
    /// The composition modes: overview, agent HUD, peek, clone preview, command palette,
    /// timeline scrub and layout preview.
    pub mode_stack: CompositionModeStack,
    /// Spotlight, callouts and the walkthrough when the look draws none: the state still
    /// answers the AI tools, and nothing is drawn.
    no_overlays: OverlayState,
    pointer: pointer::PointerState,
    /// The 3.1 system menu, while it is open.
    pub system_menu: Option<OpenMenu>,
}

impl ShellI3 {
    /// The shell for `config`. `animate_layout` is the FX look's, which the backend decides.
    #[must_use]
    pub fn new(config: &PoiseConfig, animate_layout: bool) -> Self {
        Self {
            look: make_look(config, animate_layout),
            #[cfg(feature = "ai")]
            semantic_rules: SemanticRuleEngine::new(),
            mode_stack: CompositionModeStack::new(),
            no_overlays: OverlayState::default(),
            pointer: pointer::PointerState::default(),
            system_menu: None,
        }
    }

    /// Spotlight, callouts and the walkthrough.
    #[must_use]
    pub fn overlays(&self) -> &OverlayState {
        self.look.overlays().unwrap_or(&self.no_overlays)
    }

    pub fn overlays_mut(&mut self) -> &mut OverlayState {
        if self.look.overlays().is_some() {
            self.look.overlays_mut().expect("the look has overlays")
        } else {
            &mut self.no_overlays
        }
    }

    /// How many scene nodes the look draws for the overlays; none when it draws no overlays.
    #[must_use]
    pub fn overlay_node_count(&self) -> usize {
        self.fx()
            .map_or(0, SceneReconciler::projected_overlay_node_count)
    }

    /// The 3.1 look, when it is the one chosen: for the system menu.
    fn win31(&self) -> Option<&Win31Look> {
        self.look.as_any().downcast_ref()
    }

    /// Let the look draw `desktop`, with the shell's overlays that the look styles. `frozen` and
    /// `layer_effects` are engine and config state that the look reads until steps 7 and 8.
    pub fn draw(
        &mut self,
        desktop: &Desktop,
        world: &World,
        frozen: &BTreeSet<WindowId>,
        layer_effects: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        // The menu belongs to an active window; it closes when the window goes or loses focus.
        if let Some(menu) = &self.system_menu
            && !desktop
                .placement(menu.window)
                .is_some_and(|p| p.plan.states.activated)
        {
            self.system_menu = None;
        }
        let menu = self.system_menu.as_ref().map(OpenMenu::drawn);
        if let Some(win31) = self.look.as_any_mut().downcast_mut::<Win31Look>() {
            win31.menu = menu;
        }
        let around = Surroundings {
            frozen,
            layer_effects,
        };
        self.look.draw(desktop, world, &around, scene, now_ms);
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
        LookKind::Win31 => {
            let mut look =
                Win31Look::default().with_measure(Box::new(poise_render::font::measure_text_width));
            // The shell has a system menu for every window that closes.
            look.shell_menu = true;
            Box::new(look)
        }
    }
}
