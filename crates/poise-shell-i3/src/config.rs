//! The config, as the shell keeps it: what it sets in the WM and the look at start
//! and on a reload, and what it hands the engine (input settings, outputs, wallpaper, commands
//! to start) as [`ShellAction`]s.

use std::path::PathBuf;

use poise_config::{
    AccelProfile, AppearanceConfig, ConfigWarning, LookKind, PoiseConfig, config_report,
};
use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_types::{HideCursor, InForce, OutputId, TitleBars, TitleClass, TitleColors};
use poise_wm::{InputDeviceInfo, WmState};
use tracing::{info, warn};

use crate::ShellI3;
use crate::bindings::resolve_keymap;
use crate::pointer::ShellAction;

impl ShellI3 {
    /// Set up the WM from the config, at start.
    pub fn configure_wm(&self, wm: &mut WmState) {
        let config = &self.config;
        set_layout(wm, config);
        wm.focus_wrapping = config.focus_wrapping;
        set_appearance(wm, &config.appearance, config.appearance.look);
        wm.set_window_rules(config.window_rules.clone());
        wm.set_window_assigns(config.window_assigns.clone());
        wm.workspace_outputs = config.workspace_outputs.clone();
        wm.workspace_bindings = config.bound_workspaces();
        wm.binding_modes = self.binding_modes();
        let (path, first_run) = (self.config_path.clone(), config.first_run.is_some());
        wm.config_check = poise_wm::ConfigCheck((path.is_some() || first_run).then(|| {
            let check = move || match path.clone().or_else(|| PoiseConfig::find_auto(None)) {
                Some(path) => crate::config_notice::check_config(&path),
                None => Ok(()),
            };
            std::sync::Arc::new(check) as _
        }));
        wm.input_devices = wm_input_devices(config);
        wm.private_layers.config.clone_from(&config.private_layers);
        for (ns, fx) in &config.layer_effects {
            wm.layer_effects.insert(ns.clone(), fx.clone());
        }
    }

    /// Build [`ShellI3::engine_config`] again from the config and the resolved keymap.
    pub(crate) fn refresh_engine_config(&mut self) {
        let locked = crate::bindings::locked_bindings(&self.keymap);
        let mut engine = self.config.engine_config();
        engine.input.hide_cursor = engine.input.hide_cursor.with(self.hide_cursor_set);
        engine.locked_bindings = locked.iter().map(|(b, _)| b.clone()).collect();
        let ipc = self.ipc.socket_path.to_string_lossy().into_owned();
        engine.child_env = vec![
            ("SWAYSOCK".to_string(), ipc.clone()),
            ("I3SOCK".to_string(), ipc),
        ];
        if self.wants_ai_socket() {
            engine.child_env.push((
                "POISE_AI_SOCK".to_string(),
                self.ai_socket_path.to_string_lossy().into_owned(),
            ));
        }
        engine.snapshot_format = poise_wm::SESSION_FORMAT;
        self.locked_binding_index = locked.into_iter().map(|(_, i)| i).collect();
        self.engine = engine;
    }

    /// Makes an i3 shell from `config` in each Poise process.
    #[must_use]
    pub fn factory(config: PoiseConfig, config_path: Option<PathBuf>) -> poise_shell::ShellFactory {
        poise_shell::ShellFactory::new(move |args| {
            let animate = config.appearance.animates();
            let mut shell = Self::new(config.clone(), config_path.clone(), animate);
            shell.ai_socket_asked = args.ai_socket_asked;
            shell.set_sockets(args.ipc_socket.clone(), args.ai_socket.clone());
            Box::new(shell)
        })
    }

    /// Where the shell's sockets are: Sway IPC (`SWAYSOCK`) and the agents' socket. Programs the
    /// engine starts get them in their environment.
    pub fn set_sockets(&mut self, ipc: PathBuf, ai: PathBuf) {
        self.ipc.socket_path = ipc;
        self.ai_socket_path = ai;
        self.refresh_engine_config();
    }

    /// The agents' socket is off unless the config or `--ai-socket` asks for it, and always in a
    /// build without the feature `ai`.
    pub(crate) fn wants_ai_socket(&self) -> bool {
        cfg!(feature = "ai") && (self.ai_socket_asked || self.config.ai_socket)
    }

    /// Open or close the agents' socket, as [`Self::wants_ai_socket`] says. Closing it drops its
    /// clients.
    pub(crate) fn apply_ai_socket(&mut self) {
        if !self.wants_ai_socket() {
            if self.ai_server.take().is_some() {
                info!("the agents' socket is closed");
            }
        } else if self.ai_server.is_none() {
            match crate::ai::AiIpcServer::bind(&self.ai_socket_path) {
                Ok(server) => {
                    info!(path = %self.ai_socket_path.display(), "the agents' socket is open");
                    self.ai_server = Some(server);
                }
                Err(err) => tracing::error!(
                    "cannot listen on the agents' socket {}: {err}",
                    self.ai_socket_path.display()
                ),
            }
        }
    }

    /// Listen on the Sway IPC socket of [`Self::set_sockets`], and on the agents' if it is on,
    /// when the shell starts (`Shell::start`); they wake the engine's loop from then on.
    /// When `poise-host` relays the IPC socket (`relayed`), the shell listens beside it
    /// ([`poise_shell::ipc_relay_socket`]) and the host connects there for each client.
    pub fn bind_sockets(&mut self, relayed: bool) {
        let listens = if relayed {
            poise_shell::ipc_relay_socket(&self.ipc.socket_path)
        } else {
            self.ipc.socket_path.clone()
        };
        match crate::ipc::IpcServer::bind(&listens) {
            Ok(server) => self.ipc.server = Some(server),
            Err(err) => tracing::error!(
                "cannot listen on the IPC socket {}: {err}",
                listens.display()
            ),
        }
        self.apply_ai_socket();
    }

    /// The binding modes that have bindings, in the order of the config.
    pub(crate) fn binding_modes(&self) -> Vec<String> {
        let mut modes: Vec<String> = Vec::new();
        for binding in &self.keymap.bindings {
            if !modes.contains(&binding.mode) {
                modes.push(binding.mode.clone());
            }
        }
        modes
    }

    /// The config's `exec` and `exec_always` commands, for the first start of a session.
    #[must_use]
    pub fn startup_commands(&self) -> Vec<String> {
        self.config
            .startup_exec
            .iter()
            .chain(&self.config.startup_exec_always)
            .cloned()
            .collect()
    }

    /// Read the config file again and apply only the sections that changed; with an error in the
    /// file nothing changes, and [`Self::config_report`] has it. `primary_output`
    /// is the output whose wallpaper counts when no output has focus. Without a config file
    /// only the outputs are matched again. Who started without one may have written it since.
    pub fn reload_config(&mut self, primary_output: Option<OutputId>) -> Vec<ShellAction> {
        if self.config_path.is_none() && self.config.first_run.is_some() {
            self.config_path = PoiseConfig::find_auto(None);
        }
        let Some(path) = self.config_path.clone() else {
            return vec![ShellAction::ReloadOutputs];
        };
        let next = match PoiseConfig::load_without_errors(&path) {
            Ok(next) => next,
            Err(problems) => {
                warn!(path = %path.display(), "the config has errors, so nothing changed");
                log_problems(&problems);
                let report = config_report(Some(&path), InForce::Before, &problems);
                self.config_was_read(report);
                return vec![ShellAction::Redraw];
            }
        };
        info!(path = %path.display(), "reloaded config");
        log_problems(&next.parse_warnings);
        self.config_was_read(next.report(Some(&path)));
        let diff = self.config.diff(&next);
        // The config's own settings, also when it did not change; as sway, which starts anew.
        self.title_colors_set.clear();
        let restyle = !std::mem::take(&mut self.settings_set).is_empty() || diff.appearance_changed;
        let respace = gaps_differ(&self.wm, &self.config) || diff.layout_changed;
        if let Some(edge) = self.edge_mut() {
            edge.config.titles = next.appearance.for_look(LookKind::Edge).titles;
        }
        let mut actions = Vec::new();

        if diff.layout_changed {
            set_layout(&mut self.wm, &next);
        } else if respace {
            set_gaps(&mut self.wm, &next);
        }
        self.wm.forget_own_gaps();
        if diff.behavior_changed {
            self.wm.focus_wrapping = next.focus_wrapping;
        }
        if restyle {
            poise_render::font::update_font_description(next.appearance.font.clone());
            // `--look` and `poise_look` as a command hold until the file names another look.
            let look = if next.appearance.look == self.config.appearance.look {
                self.running_look()
            } else {
                next.appearance.look
            };
            let hide_lone_tab = self.wm.hide_lone_tab;
            set_appearance(&mut self.wm, &next.appearance, look);
            if !diff.appearance_changed {
                self.wm.hide_lone_tab = hide_lone_tab;
            }
            if look != self.running_look() {
                self.replace_look(&next.appearance, look);
            }
            self.dress_edge(&next.appearance);
            actions.push(ShellAction::DamageAll);
        }
        if diff.window_rules_changed {
            // Preserves `applied_window_rules` for unchanged rules so `for_window`
            // (e.g. `floating toggle`) never re-fires on reload.
            self.wm.set_window_rules(next.window_rules.clone());
            self.wm.set_window_assigns(next.window_assigns.clone());
            // It changes nothing that an event tells of.
            let _ = self.wm.apply_private_rules();
        }
        if diff.private_layers_changed {
            self.wm.private_layers.config = next.private_layers.clone();
        }
        if diff.workspace_outputs_changed {
            self.wm.workspace_outputs = next.workspace_outputs.clone();
        }
        if diff.keymap_changed {
            self.wm.workspace_bindings = next.bound_workspaces();
            self.keymap = resolve_keymap(&next);
            self.wm.binding_modes = self.binding_modes();
        }
        if diff.layer_effects_changed {
            // Replace the entire map so deleted `layer_effects` namespaces are removed.
            // World-space diffing in `sync_scene` damages only affected glass nodes.
            self.wm.layer_effects = next.layer_effects.clone();
        }
        if diff.wallpaper_changed || diff.outputs_changed {
            let wallpaper = self
                .wm
                .focused_output
                .or(primary_output)
                .and_then(|oid| self.wm.outputs.get(&oid))
                .and_then(|o| {
                    let id = format!("{} {} {}", o.make, o.model, o.serial);
                    next.wallpaper_for_output(&o.name, id.trim())
                })
                .or_else(|| next.wallpaper.wallpaper());
            actions.push(ShellAction::SetWallpaper(wallpaper));
        }

        self.config_raw = config_text(&next, Some(path.as_path()));
        let exec_always = next.startup_exec_always.clone();
        self.config = next;
        self.hide_cursor_set = HideCursor::default();
        self.refresh_engine_config();
        // Not here: an agent's own request may have asked for the reload.
        self.ai_socket_stale = true;

        if diff.input_changed {
            self.wm.input_devices = wm_input_devices(&self.config);
            actions.push(ShellAction::ApplyInput(Box::new(self.config.input.clone())));
        }
        if respace || restyle {
            let events = self.wm.relayout_all();
            actions.push(ShellAction::WmEvents(events));
        }
        if diff.outputs_changed || diff.workspace_outputs_changed {
            actions.push(ShellAction::ReloadOutputs);
        }
        actions.extend(exec_always.into_iter().map(ShellAction::Spawn));
        actions
    }
}

/// Every line that is not applied as it is written, in the log.
pub fn log_problems(problems: &[ConfigWarning]) {
    for w in problems {
        if w.error {
            tracing::error!("config error: {w}");
        } else {
            warn!("config warning: {w}");
        }
    }
}

fn set_layout(wm: &mut WmState, config: &PoiseConfig) {
    wm.default_layout = config.layout.default_layout;
    set_gaps(wm, config);
    wm.smart_gaps = config.layout.smart_gaps;
    wm.workspace_auto_back_and_forth = config.layout.workspace_auto_back_and_forth;
    wm.floating_min_size = config.layout.floating_minimum_size;
    wm.floating_max_size = config.layout.floating_maximum_size;
    wm.snap.enabled = config.layout.floating_snap;
}

/// The gaps that the config gives.
fn set_gaps(wm: &mut WmState, config: &PoiseConfig) {
    wm.inner_gap = config.layout.inner_gap;
    wm.outer_gap = config.layout.outer_gap;
    wm.side_gaps = config.layout.side_gaps;
    wm.workspace_gaps.clone_from(&config.workspace_gaps);
}

/// Whether a command changed gaps since the config was read.
fn gaps_differ(wm: &WmState, config: &PoiseConfig) -> bool {
    wm.inner_gap != config.layout.inner_gap
        || wm.outer_gap != config.layout.outer_gap
        || wm.side_gaps != config.layout.side_gaps
        || wm.workspace_gaps != config.workspace_gaps
        || wm.workspaces.values().any(|w| !w.gaps.is_empty())
}

pub(crate) fn set_appearance(wm: &mut WmState, appearance: &AppearanceConfig, look: LookKind) {
    wm.settings_now = std::sync::Arc::new(appearance.settings_now(look));
    let appearance = appearance.for_look(look);
    wm.border_width = appearance.border_width;
    wm.floating_border_width = appearance.floating_border_width;
    wm.smart_borders = appearance.smart_borders;
    wm.hide_edge_borders = appearance.hide_edge_borders;
    wm.hide_lone_tab = appearance.hide_lone_tab;
    wm.default_blur_enabled = appearance.blur.enabled;
    wm.default_shadows_enabled = appearance.shadow.enabled;
    wm.smart_corner_radius = appearance.smart_corner_radius;
}

/// Give the edge look its settings, at start and at every reload.
pub(crate) fn set_look(look: &mut ReconcilerConfig, appearance: &AppearanceConfig) {
    let explicit = appearance.explicit;
    let appearance = appearance.for_look(LookKind::Edge);
    look.edge = EdgeStyle {
        title_padding: explicit.title_padding,
        title_align: appearance
            .titles
            .filter(|_| explicit.title_align)
            .map(|t| t.align),
        shadows: appearance.shadow.enabled,
        shadow: explicit.shadow_shape.then_some(appearance.shadow),
        settings: appearance.edge,
        dim: appearance.dim,
    };
    // Without a time for `move` nothing uses it but the overview and a swipe.
    let spring = appearance.motion().spring;
    look.spring = spring.unwrap_or_else(|| appearance.spring_config());
    look.animate_layout = appearance.animates();
    look.border_width = appearance.border_width;
    look.titles = appearance.titles;
    look.font = appearance.font;
    look.corner_radius = appearance.corner_radius;
    look.corner_exponent = appearance.corner_exponent;
    look.focused_border = appearance.focused_border;
    look.blur = appearance.blur;
    look.animation_duration_ms = appearance.animation_duration_ms;
    look.open_scale = appearance.open_scale;
}

/// Draw with `colors` for `class`, whatever the config says.
pub(crate) fn set_title_colors(
    look: &mut ReconcilerConfig,
    class: TitleClass,
    colors: TitleColors,
) {
    let ring = look.focused_border.to_linear_rgba().to_srgba();
    let titles = look.titles.get_or_insert_with(|| {
        // The other classes stay as the look has them without a sway config.
        let mut titles = TitleBars::default();
        titles.focused.child_border = ring;
        titles.focused.indicator = ring;
        titles
    });
    *titles.colors_mut(class) = colors;
}

/// The input devices IPC `get_inputs` reports: one keyboard, pointer and touchpad with the
/// config's settings.
#[must_use]
pub fn wm_input_devices(config: &PoiseConfig) -> Vec<InputDeviceInfo> {
    let accel_name = |profile: AccelProfile| match profile {
        AccelProfile::Adaptive => "adaptive",
        AccelProfile::Flat => "flat",
    };
    let input = &config.input;
    vec![
        InputDeviceInfo {
            identifier: "1:1:poise-keyboard".to_string(),
            name: "Poise Keyboard".to_string(),
            input_type: "keyboard".to_string(),
            vendor: 1,
            product: 1,
            repeat_delay: Some(input.repeat_delay),
            repeat_rate: Some(input.repeat_rate),
            natural_scroll: None,
            accel_profile: None,
            pointer_accel: None,
            tap: None,
            dwt: None,
            middle_emulation: None,
            click_method: None,
            scroll_factor: None,
        },
        InputDeviceInfo {
            identifier: "2:1:poise-pointer".to_string(),
            name: "Poise Pointer".to_string(),
            input_type: "pointer".to_string(),
            vendor: 2,
            product: 1,
            repeat_delay: None,
            repeat_rate: None,
            natural_scroll: Some(input.pointer.natural_scroll),
            accel_profile: Some(accel_name(input.pointer.accel_profile).to_string()),
            pointer_accel: Some(input.pointer.pointer_accel),
            tap: None,
            dwt: None,
            middle_emulation: None,
            click_method: None,
            scroll_factor: None,
        },
        InputDeviceInfo {
            identifier: "2:2:poise-touchpad".to_string(),
            name: "Poise Touchpad".to_string(),
            input_type: "touchpad".to_string(),
            vendor: 2,
            product: 2,
            repeat_delay: None,
            repeat_rate: None,
            natural_scroll: Some(input.touchpad.natural_scroll),
            accel_profile: Some(accel_name(input.touchpad.accel_profile).to_string()),
            pointer_accel: Some(input.touchpad.pointer_accel),
            tap: Some(input.touchpad.tap),
            dwt: Some(input.touchpad.dwt),
            middle_emulation: Some(input.touchpad.middle_emulation),
            click_method: Some(input.touchpad.click_method.clone()),
            scroll_factor: Some(input.touchpad.scroll_factor),
        },
    ]
}

/// The text `GET_CONFIG` answers with: the config file Poise loaded, verbatim, as sway answers with
/// the main file it read (includes are not expanded). Clients parse it: Posture's held-Super sheet
/// builds its rows from the `bindsym` lines, and a TOML dump of the parsed config has none. Only a
/// session without a file gets the text of `PoiseConfig::first_run`, or a TOML dump of a config that a
/// test made.
#[must_use]
pub fn config_text(config: &PoiseConfig, path: Option<&std::path::Path>) -> String {
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .or_else(|| config.first_run.clone())
        .unwrap_or_else(|| config.to_toml_string())
}
