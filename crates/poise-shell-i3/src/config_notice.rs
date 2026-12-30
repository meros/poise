//! The errors of the config, on the screen: a box at the top of the focused output with the file,
//! the line and what is wrong. It stays until the config is read without an error or a click (or
//! `poise_config_error close`) closes it. Poise draws it itself, so it needs no panel; a panel
//! that shows the errors in its own way turns it off with `poise_config_error off` and listens to
//! the `poise_config` event.
//!
//! The same box, in the middle of the screen, names the most important keys to somebody who has no
//! config ([`PoiseConfig::first_run`]). It goes with the first window, or with a click, and makes
//! room for a launcher or another panel in its place.
//!
//! It also says that HDR stays off after a crash or a hang, until HDR is asked for again or a click.

use std::sync::Arc;

use poise_config::PoiseConfig;
use poise_config::first_run::{TERMINAL_KEY, keys_to_show};
use poise_math::{Mat4, Point, Rect};
use poise_render::font::RendererTextMeasure;
use poise_scene::{
    PartNode, SceneGraph, SceneNodeId, SceneNodeKind, SceneOverride, SurfaceSource, TextFont,
    TextMeasure, part_line, part_surface,
};
use poise_types::{
    ConfigProblem, ConfigReport, InForce, LayerPlane, OutputId, PartStyle, StyledPart,
};
use poise_wm::WmEvent;

use crate::ShellI3;

/// The box is no wider than this.
const WIDTH: f32 = 620.0;
/// Space between the box and the edges of the screen, and between it and an agent's request.
const MARGIN: f32 = 8.0;
/// Space above each error.
const GAP: f32 = 8.0;
/// So many errors have room; the others are counted.
const ERRORS: usize = 4;
/// So many lines has the text of one error.
const LINES: usize = 3;
/// Below an agent's request, above all else.
const Z: i32 = 5_900;
/// Ids of the nodes, away from those of the scene and of the other overlays.
const NODE: u64 = u64::MAX - 91_000;

/// The notice, and what it was laid out from.
#[derive(Debug, Default)]
pub(crate) struct ConfigNotice {
    open: bool,
    /// The keys are to be shown, once no error is.
    welcome: bool,
    /// HDR stays off after a crash.
    hdr_off: bool,
    laid: Option<(Key, Laid)>,
    /// A panel is where the keys are: a launcher that one of them opened. They wait.
    covered: bool,
    measure: Option<Arc<RendererTextMeasure>>,
}

/// What the box says. The first one that is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Errors,
    HdrOff,
    Welcome,
}

#[derive(Debug, Clone, PartialEq)]
struct Key {
    what: What,
    output: OutputId,
    area: Rect,
    style: PartStyle,
}

#[derive(Debug, Clone, PartialEq)]
struct Laid {
    rect: Rect,
    texts: Vec<Text>,
}

#[derive(Debug, Clone, PartialEq)]
struct Text {
    text: String,
    role: Role,
    rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Title,
    Body,
    Soft,
}

impl ConfigNotice {
    pub(crate) fn new(report: &ConfigReport, first_run: bool) -> Self {
        Self {
            open: report.failed(),
            welcome: first_run,
            ..Self::default()
        }
    }
}

impl ShellI3 {
    /// The config was read again: show its errors, or take the notice away, and tell who listens.
    pub(crate) fn config_was_read(&mut self, report: ConfigReport) {
        self.config_notice.open = report.failed();
        self.config_notice.welcome = false;
        self.config_notice.laid = None;
        self.ipc
            .events
            .push(WmEvent::ConfigRead(Box::new(report.clone())));
        self.config_report = report;
    }

    /// What became of the config when it was last read.
    #[must_use]
    pub fn config_report(&self) -> &ConfigReport {
        &self.config_report
    }

    /// Whether the errors of the config are on the screen (behind a lock they wait).
    #[must_use]
    pub fn config_notice_open(&self) -> bool {
        self.config_notice.open && self.config.config_error
    }

    /// Whether the keys for a newcomer are on the screen (behind a lock they wait).
    #[must_use]
    pub fn welcome_open(&self) -> bool {
        self.notice_open() == Some(What::Welcome)
    }

    fn notice_open(&self) -> Option<What> {
        if self.config_notice_open() {
            Some(What::Errors)
        } else if self.config_notice.hdr_off {
            Some(What::HdrOff)
        } else {
            self.config_notice.welcome.then_some(What::Welcome)
        }
    }

    /// Outputs stay out of HDR after a crash or a hang, or no longer.
    pub(crate) fn hdr_was_held_off(&mut self, held: bool) {
        self.config_notice.hdr_off = held;
    }

    /// The user has seen it.
    pub(crate) fn close_config_notice(&mut self) {
        match self.notice_open() {
            Some(What::Welcome) => self.config_notice.welcome = false,
            Some(What::HdrOff) => self.config_notice.hdr_off = false,
            Some(What::Errors) | None => {}
        }
        self.config_notice.open = false;
        self.config_notice.laid = None;
    }

    /// Bring the notice up to date with the screen, before a frame.
    pub(crate) fn update_config_notice(&mut self, locked: bool) {
        if self.config_notice.welcome && self.wm.containers.values().any(|c| c.as_leaf().is_some())
        {
            self.config_notice.welcome = false;
        }
        let output = (self.wm.focused_output)
            .or_else(|| self.wm.outputs.keys().next().copied())
            .and_then(|id| self.wm.outputs.get(&id));
        let what = self.notice_open().filter(|_| !locked);
        let (Some(output), Some(what)) = (output, what) else {
            self.config_notice.laid = None;
            return;
        };
        let mut area = output.usable_area;
        if let Some(bottom) = self.approval_prompt_bottom(output.id) {
            let top = (bottom - area.y).clamp(0.0, area.h);
            area = Rect::new(area.x, area.y + top, area.w, area.h - top);
        }
        let key = Key {
            what,
            output: output.id,
            area,
            style: self.look.style(match what {
                What::Welcome => StyledPart::Welcome,
                What::Errors | What::HdrOff => StyledPart::Notice,
            }),
        };
        if (self.config_notice.laid.as_ref()).is_some_and(|(k, _)| *k == key) {
            return;
        }
        let measure = self
            .config_notice
            .measure
            .get_or_insert_with(|| Arc::new(RendererTextMeasure::new()));
        let laid = match what {
            What::Welcome => lay_out_welcome(&keys_to_show(&self.keymap), &key, measure.as_ref()),
            What::Errors => lay_out(&errors(&self.config_report), &key, measure.as_ref()),
            What::HdrOff => lay_out(&hdr_off(), &key, measure.as_ref()),
        };
        self.config_notice.laid = Some((key, laid));
    }

    /// The notice is drawn above all panels. That is right for an error, but the keys must not
    /// hide what one of them opens.
    pub(crate) fn make_room_for_panels(&mut self, scene: &SceneGraph) {
        let laid = self.config_notice.laid.as_ref();
        self.config_notice.covered =
            laid.is_some_and(|(key, laid)| key.what == What::Welcome && panel_at(scene, laid.rect));
    }

    /// Whether `at` is on the notice, which takes the pointer from what is below it.
    pub(crate) fn on_config_notice(&self, at: Point) -> bool {
        !self.config_notice.covered
            && (self.config_notice.laid.as_ref()).is_some_and(|(_, l)| l.rect.contains(at))
    }

    /// A button on the notice closes it. Whether the press was on it.
    pub(crate) fn press_config_notice(&mut self, at: Point) -> bool {
        let hit = self.on_config_notice(at);
        if hit {
            self.close_config_notice();
        }
        hit
    }

    /// What draws the notice.
    pub(crate) fn config_notice_nodes(&self) -> Vec<SceneOverride> {
        let laid = self.config_notice.laid.as_ref();
        let Some((key, laid)) = laid.filter(|_| !self.config_notice.covered) else {
            return Vec::new();
        };
        let style = &key.style;
        let strong = match key.what {
            What::Errors => style.danger,
            What::Welcome | What::HdrOff => style.text,
        };
        let rect = laid.rect;
        let glass = style.glass(&self.wm.layer_effects, rect.w.min(rect.h));
        let mut parts = vec![
            (part_surface(style, glass, rect), rect),
            (part_line(style, rect), rect),
        ];
        parts.extend(laid.texts.iter().map(|t| {
            let color = match t.role {
                Role::Title => strong,
                Role::Body => style.text,
                Role::Soft => style.text_soft,
            };
            let kind = SceneNodeKind::TextLabel {
                text: t.text.clone(),
                color: color.to_linear(),
                font_size: style.font_size,
                font: font_of(style, t.role),
                names: None,
            };
            let text = PartNode {
                kind,
                opacity: 1.0,
                clip: None,
            };
            (text, t.rect)
        }));
        let nodes = (0_i32..)
            .zip(parts)
            .map(|(i, (node, local_rect))| SceneOverride::InjectNode {
                id: SceneNodeId(NODE - u64::from(i.unsigned_abs())),
                kind: node.kind,
                local_rect,
                transform: Mat4::IDENTITY,
                opacity: node.opacity,
                clip: node.clip,
                z_index: Z + i,
            });
        nodes.collect()
    }
}

/// Whether a client shows a panel above the windows that reaches into `rect`; a wallpaper or a
/// bar at the edge does not.
fn panel_at(scene: &SceneGraph, rect: Rect) -> bool {
    let Some(root) = scene.get(scene.root) else {
        return false;
    };
    let mut nodes = root.children.iter().filter_map(|id| scene.get(*id));
    nodes.any(|n| {
        let SceneNodeKind::LayerSurface { surface, .. } = n.kind else {
            return false;
        };
        let shows = |s: &SurfaceSource| s.live_buffer.is_some();
        n.visible
            && n.z_index >= LayerPlane::Top.base_z_index()
            && n.local_rect.intersects(rect)
            && scene.surfaces.get(surface).is_some_and(shows)
    })
}

fn font_of(style: &PartStyle, role: Role) -> TextFont {
    match role {
        Role::Title => style.strong_font(),
        Role::Body | Role::Soft => style.plain_font(),
    }
}

/// The text of a box: rows of a role, each with the most lines it may have and the space above it.
type Rows = Vec<(Role, String, usize, f32)>;

fn errors(report: &ConfigReport) -> Rows {
    let count = report.errors.len();
    let title = match count {
        1 => "The config has an error".to_string(),
        n => format!("The config has {n} errors"),
    };
    let mut rows = vec![
        (Role::Title, title, 1, 0.0),
        (Role::Soft, in_force(report.in_force).to_string(), 2, 0.0),
    ];
    let shown = if count > ERRORS { ERRORS - 1 } else { count };
    for error in &report.errors[..shown] {
        rows.push((Role::Soft, place(error), 1, GAP));
        rows.push((Role::Body, says(error), LINES, 0.0));
    }
    if count > shown {
        let more = format!(
            "{} more: poise --check-config names them all",
            count - shown
        );
        rows.push((Role::Soft, more, 1, GAP));
    }
    rows
}

fn hdr_off() -> Rows {
    let why = "Poise crashed or stopped answering and started again. HDR may be why.";
    let what = "A reload of the config turns it on again.";
    vec![
        (Role::Title, "HDR is off".to_string(), 1, 0.0),
        (Role::Soft, why.to_string(), LINES, 0.0),
        (Role::Body, what.to_string(), LINES, 0.0),
    ]
}

fn lay_out(rows: &Rows, key: &Key, measure: &dyn TextMeasure) -> Laid {
    let Key { area, style, .. } = key;
    let pad = style.padding;
    let width = WIDTH.min(area.w - 2.0 * MARGIN).max(1.0);
    let row = (measure.line_height(&style.plain_font(), style.font_size) + 4.0).round();
    let room = (width - 2.0 * pad).max(1.0);
    let x = (area.x + (area.w - width) / 2.0).round();
    let top = (area.y + MARGIN).round();
    let mut y = top + pad;
    let mut texts = vec![Text {
        text: "×".to_string(),
        role: Role::Soft,
        rect: Rect::new(x + width - pad - 10.0, y, 10.0, row),
    }];
    for (role, text, lines, above) in rows {
        y += above;
        // The title leaves room for the cross.
        let room = if *role == Role::Title {
            room - 20.0
        } else {
            room
        };
        let fits = |text: &str| {
            measure.text_width(text, &font_of(style, *role), style.font_size) + 1.0 <= room
        };
        for text in wrap(text, *lines, fits) {
            texts.push(Text {
                text,
                role: *role,
                rect: Rect::new(x + pad, y, room, row),
            });
            y += row;
        }
    }
    Laid {
        rect: Rect::new(x, top, width, y + pad - top),
        texts,
    }
}

/// The keys and what they do, in the middle of the screen.
fn lay_out_welcome(keys: &[(&str, String)], key: &Key, measure: &dyn TextMeasure) -> Laid {
    let Key { area, style, .. } = key;
    let pad = style.padding;
    let row = (measure.line_height(&style.plain_font(), style.font_size) + 4.0).round();
    let width_of = |text: &str, role: Role| {
        (measure.text_width(text, &font_of(style, role), style.font_size) + 1.0).ceil()
    };
    let mut after = Vec::new();
    if !keys.iter().any(|(name, _)| *name == TERMINAL_KEY) {
        after.push("No terminal was found. Install foot, alacritty or kitty.");
    }
    after.extend([
        "Your own settings start with",
        "mkdir -p ~/.config/poise",
        "poise --default-config > ~/.config/poise/config",
        "This goes away with the first window, or with a click.",
    ]);
    let names = keys.iter().map(|(name, _)| width_of(name, Role::Body));
    let names = names.fold(0.0, f32::max) + 2.0 * pad;
    let does = keys.iter().map(|(_, does)| width_of(does, Role::Soft));
    let below = after.iter().map(|text| width_of(text, Role::Soft));
    let inner = below.fold(names + does.fold(0.0, f32::max), f32::max);
    let gaps = 2.0 * GAP;
    let rows: f32 = (0..=keys.len() + after.len()).map(|_| row).sum();
    let size = (inner + 4.0 * pad, rows + gaps + 4.0 * pad);
    let rect = Rect::new(
        (area.x + (area.w - size.0) / 2.0).round(),
        (area.y + (area.h - size.1) / 2.0).round(),
        size.0,
        size.1,
    );
    let (x, mut y) = (rect.x + 2.0 * pad, rect.y + 2.0 * pad);
    let mut texts = Vec::new();
    let mut put = |text: &str, role: Role, x: f32, y: f32, w: f32| {
        texts.push(Text {
            text: text.to_string(),
            role,
            rect: Rect::new(x, y, w, row),
        });
    };
    put("Welcome to Poise", Role::Title, x, y, inner);
    y += row + GAP;
    for (name, does) in keys {
        put(name, Role::Body, x, y, names);
        put(does, Role::Soft, x + names, y, inner - names);
        y += row;
    }
    y += GAP;
    for text in after {
        put(text, Role::Soft, x, y, inner);
        y += row;
    }
    Laid { rect, texts }
}

const fn in_force(what: InForce) -> &'static str {
    match what {
        InForce::All | InForce::Rest => {
            "These lines are left out, and the rest of the file counts."
        }
        InForce::Before => "Nothing changed: the settings from before stay.",
        InForce::Defaults => "Until the file can be read, the built-in settings count.",
    }
}

/// `~/.config/poise/config:12`.
fn place(error: &ConfigProblem) -> String {
    let file = error.file.as_deref().unwrap_or("config");
    let home = std::env::var("HOME").unwrap_or_default();
    let file = match file.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => file.to_string(),
    };
    match error.line {
        0 => file,
        line => format!("{file}:{line}"),
    }
}

fn says(error: &ConfigProblem) -> String {
    let text = match error.directive.as_str() {
        "" => error.message.clone(),
        directive => format!("{directive}: {}", error.message),
    };
    // A line of the file may hold tabs, and a parser's message may have several lines.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` in at most `lines` lines that `fits` takes, the last one cut when there is more.
fn wrap(text: &str, lines: usize, fits: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() && out.len() < lines {
        if fits(rest) {
            out.push(rest.to_string());
            return out;
        }
        let last = out.len() + 1 == lines;
        // The most characters that fit, with the sign for more on the last line.
        let ends: Vec<usize> = rest.char_indices().map(|(i, _)| i).skip(1).collect();
        let most = ends.partition_point(|&end| {
            let cut = &rest[..end];
            if last {
                fits(&format!("{cut}…"))
            } else {
                fits(cut)
            }
        });
        let end = most.checked_sub(1).map_or(rest.len(), |i| ends[i]);
        if last {
            out.push(format!("{}…", rest[..end].trim_end()));
            break;
        }
        // At a space; a word longer than the line is cut.
        let at = if rest[end..].starts_with(' ') {
            end
        } else {
            rest[..end].rfind(' ').filter(|&i| i > 0).unwrap_or(end)
        };
        out.push(rest[..at].trim_end().to_string());
        rest = rest[at..].trim_start();
    }
    out
}

/// Whether the config at `path` can be loaded again, for the `reload` command: `Err` says what is
/// wrong.
pub(crate) fn check_config(path: &std::path::Path) -> Result<(), String> {
    let Err(problems) = PoiseConfig::load_without_errors(path) else {
        return Ok(());
    };
    let errors: Vec<String> = problems
        .iter()
        .filter(|w| w.error)
        .map(ToString::to_string)
        .collect();
    Err(format!(
        "The config has errors, so nothing changed: {}",
        errors.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_wraps_at_spaces_and_its_last_line_is_cut() {
        let fits = |t: &str| t.chars().count() <= 10;
        assert_eq!(wrap("short", 2, fits), ["short"]);
        assert_eq!(wrap("one two three", 2, fits), ["one two", "three"]);
        assert_eq!(
            wrap("one two three four five", 2, fits),
            ["one two", "three fou…"]
        );
        assert_eq!(wrap("0123456789ab", 2, fits), ["0123456789", "ab"]);
        assert_eq!(wrap("ååååååååååå", 1, fits), ["ååååååååå…"]);
    }

    #[test]
    fn a_newcomer_sees_the_keys_until_the_first_window() {
        let shown = |shell: &mut ShellI3, locked| {
            shell.update_config_notice(locked);
            !shell.config_notice_nodes().is_empty()
        };
        let screen = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let start = |config: PoiseConfig| {
            let mut shell = ShellI3::new(config, None, false);
            shell.wm.add_output("A", screen, 1.0);
            shell
        };
        // Any other config, also the built-in settings of a test or of a file that is broken.
        assert!(!shown(&mut start(PoiseConfig::default()), false));
        assert!(!shown(&mut start(PoiseConfig::from_sway_config("")), false));

        let mut shell = start(PoiseConfig::first_run());
        assert!(!shown(&mut shell, true), "never on a locked screen");
        assert!(shown(&mut shell, false));
        let rect = shell.config_notice.laid.as_ref().expect("laid out").1.rect;
        assert!(screen.contains(Point::new(rect.x, rect.y)), "{rect:?}");
        assert!(shell.on_config_notice(screen.center()));
        shell.wm.open_window("a", "a");
        assert!(!shown(&mut shell, false));

        let mut shell = start(PoiseConfig::first_run());
        assert!(shown(&mut shell, false));
        assert!(shell.press_config_notice(screen.center()));
        assert!(!shown(&mut shell, false));
    }

    fn says(shell: &ShellI3) -> String {
        let texts = |o: &SceneOverride| match o {
            SceneOverride::InjectNode {
                kind: SceneNodeKind::TextLabel { text, .. },
                ..
            } => Some(text.clone()),
            _ => None,
        };
        let nodes = shell.config_notice_nodes();
        let texts: Vec<_> = nodes.iter().filter_map(texts).collect();
        texts.join("\n")
    }

    /// Also for who has turned the box for errors off, and never on a locked screen.
    #[test]
    fn it_says_that_hdr_stays_off() {
        let config = PoiseConfig::from_sway_config("poise_config_error off\nbogus 1\n");
        let mut shell = ShellI3::new(config, None, false);
        let screen = Rect::new(0.0, 0.0, 1000.0, 600.0);
        shell.wm.add_output("A", screen, 1.0);
        let now = |shell: &mut ShellI3, locked| {
            shell.update_config_notice(locked);
            says(shell)
        };
        assert_eq!(now(&mut shell, false), "");
        shell.hdr_was_held_off(true);
        assert_eq!(now(&mut shell, true), "");
        let text = now(&mut shell, false);
        assert!(text.contains("HDR is off\n"), "{text}");
        assert!(text.contains("A reload of the config"), "{text}");
        shell.hdr_was_held_off(false);
        assert_eq!(now(&mut shell, false), "", "it is asked for again");
        shell.hdr_was_held_off(true);
        assert_ne!(now(&mut shell, false), "");
        assert!(shell.press_config_notice(Point::new(500.0, 20.0)));
        assert_eq!(now(&mut shell, false), "");
    }

    /// It shows below what an agent asks, not while the screen is locked, and not after a close.
    #[test]
    fn it_waits_behind_a_lock_and_goes_when_closed() {
        let config = PoiseConfig::from_sway_config("bogus 1\nbogus 2\n");
        let mut shell = ShellI3::new(config, None, false);
        let screen = Rect::new(0.0, 0.0, 1000.0, 600.0);
        shell.wm.add_output("A", screen, 1.0);
        shell.update_config_notice(false);
        assert!(shell.on_config_notice(Point::new(500.0, 20.0)));
        assert!(!shell.on_config_notice(Point::new(20.0, 20.0)));
        let text = says(&shell);
        assert!(text.contains("The config has 2 errors"), "{text}");
        assert!(text.contains("the rest of the file counts"), "{text}");
        assert!(text.contains("config:2\nbogus: no setting"), "{text}");

        shell.update_config_notice(true);
        assert_eq!(says(&shell), "");
        shell.update_config_notice(false);
        assert_eq!(says(&shell), text);
        shell.close_config_notice();
        shell.update_config_notice(false);
        assert_eq!(says(&shell), "");
    }
}
