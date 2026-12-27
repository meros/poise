//! The settings of a config that stand on a line of their own: `gaps inner 8`, `for_window ...`.

use std::path::Path;

use poise_types::{LookKind, Setting, TitleClass, TitleColors};
use poise_wm::{
    BORDER_CSD, BORDER_NORMAL, FocusWrapping, HideEdgeBorders, LayoutMode, NoEffect,
    ParseCommandError, SmartBorders, SmartGaps, WorkspaceAssignment, is_word_of_sway_only,
    parse_assign_rule, parse_for_window_rule, parse_gap, parse_private_layer, parse_sway_commands,
    set_gap,
};

use super::words::strip_exec_prefix;
use super::{
    At, ParseCtx, Refused, parse_floating_modifier, parse_size_pair, parse_sway_bool,
    parse_zoom_modifier,
};
use crate::{FocusFollowsMouse, FocusOnWindowActivation, PoiseConfig, XwaylandMode};

const MOUSE_WARPING: NoEffect = NoEffect {
    what: "mouse_warping",
    instead: "the pointer stays where it is when the focus moves",
};

const TITLEBAR_BORDER: NoEffect = NoEffect {
    what: "titlebar_border_thickness",
    instead: "a title has a hairline that belongs to the look",
};

const HIDE_EDGE_BORDERS: NoEffect = NoEffect {
    what: "hide_edge_borders vertical|horizontal|both",
    instead: "windows keep their borders at the edge of the screen",
};

/// A line outside of any block, in its words.
pub(super) struct Directive<'a> {
    pub at: At<'a>,
    /// All of it, as written.
    pub line: &'a str,
    pub name: &'a str,
    pub args: &'a [String],
}

impl Directive<'_> {
    /// The first word after the name.
    fn value(&self) -> Option<&str> {
        self.args.first().map(String::as_str)
    }

    fn words(&self) -> Vec<&str> {
        self.args.iter().map(String::as_str).collect()
    }
}

impl ParseCtx {
    /// Apply one line. `base_dir` is where a relative `include` starts.
    pub(super) fn directive(&mut self, d: &Directive<'_>, base_dir: Option<&Path>) {
        let value = d.value();
        match d.name {
            "include" => self.handle_include(d.args, base_dir, d.at),
            "assign" => self.rule(d, parse_assign_rule(d.line), |c, rule| {
                c.window_assigns.push(rule);
            }),
            "for_window" => self.rule(d, parse_for_window_rule(d.line), |c, rule| {
                c.window_rules.push(rule);
            }),
            "gaps" => match parse_gap(&d.words()) {
                Ok(gap) => {
                    let layout = &mut self.cfg.layout;
                    set_gap(
                        &mut layout.inner_gap,
                        &mut layout.outer_gap,
                        &mut layout.side_gaps,
                        gap,
                    );
                }
                Err(bad) => self.bad_value(d.at, bad),
            },
            "smart_gaps" => {
                let mode = value.and_then(SmartGaps::parse);
                self.set(d, mode, "expected on|off|inverse_outer", |c, mode| {
                    c.layout.smart_gaps = mode;
                });
            }
            "smart_borders" => {
                let mode = value.and_then(SmartBorders::parse);
                self.set(d, mode, "expected on|no_gaps|off", |c, mode| {
                    c.appearance.smart_borders = mode;
                });
            }
            "hide_edge_borders" => self.hide_edge_borders(d),
            name if Setting::NAMES.contains(&name) => {
                self.setting(name, d.args, d.at);
                match (name, value) {
                    ("default_border", Some("normal")) => self.no_effect(d.at, BORDER_NORMAL),
                    ("default_border" | "default_floating_border", Some("csd")) => {
                        self.no_effect(d.at, BORDER_CSD);
                    }
                    _ => {}
                }
            }
            "floating_modifier" => {
                let modifier = parse_floating_modifier(d.args);
                let message = "invalid floating_modifier directive";
                self.set(d, modifier, message, |c, m| c.floating_modifier = m);
            }
            "poise_zoom_modifier" => {
                let keys = value.and_then(parse_zoom_modifier);
                self.set(
                    d,
                    keys,
                    "expected modifiers such as Mod4+Ctrl, or none",
                    |c, m| {
                        c.zoom_modifier = m;
                    },
                );
            }
            "floating_minimum_size" => {
                let size = parse_size_pair(d.args);
                self.set(d, size, "expected '<width> x <height>'", |c, size| {
                    c.layout.floating_minimum_size = size;
                });
            }
            "floating_maximum_size" => {
                let size = parse_size_pair(d.args);
                self.set(d, size, "expected '<width> x <height>'", |c, size| {
                    c.layout.floating_maximum_size = size;
                });
            }
            "poise_overview_gesture" => {
                let fingers = value.and_then(parse_finger_count);
                self.set(d, fingers, "expected 2..5 or off", |c, n| {
                    c.overview_swipe_fingers = (n > 0).then_some(n).into_iter().collect();
                    c.workspace_swipe_fingers = n;
                });
            }
            "poise_strip_gesture" => {
                let fingers = value.and_then(parse_finger_count);
                self.set(d, fingers, "expected 2..5 or off", |c, n| {
                    c.strip_swipe_fingers = n;
                });
            }
            "floating_snap" => {
                let on = value.and_then(parse_sway_bool);
                self.set(d, on, "expected on|off", |c, on| {
                    c.layout.floating_snap = on;
                });
            }
            "settle_hold_ms" => {
                let ms = value.and_then(|v| v.parse::<u64>().ok());
                self.set(d, ms, "expected milliseconds", |c, ms| {
                    c.layout.settle_hold_ms = ms;
                });
            }
            "workspace_auto_back_and_forth" => {
                let on = value.and_then(parse_sway_bool);
                self.set(d, on, "expected yes|no", |c, on| {
                    c.layout.workspace_auto_back_and_forth = on;
                });
            }
            "mouse_warping" => match value {
                Some("none") => {}
                Some("output" | "container") => self.no_effect(d.at, MOUSE_WARPING),
                _ => self.expected(d, "expected output|container|none"),
            },
            "xwayland" => {
                let mode = value.and_then(XwaylandMode::parse);
                self.set(d, mode, "expected enable|disable|force", |c, mode| {
                    c.xwayland = mode;
                });
            }
            "focus_follows_mouse" => {
                let mode = value.and_then(FocusFollowsMouse::parse);
                self.set(d, mode, "expected yes|no|always", |c, mode| {
                    c.focus_follows_mouse = mode;
                });
            }
            "focus_wrapping" => {
                let wrapping = value.and_then(FocusWrapping::parse);
                self.set(d, wrapping, "expected yes|no|force|workspace", |c, w| {
                    c.focus_wrapping = w;
                });
            }
            "focus_on_window_activation" => {
                let mode = value.and_then(FocusOnWindowActivation::parse);
                self.set(d, mode, "expected smart|urgent|focus|none", |c, mode| {
                    c.focus_on_window_activation = mode;
                });
            }
            // Layout of the containers that windows open in at the top of a workspace.
            "workspace_layout" => {
                let layout = match value {
                    Some("tabbed") => Some(LayoutMode::Tabbed),
                    Some("stacking" | "stacked") => Some(LayoutMode::Stacked),
                    Some("default") => Some(LayoutMode::SplitH),
                    _ => None,
                };
                let message = "expected default|stacking|tabbed, ignored";
                self.set(d, layout, message, |c, layout| {
                    c.layout.default_layout = layout;
                });
            }
            "poise_look" => {
                let look = value.and_then(LookKind::parse);
                self.set(d, look, "expected edge or retro", |c, look| {
                    c.appearance.look = look;
                });
            }
            "poise_config_error" => {
                let on = value.and_then(parse_sway_bool);
                self.set(d, on, "expected on|off, ignored", |c, on| {
                    c.config_error = on;
                });
            }
            "poise_ai_socket" => {
                let on = value.and_then(parse_sway_bool);
                self.set(d, on, "expected on|off, ignored", |c, on| c.ai_socket = on);
            }
            "hide_lone_tab" => {
                let on = value.and_then(|v| match v {
                    "active" => Some(true),
                    "inactive" => Some(false),
                    v => parse_sway_bool(v),
                });
                self.set(d, on, "expected on|off, ignored", |c, on| {
                    c.appearance.hide_lone_tab = on;
                });
            }
            "client.focused" | "client.focused_inactive" | "client.unfocused" | "client.urgent" => {
                self.title_colors(d)
            }
            "titlebar_border_thickness" => {
                if d.args.len() == 1 && d.args[0].parse::<u16>().is_ok() {
                    self.no_effect(d.at, TITLEBAR_BORDER);
                } else {
                    self.expected(d, "expected whole pixels, ignored");
                }
            }
            "output" if d.args.len() >= 2 => self.apply_output(&d.args[0], &d.args[1..], d.at),
            "input" if d.args.len() >= 2 => self.apply_input(&d.args[0], &d.args[1..], d.at),
            "seat" if d.args.len() >= 2 => self.apply_seat(&d.args[1..], d.at),
            "workspace" => self.workspace(d),
            "layer_effects" => {
                if let [namespace, effects @ ..] = d.args
                    && !effects.is_empty()
                {
                    self.apply_layer_effects(namespace.clone(), &effects.join(" "), d.at);
                } else {
                    let expected = "expected `layer_effects <namespace> <effects>`";
                    self.wrong(d.at, d.name, expected);
                }
            }
            "poise_private_layer" => {
                let layer = parse_private_layer(&d.words());
                let message = "expected <namespace> on|off|auto, ignored";
                self.set(d, layer, message, |c, (name, private)| match private {
                    Some(on) => {
                        c.private_layers.insert(name, on);
                    }
                    None => {
                        c.private_layers.remove(&name);
                    }
                });
            }
            "exec" => self.exec(d, |c| &mut c.startup_exec),
            "exec_always" => self.exec(d, |c| &mut c.startup_exec_always),
            "poise_keep_ready" => self.exec(d, |c| &mut c.keep_ready),
            // No effect in sway either; there for i3 configs.
            "client.placeholder" | "client.background" => {}
            word if is_word_of_sway_only(word) => {
                self.warn(d.at, word, "not supported by Poise, ignored");
            }
            other => {
                let message = if parse_sway_commands(d.line).is_ok() {
                    "a command and not a setting: bind it to a key, or run it with `exec \
                     swaymsg`"
                        .to_string()
                } else {
                    format!("no setting has the name '{other}'")
                };
                self.wrong(d.at, other, message);
            }
        }
    }

    /// Set what was read, or say what was expected.
    fn set<T>(
        &mut self,
        d: &Directive<'_>,
        read: Option<T>,
        message: &str,
        put: impl FnOnce(&mut PoiseConfig, T),
    ) {
        match read {
            Some(value) => put(&mut self.cfg, value),
            None => self.expected(d, message),
        }
    }

    fn expected(&mut self, d: &Directive<'_>, message: &str) {
        self.wrong(d.at, d.name, format!("{message}: {}", d.line));
    }

    /// A rule for windows, with commands in it.
    fn rule<T>(
        &mut self,
        d: &Directive<'_>,
        read: Result<T, ParseCommandError>,
        put: impl FnOnce(&mut PoiseConfig, T),
    ) {
        match read {
            Ok(rule) => {
                self.check_commands(d.at, d.line);
                put(&mut self.cfg, rule);
            }
            Err(err) => self.tell(d.at, d.name.to_string(), err.into()),
        }
    }

    fn hide_edge_borders(&mut self, d: &Directive<'_>) {
        let arg = match d.value() {
            Some("--i3") => {
                self.hide_lone_tab_as_i3 = Some((d.at.file.map(Path::to_path_buf), d.at.line));
                d.args.get(1).map(String::as_str)
            }
            other => other,
        };
        if let Some(mode) = arg.and_then(HideEdgeBorders::parse) {
            self.cfg.appearance.hide_edge_borders = mode;
        } else if let Some("vertical" | "horizontal" | "both") = arg {
            self.cfg.appearance.hide_edge_borders = HideEdgeBorders::None;
            self.no_effect(d.at, HIDE_EDGE_BORDERS);
        } else {
            self.expected(d, "invalid hide_edge_borders directive");
        }
    }

    /// `client.focused` and the others: the colours of a title and its border.
    fn title_colors(&mut self, d: &Directive<'_>) {
        let Some(class) = TitleClass::from_directive(d.name) else {
            return;
        };
        match TitleColors::parse(class, d.args) {
            Ok(colors) => {
                let oklch = colors.child_border.to_linear().to_oklab().to_oklch();
                if class == TitleClass::Focused {
                    self.cfg.appearance.focused_border = oklch;
                }
                *self.titles().colors_mut(class) = colors;
            }
            Err(message) => self.wrong(d.at, d.name, format!("{message}, ignored")),
        }
    }

    /// `workspace <name> output <outputs>` and `workspace <name> gaps <kind> <amount>`.
    fn workspace(&mut self, d: &Directive<'_>) {
        match d.args {
            [name, word, outputs @ ..] if word == "output" && !outputs.is_empty() => {
                let all = &mut self.cfg.workspace_outputs;
                all.retain(|a| a.workspace != *name);
                all.push(WorkspaceAssignment {
                    workspace: name.clone(),
                    outputs: outputs.to_vec(),
                });
            }
            [name, word, gap @ ..] if word == "gaps" => {
                let gap: Vec<&str> = gap.iter().map(String::as_str).collect();
                match parse_gap(&gap) {
                    Ok((kind, value)) => {
                        let own = self.cfg.workspace_gaps.entry(name.clone()).or_default();
                        own.set(kind, Some(value));
                    }
                    Err(bad) => {
                        let directive = format!("workspace {name} {}", bad.written);
                        self.wrong(d.at, directive, bad.expects);
                    }
                }
            }
            args => {
                let message = format!(
                    "only `workspace <name> output <outputs>` and `workspace <name> gaps <kind> \
                     <amount>` are supported, ignored: {}",
                    d.line
                );
                // Sway goes there at the start.
                let why = match args {
                    [_] => Refused::Without(message),
                    _ => Refused::Wrong(message),
                };
                self.tell(d.at, d.name.to_string(), why);
            }
        }
    }

    /// A command to run at the start, or at each reload too.
    fn exec(&mut self, d: &Directive<'_>, list: impl FnOnce(&mut PoiseConfig) -> &mut Vec<String>) {
        let command = strip_exec_prefix(d.line, d.name);
        if command.is_empty() {
            self.wrong(d.at, d.name, "expected a command");
        } else {
            list(&mut self.cfg).push(command);
        }
    }
}

/// How many fingers make a swipe the shell's. 0 for none.
fn parse_finger_count(word: &str) -> Option<u32> {
    match word.to_ascii_lowercase().as_str() {
        "off" | "none" | "0" => Some(0),
        v => v.parse::<u32>().ok().filter(|n| (2..=5).contains(n)),
    }
}
