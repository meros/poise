//! Sway / SwayFX configuration file parser (`~/.config/sway/config`).
//!
//! Lets users dogfood Poise directly with their existing Sway/SwayFX config:
//! `bindsym`, `bindswitch`, `mode { ... }`, `input { ... }`, `output { bg ... }`,
//! `gaps`, `corner_radius`, `blur*`, `shadow*`, `for_window`, `workspace ... output ...`, `layer_effects { ... }`,
//! `exec` / `exec_always`, `client.focused` colors, `bindgesture`, and
//! `seat * shortcuts_inhibitor enable|disable`.

mod binding;
mod gesture;
mod include;
mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::bindings::{Keybinding, SwitchBinding};
use binding::{binding_without_effect, is_binding, parse_bindswitch, parse_bindsym};
use gesture::{GestureLines, command_of};
use include::{expand_glob, has_glob_meta, resolve_include_pattern};
use poise_input::{Modifiers, ShortcutsInhibitorPolicy};
use poise_types::{BadValue, HideCursor, Setting, TitleBars, TitleClass, TitleColors};
use poise_wm::{
    BACKGROUND_FALLBACK, BORDER_NORMAL, FocusWrapping, HideEdgeBorders, LayoutMode, NoEffect,
    ParseCommandError, SmartBorders, SmartGaps, TRANSFORM_DIRECTION, WorkspaceAssignment,
    is_unsupported_output_setting, is_word_of_sway_only, layer_effects_without_effect,
    parse_assign_rule, parse_for_window_rule, parse_gap, parse_output_directive,
    parse_private_layer, parse_sway_commands, set_gap, split_output_directives, without_effect,
};
use words::{expand_vars, join_continuations, split_tokens, strip_exec_prefix, strip_keyword};

use crate::{
    ConfigWarning, FloatingModifierConfig, FocusFollowsMouse, FocusOnWindowActivation, PoiseConfig,
    WallpaperConfig,
};

/// Result of parsing a Sway/SwayFX configuration file or string, including structured warnings.
#[derive(Debug, Clone, PartialEq)]
pub struct SwayParseResult {
    pub config: PoiseConfig,
    pub warnings: Vec<ConfigWarning>,
}

/// Why a line is not applied as it is written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// It is a mistake, in sway too.
    Wrong(String),
    /// Sway has it and Poise does not.
    Without(String),
}

impl From<ParseCommandError> for Refused {
    fn from(error: ParseCommandError) -> Self {
        match error {
            ParseCommandError::Unsupported(message) => Self::Without(format!("{message}, ignored")),
            other => Self::Wrong(other.to_string()),
        }
    }
}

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

const HIDE_EDGE_BORDERS_I3: NoEffect = NoEffect {
    what: "hide_edge_borders --i3",
    instead: "write `hide_lone_tab on` to hide the title of a window alone in its tabs",
};

enum BlockKind {
    Mode(String),
    Input(String),
    Output(String),
    Seat,
    /// Namespace and the line the block starts on.
    LayerEffects(String, usize),
    /// `poise_edge { ... }`.
    Edge,
    /// How many blocks are open in it.
    Ignored(u32),
}

struct ParseCtx {
    cfg: PoiseConfig,
    vars: BTreeMap<String, String>,
    custom_bindings: Vec<Keybinding>,
    switch_bindings: Vec<SwitchBinding>,
    gestures: GestureLines,
    warnings: Vec<ConfigWarning>,
    /// What [`Self::no_effect`] warned about: once each, not per line.
    without_effect: BTreeSet<&'static str>,
    /// Where `hide_edge_borders --i3` is.
    hide_lone_tab_as_i3: Option<(Option<PathBuf>, usize)>,
    include_stack: Vec<PathBuf>,
}

impl ParseCtx {
    fn new() -> Self {
        let mut cfg = PoiseConfig::default();
        // A sway config expects SwayFX's round corners.
        cfg.appearance.corner_exponent = 2.0;
        // And sway's title bars, with sway's defaults until the config says otherwise.
        cfg.appearance.titles = Some(TitleBars::default());
        Self {
            cfg,
            vars: BTreeMap::new(),
            custom_bindings: Vec::new(),
            switch_bindings: Vec::new(),
            gestures: GestureLines::default(),
            warnings: Vec::new(),
            without_effect: BTreeSet::new(),
            hide_lone_tab_as_i3: None,
            include_stack: Vec::new(),
        }
    }

    /// A line that sway would not take either, or a mistake in one of Poise's own: an error.
    fn wrong(
        &mut self,
        file: Option<&Path>,
        line: usize,
        directive: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.tell(file, line, directive.into(), Refused::Wrong(message.into()));
    }

    /// A line that is right for sway and has no effect here: a warning.
    fn warn(
        &mut self,
        file: Option<&Path>,
        line: usize,
        directive: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.tell(
            file,
            line,
            directive.into(),
            Refused::Without(message.into()),
        );
    }

    fn tell(&mut self, file: Option<&Path>, line: usize, directive: String, why: Refused) {
        let (error, message) = match why {
            Refused::Wrong(message) => (true, message),
            Refused::Without(message) => (false, message),
        };
        self.warnings.push(ConfigWarning {
            file: file.map(Path::to_path_buf),
            line,
            directive,
            message,
            error,
        });
    }

    /// Warn that something is read and has no effect, the first time it comes up.
    fn no_effect(&mut self, file: Option<&Path>, line: usize, found: NoEffect) {
        if self.without_effect.insert(found.what) {
            self.warn(file, line, found.what, found.to_string());
        }
    }

    /// The same for all that a command list holds.
    fn check_commands(&mut self, file: Option<&Path>, line: usize, commands: &str) {
        for found in without_effect(commands) {
            self.no_effect(file, line, found);
        }
    }

    fn check_binding(&mut self, file: Option<&Path>, line: usize, text: &str, commands: &str) {
        let options = text.strip_suffix(commands).unwrap_or(text);
        for found in binding_without_effect(options) {
            self.no_effect(file, line, found);
        }
        self.check_commands(file, line, commands);
    }

    /// The title bars being configured; a sway config always has them.
    fn titles(&mut self) -> &mut TitleBars {
        self.cfg
            .appearance
            .titles
            .get_or_insert_with(TitleBars::default)
    }

    fn finish(mut self) -> SwayParseResult {
        if let Some((file, line)) = self.hide_lone_tab_as_i3.take()
            && !self.cfg.appearance.hide_lone_tab
        {
            self.no_effect(file.as_deref(), line, HIDE_EDGE_BORDERS_I3);
        }
        if !self.custom_bindings.is_empty() {
            self.cfg.custom_keybindings = self.custom_bindings;
        }
        self.cfg.switch_bindings = self.switch_bindings;
        (self.cfg.gesture_bindings, self.cfg.swipe_follows) = self.gestures.finish();
        self.cfg.parse_warnings = self.warnings.clone();
        SwayParseResult {
            config: self.cfg,
            warnings: self.warnings,
        }
    }

    fn parse_str(&mut self, src: &str, base_dir: Option<&Path>, current_file: Option<&Path>) {
        let mut block: Option<BlockKind> = None;
        let mut opened = (String::new(), 0);
        let mut layer_fx_buf = String::new();

        for (line_no, raw_line) in join_continuations(src) {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            // `set $var <value>` must NOT expand the LHS variable name, only its RHS value.
            if block.is_none()
                && let Some(rest) = strip_keyword(trimmed, "set")
            {
                self.handle_set(rest, current_file, line_no);
                continue;
            }

            let expanded = expand_vars(trimmed, &self.vars);
            let line = expanded.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some(BlockKind::Ignored(depth)) = &mut block {
                if line.ends_with('{') {
                    *depth += 1;
                    continue;
                }
                if line == "}" && *depth > 0 {
                    *depth -= 1;
                    continue;
                }
            }

            // Handle closing brace of a block.
            if line == "}" {
                if block.is_none() {
                    self.wrong(current_file, line_no, "}", "no block is open here");
                }
                if let Some(BlockKind::LayerEffects(ns, start)) = block.take() {
                    self.apply_layer_effects(ns, &layer_fx_buf, current_file, start);
                    layer_fx_buf.clear();
                } else {
                    block = None;
                }
                continue;
            }

            // Inside a block?
            if let Some(active) = &block {
                match active {
                    BlockKind::Mode(mode_name) => {
                        let mode_name = mode_name.clone();
                        self.apply_binding(line, &mode_name, current_file, line_no);
                    }
                    BlockKind::Input(selector) => {
                        self.apply_input(selector, &split_tokens(line), current_file, line_no);
                    }
                    BlockKind::Output(selector) => {
                        self.apply_output(selector, &split_tokens(line), current_file, line_no);
                    }
                    BlockKind::Seat => {
                        self.apply_seat(&split_tokens(line), current_file, line_no);
                    }
                    BlockKind::LayerEffects(..) => {
                        layer_fx_buf.push_str(line);
                        if !line.ends_with(';') {
                            layer_fx_buf.push(';');
                        }
                        layer_fx_buf.push(' ');
                    }
                    BlockKind::Edge => {
                        self.setting("poise_edge", &split_tokens(line), current_file, line_no);
                    }
                    BlockKind::Ignored(_) => {}
                }
                continue;
            }

            // Opening a block (`{` at end of line)?
            if let Some(header) = line.strip_suffix('{').map(str::trim) {
                let tokens = split_tokens(header);
                opened = (header.to_string(), line_no);
                match tokens.first().map(String::as_str) {
                    Some("mode") => {
                        // `--pango_markup` is for a bar that shows the name.
                        let mut words = tokens[1..].iter().filter(|t| *t != "--pango_markup");
                        let name = words.next().cloned().unwrap_or_else(|| "default".into());
                        block = Some(BlockKind::Mode(name));
                    }
                    Some("input") => {
                        let sel = tokens.get(1).cloned().unwrap_or_else(|| "*".into());
                        block = Some(BlockKind::Input(sel));
                    }
                    Some("output") => {
                        let sel = tokens.get(1).cloned().unwrap_or_else(|| "*".into());
                        block = Some(BlockKind::Output(sel));
                    }
                    Some("seat") => {
                        block = Some(BlockKind::Seat);
                    }
                    Some("layer_effects") => {
                        let ns = tokens.get(1).cloned().unwrap_or_default();
                        layer_fx_buf.clear();
                        block = Some(BlockKind::LayerEffects(ns, line_no));
                    }
                    Some("poise_edge") => block = Some(BlockKind::Edge),
                    Some("bar") => {
                        self.warn(
                            current_file,
                            line_no,
                            "bar",
                            "not supported by Poise, ignored: start a bar with `exec`",
                        );
                        block = Some(BlockKind::Ignored(0));
                    }
                    other => {
                        let name = other.unwrap_or("{").to_string();
                        self.wrong(
                            current_file,
                            line_no,
                            name,
                            format!("unrecognized block directive: {header}"),
                        );
                        block = Some(BlockKind::Ignored(0));
                    }
                }
                continue;
            }

            // Single-line top-level directives.
            if is_binding(line) {
                self.apply_binding(line, "default", current_file, line_no);
                continue;
            }

            let tokens = split_tokens(line);
            let Some(head) = tokens.first().map(String::as_str) else {
                continue;
            };
            match head {
                "include" => {
                    self.handle_include(&tokens[1..], base_dir, current_file, line_no);
                }
                "assign" => match parse_assign_rule(line) {
                    Ok(rule) => {
                        self.check_commands(current_file, line_no, line);
                        self.cfg.window_assigns.push(rule);
                    }
                    Err(err) => self.tell(current_file, line_no, head.to_string(), err.into()),
                },
                "gaps" => {
                    let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
                    match parse_gap(&args) {
                        Ok(gap) => {
                            let layout = &mut self.cfg.layout;
                            set_gap(
                                &mut layout.inner_gap,
                                &mut layout.outer_gap,
                                &mut layout.side_gaps,
                                gap,
                            );
                        }
                        Err(bad) => self.bad_value(current_file, line_no, bad),
                    }
                }
                "smart_gaps" => {
                    if let Some(mode) = tokens.get(1).and_then(|v| SmartGaps::parse(v)) {
                        self.cfg.layout.smart_gaps = mode;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "smart_gaps",
                            format!("expected on|off|inverse_outer: {line}"),
                        );
                    }
                }
                "smart_borders" => {
                    if let Some(mode) = tokens.get(1).and_then(|v| SmartBorders::parse(v)) {
                        self.cfg.appearance.smart_borders = mode;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "smart_borders",
                            format!("expected on|no_gaps|off: {line}"),
                        );
                    }
                }
                "hide_edge_borders" => {
                    let arg = match tokens.get(1).map(String::as_str) {
                        Some("--i3") => {
                            self.hide_lone_tab_as_i3 =
                                Some((current_file.map(Path::to_path_buf), line_no));
                            tokens.get(2).map(String::as_str)
                        }
                        other => other,
                    };
                    if let Some(mode) = arg.and_then(HideEdgeBorders::parse) {
                        self.cfg.appearance.hide_edge_borders = mode;
                    } else if let Some("vertical" | "horizontal" | "both") = arg {
                        self.cfg.appearance.hide_edge_borders = HideEdgeBorders::None;
                        self.no_effect(current_file, line_no, HIDE_EDGE_BORDERS);
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "hide_edge_borders",
                            format!("invalid hide_edge_borders directive: {line}"),
                        );
                    }
                }
                name if Setting::NAMES.contains(&name) => {
                    self.setting(name, &tokens[1..], current_file, line_no);
                    if name.starts_with("default_")
                        && matches!(tokens.get(1).map(String::as_str), Some("normal" | "csd"))
                    {
                        self.no_effect(current_file, line_no, BORDER_NORMAL);
                    }
                }
                "floating_modifier" => match parse_floating_modifier(&tokens[1..]) {
                    Some(fm) => self.cfg.floating_modifier = fm,
                    None => self.wrong(
                        current_file,
                        line_no,
                        "floating_modifier",
                        format!("invalid floating_modifier directive: {line}"),
                    ),
                },
                "floating_minimum_size" => match parse_size_pair(&tokens[1..]) {
                    Some(sz) => self.cfg.layout.floating_minimum_size = sz,
                    None => self.wrong(
                        current_file,
                        line_no,
                        "floating_minimum_size",
                        format!("expected '<width> x <height>': {line}"),
                    ),
                },
                "floating_maximum_size" => match parse_size_pair(&tokens[1..]) {
                    Some(sz) => self.cfg.layout.floating_maximum_size = sz,
                    None => self.wrong(
                        current_file,
                        line_no,
                        "floating_maximum_size",
                        format!("expected '<width> x <height>': {line}"),
                    ),
                },
                "poise_overview_gesture" | "poise_strip_gesture" => {
                    let fingers = match tokens.get(1).map(|v| v.to_ascii_lowercase()) {
                        Some(v) if v == "off" || v == "none" || v == "0" => Some(0),
                        Some(v) => v.parse::<u32>().ok().filter(|n| (2..=5).contains(n)),
                        None => None,
                    };
                    match (fingers, head) {
                        (Some(n), "poise_overview_gesture") => self.cfg.overview_swipe_fingers = n,
                        (Some(n), _) => self.cfg.strip_swipe_fingers = n,
                        (None, directive) => self.wrong(
                            current_file,
                            line_no,
                            directive,
                            format!("expected 2..5 or off: {line}"),
                        ),
                    }
                }
                "floating_snap" => {
                    if let Some(on) = tokens.get(1).and_then(|v| parse_sway_bool(v)) {
                        self.cfg.layout.floating_snap = on;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "floating_snap",
                            format!("expected on|off: {line}"),
                        );
                    }
                }
                "settle_hold_ms" => {
                    if let Some(ms) = tokens.get(1).and_then(|v| v.parse::<u64>().ok()) {
                        self.cfg.layout.settle_hold_ms = ms;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "settle_hold_ms",
                            format!("expected milliseconds: {line}"),
                        );
                    }
                }
                "workspace_auto_back_and_forth" => {
                    if let Some(on) = tokens.get(1).and_then(|v| parse_sway_bool(v)) {
                        self.cfg.layout.workspace_auto_back_and_forth = on;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "workspace_auto_back_and_forth",
                            format!("expected yes|no: {line}"),
                        );
                    }
                }
                "mouse_warping" => match tokens.get(1).map(String::as_str) {
                    Some("none") => {}
                    Some("output" | "container") => {
                        self.no_effect(current_file, line_no, MOUSE_WARPING);
                    }
                    _ => self.wrong(
                        current_file,
                        line_no,
                        "mouse_warping",
                        format!("expected output|container|none: {line}"),
                    ),
                },
                "xwayland" => {
                    if let Some(mode) = tokens.get(1).and_then(|v| crate::XwaylandMode::parse(v)) {
                        self.cfg.xwayland = mode;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "xwayland",
                            format!("expected enable|disable|force: {line}"),
                        );
                    }
                }
                "focus_follows_mouse" => {
                    if let Some(mode) = tokens.get(1).and_then(|v| FocusFollowsMouse::parse(v)) {
                        self.cfg.focus_follows_mouse = mode;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "focus_follows_mouse",
                            format!("expected yes|no|always: {line}"),
                        );
                    }
                }
                "focus_wrapping" => {
                    if let Some(wrapping) = tokens.get(1).and_then(|v| FocusWrapping::parse(v)) {
                        self.cfg.focus_wrapping = wrapping;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "focus_wrapping",
                            format!("expected yes|no|force|workspace: {line}"),
                        );
                    }
                }
                // Layout of the containers that windows open in at the top of a workspace.
                "workspace_layout" => {
                    self.cfg.layout.default_layout = match tokens.get(1).map(String::as_str) {
                        Some("tabbed") => LayoutMode::Tabbed,
                        Some("stacking" | "stacked") => LayoutMode::Stacked,
                        Some("default") => LayoutMode::SplitH,
                        _ => {
                            self.wrong(
                                current_file,
                                line_no,
                                head,
                                format!("expected default|stacking|tabbed, ignored: {line}"),
                            );
                            continue;
                        }
                    };
                }
                "poise_look" => {
                    if let Some(look) = tokens.get(1).and_then(|v| crate::LookKind::parse(v)) {
                        self.cfg.appearance.look = look;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "poise_look",
                            format!("expected edge or retro: {line}"),
                        );
                    }
                }
                "poise_config_error" => match tokens.get(1).and_then(|v| parse_sway_bool(v)) {
                    Some(on) => self.cfg.config_error = on,
                    None => self.wrong(
                        current_file,
                        line_no,
                        head,
                        format!("expected on|off, ignored: {line}"),
                    ),
                },
                "poise_ai_socket" => match tokens.get(1).and_then(|v| parse_sway_bool(v)) {
                    Some(on) => self.cfg.ai_socket = on,
                    None => self.wrong(
                        current_file,
                        line_no,
                        head,
                        format!("expected on|off, ignored: {line}"),
                    ),
                },
                "hide_lone_tab" => {
                    let on = tokens.get(1).and_then(|v| match v.as_str() {
                        "active" => Some(true),
                        "inactive" => Some(false),
                        v => parse_sway_bool(v),
                    });
                    match on {
                        Some(on) => self.cfg.appearance.hide_lone_tab = on,
                        None => self.wrong(
                            current_file,
                            line_no,
                            head,
                            format!("expected on|off, ignored: {line}"),
                        ),
                    }
                }
                "focus_on_window_activation" => {
                    if let Some(mode) = tokens
                        .get(1)
                        .and_then(|v| FocusOnWindowActivation::parse(v))
                    {
                        self.cfg.focus_on_window_activation = mode;
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            "focus_on_window_activation",
                            format!("expected smart|urgent|focus|none: {line}"),
                        );
                    }
                }
                "client.focused"
                | "client.focused_inactive"
                | "client.unfocused"
                | "client.urgent" => {
                    let Some(class) = TitleClass::from_directive(head) else {
                        continue;
                    };
                    match TitleColors::parse(class, &tokens[1..]) {
                        Ok(colors) => {
                            let oklch = colors.child_border.to_linear().to_oklab().to_oklch();
                            if class == TitleClass::Focused {
                                self.cfg.appearance.focused_border = oklch;
                            }
                            *self.titles().colors_mut(class) = colors;
                        }
                        Err(message) => {
                            self.wrong(current_file, line_no, head, format!("{message}, ignored"))
                        }
                    }
                }
                "titlebar_border_thickness" => {
                    if tokens.len() == 2 && tokens[1].parse::<u16>().is_ok() {
                        self.no_effect(current_file, line_no, TITLEBAR_BORDER);
                    } else {
                        self.wrong(
                            current_file,
                            line_no,
                            head,
                            format!("expected whole pixels, ignored: {line}"),
                        );
                    }
                }
                "output" if tokens.len() >= 3 => {
                    self.apply_output(&tokens[1], &tokens[2..], current_file, line_no);
                }
                "input" if tokens.len() >= 3 => {
                    self.apply_input(&tokens[1], &tokens[2..], current_file, line_no);
                }
                "workspace" => {
                    if tokens.len() >= 4 && tokens[2] == "output" {
                        let workspace = tokens[1].clone();
                        self.cfg
                            .workspace_outputs
                            .retain(|a| a.workspace != workspace);
                        self.cfg.workspace_outputs.push(WorkspaceAssignment {
                            workspace,
                            outputs: tokens[3..].to_vec(),
                        });
                    } else if tokens.len() >= 3 && tokens[2] == "gaps" {
                        let args: Vec<&str> = tokens[3..].iter().map(String::as_str).collect();
                        match parse_gap(&args) {
                            Ok((kind, value)) => {
                                let gaps = &mut self.cfg.workspace_gaps;
                                let own = gaps.entry(tokens[1].clone()).or_default();
                                own.set(kind, Some(value));
                            }
                            Err(bad) => {
                                let directive = format!("workspace {} {}", tokens[1], bad.written);
                                self.wrong(current_file, line_no, directive, bad.expects);
                            }
                        }
                    } else {
                        let message = format!(
                            "only `workspace <name> output <outputs>` and `workspace <name> \
                             gaps <kind> <amount>` are supported, ignored: {line}"
                        );
                        // Sway goes there at the start.
                        let why = match tokens.len() {
                            2 => Refused::Without(message),
                            _ => Refused::Wrong(message),
                        };
                        self.tell(current_file, line_no, head.to_string(), why);
                    }
                }
                "for_window" => match parse_for_window_rule(line) {
                    Ok(rule) => {
                        self.check_commands(current_file, line_no, line);
                        self.cfg.window_rules.push(rule);
                    }
                    Err(err) => self.tell(current_file, line_no, head.to_string(), err.into()),
                },
                "layer_effects" => {
                    if tokens.len() >= 3 {
                        let ns = tokens[1].clone();
                        let directives = tokens[2..].join(" ");
                        self.apply_layer_effects(ns, &directives, current_file, line_no);
                    } else {
                        let expected = "expected `layer_effects <namespace> <effects>`";
                        self.wrong(current_file, line_no, head, expected);
                    }
                }
                "poise_private_layer" => {
                    let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
                    match parse_private_layer(&args) {
                        Some((name, Some(on))) => {
                            self.cfg.private_layers.insert(name, on);
                        }
                        Some((name, None)) => {
                            self.cfg.private_layers.remove(&name);
                        }
                        None => self.wrong(
                            current_file,
                            line_no,
                            head,
                            format!("expected <namespace> on|off|auto, ignored: {line}"),
                        ),
                    }
                }
                "seat" if tokens.len() >= 3 => {
                    self.apply_seat(&tokens[2..], current_file, line_no);
                }
                "exec" => {
                    let arg = strip_exec_prefix(line, "exec");
                    if arg.is_empty() {
                        self.wrong(current_file, line_no, head, "expected a command");
                    } else {
                        self.cfg.startup_exec.push(arg);
                    }
                }
                "exec_always" => {
                    let arg = strip_exec_prefix(line, "exec_always");
                    if arg.is_empty() {
                        self.wrong(current_file, line_no, head, "expected a command");
                    } else {
                        self.cfg.startup_exec_always.push(arg);
                    }
                }
                // No effect in sway either; there for i3 configs.
                "client.placeholder" | "client.background" => {}
                word if is_word_of_sway_only(word) => {
                    self.warn(
                        current_file,
                        line_no,
                        word,
                        "not supported by Poise, ignored",
                    );
                }
                other => {
                    let message = if parse_sway_commands(line).is_ok() {
                        "a command and not a setting: bind it to a key, or run it with `exec \
                         swaymsg`"
                            .to_string()
                    } else {
                        format!("no setting has the name '{other}'")
                    };
                    self.wrong(current_file, line_no, other, message);
                }
            }
        }
        if block.is_some() {
            let (header, line_no) = opened;
            self.wrong(current_file, line_no, header, "the block has no `}`");
        }
    }

    /// `bindsym`, `bindcode`, `bindswitch`, `bindgesture` or `unbindgesture`. In a mode there are
    /// only keys.
    fn apply_binding(&mut self, line: &str, mode: &str, file: Option<&Path>, line_no: usize) {
        let head = line.split_whitespace().next().unwrap_or(line);
        let result = match head {
            "bindsym" | "bindcode" => parse_bindsym(line, mode).map(|b| {
                self.check_binding(file, line_no, line, &b.raw_command);
                self.custom_bindings.push(b);
            }),
            "bindswitch" if mode == "default" => parse_bindswitch(line).map(|(b, commands)| {
                self.check_commands(file, line_no, commands);
                self.switch_bindings.push(b);
            }),
            "bindgesture" if mode == "default" => {
                self.check_binding(file, line_no, line, command_of(line));
                self.gestures.bind(line, file, line_no)
            }
            "unbindgesture" if mode == "default" => self.gestures.unbind(line, file, line_no),
            "bindswitch" | "bindgesture" | "unbindsym" | "unbindcode" | "unbindswitch"
            | "unbindgesture" => Err(Refused::Without(format!(
                "not supported by Poise in a mode, ignored: {line}"
            ))),
            _ => Err(Refused::Wrong(format!("unrecognized directive: {line}"))),
        };
        if let Err(why) = result {
            let place = match mode {
                "default" => String::new(),
                mode => format!("in mode '{mode}': "),
            };
            let why = match why {
                Refused::Wrong(message) => Refused::Wrong(format!("{place}{message}")),
                Refused::Without(message) => Refused::Without(format!("{place}{message}")),
            };
            self.tell(file, line_no, head.to_string(), why);
        }
    }

    /// A setting of how windows look: `name` and what comes after it.
    fn setting(&mut self, name: &str, args: &[String], file: Option<&Path>, line: usize) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match Setting::parse(name, &args) {
            Some(Ok(setting)) => self.cfg.appearance.set(&setting),
            Some(Err(bad)) => self.bad_value(file, line, bad),
            None => {}
        }
    }

    /// Warn that a setting does not take the value, with the one that stays.
    fn bad_value(&mut self, file: Option<&Path>, line: usize, bad: BadValue) {
        let now = match bad.name.as_str() {
            "gaps inner" => Some(self.cfg.layout.inner_gap.to_string()),
            "gaps outer" => Some(self.cfg.layout.outer_gap.to_string()),
            name => {
                let appearance = &self.cfg.appearance;
                appearance.settings_now(appearance.look).remove(name)
            }
        };
        let message = match now {
            Some(now) => format!("{}, keeping {now}", bad.expects),
            None => bad.expects,
        };
        self.wrong(file, line, bad.written, message);
    }

    fn apply_input(&mut self, selector: &str, tokens: &[String], file: Option<&Path>, line: usize) {
        let Some((key, args)) = tokens.split_first() else {
            return;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(why) = crate::sway_input::apply(&mut self.cfg, selector, key, &args) {
            self.tell(file, line, format!("input {selector} {key}"), why);
        }
    }

    /// `output <selector> <settings...>` (single line or inside an `output <sel> { }` block).
    fn apply_output(
        &mut self,
        selector: &str,
        tokens: &[String],
        file: Option<&Path>,
        line: usize,
    ) {
        let toks: Vec<&str> = tokens.iter().map(String::as_str).collect();
        for group in split_output_directives(&toks) {
            if let ["bg" | "background", _, _, _, ..] = group.as_slice() {
                self.no_effect(file, line, BACKGROUND_FALLBACK);
            }
            if let ["transform", _, "clockwise" | "anticlockwise", ..] = group.as_slice() {
                self.no_effect(file, line, TRANSFORM_DIRECTION);
            }
            if let Err(why) = apply_output_directive(&mut self.cfg, selector, &group) {
                let directive = format!("output {selector} {}", group[0]);
                self.tell(file, line, directive, why);
            }
        }
    }

    fn apply_seat(&mut self, tokens: &[String], file: Option<&Path>, line: usize) {
        if let Err(why) = apply_seat_directive(&mut self.cfg, tokens) {
            let key = tokens.first().map_or("", String::as_str);
            self.tell(file, line, format!("seat {key}"), why);
        }
    }

    fn apply_layer_effects(
        &mut self,
        namespace: String,
        directives: &str,
        file: Option<&Path>,
        line: usize,
    ) {
        for found in layer_effects_without_effect(directives) {
            self.no_effect(file, line, found);
        }
        let directive = format!("layer_effects {namespace}");
        let entry = self.cfg.layer_effects.entry(namespace).or_default();
        if let Err(err) = entry.apply_directives(directives) {
            let message = format!("{err}; none of these effects are applied");
            self.wrong(file, line, directive, message);
        }
    }

    fn handle_set(&mut self, rest: &str, current_file: Option<&Path>, line_no: usize) {
        let rest = rest.trim_start();
        let Some((name, val)) = rest.split_once(char::is_whitespace) else {
            self.wrong(
                current_file,
                line_no,
                "set",
                format!("expected 'set $<name> <value>': set {rest}"),
            );
            return;
        };
        if !name.starts_with('$') || name.len() < 2 {
            self.wrong(
                current_file,
                line_no,
                "set",
                format!("variable name must start with '$': {name}"),
            );
            return;
        }
        let expanded_val = expand_vars(val.trim(), &self.vars);
        self.vars.insert(name.to_string(), expanded_val);
    }

    fn handle_include(
        &mut self,
        args: &[String],
        base_dir: Option<&Path>,
        current_file: Option<&Path>,
        line_no: usize,
    ) {
        if args.is_empty() {
            self.wrong(current_file, line_no, "include", "include requires a path");
            return;
        }
        let pattern_str = args.join(" ");
        let resolved = resolve_include_pattern(&pattern_str, base_dir);
        let paths = expand_glob(&resolved);
        // A pattern may match nothing, as sway's own `include /etc/sway/config.d/*`.
        if paths.is_empty() && !has_glob_meta(&resolved.to_string_lossy()) {
            let message = format!("no such file: {}", resolved.display());
            // Not an error in sway either: a file of the user's that is not on every machine.
            self.warn(current_file, line_no, "include", message);
        }
        for path in paths {
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if self.include_stack.contains(&canonical) {
                self.warn(
                    current_file,
                    line_no,
                    "include",
                    format!("cyclic include skipped: {}", canonical.display()),
                );
                continue;
            }
            match std::fs::read_to_string(&canonical) {
                Ok(text) => {
                    self.include_stack.push(canonical.clone());
                    let next_base = canonical.parent().map(Path::to_path_buf);
                    self.parse_str(&text, next_base.as_deref(), Some(&canonical));
                    self.include_stack.pop();
                }
                Err(err) => {
                    self.wrong(
                        current_file,
                        line_no,
                        "include",
                        format!("failed to read '{}': {err}", canonical.display()),
                    );
                }
            }
        }
    }
}

/// Parse a Sway/SwayFX configuration string into a `PoiseConfig`.
#[must_use]
pub fn parse_sway_config(src: &str) -> PoiseConfig {
    parse_sway_config_with_base(src, None, None).config
}

/// Parse a Sway/SwayFX configuration string with an optional base directory for relative
/// `include` resolution, returning both the parsed config and structured warnings.
#[must_use]
pub fn parse_sway_config_with_base(
    src: &str,
    base_dir: Option<&Path>,
    current_file: Option<&Path>,
) -> SwayParseResult {
    let mut ctx = ParseCtx::new();
    if let Some(f) = current_file {
        let canonical = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
        ctx.include_stack.push(canonical);
    }
    ctx.parse_str(src, base_dir, current_file);
    ctx.finish()
}

/// Parse a Sway/SwayFX configuration file from disk, resolving relative `include`s from its
/// parent directory with cycle protection and structured warnings.
pub fn parse_sway_config_file(path: &Path) -> Result<SwayParseResult, std::io::Error> {
    let text = std::fs::read_to_string(path)?;
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let base_dir = canonical.parent().map(Path::to_path_buf);
    Ok(parse_sway_config_with_base(
        &text,
        base_dir.as_deref(),
        Some(&canonical),
    ))
}

pub(crate) use poise_shell::input_settings::parse_switch as parse_sway_bool;

fn parse_floating_modifier(args: &[String]) -> Option<FloatingModifierConfig> {
    let first = args.first()?.as_str();
    if first.eq_ignore_ascii_case("none") {
        return Some(FloatingModifierConfig {
            modifier: None,
            inverse: false,
        });
    }
    let mut mods = Modifiers::NONE;
    for part in first.split('+').filter(|p| !p.is_empty()) {
        if !mods.add_named(part) {
            return None;
        }
    }
    if mods == Modifiers::NONE {
        return None;
    }
    let inverse = match args.get(1).map(String::as_str) {
        None | Some("normal") => false,
        Some("inverse") => true,
        Some(_) => return None,
    };
    Some(FloatingModifierConfig {
        modifier: Some(mods),
        inverse,
    })
}

fn parse_size_pair(args: &[String]) -> Option<(i32, i32)> {
    match args {
        [single] => {
            let (w, h) = single.split_once('x').or_else(|| single.split_once('X'))?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        }
        [w, h] => Some((w.parse().ok()?, h.parse().ok()?)),
        [w, sep, h] if sep.eq_ignore_ascii_case("x") => Some((w.parse().ok()?, h.parse().ok()?)),
        _ => None,
    }
}

/// `seat <name> <setting...>` (`hide_cursor`, `shortcuts_inhibitor` and `xcursor_theme` affect Poise). `Err` says what
/// happens instead.
fn apply_seat_directive(cfg: &mut PoiseConfig, tokens: &[String]) -> Result<(), Refused> {
    let key = tokens.first().map_or("", String::as_str);
    let effect = match key {
        "shortcuts_inhibitor" => {
            let val = tokens.get(1).map_or("", String::as_str);
            cfg.input.shortcuts_inhibitor =
                ShortcutsInhibitorPolicy::parse(val).ok_or_else(|| {
                    Refused::Wrong(format!("cannot read `{}`, ignored", tokens.join(" ")))
                })?;
            return Ok(());
        }
        // As sway's `seat_configure_xcursor`; sway's default size is 24.
        "xcursor_theme" => {
            let name = tokens.get(1).ok_or_else(|| {
                let message = "expected `xcursor_theme <theme> [<size>]`, ignored";
                Refused::Wrong(message.to_string())
            })?;
            let size = match tokens.get(2) {
                Some(v) => v.parse::<u32>().ok().filter(|&s| s > 0).ok_or_else(|| {
                    Refused::Wrong(format!("`{v}` is not a cursor size, ignored"))
                })?,
                None => 24,
            };
            cfg.input.xcursor_theme = Some(crate::XcursorTheme {
                name: name.clone(),
                size,
            });
            return Ok(());
        }
        "hide_cursor" => {
            let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
            let set = HideCursor::parse(&args)
                .map_err(|err| Refused::Wrong(format!("{err}, ignored")))?;
            cfg.input.hide_cursor = cfg.input.hide_cursor.with(set);
            return Ok(());
        }
        "attach" | "fallback" => "Poise has one seat with all devices",
        "cursor" | "idle_inhibit" | "idle_wake" | "keyboard_grouping" | "lock_exempt"
        | "pointer_constraint" => "the seat keeps the default",
        _ => return Err(Refused::Wrong("unknown seat setting, ignored".to_string())),
    };
    Err(not_supported(effect))
}

pub(crate) fn not_supported(effect: &str) -> Refused {
    Refused::Without(format!("not supported by Poise, ignored: {effect}"))
}

/// Apply one setting of an `output <selector>` line. `Err` says what happens instead.
fn apply_output_directive(
    cfg: &mut PoiseConfig,
    selector: &str,
    group: &[&str],
) -> Result<(), Refused> {
    if let ["bg" | "background", path, mode, ..] = group {
        let wp = WallpaperConfig {
            path: Some(PathBuf::from(path)),
            mode: (*mode).to_string(),
        };
        if selector == "*" {
            cfg.wallpaper = wp;
        } else {
            cfg.output_entry_mut(selector).wallpaper = Some(wp);
        }
        return Ok(());
    }
    if let ["hdr", "try"] = group {
        return Err(Refused::Wrong(
            "`hdr try` is a command, ignored here: use `hdr on`".to_string(),
        ));
    }
    if let Some(directive) = parse_output_directive(group) {
        let entry = cfg.output_entry_mut(selector);
        let enabled = entry.is_enabled();
        entry.apply_directive(&directive, enabled);
        return Ok(());
    }
    let word = group.first().copied().unwrap_or_default();
    let effect = match word {
        "max_render_time" => "a frame starts right after the screen's refresh",
        "power" | "dpms" => "the output starts powered on",
        word if is_unsupported_output_setting(word) => "the output keeps the default",
        "bg" | "background" | "mode" | "resolution" | "res" | "custom_mode" | "pos"
        | "position" | "scale" | "transform" | "adaptive_sync" | "hdr" | "sdr_brightness"
        | "enable" | "disable" | "toggle" => {
            let message = format!("cannot read `{}`, ignored", group.join(" "));
            return Err(Refused::Wrong(message));
        }
        _ => {
            return Err(Refused::Wrong(
                "unknown output setting, ignored".to_string(),
            ));
        }
    };
    Err(not_supported(effect))
}

#[cfg(test)]
mod tests;
