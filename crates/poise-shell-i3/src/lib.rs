//! The i3 shell: Poise's i3 WM and its look, on the engine's contract 1
//! (see `docs/ENGINE_AND_SHELL.md`, Crates and Step 6).
//!
//! Step 6.0 moved two things here from `poise-backend`: the seam where `World` events reach the
//! WM ([`ShellI3::event`], which runs the semantic rules first) and the look half (the one place
//! that names a look, and the downcast to the edge look). Step 6c moved the AI control plane
//! ([`ai`]), the agents' presence on windows and the telemetry. Step 6d moved the composition
//! modes ([`mode`]), the look's overlays, the pointer on the look's parts ([`pointer`]) and the
//! 3.1 system menu ([`system_menu`]). Step 6b moved Sway IPC here ([`ipc`]): the socket server,
//! the routing of requests, the subscriptions and the queued events. Step 6a moved the config,
//! the key and switch bindings ([`bindings`]) and what a reload changes ([`config`]). The WM
//! itself is still in the backend, which passes it in; step 8 moves it here.

#[cfg(feature = "ai")]
pub mod ai;
#[cfg(not(feature = "ai"))]
#[path = "ai_stub.rs"]
pub mod ai;
pub mod bindings;
pub mod call;
pub mod config;
pub mod gesture;
pub mod input;
pub mod ipc;
pub mod mode;
pub mod mode_actions;
pub mod overview;
pub mod palette;
pub mod pointer;
mod pointer_events;
mod runtime_settings;
mod session;
mod shell_impl;
mod sockets;
pub mod swipe;
pub mod system_menu;

pub use bindings::{KeyContext, KeyDecision, KeyId, KeyReadings, KeySource, resolve_keymap};
pub use config::wm_input_devices;
pub use gesture::GestureRoute;
pub use input::Routed;
pub use mode::{
    AgentHudCard, AgentHudCardKind, AgentHudMode, AgentPeekState, CommandPaletteMode,
    CompositionMode, CompositionModeStack, InputEvent, LayoutPreviewMode, ModeOutcome, NormalMode,
    OverviewMode, PaletteSuggestion, PointerButton, TimelineScrubKeyframe, TimelineScrubMode,
    tab_child_node,
};
pub use pointer::{DragEdges, Notice, ShellAction};
pub use poise_config::AgentPeekStyle;
pub use system_menu::{MenuCommand, OpenMenu};

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use poise_config::{Keymap, LookKind, PoiseConfig};
use poise_desktop::{Desktop, Look, Panels, Surroundings};
use poise_look_edge::{ReconcilerConfig, SceneReconciler};
use poise_look_win31::Win31Look;
use poise_scene::{OverlayState, SceneGraph};
#[cfg(feature = "ai")]
use poise_shell::WindowChanges;
use poise_shell::{Event, PanelsUnder, World};
use poise_types::{LayerEffects, OutputId, TitleClass, TitleColors};
use poise_wm::{LayoutDiff, WindowId, WmCommand, WmEvent, WmState};

pub use poise_presence as presence;
use poise_presence::{Presence, ProvenanceKind};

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
    /// Agent pulses, and the styles that agents and the spotlight give windows. Also without
    /// the `ai` feature: annotations come over sway IPC too.
    pub presence: Presence,
    /// The AI runtime state (zero-sized without the `ai` feature).
    pub ai: ai::AiRuntimeBridge,
    /// The agents' frame and control-plane telemetry (zero-sized without the `ai` feature).
    pub telemetry: ai::TelemetryBridge,
    /// Where the agents' socket is, for `POISE_AI_SOCK` in spawned clients.
    pub ai_socket_path: PathBuf,
    /// The agents' socket, once bound ([`ShellI3::bind_sockets`]).
    ai_server: Option<ai::AiIpcServer>,
    /// When the earliest wait of an agent ends, as last told to the engine (a timer).
    ai_deadline: Option<std::time::Instant>,
    /// The composition modes: overview, agent HUD, peek, clone preview, command palette,
    /// timeline scrub and layout preview.
    pub mode_stack: CompositionModeStack,
    /// Spotlight, callouts and the walkthrough when the look draws none: the state still
    /// answers the AI tools, and nothing is drawn.
    no_overlays: OverlayState,
    pointer: pointer::PointerState,
    /// The 3.1 system menu, while it is open.
    pub system_menu: Option<OpenMenu>,
    /// Sway IPC: `SWAYSOCK` and the events not yet sent to subscribers.
    pub ipc: ipc::ShellIpc,
    /// The config as last read. The engine still reads its own settings here (outputs, input
    /// devices, XWayland) until it has a config type of its own (step 8).
    pub config: PoiseConfig,
    /// The file the config came from; `None` for a built-in or test config.
    pub config_path: Option<PathBuf>,
    /// The source and mode of the last `output ... bg` command, until a reload brings another
    /// wallpaper.
    pub(crate) background_set: Option<(String, String)>,
    /// The colours that `client.*` commands set, until a reload.
    pub(crate) title_colors_set: Vec<(TitleClass, TitleColors)>,
    /// What `GET_CONFIG` answers: the loaded file's text ([`config::config_text`]).
    pub config_raw: String,
    /// The key and switch bindings, with every key under the name presses are read as.
    pub keymap: Keymap,
    keys: bindings::KeyRouter,
    /// `bindgesture` matching for the gesture in progress.
    gestures: poise_input::GestureTracker,
    /// Who took the gesture in progress.
    gesture_claim: gesture::Claim,
    /// The look before this one, until this one has drawn: its nodes are still in the scene.
    last_look: Option<Box<dyn Look>>,
    /// The desktop the look last drew, when the shell changed it (the overview, a swipe).
    shown: ShownDesktop,
    /// A swipe between workspaces, held or settling.
    swipe: Option<swipe::WorkspaceSwipe>,
    /// The engine's settings from the config, with the locked bindings of the keymap.
    engine: poise_shell::EngineConfig,
    /// For each of `engine.locked_bindings`, its index in `keymap.bindings`.
    locked_binding_index: Vec<usize>,
    /// The window manager: the tree, workspaces, focus and the floating layer.
    pub wm: WmState,
    /// What the WM shows the look, kept while nothing in it changes.
    pub desktop_cache: poise_wm::desktop::DesktopCache,
    /// The scale of each output in `World`, for the look's metrics.
    look_scales: BTreeMap<OutputId, f32>,
    /// What clients and the keyboard are told (contract 1), and the desktop build and serial
    /// revision it was made from.
    plan: poise_shell::Plan,
    plan_key: Option<(u64, u64)>,
    /// For each window, how many times the WM asked to configure it: a configure is sent when
    /// this changes, also when nothing in it does (`WindowPlan::serial`).
    configure_serials: BTreeMap<WindowId, u64>,
    /// A floating window that follows the pointer.
    drag: Option<pointer_events::Drag>,
    /// Where the pointer was last, for focus that follows it.
    pointer_over: pointer_events::PointerOver,
    serial_rev: u64,
    /// After a live switch: the look animates again once the apps are back (`Event::Restored`).
    animate_after_restore: Option<bool>,
    /// The next pointer motion moves no focus (the pointer entering what is under it after a
    /// live switch).
    pointer_quiet: bool,
    /// Where `World` gives window ids on from, for the WM's part of a snapshot.
    world_next_window_id: u64,
}

/// What the drawn desktop is made of: the WM's build, the overview and the swipe.
type ShownKey = (u64, Option<overview::OverviewKey>, Option<swipe::SwipeKey>);

/// The desktop the look draws: the WM's, or the shell's copy of it. `look_builds` changes
/// whenever what the look is given changes.
#[derive(Debug, Default)]
struct ShownDesktop {
    key: Option<ShownKey>,
    look_builds: u64,
    desktop: Desktop,
}

impl ShownDesktop {
    /// What the look should draw for the WM's `desktop` (build `builds`), with the modes'
    /// overview, and its build number.
    fn shown<'a>(
        &'a mut self,
        modes: &mut CompositionModeStack,
        swipe: &mut Option<swipe::WorkspaceSwipe>,
        desktop: &'a Desktop,
        builds: Option<u64>,
        world: &World,
    ) -> (&'a Desktop, u64) {
        let before = (
            builds.unwrap_or(u64::MAX),
            modes.overview().map(OverviewMode::key),
            swipe.as_ref().map(swipe::WorkspaceSwipe::key),
        );
        let fresh = builds.is_none() || self.key != Some(before);
        if fresh {
            self.look_builds = self.look_builds.wrapping_add(1);
        }
        if before.1.is_none() && before.2.is_none() {
            self.key = Some(before);
            return (desktop, self.look_builds);
        }
        if fresh {
            self.desktop.clone_from(desktop);
            if let Some(s) = swipe.as_mut() {
                s.apply(&mut self.desktop);
            }
            if let Some(overview) = modes.overview_mut() {
                overview::apply(&mut self.desktop, overview, |o| {
                    world.output(o).map(|info| info.rect)
                });
            }
            self.key = Some((
                before.0,
                modes.overview().map(OverviewMode::key),
                swipe.as_ref().map(swipe::WorkspaceSwipe::key),
            ));
        }
        (&self.desktop, self.look_builds)
    }
}

impl ShellI3 {
    /// The shell for `config`, read from `config_path`. `animate_layout` is the edge look's,
    /// which the backend decides.
    #[must_use]
    pub fn new(config: PoiseConfig, config_path: Option<PathBuf>, animate_layout: bool) -> Self {
        let mut shell = Self {
            look: make_look(&config, config.appearance.look, animate_layout),
            last_look: None,
            #[cfg(feature = "ai")]
            semantic_rules: SemanticRuleEngine::new(),
            presence: Presence::default(),
            ai: ai::AiRuntimeBridge::new(),
            telemetry: ai::TelemetryBridge::new(),
            ai_socket_path: PathBuf::new(),
            ai_server: None,
            ai_deadline: None,
            mode_stack: CompositionModeStack::new(),
            no_overlays: OverlayState::default(),
            pointer: pointer::PointerState::default(),
            system_menu: None,
            ipc: ipc::ShellIpc::default(),
            keymap: resolve_keymap(&config),
            config_raw: config::config_text(&config, config_path.as_deref()),
            config,
            config_path,
            background_set: None,
            title_colors_set: Vec::new(),
            keys: bindings::KeyRouter::default(),
            gestures: poise_input::GestureTracker::new(),
            gesture_claim: gesture::Claim::None,
            shown: ShownDesktop::default(),
            swipe: None,
            engine: poise_shell::EngineConfig::default(),
            locked_binding_index: Vec::new(),
            wm: WmState::new(),
            desktop_cache: poise_wm::desktop::DesktopCache::default(),
            look_scales: BTreeMap::new(),
            plan: poise_shell::Plan::default(),
            plan_key: None,
            configure_serials: BTreeMap::new(),
            drag: None,
            pointer_over: (None, None),
            serial_rev: 0,
            animate_after_restore: None,
            pointer_quiet: false,
            world_next_window_id: 0,
        };
        shell.refresh_engine_config();
        let mut wm = WmState::new();
        shell.configure_wm(&mut wm);
        wm.seat_name = "seat0".to_string();
        shell.wm = wm;
        // Layout takes the height of titles from the look.
        shell.look.output_metrics(&BTreeMap::new());
        let metrics = shell.look.metrics_of(None);
        shell.wm.take_look_metrics(metrics);
        shell
    }

    /// Arrange pulses on every window an arrangement touched: those it moved or resized, the
    /// one it focused, and those its commands name.
    pub fn trigger_arrange_provenance(
        &mut self,
        diff: &LayoutDiff,
        commands: &[WmCommand],
        now_ms: u64,
    ) {
        let mut windows = HashSet::new();
        for wc in &diff.window_changes {
            windows.insert(wc.window);
        }
        if diff.focus_after != diff.focus_before
            && let Some(fw) = diff.focus_after
        {
            windows.insert(fw);
        }
        for cmd in commands {
            match cmd {
                WmCommand::AnnotateWindow { window, .. }
                | WmCommand::FocusWindow(window)
                | WmCommand::AssignWindowToWorkspace { window, .. } => {
                    windows.insert(*window);
                }
                WmCommand::ApplyLayoutTree {
                    root: Some(tree), ..
                } => {
                    for win in tree.window_ids() {
                        windows.insert(win);
                    }
                }
                _ => {}
            }
        }
        for win in windows {
            self.presence.trigger(win, ProvenanceKind::Arrange, now_ms);
        }
    }

    /// A provenance pulse on `window`.
    pub fn trigger_provenance_pulse(
        &mut self,
        window: WindowId,
        kind: ProvenanceKind,
        now_ms: u64,
    ) {
        self.presence.trigger(window, kind, now_ms);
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
        self.edge()
            .map_or(0, SceneReconciler::projected_overlay_node_count)
    }

    /// Whether the space `workspace` shows is where it belongs on screen, not moving. A look that
    /// never moves its spaces always has them at rest.
    #[must_use]
    pub fn space_at_rest(&self, workspace: poise_wm::WorkspaceId, scene: &SceneGraph) -> bool {
        self.edge()
            .is_none_or(|fx| fx.space_at_rest(workspace.into(), scene))
    }

    /// Whether the look animates layout changes.
    #[must_use]
    pub fn animates_layout(&self) -> bool {
        self.edge().is_some_and(|fx| fx.config.animate_layout)
    }

    /// Turn the look's layout animation on or off, as for a restore after a live switch.
    pub fn set_animate_layout(&mut self, animate: bool) {
        if let Some(fx) = self.edge_mut() {
            fx.config.animate_layout = animate;
        }
    }

    /// The 3.1 look, when it is the one chosen: for the system menu.
    fn win31(&self) -> Option<&Win31Look> {
        self.look.as_any().downcast_ref()
    }

    /// The look draws `desktop`, but only when the desktop (its build count `builds`),
    /// the world, the surroundings, its own state or a window's buffer presence changed, or
    /// something moves (step 7a). `true` when it drew. The 3.1 look, which has the system menu,
    /// always draws. `moved`: what [`poise_wm::desktop::DesktopCache::moved`] says; when it covers
    /// all that is new since the last draw, the look may write that one window alone.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_if_changed(
        &mut self,
        builds: u64,
        moved: Option<poise_wm::desktop::Moved>,
        desktop: &Desktop,
        world: &World,
        held: &BTreeSet<WindowId>,
        layer_effects: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        self.prepare_menu(desktop);
        // The first picture of another look is still: no window opens in it. It has all windows,
        // also those that wait for a resize, so that each takes over what is below its node.
        let last_look = self.last_look.take();
        let nothing_held = BTreeSet::new();
        let around = Surroundings {
            held: if last_look.is_some() {
                &nothing_held
            } else {
                held
            },
            layer_effects,
        };
        let animate = self.animates_layout();
        if last_look.is_some() {
            self.set_animate_layout(false);
        }
        self.end_settled_swipe(desktop, scene);
        let drawn = (self.shown.key, self.shown.look_builds);
        let wm_builds = builds;
        let (desktop, builds) = self.shown.shown(
            &mut self.mode_stack,
            &mut self.swipe,
            desktop,
            Some(builds),
            world,
        );
        // Only the WM's own desktop, before and now: the overview and a swipe place windows
        // themselves.
        if let (Some(moved), (Some((last, None, None)), from)) = (moved, drawn)
            && builds != from
            && (moved.since..wm_builds).contains(&last)
            && self.mode_stack.overview().is_none()
            && self.swipe.is_none()
        {
            let revs = (from, builds);
            self.look
                .move_held_window(moved.window, revs, desktop, &around, scene, now_ms);
        }
        let drew = self
            .look
            .draw_if_changed(builds, desktop, world, &around, scene, now_ms);
        if let Some(mut last) = last_look {
            self.set_animate_layout(animate);
            // Popups and subsurfaces are the engine's, below the node that draws the window.
            for (window, _) in world.windows() {
                if let (Some(from), Some(to)) =
                    (last.anchor_node(window), self.look.anchor_node(window))
                {
                    let children = scene.get(from).map(|n| n.children.clone());
                    for child in children.unwrap_or_default() {
                        scene.reparent(child, to);
                    }
                }
            }
            last.clear(scene);
        }
        drew
    }

    /// Make the desktop anew where something changed, with the styles of this moment, and let
    /// the look draw it when what it reads changed. `true` when the look ran.
    pub fn draw_desktop(
        &mut self,
        world: &World,
        held: &BTreeSet<WindowId>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        self.wm.set_clock_ms(now_ms);
        self.refresh_look_scales(world);
        self.presence.prune(&self.wm, now_ms);
        let styles = self.presence.styles(&self.wm, &self.overlays().spotlight);
        // The desktop and the layer effects are read while the rest of the shell draws; both
        // are out for the call (moving them allocates nothing).
        let mut cache = std::mem::take(&mut self.desktop_cache);
        let layer_effects = std::mem::take(&mut self.wm.layer_effects);
        let metrics = self.look.output_metrics(&self.look_scales);
        cache.desktop(&self.wm, metrics, &styles);
        let moved = cache.moved();
        let (desktop, builds) = cache.kept();
        let drew = self.draw_if_changed(
            builds,
            moved,
            desktop,
            world,
            held,
            &layer_effects,
            scene,
            now_ms,
        );
        self.wm.layer_effects = layer_effects;
        self.desktop_cache = cache;
        self.refresh_hidden_panels(scene);
        drew
    }

    /// Outputs whose bars hide because something fullscreen takes their place, and those where it
    /// is still on its way there or back, with their bars below it. They show again while a
    /// workspace switcher draws the workspace smaller, so this follows the scene.
    fn refresh_hidden_panels(&mut self, scene: &SceneGraph) {
        let look = &self.look;
        let hidden = |o: &&poise_wm::Output| match look.panels(o.id) {
            Some(panels) => panels == Panels::Hidden,
            None => {
                self.wm.is_output_covered(o.id) && self.space_at_rest(o.active_workspace, scene)
            }
        };
        let now = self.wm.outputs.values().filter(hidden).map(|o| o.id);
        if !self.plan.hidden_panels.iter().copied().eq(now.clone()) {
            let now = now.collect();
            self.plan.hidden_panels = now;
        }
        let under = |o: &poise_wm::Output| match look.panels(o.id)? {
            Panels::Under { z, opacity } => {
                let live = !self.wm.is_output_covered(o.id);
                Some((o.id, PanelsUnder { z, opacity, live }))
            }
            Panels::Above | Panels::Hidden => None,
        };
        let now = self.wm.outputs.values().filter_map(under);
        if !self
            .plan
            .panels_under
            .iter()
            .map(|(&o, &p)| (o, p))
            .eq(now.clone())
        {
            let now = now.collect();
            self.plan.panels_under = now;
        }
    }

    /// The size to tell each window when its frame is the rect given: what the look's frame for
    /// it leaves. The same rule as the content that is drawn (`LookMetrics::content_rect`).
    pub fn configure_sizes(
        &mut self,
        world: &World,
        frames: impl IntoIterator<Item = (WindowId, poise_math::Rect)>,
    ) -> Vec<(WindowId, (i32, i32))> {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm, &self.overlays().spotlight);
        let metrics = self.look.output_metrics(&self.look_scales);
        let desktop = self.desktop_cache.desktop(&self.wm, metrics, &styles);
        frames
            .into_iter()
            .map(|(window, rect)| {
                let content = desktop.placement(window).map_or(rect, |p| {
                    self.look.metrics_of(p.plan.output).content_rect(
                        p.frame.kind,
                        &p.frame.style,
                        rect,
                    )
                });
                let (_, _, w, h) = content.to_i32_rounded();
                (window, (w.max(1), h.max(1)))
            })
            .collect()
    }

    /// The WM asked to configure `window`: its plan gets a new serial, so the engine sends a
    /// configure even when nothing in it changed.
    pub fn request_configure(&mut self, window: WindowId) {
        *self.configure_serials.entry(window).or_default() += 1;
        self.serial_rev += 1;
    }

    /// `window` closed.
    pub fn forget_window(&mut self, window: WindowId) {
        if self.configure_serials.remove(&window).is_some() {
            self.serial_rev += 1;
        }
    }

    /// The WM's desktop as the look places it now (not the one shown in a mode).
    pub(crate) fn current_desktop(&mut self, world: &World) -> &poise_desktop::Desktop {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm, &self.overlays().spotlight);
        let metrics = self.look.output_metrics(&self.look_scales);
        self.desktop_cache.desktop(&self.wm, metrics, &styles)
    }

    /// The plan of the WM's desktop (not the one shown in a mode), with the configure serials.
    pub fn current_plan(&mut self, world: &World) -> &poise_shell::Plan {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm, &self.overlays().spotlight);
        let metrics = self.look.output_metrics(&self.look_scales);
        self.desktop_cache.desktop(&self.wm, metrics, &styles);
        let moved = self.desktop_cache.moved();
        let (desktop, builds) = self.desktop_cache.kept();
        let key = (builds, self.serial_rev);
        let last = self.plan_key.replace(key);
        if last == Some(key) {
            // The plan of this desktop already.
        } else if let Some(moved) = moved
            && last.is_some_and(|(b, s)| s == key.1 && (moved.since..builds).contains(&b))
            && let Some(p) = desktop.placement(moved.window)
            && let Some(wp) = self.plan.windows.get_mut(&moved.window)
        {
            // A drag step: one frame is elsewhere.
            wp.frame = p.plan.frame;
        } else {
            let mut plan = desktop.plan();
            for (window, wp) in &mut plan.windows {
                wp.serial = self.configure_serials.get(window).copied().unwrap_or(0);
            }
            plan.focused_output = self.plan.focused_output;
            plan.outputs_off = std::mem::take(&mut self.plan.outputs_off);
            plan.hidden_panels = std::mem::take(&mut self.plan.hidden_panels);
            plan.panels_under = std::mem::take(&mut self.plan.panels_under);
            self.plan = plan;
        }
        // None of these is in the desktop: kept up to date on every call, allocating nothing
        // while they stay the same.
        let resizing = self.resizing_window();
        for (window, wp) in &mut self.plan.windows {
            wp.states.resizing = Some(*window) == resizing;
        }
        self.plan.focused_output = self.wm.focused_output;
        self.plan.dragging = self.drag.is_some();
        let off = self.wm.outputs.values().filter(|o| !o.power).map(|o| o.id);
        if !self.plan.outputs_off.iter().copied().eq(off.clone()) {
            self.plan.outputs_off = off.collect();
        }
        &self.plan
    }

    /// Tell the agents' timeline and event stream about a WM event.
    pub fn ai_translate(&mut self, event: &WmEvent, now_ms: u64) {
        self.ai.translate_wm_event(event, &self.wm, now_ms);
    }

    /// Record the WM in the agents' timeline after `events`.
    pub fn ai_record_timeline(&mut self, events: &[WmEvent], now_ms: u64) {
        self.ai
            .record_timeline_from_events(events, &self.wm, now_ms);
    }

    /// The first keyframe of the agents' timeline.
    pub fn ai_record_initial_timeline(&mut self, now_ms: u64) {
        self.ai.record_initial_timeline(now_ms, &self.wm);
    }

    /// What the look draws for each window now, for the shell's IPC, with what was drawn last
    /// for the windows that `events` closes.
    pub fn drawn_frames(&mut self, world: &World, events: &[WmEvent]) -> ipc::DrawnFrames {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm, &self.overlays().spotlight);
        let metrics = self.look.output_metrics(&self.look_scales);
        let desktop = self.desktop_cache.desktop(&self.wm, metrics, &styles);
        let drawn = ipc::drawn_frames(self.look.as_ref(), desktop);
        self.ipc.remember_drawn(drawn, events)
    }

    /// The scales of the outputs in `World`, for the look's metrics, kept while they stay the
    /// same.
    fn refresh_look_scales(&mut self, world: &World) {
        let scales = || world.outputs().map(|(id, o)| (id, o.scale));
        if !self.look_scales.iter().map(|(&k, &v)| (k, v)).eq(scales()) {
            self.look_scales = scales().collect();
        }
    }

    /// A swipe whose release has been drawn ends once the look has its spaces at rest: from
    /// then on the WM's desktop shows the same.
    fn end_settled_swipe(&mut self, desktop: &Desktop, scene: &SceneGraph) {
        let Some(s) = &self.swipe else { return };
        if !s.settle_drawn() {
            return;
        }
        let edge = self.edge();
        if s.spaces(desktop)
            .all(|id| edge.is_none_or(|edge| edge.space_settled(id, scene)))
        {
            self.swipe = None;
        }
    }

    /// Close the menu of a window that went or lost focus, and hand the 3.1 look the menu to
    /// draw.
    fn prepare_menu(&mut self, desktop: &Desktop) {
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
    }

    /// The edge look, when it is the one chosen: for its own settings and diagnostics.
    #[must_use]
    pub fn edge(&self) -> Option<&SceneReconciler> {
        self.look.as_any().downcast_ref()
    }

    /// `poise_look` as a command: draw with `kind` until the config names another look.
    pub(crate) fn change_look(&mut self, kind: LookKind) -> Vec<WmEvent> {
        if kind == self.running_look() {
            return Vec::new();
        }
        let config = std::mem::take(&mut self.config);
        let hide_lone_tab = self.wm.hide_lone_tab;
        config::set_appearance(&mut self.wm, &config, kind);
        self.wm.hide_lone_tab = hide_lone_tab;
        self.replace_look(&config, kind);
        self.config = config;
        self.wm.set_gaps(self.wm.inner_gap, self.wm.outer_gap)
    }

    /// Let `kind` draw from the next frame on. It takes over the surfaces and the overlays; what
    /// the last look drew goes when it has drawn ([`Self::draw_if_changed`]). Lays nothing out.
    pub(crate) fn replace_look(&mut self, config: &PoiseConfig, kind: LookKind) {
        tracing::info!(look = kind.as_str(), "another look");
        let animate = config.appearance.animate_layout;
        if let Some(after) = &mut self.animate_after_restore {
            *after = animate;
        }
        let mut look = make_look(
            config,
            kind,
            animate && self.animate_after_restore.is_none(),
        );
        if let Some(edge) = look.as_any_mut().downcast_mut::<SceneReconciler>() {
            for (class, colors) in &self.title_colors_set {
                config::set_title_colors(&mut edge.config, *class, *colors);
            }
        }
        for &window in self.wm.window_to_node.keys() {
            if let Some(surface) = self.look.surface_for_window(window) {
                look.bind_surface(window, surface);
            }
        }
        if let Some(overlays) = look.overlays_mut() {
            *overlays = std::mem::take(self.overlays_mut());
        } else {
            self.no_overlays = std::mem::take(self.overlays_mut());
        }
        self.system_menu = None;
        let metrics = look.output_metrics(&self.look_scales);
        let metrics = metrics.values().next().cloned();
        let metrics = metrics.unwrap_or_else(|| look.metrics_of(None).clone());
        self.wm.take_look_metrics(&metrics);
        let last = std::mem::replace(&mut self.look, look);
        // Two changes before a frame: only the first look drew anything.
        self.last_look.get_or_insert(last);
    }

    /// `client.<class>` as a command: these colours until a reload.
    pub(crate) fn set_title_colors(&mut self, class: TitleClass, colors: TitleColors) {
        self.title_colors_set.retain(|(set, _)| *set != class);
        self.title_colors_set.push((class, colors));
        if let Some(edge) = self.edge_mut() {
            config::set_title_colors(&mut edge.config, class, colors);
        }
    }

    /// The look that draws, whatever the config says by now.
    pub(crate) fn running_look(&self) -> LookKind {
        match self.edge() {
            Some(_) => LookKind::Edge,
            None => LookKind::Win31,
        }
    }

    pub fn edge_mut(&mut self) -> Option<&mut SceneReconciler> {
        self.look.as_any_mut().downcast_mut()
    }

    /// One event, after `World` shows it: the semantic rules, then the WM.
    #[cfg(feature = "ai")]
    pub fn deliver(&mut self, world: &World, event: &Event) -> Vec<WmEvent> {
        let wm = &mut self.wm;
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

    /// Where a toplevel that has not mapped yet would go: `window`, already in the copy `world`,
    /// is opened into the copy `wm` as [`Event::WindowOpened`] would open it, with the semantic
    /// rules, and made fullscreen if it asked before its first commit. Nothing of the shell
    /// changes; the engine reads the rect and the states off `wm` for the initial configure.
    /// The first configure of a window that has not mapped (`Shell::preview_open`): worked
    /// out on a copy of the WM. Until it maps, the windows already there keep their place,
    /// their size and the focus (as in sway, only a mapped toplevel is in the layout).
    pub(crate) fn open_preview(
        &mut self,
        world: &World,
        window: WindowId,
        fullscreen: Option<Option<poise_wm::OutputId>>,
    ) -> Option<poise_shell::OpenPreview> {
        let mut wm = self.wm.clone();
        self.preview_open(&mut wm, world, window, fullscreen);
        let rect = wm.window_rect(window)?;
        let fullscreen = wm.is_window_fullscreen(window);
        let floating = wm
            .window_to_node
            .get(&window)
            .is_some_and(|&nid| wm.is_floating(nid));
        let states = poise_shell::WindowStates {
            tiled: if fullscreen || floating {
                poise_shell::Edges::NONE
            } else {
                poise_shell::Edges::ALL
            },
            fullscreen,
            activated: wm.focused_window() == Some(window),
            ..poise_shell::WindowStates::default()
        };
        // The content size comes from the look's frame of the window in that layout: measure it
        // on the copy, with a cache of its own, and put the real ones back.
        let real_wm = std::mem::replace(&mut self.wm, wm);
        let real_cache = std::mem::take(&mut self.desktop_cache);
        let size = self.configure_sizes(world, [(window, rect)])[0].1;
        self.wm = real_wm;
        self.desktop_cache = real_cache;
        Some(poise_shell::OpenPreview { size, states })
    }

    fn preview_open(
        &self,
        wm: &mut WmState,
        world: &World,
        window: WindowId,
        early_fullscreen: Option<Option<poise_wm::OutputId>>,
    ) {
        #[cfg(feature = "ai")]
        let _ = self.semantic_rules.window_opened(wm, world, window);
        #[cfg(not(feature = "ai"))]
        let _ = wm.event(world, &Event::WindowOpened { window });
        if let Some(output) = early_fullscreen {
            let request = poise_shell::Request::Fullscreen {
                output,
                before_open: true,
            };
            let _ = wm.event(world, &Event::Request { window, request });
        }
    }

    /// One event, after `World` shows it. Without the `ai` feature there are no semantic rules.
    #[cfg(not(feature = "ai"))]
    #[inline]
    pub fn deliver(&mut self, world: &World, event: &Event) -> Vec<WmEvent> {
        self.wm.event(world, event)
    }
}

/// The look the config asks for. The only place that names a look.
fn make_look(config: &PoiseConfig, kind: LookKind, animate_layout: bool) -> Box<dyn Look> {
    match kind {
        LookKind::Edge => {
            let mut fx = ReconcilerConfig {
                settle_timeout_ms: poise_look_edge::settle::SETTLE_TIMEOUT_MS,
                // Title bars are as high as the renderer's font.
                text_measure: Some(std::sync::Arc::new(
                    poise_render::font::RendererTextMeasure::new(),
                )),
                ..ReconcilerConfig::default()
            };
            config::set_look(&mut fx, config);
            fx.animate_layout = animate_layout;
            Box::new(SceneReconciler::new(fx))
        }
        // The 3.1 look jumps: a new window is drawn as soon as it has a buffer, nothing settles.
        LookKind::Win31 => {
            let mut look = Win31Look::default()
                .with_measure(Box::new(poise_render::font::measure_text_width_in));
            // The shell has a system menu for every window that closes.
            look.shell_menu = true;
            Box::new(look)
        }
    }
}
