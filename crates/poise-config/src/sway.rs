//! Sway / SwayFX configuration file parser (`~/.config/sway/config`).
//!
//! Lets users dogfood Poise directly with their existing Sway/SwayFX config:
//! `bindsym`, `bindswitch`, `mode { ... }`, `input { ... }`, `output { bg ... }`,
//! `gaps`, `corner_radius`, `blur*`, `shadow*`, `for_window`, `workspace ... output ...`, `layer_effects { ... }`,
//! `exec` / `exec_always`, `client.focused` colors, `bindgesture`, and
//! `seat * shortcuts_inhibitor enable|disable`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::bindings::{GestureBinding, InputAction, Keybinding, SwitchBinding};
use poise_input::{Modifiers, ShortcutsInhibitorPolicy, parse_gesture_spec};
use poise_types::{BadValue, HideCursor, Setting, TitleBars, TitleClass, TitleColors};
use poise_wm::{
    BACKGROUND_FALLBACK, BORDER_NORMAL, FocusWrapping, HideEdgeBorders, LayoutMode, NoEffect,
    ParseCommandError, SmartBorders, SmartGaps, TRANSFORM_DIRECTION, WorkspaceAssignment,
    is_unsupported_output_setting, is_word_of_sway_only, layer_effects_without_effect,
    parse_assign_rule, parse_for_window_rule, parse_gap, parse_output_directive,
    parse_private_layer, parse_sway_commands, set_gap, split_output_directives, without_effect,
};
use xkbcommon::xkb;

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
    gesture_bindings: Vec<GestureBinding>,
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
            gesture_bindings: Vec::new(),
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
        self.cfg.gesture_bindings = self.gesture_bindings;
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

    /// `bindsym`, `bindcode`, `bindswitch` or `bindgesture`. In a mode there are only keys.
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
            "bindgesture" if mode == "default" => parse_bindgesture(line).map(|b| {
                self.check_binding(file, line_no, line, &b.raw_command);
                self.gesture_bindings.push(b);
            }),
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

/// Join trailing-`\` line continuations (Sway semantics), returning `(1-based start line, text)`.
fn join_continuations(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut start_line = 0usize;
    let mut continuing = false;

    for (idx, raw) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if !continuing {
            if line.trim_start().starts_with('#') {
                out.push((line_no, line.to_string()));
                continue;
            }
            start_line = line_no;
            current.clear();
        }
        if let Some(stripped) = line.strip_suffix('\\') {
            current.push_str(stripped);
            continuing = true;
        } else {
            current.push_str(line);
            out.push((start_line, std::mem::take(&mut current)));
            continuing = false;
        }
    }
    if continuing {
        out.push((start_line, current));
    }
    // As in sway, the brace of a block may stand on the line after its name.
    let mut joined: Vec<(usize, String)> = Vec::with_capacity(out.len());
    for (line_no, line) in out {
        let head = joined.iter_mut().rev().map(|(_, text)| text);
        let head = head.take(2).find(|text| !text.trim().is_empty());
        match head {
            Some(head) if line.trim() == "{" && !head.trim_start().starts_with('#') => {
                head.push_str(" {");
            }
            _ => joined.push((line_no, line)),
        }
    }
    joined
}

fn strip_keyword<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    rest.starts_with(char::is_whitespace).then_some(rest)
}

/// Replace `$var` references using Sway's longest-name-first matching order.
fn expand_vars(line: &str, vars: &BTreeMap<String, String>) -> String {
    if vars.is_empty() || !line.contains('$') {
        return line.to_string();
    }
    let mut ordered: Vec<(&str, &str)> =
        vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ordered.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));

    let mut out = String::with_capacity(line.len());
    let mut cursor = line;
    while let Some(dollar_idx) = cursor.find('$') {
        out.push_str(&cursor[..dollar_idx]);
        let tail = &cursor[dollar_idx..];
        if let Some(&(name, value)) = ordered.iter().find(|(name, _)| tail.starts_with(*name)) {
            out.push_str(value);
            cursor = &tail[name.len()..];
        } else {
            out.push('$');
            cursor = &tail[1..];
        }
    }
    out.push_str(cursor);
    out
}

fn is_binding(line: &str) -> bool {
    let head = line.split_whitespace().next();
    head.is_some_and(|h| matches!(h, "bindsym" | "bindcode" | "bindswitch" | "bindgesture"))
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

fn resolve_include_pattern(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let expanded = if let Some(tail) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home).join(tail)
        } else {
            PathBuf::from(raw)
        }
    } else if raw == "~" {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from(raw), PathBuf::from)
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else if let Some(base) = base_dir {
        base.join(expanded)
    } else {
        expanded
    }
}

/// Pure-Rust deterministic glob expansion supporting `*`, `?`, `[...]`, and `**`.
fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    let mut segments: Vec<String> = Vec::new();
    let mut start = PathBuf::new();
    let mut started_matching = false;

    for comp in pattern.components() {
        match comp {
            Component::RootDir => start.push("/"),
            Component::Prefix(p) => start.push(p.as_os_str()),
            Component::CurDir => {
                if !started_matching && start.as_os_str().is_empty() {
                    start.push(".");
                }
            }
            Component::ParentDir => {
                if started_matching {
                    segments.push("..".to_string());
                } else {
                    start.push("..");
                }
            }
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if !started_matching && !has_glob_meta(&s) {
                    start.push(os);
                } else {
                    started_matching = true;
                    segments.push(s.into_owned());
                }
            }
        }
    }

    if !started_matching {
        return if start.is_file() {
            vec![start]
        } else {
            Vec::new()
        };
    }

    if start.as_os_str().is_empty() {
        start.push(".");
    }

    let mut candidates = vec![start];
    for seg in &segments {
        let mut next = Vec::new();
        if seg == "**" {
            for dir in candidates {
                collect_dirs_recursive(&dir, &mut next);
            }
        } else if seg == ".." {
            for dir in candidates {
                next.push(dir.join(".."));
            }
        } else if !has_glob_meta(seg) {
            for dir in candidates {
                let p = dir.join(seg);
                if p.exists() {
                    next.push(p);
                }
            }
        } else {
            for dir in candidates {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if name_str.starts_with('.') && !seg.starts_with('.') {
                        continue;
                    }
                    if glob_segment_matches(seg, &name_str) {
                        next.push(entry.path());
                    }
                }
            }
        }
        candidates = next;
    }

    candidates.retain(|p| p.is_file());
    candidates.sort();
    candidates.dedup();
    candidates
}

fn collect_dirs_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    out.push(dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for sub in subdirs {
        collect_dirs_recursive(&sub, out);
    }
}

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn glob_segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len()
            && p[pi] == '['
            && let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti])
        {
            if matched {
                pi += next_pi;
                ti += 1;
            } else if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], ch: char) -> Option<(bool, usize)> {
    let mut i = 1usize;
    if i >= p.len() {
        return None;
    }
    let negated = p[i] == '!' || p[i] == '^';
    if negated {
        i += 1;
    }
    let mut matched = false;
    let start = i;
    while i < p.len() {
        if p[i] == ']' && i > start {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if ch >= p[i] && ch <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == p[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn strip_exec_prefix(line: &str, keyword: &str) -> String {
    let rest = line.strip_prefix(keyword).unwrap_or(line).trim();
    let rest = rest.strip_prefix("--no-startup-id").map_or(rest, str::trim);
    let bytes = rest.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        rest[1..rest.len() - 1].to_string()
    } else {
        rest.to_string()
    }
}

fn parse_bindsym(line: &str, mode: &str) -> Result<Keybinding, Refused> {
    let malformed = || Refused::Wrong(format!("expected `[flags] <keys> <command>`: {line}"));
    let (by_code, rest) = match line.strip_prefix("bindcode") {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix("bindsym").ok_or_else(malformed)?),
    };
    if !rest.starts_with(char::is_whitespace) {
        return Err(malformed());
    }
    let mut cursor = rest.trim();
    let mut on_release = false;
    let mut on_tap = false;
    let mut no_repeat = false;
    let mut locked = false;
    let mut inhibited = false;
    let mut to_code = false;

    while cursor.starts_with("--") {
        let (flag, r) = cursor
            .split_once(char::is_whitespace)
            .ok_or_else(malformed)?;
        match flag {
            "--release" => on_release = true,
            "--tap" => on_tap = true,
            "--no-repeat" => no_repeat = true,
            "--locked" => locked = true,
            "--inhibited" => inhibited = true,
            "--to-code" => to_code = true,
            // `--no-warn`, `--input-device=...` and the mouse-only flags.
            _ => {}
        }
        cursor = r.trim_start();
    }

    let (combo, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let cmd_str = cmd_str.trim();
    if cmd_str.is_empty() {
        return Err(malformed());
    }

    let (modifiers, key) = parse_key_combo(combo, by_code)?;
    let action = command_to_action(cmd_str)?;

    Ok(Keybinding {
        mode: mode.to_string(),
        modifiers,
        key,
        on_release,
        on_tap,
        no_repeat,
        locked,
        inhibited,
        to_code: to_code && !by_code,
        raw_command: cmd_str.to_string(),
        action,
    })
}

/// What the flags and the key of a binding ask for and do not get.
fn binding_without_effect(options: &str) -> Vec<NoEffect> {
    let mut found = Vec::new();
    if options.contains(" --input-device=") {
        found.push(NoEffect {
            what: "--input-device",
            instead: "the binding is for every device",
        });
    }
    let by_code = options.starts_with("bindcode");
    let combo = options.split_whitespace().last().unwrap_or_default();
    let mouse_button = combo.split('+').any(|part| {
        if by_code {
            // BTN_LEFT and the buttons after it.
            part.parse::<u32>()
                .is_ok_and(|code| (0x110..0x118).contains(&code))
        } else {
            is_mouse_button(&part.to_ascii_lowercase())
        }
    });
    if mouse_button {
        found.push(NoEffect {
            what: "bindings to mouse buttons",
            instead: "only keys, gestures and switches run a command",
        });
    }
    found
}

/// The key of a `bindcode`: an XKB keycode, written so that it cannot clash with a keysym name.
fn keycode_key(code: &str) -> Option<String> {
    code.parse::<u32>().ok().map(poise_input::keycode_key)
}

/// Turn a Sway command string into the `InputAction` a binding runs.
fn command_to_action(cmd_str: &str) -> Result<InputAction, ParseCommandError> {
    // Not commands, so that no socket and no list of commands can run them.
    match cmd_str.trim() {
        "poise_approve" => return Ok(InputAction::ApproveRequest),
        "poise_reject" => return Ok(InputAction::RejectRequest),
        _ => {}
    }
    Ok(match parse_sway_commands(cmd_str) {
        Ok(mut cmds) if cmds.len() == 1 => match cmds.remove(0) {
            poise_wm::WmCommand::Exec(s) => InputAction::Spawn(s),
            poise_wm::WmCommand::ToggleOverview => InputAction::ToggleOverview,
            poise_wm::WmCommand::ReloadConfig => InputAction::ReloadConfig,
            poise_wm::WmCommand::Exit => InputAction::Quit,
            other => InputAction::Wm(other),
        },
        Ok(cmds) => InputAction::WmSequence {
            commands: cmds,
            raw_command: cmd_str.to_string(),
        },
        Err(err) => return Err(err),
    })
}

/// `bindgesture [--exact] [--no-warp] [--input-device=<id>] <type>[:<fingers>][:<dirs>] <cmd>`.
fn parse_bindgesture(line: &str) -> Result<GestureBinding, Refused> {
    let malformed = || Refused::Wrong(format!("expected `[flags] <gesture> <command>`: {line}"));
    let rest = line.strip_prefix("bindgesture").ok_or_else(malformed)?;
    if !rest.starts_with(char::is_whitespace) {
        return Err(malformed());
    }
    let mut cursor = rest.trim();
    let mut exact = false;
    while let Some(r) = cursor.strip_prefix("--") {
        let (flag, tail) = r.split_once(char::is_whitespace).ok_or_else(malformed)?;
        if flag == "exact" {
            exact = true;
        }
        cursor = tail.trim_start();
    }
    let (spec, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let cmd_str = cmd_str.trim();
    let (kind, fingers, directions) = parse_gesture_spec(spec)
        .ok_or_else(|| Refused::Wrong(format!("no such gesture: `{spec}`")))?;
    let action = command_to_action(cmd_str)?;
    if matches!(
        action,
        InputAction::ApproveRequest | InputAction::RejectRequest
    ) {
        return Err(ParseCommandError::KeyOnly(cmd_str.to_string()).into());
    }
    Ok(GestureBinding {
        kind,
        fingers,
        directions,
        exact,
        raw_command: cmd_str.to_string(),
        action,
    })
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

/// The binding, and its command list as written.
fn parse_bindswitch(line: &str) -> Result<(SwitchBinding, &str), Refused> {
    let malformed = || {
        let form = "expected `[--locked] <lid|tablet>:<on|off|toggle> <command>`";
        Refused::Wrong(format!("{form}: {line}"))
    };
    let rest = line
        .strip_prefix("bindswitch")
        .ok_or_else(malformed)?
        .trim();
    let mut locked = false;
    let mut cursor = rest;
    // Flags: `--locked`, `--reload` (re-run on reload; Poise always re-applies the lid
    // state after a reload), `--no-warn`, `--inhibited`.
    while cursor.starts_with("--") {
        let (flag, r) = cursor
            .split_once(char::is_whitespace)
            .unwrap_or((cursor, ""));
        if flag == "--locked" {
            locked = true;
        }
        cursor = r.trim_start();
    }
    let (trigger, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let commands = parse_sway_commands(cmd_str.trim())?;
    let known = trigger.split_once(':').is_some_and(|(switch, state)| {
        matches!(switch, "lid" | "tablet") && matches!(state, "on" | "off" | "toggle")
    });
    if !known {
        return Err(malformed());
    }
    let binding = SwitchBinding {
        trigger: trigger.to_string(),
        locked,
        commands,
    };
    Ok((binding, cmd_str))
}

/// The modifiers and the key of a binding. A name that is neither is an error, so that a slip in
/// a modifier does not bind the key alone.
fn parse_key_combo(combo: &str, by_code: bool) -> Result<(Modifiers, String), Refused> {
    let mut mods = Modifiers::NONE;
    let mut keys: Vec<String> = Vec::new();
    for part in combo.split('+').filter(|p| !p.is_empty()) {
        if mods.add_named(part) {
            continue;
        }
        let key = if by_code {
            keycode_key(part)
        } else {
            let name = part.to_ascii_lowercase();
            let sym = xkb::keysym_from_name(&name, xkb::KEYSYM_CASE_INSENSITIVE);
            (sym != xkb::Keysym::NoSymbol || is_mouse_button(&name)).then_some(name)
        };
        keys.push(key.ok_or_else(|| {
            Refused::Wrong(format!("no key and no modifier has the name `{part}`"))
        })?);
    }
    match keys.len() {
        1 => Ok((mods, keys.remove(0))),
        0 => Err(Refused::Wrong(format!(
            "`{combo}` has no key besides modifiers"
        ))),
        _ => Err(Refused::Without(format!(
            "`{combo}` has more than one key, and Poise takes one with its modifiers, ignored"
        ))),
    }
}

fn is_mouse_button(name: &str) -> bool {
    name.starts_with("btn_")
        || name
            .strip_prefix("button")
            .is_some_and(|n| n.parse::<u32>().is_ok())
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

fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_tok = false;
    for ch in input.chars() {
        match ch {
            '"' | '\'' => match quote {
                Some(q) if q == ch => {
                    quote = None;
                    has_tok = true;
                }
                None => {
                    quote = Some(ch);
                    has_tok = true;
                }
                _ => {
                    cur.push(ch);
                    has_tok = true;
                }
            },
            c if c.is_whitespace() && quote.is_none() => {
                if has_tok {
                    tokens.push(std::mem::take(&mut cur));
                    has_tok = false;
                }
            }
            c => {
                cur.push(c);
                has_tok = true;
            }
        }
    }
    if has_tok {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use poise_wm::{WindowBlur, WindowShadow};

    use crate::AccelProfile;

    use super::*;
    use poise_math::Srgba;
    use poise_types::{TitleAlign, parse_hex_rgba};

    #[test]
    fn font_directive_sets_title_font_last_one_wins_and_survives_toml() {
        let cfg = parse_sway_config(
            "font pango:monospace 8\nbar {\n  font pango:Bar Font 20\n}\nfont pango:Sans Medium 10\n",
        );
        let font = cfg.appearance.font.clone().expect("font parsed");
        assert_eq!(font.families, vec!["Sans".to_string()]);
        assert_eq!((font.weight, font.size_pt), (500, Some(10.0)));
        assert!(
            cfg.parse_warnings.iter().all(|w| w.directive != "font"),
            "{:?}",
            cfg.parse_warnings
        );
        let mut again = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("round trip");
        // The text names every setting, so all of them count as set.
        again.appearance.explicit = cfg.appearance.explicit;
        assert_eq!(again.appearance, cfg.appearance);
        assert!(PoiseConfig::default().appearance.font.is_none());
    }

    #[test]
    fn window_effects_keep_swayfx_defaults_and_survive_toml() {
        let cfg = parse_sway_config(
            "blur enable\nblur_xray on\nblur_passes 11\nblur_radius x\nblur_noise 0\n\
             shadows enable\nshadow_offset 0 -3\nshadow_inactive_color #11223344",
        );
        let blur = cfg.appearance.blur;
        assert!(blur.enabled && blur.xray);
        assert_eq!((blur.passes, blur.radius, blur.noise), (3, 5.0, 0.0));
        let shadow = cfg.appearance.shadow;
        assert_eq!((shadow.blur_radius, shadow.offset), (20.0, [0.0, -3.0]));
        assert_eq!(shadow.color_for(true), WindowShadow::default().color);
        assert_eq!(
            shadow.color_for(false),
            Srgba::from_u8(0x11, 0x22, 0x33, 0x44)
        );

        let mut again = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("round trip");
        // The text names every setting, so all of them count as set.
        again.appearance.explicit = cfg.appearance.explicit;
        assert_eq!(again.appearance, cfg.appearance);
        assert!(!PoiseConfig::default().appearance.blur.enabled);
        assert!(!parse_sway_config("blur disable").appearance.blur.enabled);
    }

    #[test]
    fn title_bar_settings_are_read_as_sway_reads_them() {
        let src = "\
client.focused #689d6a99 #689d6a59 #ebdbb2 #689d6a #689d6a
client.focused_inactive #ebdbb22e #ebdbb214 #ebdbb2 #a89984 #a89984
client.unfocused #00000000 #00000000 #a89984 #32302f #3c3836
client.urgent #cc241d99 #cc241d59 #ebdbb2
titlebar_padding 16 10
title_align center
";
        let parsed = parse_sway_config_with_base(src, None, None);
        assert_eq!(parsed.warnings, vec![], "every title setting has an effect");
        let titles = parsed
            .config
            .appearance
            .titles
            .expect("a sway config has sway titles");
        let hex = |h| parse_hex_rgba(h).unwrap();
        assert_eq!((titles.padding_h, titles.padding_v), (16.0, 10.0));
        assert_eq!(titles.align, TitleAlign::Center);
        assert_eq!(titles.focused.border, hex("#689d6a99"));
        assert_eq!(titles.focused.background, hex("#689d6a59"));
        assert_eq!(titles.focused.text, hex("#ebdbb2"));
        assert_eq!(titles.focused_inactive.child_border, hex("#a89984"));
        assert_eq!(titles.unfocused.child_border, hex("#3c3836"));
        // Three colours: the indicator is the class's default, the child border the background.
        assert_eq!(titles.urgent.indicator, hex("#900000"));
        assert_eq!(titles.urgent.child_border, hex("#cc241d59"));

        let one = parse_sway_config("titlebar_padding 7")
            .appearance
            .titles
            .unwrap();
        assert_eq!((one.padding_h, one.padding_v), (7.0, 7.0));
        let defaults = parse_sway_config("gaps inner 4").appearance.titles.unwrap();
        assert_eq!(defaults, TitleBars::default());
        assert_eq!((defaults.padding_h, defaults.padding_v), (5.0, 4.0));
        assert!(PoiseConfig::default().appearance.titles.is_none());
    }

    #[test]
    fn seat_xcursor_theme_sets_the_pointer_theme() {
        let parsed = parse_sway_config_with_base(
            "seat \"*\" {\n  xcursor_theme capitaine-cursors 32\n}\n",
            None,
            None,
        );
        assert_eq!(parsed.warnings, vec![]);
        let theme = parsed.config.input.xcursor_theme.expect("a theme");
        assert_eq!((theme.name.as_str(), theme.size), ("capitaine-cursors", 32));
        let theme = parse_sway_config("seat seat0 xcursor_theme Adwaita")
            .input
            .xcursor_theme;
        assert_eq!(theme.map(|t| t.size), Some(24), "sway's default size");
        assert!(
            parse_sway_config("seat * xcursor_theme Adwaita big")
                .input
                .xcursor_theme
                .is_none()
        );
    }

    #[test]
    fn title_bar_settings_sway_refuses_are_warned_and_ignored() {
        let src = "\
titlebar_padding 3 2
titlebar_border_thickness x
titlebar_padding -1
title_align middle
client.urgent #ff0000 #00ff00
client.focused #ff0000 #00ff00 nope
";
        let parsed = parse_sway_config_with_base(src, None, None);
        let titles = parsed.config.appearance.titles.unwrap();
        assert_eq!((titles.padding_h, titles.padding_v), (3.0, 2.0));
        assert_eq!(titles.align, TitleAlign::Left);
        assert_eq!(titles.urgent, TitleBars::default().urgent);
        let warned: Vec<_> = parsed.warnings.iter().map(|w| w.line).collect();
        assert_eq!(warned, vec![2, 3, 4, 5, 6]);
        let roundtrip = PoiseConfig::from_toml(&parsed.config.to_toml_string()).unwrap();
        assert_eq!(roundtrip.appearance.titles, Some(titles));
    }

    #[test]
    fn parses_real_swayfx_posture_config_subset() {
        let sample = r#"
gaps inner 4
gaps outer 0
corner_radius 14
shadows enable
shadow_blur_radius 4
shadow_color #00000033
blur enable
blur_passes 1
blur_radius 5
default_border pixel 1
focus_follows_mouse yes
client.focused #689d6a99 #689d6a59 #ebdbb2 #689d6a #689d6a
client.unfocused #00000000 #00000000 #a89984 #32302f #3c3836
client.focused_inactive #ebdbb22e #ebdbb214 #ebdbb2 #a89984 #a89984
bindsym --no-repeat Mod4+Tab exec posture-jump step
bindsym Mod4+space nop posture toggle
bindsym Mod4+3 workspace number 17:w3
bindsym --locked Mod4+Shift+o exec 'swaymsg "output * power on"'
bindswitch --locked lid:on exec 'swaymsg -q "output * power off"; loginctl lock-session'
input "type:keyboard" {
  xkb_layout se
  xkb_numlock enabled
  repeat_delay 200
  repeat_rate 40
}
input "type:touchpad" {
  accel_profile flat
  natural_scroll enabled
  pointer_accel 0.2
  scroll_factor 0.25
  tap disabled
}
output "*" {
  bg /home/user/Pictures/wallpapers/beach-waves-4k.jpg fill
}
mode "posture-jump" {
  bindsym Escape mode default; exec posture-jump cancel
}
for_window [app_id="pwvucontrol"] floating enable
for_window [title="Picture in picture"] floating enable, sticky enable, border none
for_window [class="steam"] floating enable
for_window [shell="xwayland"] border none
xwayland force
workspace "33:wp" output "eDP-1"
layer_effects "posture-bar" {
  liquid_glass enable;
  liquid_glass_bezel 18;
  liquid_glass_surface droplet;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.500000;
  corner_radius 19;
}
"#;
        let cfg = parse_sway_config(sample);
        assert_eq!(cfg.layout.inner_gap, 4.0);
        assert_eq!(cfg.appearance.corner_radius, 14.0);
        assert_eq!(cfg.appearance.corner_exponent, 2.0, "SwayFX draws arcs");
        let blur = WindowBlur {
            enabled: true,
            passes: 1,
            radius: 5.0,
            ..WindowBlur::default()
        };
        assert_eq!(cfg.appearance.blur, blur);
        assert_eq!(blur.reach(), 20.0);
        let shadow = cfg.appearance.shadow;
        assert!(shadow.enabled);
        assert_eq!(shadow.blur_radius, 4.0);
        assert_eq!(shadow.color_for(false), Srgba::from_u8(0, 0, 0, 0x33));
        let hex = |h| parse_hex_rgba(h).unwrap().to_linear().to_oklab().to_oklch();
        assert_eq!(cfg.appearance.focused_border, hex("#689d6a"));
        assert_eq!(cfg.appearance.border_width, 1.0);
        assert_eq!(cfg.input.xkb_layout, "se");
        assert_eq!(cfg.input.repeat_delay, 200);
        assert_eq!(cfg.input.repeat_rate, 40);
        assert!(cfg.input.touchpad.natural_scroll);
        assert_eq!(cfg.input.touchpad.accel_profile, AccelProfile::Flat);
        assert!(!cfg.input.touchpad.tap);
        assert_eq!(
            cfg.wallpaper.path.as_deref(),
            Some(std::path::Path::new(
                "/home/user/Pictures/wallpapers/beach-waves-4k.jpg"
            ))
        );
        assert_eq!(cfg.window_rules.len(), 4);
        assert_eq!(cfg.window_rules[2].class.as_deref(), Some("steam"));
        assert_eq!(cfg.window_rules[2].floating, Some(true));
        assert_eq!(
            cfg.window_rules[3].shell,
            Some(poise_wm::WindowShell::Xwayland)
        );
        assert_eq!(cfg.xwayland, crate::XwaylandMode::Force);
        assert_eq!(cfg.switch_bindings.len(), 1);
        assert_eq!(
            cfg.workspace_outputs,
            vec![WorkspaceAssignment {
                workspace: "33:wp".into(),
                outputs: vec!["eDP-1".into()],
            }]
        );
        let bar_fx = cfg.layer_effects.get("posture-bar").expect("bar glass");
        assert!(bar_fx.liquid_glass);
        assert_eq!(bar_fx.bezel, 18.0);
        assert_eq!(bar_fx.corner_radius, 19.0);
        assert_eq!(bar_fx.fill_key, "#32302f");

        assert!(cfg.output_config("eDP-1").is_none());

        let keymap = cfg.build_keymap();
        assert!(
            keymap
                .lookup_full(
                    "posture-jump",
                    Modifiers::NONE,
                    "escape",
                    true,
                    false,
                    false
                )
                .is_some()
        );
        assert!(
            keymap
                .lookup_full("default", Modifiers::SUPER, "space", true, false, false)
                .is_some()
        );
        assert!(
            keymap
                .lookup_full("default", Modifiers::SUPER_SHIFT, "o", true, false, true)
                .is_some()
        );
    }

    #[test]
    fn parses_bindcode_flags_and_workspace_assignments() {
        let cfg = parse_sway_config(
            r#"
bindcode --release Mod4+38 exec one
bindsym --to-code --input-device=1:1:kbd Mod5+Mod4+a exec two
bindcode Mod4+a exec not-a-code
bindsym --tap Super_L poise_overview
workspace 3 output DP-1 eDP-1
bindsym Mod4+1 workspace number 1:web
mode "x" {
  bindsym 2 workspace 2
}
"#,
        );
        let [code, sym, tap, _, _] = &cfg.custom_keybindings[..] else {
            panic!("{:?}", cfg.custom_keybindings);
        };
        assert_eq!(code.key, poise_input::keycode_key(38));
        assert!(code.on_release && !code.to_code);
        assert_eq!(sym.key, "a");
        assert!(sym.to_code && sym.modifiers.mod5 && sym.modifiers.super_key);
        assert!(tap.on_tap && !tap.on_release && !sym.on_tap);
        assert_eq!(tap.action, InputAction::ToggleOverview);
        assert_eq!(cfg.workspace_outputs[0].outputs, ["DP-1", "eDP-1"]);
        let bound = cfg.bound_workspaces();
        assert_eq!(bound.len(), 1, "only the default mode names workspaces");
        assert_eq!(bound[0].name, "1:web");
    }

    #[test]
    fn only_a_key_binding_alone_answers_an_agent() {
        let config = parse_sway_config(
            "bindsym Mod4+F9 poise_approve\nbindsym Mod4+F10 poise_reject\n\
             bindsym Mod4+F11 nop; poise_approve\nbindsym Mod4+F12 poise_approve all\n\
             bindgesture swipe:3:up poise_approve\nbindswitch lid:on poise_approve\n",
        );
        let answers: Vec<_> = config
            .custom_keybindings
            .iter()
            .map(|b| (b.key.as_str(), b.action.clone()))
            .collect();
        assert_eq!(
            answers,
            [
                ("f9", InputAction::ApproveRequest),
                ("f10", InputAction::RejectRequest)
            ]
        );
        assert!(config.gesture_bindings.is_empty() && config.switch_bindings.is_empty());
        assert_eq!(
            config.parse_warnings.len(),
            4,
            "{:?}",
            config.parse_warnings
        );
    }

    #[test]
    fn parses_bindgesture_seat_inhibitor_and_inhibited_bindsym() {
        let sample = r#"
bindgesture swipe:3:right workspace prev
bindgesture --exact swipe:4:left+up exec notify-send diag
bindgesture pinch:inward exec overview
bindgesture hold:3 nop
bindgesture swipe:3:sideways workspace next
bindsym --inhibited Mod4+Shift+l exec swaylock
bindsym Mod4+q kill
seat * shortcuts_inhibitor disable
"#;
        let cfg = parse_sway_config(sample);
        assert_eq!(cfg.gesture_bindings.len(), 4, "invalid spec is skipped");
        let g = &cfg.gesture_bindings[0];
        assert_eq!(g.kind, poise_input::GestureKind::Swipe);
        assert_eq!(g.fingers, Some(3));
        assert_eq!(g.directions, vec![poise_input::GestureDirection::Right]);
        assert!(!g.exact);
        assert!(cfg.gesture_bindings[1].exact);
        assert_eq!(cfg.gesture_bindings[2].fingers, None);
        assert!(matches!(
            cfg.gesture_bindings[2].action,
            InputAction::Spawn(ref s) if s == "overview"
        ));
        assert_eq!(
            cfg.input.shortcuts_inhibitor,
            ShortcutsInhibitorPolicy::Disable
        );
        let lock = cfg
            .custom_keybindings
            .iter()
            .find(|b| b.key == "l")
            .unwrap();
        assert!(lock.inhibited);
        let kill = cfg
            .custom_keybindings
            .iter()
            .find(|b| b.key == "q")
            .unwrap();
        assert!(!kill.inhibited);

        let block = parse_sway_config("seat seat0 {\n  shortcuts_inhibitor enable\n}\n");
        assert_eq!(
            block.input.shortcuts_inhibitor,
            ShortcutsInhibitorPolicy::Enable
        );
    }

    #[test]
    fn hdr_try_is_only_a_command() {
        let cfg = parse_sway_config("output eDP-1 {\n  hdr try\n  scale 1.5\n}\n");
        let edp = cfg.output_config("eDP-1").expect("eDP-1");
        assert_eq!((edp.hdr, edp.scale), (None, Some(1.5)));
    }

    #[test]
    fn parses_sway_output_directives_single_line_and_block() {
        let cfg = parse_sway_config(
            r#"
output eDP-1 mode 2880x1800@120Hz scale 1.75 pos 0 0
output "DP-1" {
  mode 3840x2160@60.000Hz
  position 1646 0
  transform 90
  adaptive_sync on
  hdr off
  sdr_brightness 250
  bg /tmp/wall.png fill
}
output HDMI-A-1 disable
output * scale 1
bindswitch --reload --locked lid:on output eDP-1 disable
bindswitch --reload --locked lid:off output eDP-1 enable
"#,
        );
        let edp = cfg.output_config("eDP-1").expect("eDP-1");
        assert_eq!(edp.scale, Some(1.75));
        assert_eq!(edp.position, Some((0, 0)));
        let mode = edp.mode.expect("mode");
        assert_eq!(
            (mode.width, mode.height, mode.refresh_mhz),
            (2880, 1800, Some(120_000))
        );
        let dp = cfg.output_config("DP-1").expect("DP-1");
        assert_eq!(dp.position, Some((1646, 0)));
        assert_eq!(dp.transform, Some(poise_wm::OutputTransform::Rotate270));
        assert_eq!(dp.adaptive_sync, Some(poise_wm::AdaptiveSync::Always));
        assert_eq!((dp.hdr, dp.sdr_brightness), (Some(false), Some(250.0)));
        assert_eq!(edp.hdr, None, "unset: the backend decides");
        assert_eq!(dp.scale, Some(1.0));
        assert!(!cfg.output_config("HDMI-A-1").expect("hdmi").is_enabled());
        assert_eq!(
            dp.wallpaper.as_ref().and_then(|w| w.path.as_deref()),
            Some(std::path::Path::new("/tmp/wall.png"))
        );
        assert!(
            cfg.wallpaper.path.is_none(),
            "output-specific bg must not overwrite global wallpaper"
        );
        assert_eq!(cfg.switch_bindings.len(), 2);
        let lid_on = cfg
            .build_keymap()
            .lookup_switch("lid:on", false)
            .into_iter()
            .next()
            .map(|b| b.commands.clone())
            .expect("lid:on binding");
        assert_eq!(
            lid_on,
            vec![poise_wm::WmCommand::OutputConfig {
                target: "eDP-1".into(),
                directives: vec![poise_wm::OutputDirective::Disable],
            }]
        );
    }

    #[test]
    fn parses_arbitrary_for_window_hide_lone_tab_and_glass_tab_strip() {
        let cfg = parse_sway_config(
            r#"
hide_lone_tab on
for_window [app_id="foot" floating] resize set 800 600, move position center, blur disable, shadows disable
for_window [title="^PiP$"] move container to workspace 3, sticky enable, mark pip
layer_effects "tab-strip" {
  liquid_glass enable;
  liquid_glass_surface squircle;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.50;
  corner_radius 14;
}
"#,
        );
        assert!(cfg.appearance.hide_lone_tab);
        let roundtrip = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("toml round trip");
        assert!(roundtrip.appearance.hide_lone_tab);

        assert_eq!(cfg.window_rules.len(), 2);
        let r0 = &cfg.window_rules[0];
        assert_eq!(r0.app_id.as_deref(), Some("foot"));
        assert!(r0.criteria.as_ref().is_some_and(|c| c.floating));
        assert_eq!(
            r0.command.as_deref(),
            Some("resize set 800 600, move position center, blur disable, shadows disable")
        );

        let r1 = &cfg.window_rules[1];
        assert_eq!(r1.title.as_deref(), Some("^PiP$"));
        assert_eq!(r1.sticky, Some(true));
        assert_eq!(
            r1.command.as_deref(),
            Some("move container to workspace 3, sticky enable, mark pip")
        );

        let tab_fx = cfg
            .layer_effects
            .get("tab-strip")
            .expect("tab-strip glass material");
        assert!(tab_fx.liquid_glass);
        assert_eq!(tab_fx.corner_radius, 14.0);
        assert_eq!(tab_fx.fill_key, "#32302f");

        assert!(
            !parse_sway_config("hide_lone_tab off")
                .appearance
                .hide_lone_tab
        );
    }

    #[test]
    fn parses_variables_continuations_assign_and_new_sway_directives() {
        let src = r#"
set $mod Mod1
set $term foot
set $ws1 "1:code"
set $ws10 "10:ops"
set $launch $term --title=main

floating_modifier $mod inverse
floating_minimum_size 120 x 90
floating_maximum_size 1600 x 900
workspace_auto_back_and_forth yes
floating_snap off
settle_hold_ms 80
poise_overview_gesture 3
poise_strip_gesture off
poise_ai_socket on
smart_gaps inverse_outer
smart_borders no_gaps
hide_edge_borders smart_no_gaps
default_border pixel 3
default_floating_border pixel 1
mouse_warping container
focus_follows_mouse always
focus_on_window_activation urgent

assign [app_id="^firefox$"] → number 2:web
assign [class="Slack"] -> $ws10

bindsym $mod+Return \
    exec $launch
bindsym $mod+0 workspace $ws10
bindsym $mod+1 workspace $ws1

output * bg /wall/default.png fill
output DP-1 bg /wall/dp1.png stretch

unknown_magic_directive 42
"#;
        let parsed = parse_sway_config_with_base(src, None, None);
        let cfg = &parsed.config;

        assert_eq!(
            cfg.floating_modifier.modifier,
            Some(Modifiers {
                alt: true,
                ..Modifiers::NONE
            })
        );
        assert!(cfg.floating_modifier.inverse);
        assert!(cfg.ai_socket);
        assert!(
            !parse_sway_config("gaps inner 4").ai_socket,
            "off by default"
        );
        assert_eq!(cfg.layout.floating_minimum_size, (120, 90));
        assert_eq!(cfg.layout.floating_maximum_size, (1600, 900));
        assert!(cfg.layout.workspace_auto_back_and_forth);
        assert!(!cfg.layout.floating_snap);
        assert!(parse_sway_config("").layout.floating_snap, "on by default");
        assert_eq!(cfg.layout.settle_hold_ms, 80);
        assert_eq!(cfg.overview_swipe_fingers, 3);
        assert_eq!(cfg.strip_swipe_fingers, 0);
        assert_eq!(
            parse_sway_config("poise_overview_gesture off").overview_swipe_fingers,
            0
        );
        assert_eq!(PoiseConfig::default().overview_swipe_fingers, 4);
        assert_eq!(cfg.layout.smart_gaps, SmartGaps::InverseOuter);
        assert_eq!(cfg.appearance.smart_borders, SmartBorders::NoGaps);
        assert_eq!(
            cfg.appearance.hide_edge_borders,
            HideEdgeBorders::SmartNoGaps
        );
        assert_eq!(cfg.appearance.border_width, 3.0);
        assert_eq!(cfg.appearance.floating_border_width, Some(1.0));
        assert_eq!(cfg.focus_follows_mouse, FocusFollowsMouse::Always);
        assert_eq!(
            cfg.focus_on_window_activation,
            FocusOnWindowActivation::Urgent
        );

        // Longest-name-first variable expansion: `$ws10` must not be corrupted by `$ws1`.
        assert_eq!(cfg.window_assigns.len(), 2);
        assert_eq!(cfg.window_assigns[0].workspace, "2:web");
        assert!(cfg.window_assigns[0].by_number);
        assert_eq!(cfg.window_assigns[1].workspace, "10:ops");
        assert!(!cfg.window_assigns[1].by_number);

        // Line continuation + nested `$var` expansion in bindsym.
        assert_eq!(cfg.custom_keybindings.len(), 3);
        assert_eq!(
            cfg.custom_keybindings[0].action,
            InputAction::Spawn("foot --title=main".to_string())
        );
        assert_eq!(
            cfg.custom_keybindings[1].raw_command,
            r#"workspace "10:ops""#
        );
        assert_eq!(
            cfg.custom_keybindings[2].raw_command,
            r#"workspace "1:code""#
        );

        // Per-output bg does NOT overwrite global wildcard wallpaper.
        assert_eq!(
            cfg.wallpaper.path.as_deref(),
            Some(Path::new("/wall/default.png"))
        );
        assert_eq!(
            cfg.wallpaper_for_output("DP-1", ""),
            poise_wm::Wallpaper::from_background("/wall/dp1.png", "stretch")
        );
        assert_eq!(
            cfg.wallpaper_for_output("eDP-1", ""),
            poise_wm::Wallpaper::from_background("/wall/default.png", "fill")
        );

        // Unknown directive produces structured warning rather than being silently ignored.
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.directive == "unknown_magic_directive"),
            "expected structured warning for unknown directive, got {:?}",
            parsed.warnings
        );
    }

    #[test]
    fn include_globs_share_vars_and_guard_cycles() {
        let dir = std::env::temp_dir().join(format!("poise-sway-inc-{}", std::process::id()));
        let conf_d = dir.join("conf.d");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&conf_d).expect("mkdir");

        std::fs::write(dir.join("config"), "set $gap 8\ninclude conf.d/*.conf\n").unwrap();
        std::fs::write(
            conf_d.join("10-gaps.conf"),
            "gaps inner $gap\nset $corner 12\n",
        )
        .unwrap();
        std::fs::write(
            conf_d.join("20-cycle.conf"),
            "corner_radius $corner\ninclude ../config\n",
        )
        .unwrap();

        let parsed = parse_sway_config_file(&dir.join("config")).expect("parse file");
        assert_eq!(parsed.config.layout.inner_gap, 8.0);
        assert_eq!(parsed.config.appearance.corner_radius, 12.0);
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.directive == "include" && w.message.contains("cyclic")),
            "expected cyclic include warning, got {:?}",
            parsed.warnings
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_accepts_legacy_bool_and_sway_enum_variants_and_full_diff() {
        let legacy = PoiseConfig::from_toml(
            "focus_follows_mouse = false\nfocus_on_window_activation = true\n",
        )
        .expect("legacy bools");
        assert_eq!(legacy.focus_follows_mouse, FocusFollowsMouse::No);
        assert_eq!(
            legacy.focus_on_window_activation,
            FocusOnWindowActivation::Smart
        );

        let modern = PoiseConfig::from_toml(
            "focus_follows_mouse = \"always\"\nfocus_on_window_activation = \"focus\"\n",
        )
        .expect("enum strings");
        assert_eq!(modern.focus_follows_mouse, FocusFollowsMouse::Always);
        assert_eq!(
            modern.focus_on_window_activation,
            FocusOnWindowActivation::Focus
        );

        let mut next = modern.clone();
        next.layer_effects
            .insert("bar".into(), poise_wm::LayerEffects::default());
        let diff = modern.diff(&next);
        assert!(diff.layer_effects_changed);
        assert!(diff.any());

        let mut next_rules = modern.clone();
        next_rules
            .window_assigns
            .push(parse_assign_rule(r#"assign [app_id="a"] 2"#).unwrap());
        assert!(modern.diff(&next_rules).window_rules_changed);
        assert!(legacy.diff(&modern).behavior_changed);
    }
}
