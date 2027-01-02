//! The config, as the shell keeps it: what it sets in the WM and the look, at start and whenever
//! a setting changes, and what it hands the engine (input settings, outputs, wallpaper, commands
//! to start).

use std::path::PathBuf;

use poise_config::{AppearanceConfig, ConfigWarning, Keymap, LookKind, PoiseConfig, config_report};
use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_look_retro::{Align, Theme};
use poise_shell::{Effect, Effects, Engine};
use poise_types::{FontDescription, InForce, TitleAlign};
use poise_wm::{WmCommand, WmEvent, WmState};
use tracing::{info, warn};

use crate::ShellI3;
use crate::bindings::resolve_keymap;

impl ShellI3 {
    /// What `reload` asks before it says that it worked.
    pub(crate) fn config_check(&self) -> poise_wm::ConfigCheck {
        let (path, first_run) = (self.config_path.clone(), self.file.first_run.is_some());
        poise_wm::ConfigCheck((path.is_some() || first_run).then(|| {
            let check = move || match path.clone().or_else(|| PoiseConfig::find_auto(None)) {
                Some(path) => crate::config_notice::check_config(&path),
                None => Ok(()),
            };
            std::sync::Arc::new(check) as _
        }))
    }

    /// Let the settings of the file, with what commands set over them, take effect: the one way,
    /// for a command, a reload and a live switch. All follows from [`Self::file`] and
    /// [`WmState::overrides`]; what came before only says what need not be done again. The
    /// windows are laid out again when a setting moves them, or with `lay_out`.
    pub(crate) fn apply_settings(&mut self, lay_out: bool, fx: &mut Effects) -> Vec<WmEvent> {
        let next = self.file.with(&self.wm.overrides);
        let before = std::mem::replace(&mut self.config, next);
        let laid_out_with = self.wm.layout_settings();
        let mut events = give_wm(&mut self.wm, &self.config, &self.keymap);
        let look = self.config.appearance.clone();
        if look.font != before.appearance.font {
            poise_render::font::update_font_description(look.font.clone());
        }
        if look.look != before.appearance.look {
            self.replace_look(&look);
        } else if look != before.appearance {
            self.dress_look(&look);
        }
        if look != before.appearance {
            fx.push(Effect::DamageAll);
        }
        self.refresh_engine_config();
        fx.push(Effect::Configure(Box::new(self.engine.clone())));
        fx.push(Effect::Wallpaper(self.engine.wallpaper.wallpaper()));
        if lay_out || self.wm.layout_settings() != laid_out_with {
            events.extend(self.wm.relayout_all());
        }
        events
    }

    /// Build [`ShellI3::engine_config`] again from the config and the resolved keymap.
    pub(crate) fn refresh_engine_config(&mut self) {
        let locked = crate::bindings::locked_bindings(&self.keymap);
        let mut engine = self.config.engine_config();
        engine.input.settle();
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
        Self::factory_with_look(None, config, config_path, None)
    }

    /// [`Self::factory`] with the look of `--look`, which wins over the file, and the folder where
    /// it remembers what the user allows.
    #[must_use]
    pub fn factory_with_look(
        look: Option<LookKind>,
        mut config: PoiseConfig,
        config_path: Option<PathBuf>,
        state_dir: Option<PathBuf>,
    ) -> poise_shell::ShellFactory {
        config.appearance.look = look.unwrap_or(config.appearance.look);
        poise_shell::ShellFactory::new(move |args| {
            let animate = config.appearance.animates();
            let mut shell = Self::new(config.clone(), config_path.clone(), animate)
                .keeping_state_in(state_dir.clone());
            shell.look_asked = look;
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

    /// Read the config again and start from it, as sway does: what commands set goes, but for what
    /// [`poise_wm::Overrides::forget`] keeps, and the binding mode is `default`. With an error in
    /// the file nothing changes, and [`Self::config_report`] has it. Without a file it is the
    /// config that Poise started with; who started without one may have written it since.
    pub fn reload(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        // What the look reads of the config is compared, but a reload is rare: draw anew.
        self.look.invalidate();
        if self.config_path.is_none() && self.file.first_run.is_some() {
            self.config_path = PoiseConfig::find_auto(None);
        }
        let mut next = match self.config_path.clone().map(|path| self.read_config(&path)) {
            None => self.file.clone(),
            Some(Some(next)) => next,
            Some(None) => return fx.push(Effect::Redraw),
        };
        next.appearance.look = self.look_asked.unwrap_or(next.appearance.look);
        let same_look = next.appearance.look == self.file.appearance.look;
        self.wm.overrides.forget(same_look);
        let last = std::mem::replace(&mut self.file, next);
        self.keymap = resolve_keymap(&self.file);
        let had_own_gaps = self.wm.forget_own_gaps();
        // Not here: an agent's own request may have asked for the reload.
        self.ai_socket_stale = true;

        let mut events = self.apply_settings(had_own_gaps, fx);
        self.shortcuts_after_reload(fx);
        events.extend(self.wm.apply(WmCommand::SetBindingMode("default".into())));
        self.handle_wm_events(eng, events, fx);
        // Also when the file is the same: a command may have changed an output since.
        fx.push(Effect::ReloadOutputs {
            changed: self.config_path.is_none()
                || last.outputs != self.file.outputs
                || last.workspace_outputs != self.file.workspace_outputs,
        });
        if self.config_path.is_some() {
            let again = self.file.startup_exec_always.iter().cloned();
            again.for_each(|command| fx.push(Effect::Spawn(command)));
        }
    }

    /// The config in the file at `path`, and what is wrong with it told. `None`: it has errors.
    fn read_config(&mut self, path: &std::path::Path) -> Option<PoiseConfig> {
        match PoiseConfig::load_without_errors(path) {
            Ok(next) => {
                info!(path = %path.display(), "reloaded config");
                log_problems(&next.parse_warnings);
                self.config_was_read(next.report(Some(path)));
                self.config_raw = config_text(&next, Some(path));
                Some(next)
            }
            Err(problems) => {
                warn!(path = %path.display(), "the config has errors, so nothing changed");
                log_problems(&problems);
                self.config_was_read(config_report(Some(path), InForce::Before, &problems));
                None
            }
        }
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

/// Give the WM all that it reads of `config`, at start and after each change. Same settings change
/// nothing. What it returns is from rules that make open windows private.
pub(crate) fn give_wm(wm: &mut WmState, config: &PoiseConfig, keymap: &Keymap) -> Vec<WmEvent> {
    let layout = &config.layout;
    wm.default_layout = layout.default_layout;
    wm.inner_gap = layout.inner_gap;
    wm.outer_gap = layout.outer_gap;
    wm.side_gaps = layout.side_gaps;
    wm.workspace_gaps.clone_from(&config.workspace_gaps);
    wm.smart_gaps = layout.smart_gaps;
    wm.workspace_auto_back_and_forth = layout.workspace_auto_back_and_forth;
    wm.floating_min_size = layout.floating_minimum_size;
    wm.floating_max_size = layout.floating_maximum_size;
    wm.snap.enable(layout.floating_snap);
    wm.focus_wrapping = config.focus_wrapping;

    wm.settings_now = std::sync::Arc::new(config.settings_now());
    let appearance = config.appearance.for_look(config.appearance.look);
    wm.border_width = appearance.border_width;
    wm.floating_border_width = appearance.floating_border_width;
    wm.floating_border = appearance.floating_border;
    wm.smart_borders = appearance.smart_borders;
    wm.hide_edge_borders = appearance.hide_edge_borders;
    wm.hide_lone_tab = appearance.hide_lone_tab;
    wm.default_blur_enabled = appearance.blur.enabled;
    wm.default_shadows_enabled = appearance.shadow.enabled;
    wm.smart_corner_radius = appearance.smart_corner_radius;

    wm.workspace_outputs.clone_from(&config.workspace_outputs);
    wm.workspace_bindings = config.bound_workspaces();
    wm.binding_modes = modes_of(config, keymap);
    wm.layer_effects.clone_from(&config.layer_effects);
    wm.config_private_layers.clone_from(&config.private_layers);
    wm.set_window_assigns(&config.window_assigns);
    wm.set_no_focus(&config.no_focus);
    if wm.window_rules == config.window_rules {
        return Vec::new();
    }
    // A rule that was there before does not run again on the windows it ran on.
    wm.set_window_rules(config.window_rules.clone());
    wm.apply_private_rules()
}

/// The binding modes that have bindings, in the order of the config.
fn modes_of(config: &PoiseConfig, keymap: &Keymap) -> Vec<String> {
    let mut modes: Vec<String> = Vec::new();
    let keys = keymap.bindings.iter().map(|b| &b.mode);
    for mode in keys.chain(config.mouse_bindings.iter().map(|b| &b.mode)) {
        if !modes.contains(mode) {
            modes.push(mode.clone());
        }
    }
    modes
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
    // Without a time for `move` nothing uses it but the stage.
    let spring = appearance.motion().spring;
    look.spring = spring.unwrap_or_else(|| appearance.spring_config());
    look.animate_layout = appearance.animates();
    look.border_width = appearance.border_width;
    look.titles = appearance.titles;
    look.font = appearance.font;
    look.parts = appearance.parts;
    look.corner_radius = appearance.corner_radius;
    look.corner_exponent = appearance.corner_exponent;
    look.focused_border = appearance.focused_border;
    look.blur = appearance.blur;
    look.animation_duration_ms = appearance.animation_duration_ms;
    look.open_scale = appearance.open_scale;
}

/// The colours and sizes of the retro look. It has its own border and its titles in the middle,
/// unless the config says otherwise.
pub(crate) fn retro_theme(appearance: &AppearanceConfig) -> Theme {
    let explicit = appearance.explicit;
    let plain = Theme::default();
    let align = (appearance.titles)
        .filter(|_| explicit.title_align)
        .map(|t| match t.align {
            TitleAlign::Left => Align::Left,
            TitleAlign::Center => Align::Centre,
            TitleAlign::Right => Align::Right,
        });
    let font_size = appearance.font.as_ref().and_then(FontDescription::size_px);
    Theme {
        border: if explicit.border_width {
            appearance.border_width
        } else {
            plain.border
        },
        title_align: align.unwrap_or(plain.title_align),
        font_size: font_size.unwrap_or(plain.font_size),
        dim_inactive: appearance.dim.amount,
        ..plain
    }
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
