//! Sway / SwayFX configuration file parser (`~/.config/sway/config`).
//!
//! Lets users dogfood Poise directly with their existing Sway/SwayFX config:
//! `bindsym`, `bindswitch`, `mode { ... }`, `input { ... }`, `output { bg ... }`,
//! `gaps`, `corner_radius`, `blur*`, `shadow*`, `for_window`, `workspace ... output ...`, `layer_effects { ... }`,
//! `exec` / `exec_always`, `client.focused` colors, `bindgesture`, and
//! `seat * shortcuts_inhibitor enable|disable`.

mod binding;
mod directive;
mod gesture;
mod include;
mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::bindings::{Keybinding, MouseBinding, SwitchBinding};
use binding::{
    Bindings, Bound, KeyId, SwitchId, bind_switch, binding_without_effect, is_binding,
    parse_key_line, parse_switch_line,
};
use directive::Directive;
use gesture::{GestureLines, command_of};
use include::{expand_glob, has_glob_meta, resolve_include_pattern};
use poise_input::{Modifiers, ShortcutsInhibitorPolicy};
use poise_types::{BadValue, HideCursor, Setting, TitleBars};
use poise_wm::{
    BACKGROUND_FALLBACK, NoEffect, ParseCommandError, TRANSFORM_DIRECTION,
    is_unsupported_output_setting, layer_effects_without_effect, parse_output_directive,
    split_output_directives, without_effect,
};
use words::{expand_vars, join_continuations, split_tokens, strip_keyword};

use crate::{ConfigWarning, FloatingModifierConfig, PoiseConfig, WallpaperConfig, ZoomModifier};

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

const HIDE_EDGE_BORDERS_I3: NoEffect = NoEffect {
    what: "hide_edge_borders --i3",
    instead: "write `hide_lone_tab on` to hide the title of a window alone in its tabs",
};

/// A line of the config, for what is said about it.
#[derive(Debug, Clone, Copy)]
struct At<'a> {
    file: Option<&'a Path>,
    line: usize,
}

/// A block that is open: its header without the brace, and where that is.
struct Block<'a> {
    kind: BlockKind,
    header: String,
    at: At<'a>,
}

enum BlockKind {
    Mode(String),
    Input(String),
    Output(String),
    Seat,
    /// The effects of all its lines are applied together, at the end.
    LayerEffects {
        namespace: String,
        effects: String,
    },
    /// `poise_style <part> { ... }`: together too.
    PartStyle {
        selector: String,
        items: String,
    },
    /// `poise_edge { ... }`.
    Edge,
    /// How many blocks are open in it.
    Ignored(u32),
}

/// A binding that may have been refused, and why.
fn kept<B>(bound: Result<B, Refused>) -> (Option<B>, Result<(), Refused>) {
    match bound {
        Ok(bound) => (Some(bound), Ok(())),
        Err(why) => (None, Err(why)),
    }
}

struct ParseCtx {
    cfg: PoiseConfig,
    vars: BTreeMap<String, String>,
    bindings: Bindings<KeyId, Bound>,
    switch_bindings: Bindings<SwitchId, SwitchBinding>,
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
            bindings: Bindings::default(),
            switch_bindings: Bindings::default(),
            gestures: GestureLines::default(),
            warnings: Vec::new(),
            without_effect: BTreeSet::new(),
            hide_lone_tab_as_i3: None,
            include_stack: Vec::new(),
        }
    }

    /// A line that sway would not take either, or a mistake in one of Poise's own: an error.
    fn wrong(&mut self, at: At<'_>, directive: impl Into<String>, message: impl Into<String>) {
        self.tell(at, directive.into(), Refused::Wrong(message.into()));
    }

    /// A line that is right for sway and has no effect here: a warning.
    fn warn(&mut self, at: At<'_>, directive: impl Into<String>, message: impl Into<String>) {
        self.tell(at, directive.into(), Refused::Without(message.into()));
    }

    fn tell(&mut self, at: At<'_>, directive: String, why: Refused) {
        let (error, message) = match why {
            Refused::Wrong(message) => (true, message),
            Refused::Without(message) => (false, message),
        };
        self.warnings.push(ConfigWarning {
            file: at.file.map(Path::to_path_buf),
            line: at.line,
            directive,
            message,
            error,
        });
    }

    /// Warn that something is read and has no effect, the first time it comes up.
    fn no_effect(&mut self, at: At<'_>, found: NoEffect) {
        if self.without_effect.insert(found.what) {
            self.warn(at, found.what, found.to_string());
        }
    }

    /// The same for all that a command list holds.
    fn check_commands(&mut self, at: At<'_>, commands: &str) {
        for found in without_effect(commands) {
            self.no_effect(at, found);
        }
    }

    fn check_binding(&mut self, at: At<'_>, text: &str, commands: &str) {
        let options = text.strip_suffix(commands).unwrap_or(text);
        for found in binding_without_effect(options) {
            self.no_effect(at, found);
        }
        self.check_commands(at, commands);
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
            let at = At {
                file: file.as_deref(),
                line,
            };
            self.no_effect(at, HIDE_EDGE_BORDERS_I3);
        }
        for bound in self.bindings.into_bound() {
            match bound {
                Bound::Key(b) => self.cfg.custom_keybindings.push(b),
                Bound::Mouse(b) => self.cfg.mouse_bindings.push(b),
            }
        }
        self.cfg.switch_bindings = self.switch_bindings.into_bound().collect();
        (self.cfg.gesture_bindings, self.cfg.swipe_follows) = self.gestures.finish();
        self.cfg.parse_warnings = self.warnings.clone();
        SwayParseResult {
            config: self.cfg,
            warnings: self.warnings,
        }
    }

    fn parse_str(&mut self, src: &str, base_dir: Option<&Path>, file: Option<&Path>) {
        let mut open: Option<Block<'_>> = None;

        for (line_no, raw_line) in join_continuations(src) {
            let at = At {
                file,
                line: line_no,
            };
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            // `set $var <value>` must NOT expand the LHS variable name, only its RHS value.
            if open.is_none()
                && let Some(rest) = strip_keyword(trimmed, "set")
            {
                self.handle_set(rest, at);
                continue;
            }

            let expanded = expand_vars(trimmed, &self.vars);
            let line = expanded.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            match open.take() {
                Some(mut block) => {
                    if self.block_line(&mut block, line, at) {
                        open = Some(block);
                    }
                }
                None if line == "}" => self.wrong(at, "}", "no block is open here"),
                None => match line.strip_suffix('{').map(str::trim) {
                    Some(header) => open = Some(self.open_block(header, at)),
                    None => self.top_line(line, base_dir, at),
                },
            }
        }
        if let Some(block) = open {
            self.wrong(block.at, block.header, "the block has no `}`");
        }
    }

    fn open_block<'a>(&mut self, header: &str, at: At<'a>) -> Block<'a> {
        let tokens = split_tokens(header);
        let selector = || tokens.get(1).cloned().unwrap_or_else(|| "*".into());
        let kind = match tokens.first().map(String::as_str) {
            Some("mode") => {
                // `--pango_markup` is for a bar that shows the name.
                let mut words = tokens[1..].iter().filter(|t| *t != "--pango_markup");
                BlockKind::Mode(words.next().cloned().unwrap_or_else(|| "default".into()))
            }
            Some("input") => BlockKind::Input(selector()),
            Some("output") => BlockKind::Output(selector()),
            Some("seat") => BlockKind::Seat,
            Some("layer_effects") => BlockKind::LayerEffects {
                namespace: tokens.get(1).cloned().unwrap_or_default(),
                effects: String::new(),
            },
            Some("poise_edge") => BlockKind::Edge,
            Some("poise_style") => BlockKind::PartStyle {
                selector: selector(),
                items: String::new(),
            },
            Some("bar") => {
                let message = "not supported by Poise, ignored: start a bar with `exec`";
                self.warn(at, "bar", message);
                BlockKind::Ignored(0)
            }
            other => {
                let message = format!("unrecognized block directive: {header}");
                self.wrong(at, other.unwrap_or("{"), message);
                BlockKind::Ignored(0)
            }
        };
        Block {
            kind,
            header: header.to_string(),
            at,
        }
    }

    /// One line inside of a block. False when it closes the block.
    fn block_line(&mut self, block: &mut Block<'_>, line: &str, at: At<'_>) -> bool {
        if let BlockKind::Ignored(depth) = &mut block.kind {
            if line.ends_with('{') {
                *depth += 1;
                return true;
            }
            if line == "}" && *depth > 0 {
                *depth -= 1;
                return true;
            }
        }
        if line == "}" {
            if let BlockKind::LayerEffects { namespace, effects } = &mut block.kind {
                self.apply_layer_effects(std::mem::take(namespace), effects, block.at);
            }
            if let BlockKind::PartStyle { selector, items } = &block.kind {
                self.apply_part_style(selector, items, block.at);
            }
            return false;
        }
        match &mut block.kind {
            BlockKind::Mode(name) => self.apply_binding(line, name, at),
            BlockKind::Input(selector) => self.apply_input(selector, &split_tokens(line), at),
            BlockKind::Output(selector) => self.apply_output(selector, &split_tokens(line), at),
            BlockKind::Seat => self.apply_seat(&split_tokens(line), at),
            BlockKind::LayerEffects { effects, .. }
            | BlockKind::PartStyle { items: effects, .. } => {
                effects.push_str(line);
                if !line.ends_with(';') {
                    effects.push(';');
                }
                effects.push(' ');
            }
            BlockKind::Edge => self.setting("poise_edge", &split_tokens(line), at),
            BlockKind::Ignored(_) => {}
        }
        true
    }

    /// One line outside of any block.
    fn top_line(&mut self, line: &str, base_dir: Option<&Path>, at: At<'_>) {
        if is_binding(line) {
            self.apply_binding(line, "default", at);
            return;
        }
        let tokens = split_tokens(line);
        if let Some((name, args)) = tokens.split_first() {
            let directive = Directive {
                at,
                line,
                name,
                args,
            };
            self.directive(&directive, base_dir);
        }
    }

    /// `bindsym` or `bindcode`. The binding counts for `unbindsym` also when it is refused.
    fn bind_key(&mut self, line: &str, mode: &str, at: At<'_>) -> Result<(), Refused> {
        let parsed = parse_key_line(line, mode)?;
        let id = parsed.id.clone();
        let bound = parsed.bind();
        if let Ok(
            Bound::Key(Keybinding { raw_command, .. })
            | Bound::Mouse(MouseBinding { raw_command, .. }),
        ) = &bound
        {
            self.check_binding(at, line, raw_command);
        }
        let (bound, result) = kept(bound);
        self.bindings.add(id, bound);
        result
    }

    fn bind_switch(&mut self, line: &str, at: At<'_>) -> Result<(), Refused> {
        let (id, commands) = parse_switch_line(line)?;
        let (bound, result) = kept(bind_switch(id.clone(), commands));
        if bound.is_some() {
            self.check_commands(at, commands);
        }
        self.switch_bindings.add(id, bound);
        result
    }

    /// `bindsym`, `bindcode`, `bindswitch`, `bindgesture`, or one of them with `un` before it. In a
    /// mode there are only keys and mouse buttons.
    fn apply_binding(&mut self, line: &str, mode: &str, at: At<'_>) {
        let head = line.split_whitespace().next().unwrap_or(line);
        let result = match head {
            "bindsym" | "bindcode" => self.bind_key(line, mode, at),
            "unbindsym" | "unbindcode" => {
                parse_key_line(line, mode).and_then(|parsed| self.bindings.take_away(&parsed.id))
            }
            "bindswitch" if mode == "default" => self.bind_switch(line, at),
            "unbindswitch" if mode == "default" => {
                parse_switch_line(line).and_then(|(id, _)| self.switch_bindings.take_away(&id))
            }
            "bindgesture" if mode == "default" => {
                self.check_binding(at, line, command_of(line));
                self.gestures.bind(line, at.file, at.line)
            }
            "unbindgesture" if mode == "default" => self.gestures.unbind(line, at.file, at.line),
            "bindswitch" | "bindgesture" | "unbindswitch" | "unbindgesture" => Err(
                Refused::Without(format!("not supported by Poise in a mode, ignored: {line}")),
            ),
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
            self.tell(at, head.to_string(), why);
        }
    }

    /// A setting of how windows look: `name` and what comes after it.
    fn setting(&mut self, name: &str, args: &[String], at: At<'_>) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match Setting::parse(name, &args) {
            Some(Ok(setting)) => self.cfg.set(&setting),
            Some(Err(bad)) => self.bad_value(at, bad),
            None => {}
        }
    }

    /// Warn that a setting does not take the value, with the one that stays.
    fn bad_value(&mut self, at: At<'_>, bad: BadValue) {
        let now = self.cfg.settings_now().remove(&bad.name);
        let message = match now {
            Some(now) => format!("{}, keeping {now}", bad.expects),
            None => bad.expects,
        };
        self.wrong(at, bad.written, message);
    }

    fn apply_input(&mut self, selector: &str, tokens: &[String], at: At<'_>) {
        let Some((key, args)) = tokens.split_first() else {
            return;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(why) = crate::sway_input::apply(&mut self.cfg, selector, key, &args) {
            self.tell(at, format!("input {selector} {key}"), why);
        }
    }

    /// `output <selector> <settings...>` (single line or inside an `output <sel> { }` block).
    fn apply_output(&mut self, selector: &str, tokens: &[String], at: At<'_>) {
        let toks: Vec<&str> = tokens.iter().map(String::as_str).collect();
        for group in split_output_directives(&toks) {
            if let ["bg" | "background", _, _, _, ..] = group.as_slice() {
                self.no_effect(at, BACKGROUND_FALLBACK);
            }
            if let ["transform", _, "clockwise" | "anticlockwise", ..] = group.as_slice() {
                self.no_effect(at, TRANSFORM_DIRECTION);
            }
            if let Err(why) = apply_output_directive(&mut self.cfg, selector, &group) {
                let directive = format!("output {selector} {}", group[0]);
                self.tell(at, directive, why);
            }
        }
    }

    fn apply_seat(&mut self, tokens: &[String], at: At<'_>) {
        if let Err(why) = apply_seat_directive(&mut self.cfg, tokens) {
            let key = tokens.first().map_or("", String::as_str);
            self.tell(at, format!("seat {key}"), why);
        }
    }

    fn apply_layer_effects(&mut self, namespace: String, directives: &str, at: At<'_>) {
        for found in layer_effects_without_effect(directives) {
            self.no_effect(at, found);
        }
        let directive = format!("layer_effects {namespace}");
        let entry = self.cfg.layer_effects.entry(namespace).or_default();
        if let Err(err) = entry.apply_directives(directives) {
            let message = format!("{err}; none of these effects are applied");
            self.wrong(at, directive, message);
        }
    }

    fn apply_part_style(&mut self, selector: &str, items: &str, at: At<'_>) {
        let directive = format!("poise_style {selector}");
        match self.cfg.appearance.parts.apply(selector, items) {
            Ok(None) => {}
            Ok(Some(unknown)) => {
                let message = format!("`{unknown}` is not known, skipped");
                self.wrong(at, directive, message);
            }
            Err(err) => {
                let message = format!("{err}; nothing of this style is applied");
                self.wrong(at, directive, message);
            }
        }
    }

    fn handle_set(&mut self, rest: &str, at: At<'_>) {
        let rest = rest.trim_start();
        let Some((name, val)) = rest.split_once(char::is_whitespace) else {
            self.wrong(
                at,
                "set",
                format!("expected 'set $<name> <value>': set {rest}"),
            );
            return;
        };
        if !name.starts_with('$') || name.len() < 2 {
            self.wrong(
                at,
                "set",
                format!("variable name must start with '$': {name}"),
            );
            return;
        }
        let expanded_val = expand_vars(val.trim(), &self.vars);
        self.vars.insert(name.to_string(), expanded_val);
    }

    fn handle_include(&mut self, args: &[String], base_dir: Option<&Path>, at: At<'_>) {
        if args.is_empty() {
            self.wrong(at, "include", "include requires a path");
            return;
        }
        let pattern_str = args.join(" ");
        let resolved = resolve_include_pattern(&pattern_str, base_dir);
        let paths = expand_glob(&resolved);
        // A pattern may match nothing, as sway's own `include /etc/sway/config.d/*`.
        if paths.is_empty() && !has_glob_meta(&resolved.to_string_lossy()) {
            let message = format!("no such file: {}", resolved.display());
            // Not an error in sway either: a file of the user's that is not on every machine.
            self.warn(at, "include", message);
        }
        for path in paths {
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if self.include_stack.contains(&canonical) {
                self.warn(
                    at,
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
                        at,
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

/// `Mod4+Ctrl` and the like: at least one, and nothing else.
fn parse_modifiers(word: &str) -> Option<Modifiers> {
    let mut mods = Modifiers::NONE;
    let mut parts = word.split('+').filter(|p| !p.is_empty());
    (parts.all(|part| mods.add_named(part)) && mods != Modifiers::NONE).then_some(mods)
}

fn parse_zoom_modifier(word: &str) -> Option<ZoomModifier> {
    if word.eq_ignore_ascii_case("none") {
        return Some(ZoomModifier::Off);
    }
    parse_modifiers(word).map(ZoomModifier::Keys)
}

fn parse_floating_modifier(args: &[String]) -> Option<FloatingModifierConfig> {
    let first = args.first()?.as_str();
    if first.eq_ignore_ascii_case("none") {
        return Some(FloatingModifierConfig {
            modifier: None,
            inverse: false,
        });
    }
    let mods = parse_modifiers(first)?;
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
        | "overlays" | "enable" | "disable" | "toggle" => {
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
