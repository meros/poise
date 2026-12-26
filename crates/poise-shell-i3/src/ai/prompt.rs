//! What an agent asks for, on one line at the top of the focused screen, and the keys that
//! answer it (`poise_approve`, `poise_reject`).
//!
//! The owner must see what they approve. So a key answers the request that is shown, and only
//! after it was on the screen for [`READ_MS`]; it does not approve one whose line was cut. Only
//! a device's key counts ([`poise_shell::Event::Key`]), never a socket or a virtual keyboard.

use std::sync::Arc;

use poise_ai::ApprovalRequest;
use poise_config::InputAction;
use poise_math::{LinearRgba, Mat4, Oklch, Rect, Squircle};
use poise_presence::AgentStatus;
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride, TextFont, TextMeasure};
use poise_shell::{Effect, Effects, Engine};
use poise_wm::{NodeId, OutputId, WindowId, WmState};
use tracing::info;

use super::ipc::resolve_approval;
use crate::ShellI3;
use crate::call::ShellCall;

/// How long a request must have been on the screen before a key answers it.
pub const READ_MS: u64 = 500;

const FONT_PX: f32 = 13.0;
/// Space around the line in its box, and between its parts.
const PAD: f32 = 14.0;
/// Space between the box and the edges of the screen.
const MARGIN: f32 = 8.0;
/// Above all else; the lock screen is not drawn together with it.
const Z: i32 = 6_000;
/// Ids of the nodes, away from those of the scene and of the modes.
const NODE: u64 = u64::MAX - 90_000;

/// The request on the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalPrompt {
    id: String,
    output: OutputId,
    /// The box, in the global logical space.
    rect: Rect,
    line: String,
    /// The window that the line names or whose text it has.
    names: Option<WindowId>,
    hint: String,
    line_width: f32,
    /// The line says all of it.
    whole: bool,
    /// When a frame with it was first on the screen.
    shown_at_ms: Option<u64>,
}

impl ApprovalPrompt {
    /// Whether who has read `other` has read this. The hint does not count: more requests change
    /// it, and an agent must not keep the owner from answering by sending them.
    fn reads_as(&self, other: &Self) -> bool {
        self.id == other.id
            && self.output == other.output
            && self.whole == other.whole
            && self.line == other.line
    }
}

/// The prompt of the shell and what it needs to make one.
#[derive(Debug, Default)]
pub struct Prompts {
    shown: Option<ApprovalPrompt>,
    measure: Option<Arc<poise_render::font::RendererTextMeasure>>,
}

impl ShellI3 {
    /// Bring the prompt up to date with the queue, before a frame. The oldest request comes
    /// first, so a new one never takes the place of the one being read.
    pub(crate) fn update_approval_prompt(&mut self, locked: bool) {
        let next = if locked { None } else { self.approval_prompt() };
        let old = self.ai.prompts.shown.take();
        self.ai.prompts.shown = next.map(|mut next| {
            next.shown_at_ms = old
                .filter(|old| next.reads_as(old))
                .and_then(|old| old.shown_at_ms);
            next
        });
    }

    fn approval_prompt(&mut self) -> Option<ApprovalPrompt> {
        let (request, waiting) = {
            let mut pending = self.ai.approval_queue.pending();
            (pending.next()?.clone(), pending.count())
        };
        let output = self.wm.outputs.get(&self.wm.focused_output?)?;
        if !output.power {
            return None;
        }
        let measure = self
            .ai
            .prompts
            .measure
            .get_or_insert_with(|| Arc::new(poise_render::font::RendererTextMeasure::new()))
            .clone();
        let width = |text: &str| {
            measure
                .text_width(text, &TextFont::default(), FONT_PX)
                .ceil()
        };

        let line = visible(&format!(
            "{} asks: {}",
            request.agent_id,
            what(&request, &self.wm)
        ));
        let more = match waiting {
            0 => String::new(),
            n => format!(", {n} more"),
        };
        let approve = self.key_of(&InputAction::ApproveRequest);
        let reject = self.key_of(&InputAction::RejectRequest);
        let by_hand = |verb: &str| format!("poisectl ai {verb} {}", request.id);
        let hint = |approve: Option<String>| {
            let approve = approve.unwrap_or_else(|| by_hand("approve"));
            let reject = reject.clone().unwrap_or_else(|| by_hand("reject"));
            format!("{approve}: yes, {reject}: no{more}")
        };

        let room = output.rect.w - 2.0 * MARGIN - 3.0 * PAD;
        let mut hint = hint(approve);
        let mut shown = line.clone();
        let whole = width(&shown) + width(&hint) <= room;
        if !whole {
            hint = format!(
                "too long to show here, see poisectl ai approvals; {}: no{more}",
                reject.unwrap_or_else(|| by_hand("reject"))
            );
            let mut chars: Vec<char> = line.chars().collect();
            while !chars.is_empty() && width(&shown) + width(&hint) > room {
                chars.truncate(chars.len() - (chars.len() / 16).max(1));
                shown = chars.iter().chain(&['…']).collect();
            }
        }
        let names = window_of(&request);
        let line_width = width(&shown);
        let w = (line_width + width(&hint) + 3.0 * PAD).min(output.rect.w - 2.0 * MARGIN);
        let h = (measure.line_height(&TextFont::default(), FONT_PX) + 12.0).max(28.0);
        let area = output.usable_area;
        Some(ApprovalPrompt {
            id: request.id,
            output: output.id,
            rect: Rect::new(
                (area.x + (area.w - w) / 2.0).round(),
                (area.y + MARGIN).round(),
                w,
                h,
            ),
            line: shown,
            names,
            hint,
            line_width,
            whole,
            shown_at_ms: None,
        })
    }

    /// The first key bound to `action`, as one writes it: `Super+Shift+y`.
    fn key_of(&self, action: &InputAction) -> Option<String> {
        let binding = self.keymap.bindings.iter().find(|b| b.action == *action)?;
        let m = binding.modifiers;
        let held = [
            (m.super_key, "Super+"),
            (m.ctrl, "Ctrl+"),
            (m.alt, "Alt+"),
            (m.shift, "Shift+"),
            (m.mod5, "AltGr+"),
        ];
        let held: String = held.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        Some(visible(&format!("{held}{}", binding.key)))
    }

    /// Where the prompt on `output` ends, for what is drawn below it.
    pub(crate) fn approval_prompt_bottom(&self, output: OutputId) -> Option<f32> {
        let prompt = self.ai.prompts.shown.as_ref();
        prompt
            .filter(|p| p.output == output)
            .map(|p| p.rect.bottom())
    }

    /// What draws the prompt.
    pub(crate) fn approval_prompt_nodes(&self) -> Vec<SceneOverride> {
        let Some(prompt) = &self.ai.prompts.shown else {
            return Vec::new();
        };
        let amber = Oklch::new(0.80, 0.16, AgentStatus::NeedsApproval.hue(), 1.0);
        let label = |text: &str, color: LinearRgba| SceneNodeKind::TextLabel {
            text: text.to_string(),
            color,
            font_size: FONT_PX,
            font: TextFont::default(),
            names: None,
        };
        let r = prompt.rect;
        let hint_x = r.x + PAD + prompt.line_width + PAD;
        let parts = [
            (
                SceneNodeKind::SolidRect {
                    color: Oklch::new(0.18, 0.02, 270.0, 1.0).to_linear_rgba(),
                },
                r,
            ),
            (
                SceneNodeKind::HaloOutline {
                    color: amber.to_linear_rgba(),
                    thickness: 2.0,
                    rim_highlight: 0.0,
                    heavy: None,
                },
                r,
            ),
            (
                label(
                    &prompt.line,
                    Oklch::new(0.97, 0.0, 0.0, 1.0).to_linear_rgba(),
                )
                .naming(prompt.names),
                Rect::new(r.x + PAD, r.y, prompt.line_width, r.h),
            ),
            (
                label(&prompt.hint, amber.to_linear_rgba()),
                Rect::new(hint_x, r.y, (r.x + r.w - PAD - hint_x).max(0.0), r.h),
            ),
        ];
        let mut nodes = Vec::with_capacity(parts.len());
        for (i, (kind, local_rect)) in (0_i32..).zip(parts) {
            let boxed = !matches!(kind, SceneNodeKind::TextLabel { .. });
            nodes.push(SceneOverride::InjectNode {
                id: SceneNodeId(NODE - u64::from(i.unsigned_abs())),
                kind,
                local_rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: boxed.then(|| Squircle::new(8.0, 2.0)),
                z_index: Z + i,
            });
        }
        nodes
    }

    /// A frame is on the screen, with the prompt if there is one.
    pub(crate) fn approval_prompt_presented(&mut self, now_ms: u64) {
        if let Some(prompt) = &mut self.ai.prompts.shown {
            prompt.shown_at_ms.get_or_insert(now_ms);
        }
    }

    /// The session was locked or unlocked: what was read before does not count any more.
    pub(crate) fn hide_approval_prompt(&mut self) {
        self.ai.prompts.shown = None;
    }

    /// The owner pressed the key that approves or rejects the request on the screen.
    pub(crate) fn answer_approval_prompt(
        &mut self,
        eng: &mut dyn Engine,
        approve: bool,
        fx: &mut Effects,
    ) {
        let now = eng.now_ms();
        let Some(prompt) = self.ai.prompts.shown.as_ref().filter(|p| {
            !eng.world().locked()
                && p.shown_at_ms
                    .is_some_and(|at| now.saturating_sub(at) >= READ_MS)
        }) else {
            info!("no request of an agent was on the screen long enough to answer");
            return;
        };
        if approve && !prompt.whole {
            info!(id = %prompt.id, "this request is too long to show, so no key approves it");
            return;
        }
        let id = prompt.id.clone();
        self.ai.prompts.shown = None;
        let mut call = ShellCall::new(self, eng, fx);
        resolve_approval(&mut call, approve, &id);
        fx.push(Effect::Redraw);
    }
}

fn window_of(request: &ApprovalRequest) -> Option<WindowId> {
    let params: serde_json::Value = serde_json::from_str(&request.params_json).ok()?;
    params["window_id"].as_u64().map(WindowId)
}

/// What `request` does, with the names of windows instead of their numbers.
fn what(request: &ApprovalRequest, wm: &WmState) -> String {
    let params: serde_json::Value =
        serde_json::from_str(&request.params_json).unwrap_or(serde_json::Value::Null);
    let method = request.method.rsplit('.').next().unwrap_or_default();
    if method == "run_commands" {
        return name_containers(&request.summary, wm);
    }
    let Some(window) = params["window_id"].as_u64() else {
        return request.summary.clone();
    };
    let app = app_of(wm, WindowId(window));
    if method == "capture_window" {
        // Which one matters here: it may be on another workspace.
        let node = wm.window_to_node.get(&WindowId(window));
        let title = node.and_then(|n| Some(&wm.containers.get(n)?.as_leaf()?.title));
        return match title.filter(|t| !t.is_empty() && short(t) != app) {
            Some(title) => format!("Take a picture of {app}, “{}”", short(title)),
            None => format!("Take a picture of {app}"),
        };
    }
    match params["text"].as_str().filter(|_| method == "type_text") {
        Some(text) => format!("Type “{text}” into {app}"),
        None => (request.summary).replace(&format!("window #{window}"), &app),
    }
}

/// A name that an app chose, cut: a long one must not take the owner's yes key away.
fn short(name: &str) -> String {
    match name.char_indices().nth(60) {
        Some((at, _)) => format!("{}…", &name[..at]),
        None => name.to_owned(),
    }
}

fn app_of(wm: &WmState, window: WindowId) -> String {
    let node = wm.window_to_node.get(&window);
    node.and_then(|n| wm.containers.get(n)?.as_leaf())
        .map(|m| match m.app_id.as_str() {
            "" => short(&m.title),
            app => short(app),
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("window #{}", window.raw()))
}

/// `[con_id=12] kill` as `[con_id=12 (foot)] kill`.
fn name_containers(commands: &str, wm: &WmState) -> String {
    let mut out = String::with_capacity(commands.len());
    let mut rest = commands;
    while let Some(at) = rest.find("con_id=") {
        let digits = at + "con_id=".len();
        let quoted = usize::from(rest[digits..].starts_with(['"', '\'']));
        let start = digits + quoted;
        let len = rest[start..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len() - start);
        let window = (rest[start..start + len].parse().ok())
            .and_then(|id| Some(wm.containers.get(&NodeId(id))?.as_leaf()?.window));
        out.push_str(&rest[..start + len]);
        if let Some(window) = window {
            out.push_str(&format!(" ({})", app_of(wm, window)));
        }
        rest = &rest[start + len..];
    }
    out.push_str(rest);
    out
}

/// `text` with nothing hidden in it: the agent wrote it. A line break shows as a sign, and what
/// has no picture, or turns the text around, as a box.
fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\r' => '⏎',
            '\t' => '⇥',
            c if c.is_control() || is_invisible(c) => '□',
            c => c,
        })
        .collect()
}

const fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{2000}'..='\u{200f}'
            | '\u{2028}'..='\u{202f}'
            | '\u{205f}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3000}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}
