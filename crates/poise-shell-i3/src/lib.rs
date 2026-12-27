//! The i3 shell: Poise's window manager and its looks, on the engine's contract 1
//! (see `docs/ENGINE_AND_SHELL.md`).
//!
//! [`ShellI3`] owns the WM. [`ShellI3::event`] is where the engine's events reach it. This is the
//! one place that names a look. Beside them: the config and what a reload changes ([`config`]), key
//! and switch bindings ([`bindings`]), Sway IPC ([`ipc`]), how the workspaces are shown
//! ([`stage`]), what input means ([`mode`]), the pointer on the look's parts ([`pointer`]), the
//! retro system menu ([`system_menu`]) and the AI control plane ([`ai`]).

#[cfg(feature = "ai")]
pub mod ai;
#[cfg(not(feature = "ai"))]
#[path = "ai_stub.rs"]
pub mod ai;
pub mod bindings;
pub mod call;
mod carry;
pub mod config;
mod config_notice;
pub mod fingers;
pub mod gesture;
mod hold;
pub mod input;
pub mod ipc;
#[cfg(test)]
mod laws;
pub mod mode;
pub mod overview;
pub mod pointer;
mod pointer_events;
mod runtime_settings;
mod seam_drag;
mod session;
mod shell_impl;
mod sockets;
pub mod stage;
pub mod swipe;
pub mod system_menu;

pub use bindings::{KeyContext, KeyDecision, KeyId, KeyReadings, KeySource, resolve_keymap};
pub use gesture::GestureRoute;
pub use input::Routed;
pub use mode::{InputEvent, ModeOutcome, NormalMode, PointerButton, tab_child_node};
pub use overview::OverviewMode;
pub use pointer::{DragEdges, ShellAction};
pub use system_menu::{MenuCommand, OpenMenu};

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use poise_config::{AppearanceConfig, Keymap, LookKind, PoiseConfig};
use poise_desktop::{Desktop, Look, Panels, Surroundings};
use poise_look_edge::{ReconcilerConfig, SceneReconciler};
use poise_look_retro::RetroLook;
use poise_scene::SceneGraph;
use poise_shell::{Event, PanelsUnder, World};
use poise_types::{HideCursor, LayerEffects, OutputId, Setting, TitleClass, TitleColors};
use poise_wm::{LayoutDiff, WindowId, WmCommand, WmEvent, WmState};

pub use poise_presence as presence;
use poise_presence::{Presence, ProvenanceKind};

/// The i3 shell, as much of it as has moved out of the backend.
pub struct ShellI3 {
    /// The look the config chose, made once at start.
    pub look: Box<dyn Look>,
    /// Agent pulses, and the styles that agents give windows. Also without
    /// the `ai` feature: annotations come over sway IPC too.
    pub presence: Presence,
    /// The AI runtime state (zero-sized without the `ai` feature).
    pub ai: ai::AiRuntimeBridge,
    /// Where the agents' socket is, for `POISE_AI_SOCK` in spawned clients.
    pub ai_socket_path: PathBuf,
    /// The agents' socket, once bound ([`ShellI3::bind_sockets`]).
    ai_server: Option<ai::AiIpcServer>,
    /// `--ai-socket` was given, so the config does not turn the socket off.
    ai_socket_asked: bool,
    /// The config was read again: open or close the agents' socket at the next poll.
    ai_socket_stale: bool,
    /// When the earliest wait of an agent ends, as last told to the engine (a timer).
    ai_deadline: Option<std::time::Instant>,
    /// What input means on the desktop, with the clone preview.
    pub mode: NormalMode,
    pointer: pointer::PointerState,
    /// The retro system menu, while it is open.
    pub system_menu: Option<OpenMenu>,
    /// Sway IPC: `SWAYSOCK` and the events not yet sent to subscribers.
    pub ipc: ipc::ShellIpc,
    /// The config as last read. The engine still reads its own settings here (outputs, input
    /// devices, XWayland) until it has a config type of its own.
    pub config: PoiseConfig,
    /// The file the config came from; `None` for a built-in or test config.
    pub config_path: Option<PathBuf>,
    config_report: poise_types::ConfigReport,
    config_notice: config_notice::ConfigNotice,
    /// The source and mode of the last `output ... bg` command, until a reload brings another
    /// wallpaper.
    pub(crate) background_set: Option<(String, String)>,
    /// The colours that `client.*` commands set, until a reload.
    pub(crate) title_colors_set: Vec<(TitleClass, TitleColors)>,
    /// The settings that commands changed, one of each name, until a reload.
    pub(crate) settings_set: Vec<Setting>,
    /// `seat <name> hide_cursor` as a command, over what the config says.
    pub(crate) hide_cursor_set: HideCursor,
    /// What `input` commands set since the config was read.
    pub(crate) input_set: Vec<(String, poise_config::DeviceSettings)>,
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
    /// How the workspaces are shown: as the WM has them, or not.
    pub stage: stage::Stage,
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
    /// Who has the pointer's buttons.
    owner: hold::Owner,
    /// How the workspaces were shown when that was last checked.
    held_in: stage::Arrangement,
    /// The mouse on an edge between tiles.
    seam: seam_drag::SeamPointer,
    /// Where the pointer was last, for focus that follows it.
    pointer_over: pointer_events::PointerOver,
    /// The place where the pointer was over that.
    pointer_over_at: Option<poise_math::Point>,
    serial_rev: u64,
    /// After a live switch: the look animates again once the apps are back (`Event::Restored`).
    animate_after_restore: Option<bool>,
    /// The next pointer motion moves no focus (the pointer entering what is under it after a
    /// live switch).
    pointer_quiet: bool,
    /// Where `World` gives window ids on from, for the WM's part of a snapshot.
    world_next_window_id: u64,
}

impl ShellI3 {
    /// The shell for `config`, read from `config_path`. `animate_layout` is the edge look's,
    /// which the backend decides.
    #[must_use]
    pub fn new(config: PoiseConfig, config_path: Option<PathBuf>, animate_layout: bool) -> Self {
        let config_report = config.report(config_path.as_deref());
        let mut shell = Self {
            config_notice: config_notice::ConfigNotice::new(
                &config_report,
                config.first_run.is_some(),
            ),
            config_report,
            look: make_look(&config.appearance, config.appearance.look, animate_layout),
            last_look: None,
            presence: Presence::default(),
            ai: ai::AiRuntimeBridge::new(),
            ai_socket_path: PathBuf::new(),
            ai_server: None,
            ai_socket_asked: false,
            ai_socket_stale: false,
            ai_deadline: None,
            mode: NormalMode::new(),
            pointer: pointer::PointerState::default(),
            system_menu: None,
            ipc: ipc::ShellIpc::default(),
            keymap: resolve_keymap(&config),
            config_raw: config::config_text(&config, config_path.as_deref()),
            config,
            config_path,
            background_set: None,
            title_colors_set: Vec::new(),
            settings_set: Vec::new(),
            hide_cursor_set: HideCursor::default(),
            input_set: Vec::new(),
            keys: bindings::KeyRouter::default(),
            gestures: poise_input::GestureTracker::new(),
            gesture_claim: gesture::Claim::None,
            stage: stage::Stage::default(),
            engine: poise_shell::EngineConfig::default(),
            locked_binding_index: Vec::new(),
            wm: WmState::new(),
            desktop_cache: poise_wm::desktop::DesktopCache::default(),
            look_scales: BTreeMap::new(),
            plan: poise_shell::Plan::default(),
            plan_key: None,
            configure_serials: BTreeMap::new(),
            owner: hold::Owner::default(),
            held_in: stage::Arrangement::default(),
            seam: seam_drag::SeamPointer::default(),
            pointer_over: (None, None),
            pointer_over_at: None,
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
                WmCommand::AnnotateWindow { window, .. } | WmCommand::FocusWindow(window) => {
                    windows.insert(*window);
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

    /// The retro look, when it is the one chosen: for the system menu.
    fn retro(&self) -> Option<&RetroLook> {
        self.look.as_any().downcast_ref()
    }

    /// The look draws `desktop`, but only when the desktop (its build count `builds`),
    /// the world, the surroundings, its own state or a window's buffer presence changed, or
    /// something moves. `true` when it drew. The retro look, which has the system menu,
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
        let edge = self.look.as_any().downcast_ref::<SceneReconciler>();
        self.stage.end_settled(desktop, |id| {
            edge.is_none_or(|edge| edge.space_settled(id, scene))
        });
        let wm_builds = builds;
        let (from, last) = self.stage.last_drawn();
        let plain = self.stage.at_rest();
        let (desktop, builds) = self
            .stage
            .show(desktop, builds, &self.wm, world, &self.keymap);
        // Only the WM's own desktop, before and now: the stage places windows itself.
        if let (Some(moved), Some(last)) = (moved, last)
            && plain
            && builds != from
            && (moved.since..wm_builds).contains(&last)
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
        // What the look draws goes by the clock of the scene, as its springs do.
        let scene_ms = scene.now_ms();
        let styles = self.presence.styles(&self.wm);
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
            scene_ms,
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
        let styles = self.presence.styles(&self.wm);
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
        let styles = self.presence.styles(&self.wm);
        let metrics = self.look.output_metrics(&self.look_scales);
        self.desktop_cache.desktop(&self.wm, metrics, &styles)
    }

    /// The plan of the WM's desktop (not the one shown in a mode), with the configure serials.
    pub fn current_plan(&mut self, world: &World) -> &poise_shell::Plan {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm);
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
            plan.private_layers = std::mem::take(&mut self.plan.private_layers);
            self.plan = plan;
        }
        // None of these is in the desktop: kept up to date on every call, allocating nothing
        // while they stay the same.
        let resizing = self.resizing_window();
        for (window, wp) in &mut self.plan.windows {
            wp.states.resizing = Some(*window) == resizing;
        }
        self.plan.focused_output = self.wm.focused_output;
        self.plan.dragging = self.owner.captures();
        self.plan.resize_serial = self.wm.resize_command_seq;
        let private_layers = self.wm.private_layers.merged();
        if !self.plan.private_layers.iter().eq(private_layers.clone()) {
            self.plan.private_layers = private_layers.map(|(n, on)| (n.clone(), *on)).collect();
        }
        let off = self.wm.outputs.values().filter(|o| !o.power).map(|o| o.id);
        if !self.plan.outputs_off.iter().copied().eq(off.clone()) {
            self.plan.outputs_off = off.collect();
        }
        &self.plan
    }

    /// Tell the agents' event stream about a WM event.
    pub fn ai_translate(&mut self, event: &WmEvent, now_ms: u64) {
        self.ai.translate_wm_event(event, &self.wm, now_ms);
    }

    /// What the look draws for each window now, for the shell's IPC, with what was drawn last
    /// for the windows that `events` closes.
    pub fn drawn_frames(&mut self, world: &World, events: &[WmEvent]) -> ipc::DrawnFrames {
        self.refresh_look_scales(world);
        let styles = self.presence.styles(&self.wm);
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

    /// Close the menu of a window that went or lost focus, and hand the retro look the menu to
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
        if let Some(retro) = self.look.as_any_mut().downcast_mut::<RetroLook>() {
            retro.menu = menu;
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
        let appearance = self.appearance_now();
        self.style_wm(&appearance, kind);
        self.replace_look(&appearance, kind);
        self.wm.relayout_all()
    }

    /// The appearance of the config with what commands changed in it.
    fn appearance_now(&self) -> AppearanceConfig {
        let mut appearance = self.config.appearance.clone();
        for setting in &self.settings_set {
            appearance.set(setting);
        }
        appearance
    }

    /// Give the WM its part of `appearance`, but for `hide_lone_tab`, which has a command.
    fn style_wm(&mut self, appearance: &AppearanceConfig, kind: LookKind) {
        let hide_lone_tab = self.wm.hide_lone_tab;
        config::set_appearance(&mut self.wm, appearance, kind);
        self.wm.hide_lone_tab = hide_lone_tab;
    }

    /// Give the edge look, when it draws, its settings and the `client.*` colours of commands.
    pub(crate) fn dress_edge(&mut self, appearance: &AppearanceConfig) {
        let restoring = self.animate_after_restore.is_some();
        let titles = std::mem::take(&mut self.title_colors_set);
        if let Some(edge) = self.edge_mut() {
            config::set_look(&mut edge.config, appearance);
            edge.config.animate_layout &= !restoring;
            for (class, colors) in &titles {
                config::set_title_colors(&mut edge.config, *class, *colors);
            }
            let metrics = edge.config.metrics();
            self.wm.take_look_metrics(&metrics);
        }
        self.title_colors_set = titles;
        if let Some(after) = &mut self.animate_after_restore {
            *after = appearance.animates();
        }
    }

    /// Settings as commands: they hold until a reload.
    pub(crate) fn change_settings(&mut self, settings: Vec<Setting>) -> Vec<WmEvent> {
        if settings.is_empty() {
            return Vec::new();
        }
        let font = settings.iter().any(|s| matches!(s, Setting::Font(_)));
        for setting in settings {
            self.settings_set.retain(|s| s.name() != setting.name());
            self.settings_set.push(setting);
        }
        let appearance = self.appearance_now();
        if font {
            poise_render::font::update_font_description(appearance.font.clone());
        }
        self.style_wm(&appearance, self.running_look());
        self.dress_edge(&appearance);
        self.wm.relayout_all()
    }

    /// Let `kind` draw from the next frame on. It takes over the surfaces; what the
    /// last look drew goes when it has drawn ([`Self::draw_if_changed`]). Lays nothing out.
    pub(crate) fn replace_look(&mut self, appearance: &AppearanceConfig, kind: LookKind) {
        tracing::info!(look = kind.as_str(), "another look");
        let animate = appearance.animates();
        if let Some(after) = &mut self.animate_after_restore {
            *after = animate;
        }
        let mut look = make_look(
            appearance,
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
            None => LookKind::Retro,
        }
    }

    pub fn edge_mut(&mut self) -> Option<&mut SceneReconciler> {
        self.look.as_any_mut().downcast_mut()
    }

    /// One event, after `World` shows it: the WM takes it.
    pub fn deliver(&mut self, world: &World, event: &Event) -> Vec<WmEvent> {
        self.wm.event(world, event)
    }

    /// Where a toplevel that has not mapped yet would go: `window`, already in the copy `world`,
    /// is opened into the copy `wm` as [`Event::WindowOpened`] would open it, and made fullscreen if it asked before its first commit. Nothing of the shell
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
        let _ = wm.event(world, &Event::WindowOpened { window });
        if let Some(output) = fullscreen {
            let request = poise_shell::Request::Fullscreen {
                output,
                before_open: true,
            };
            let _ = wm.event(world, &Event::Request { window, request });
        }
        let rect = wm.frame_rect(window)?;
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
        let output = wm.window_output(window);
        // The content size comes from the look's frame of the window in that layout: measure it
        // on the copy, with a cache of its own, and put the real ones back.
        let real_wm = std::mem::replace(&mut self.wm, wm);
        let real_cache = std::mem::take(&mut self.desktop_cache);
        let size = self.configure_sizes(world, [(window, rect)])[0].1;
        self.wm = real_wm;
        self.desktop_cache = real_cache;
        Some(poise_shell::OpenPreview {
            size,
            states,
            output,
        })
    }
}

/// The look the config asks for. The only place that names a look.
fn make_look(appearance: &AppearanceConfig, kind: LookKind, animate_layout: bool) -> Box<dyn Look> {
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
            config::set_look(&mut fx, appearance);
            fx.animate_layout = animate_layout;
            Box::new(SceneReconciler::new(fx))
        }
        // The retro look jumps: a new window is drawn as soon as it has a buffer, nothing settles.
        LookKind::Retro => {
            let mut look = RetroLook::default()
                .with_measure(Box::new(poise_render::font::measure_text_width_in));
            // The shell has a system menu for every window that closes.
            look.shell_menu = true;
            Box::new(look)
        }
    }
}
