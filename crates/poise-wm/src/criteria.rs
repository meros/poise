//! Sway criteria: `[app_id="foot" con_mark=x] <command>` and the matching part of `for_window`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// How the message ends about a criterion that sway has and Poise does not.
pub(crate) const UNSUPPORTED: &str = "is not supported by Poise";

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::command::split_shell_tokens;
use crate::id::NodeId;
use crate::state::WmState;
use crate::tree::{Container, WindowMeta};

/// Stands for the value that the focused window has.
const FOCUSED: &str = "__focused__";

/// IPC ids of containers start here (see `poise-ipc`); raw node ids are accepted as well.
const IPC_CONTAINER_BASE: u64 = 100_000;

/// Maximum number of compiled patterns retained in the standalone [`pattern_matches`] cache.
const PATTERN_CACHE_LIMIT: usize = 256;

/// A pre-compiled pattern entry paired with its source string so direct mutations to public
/// `Option<String>` fields never match against a stale compiled [`Regex`].
#[derive(Debug, Clone)]
pub(crate) struct CachedPattern {
    source: String,
    is_plain: bool,
    regex: Option<Regex>,
}

impl CachedPattern {
    pub(crate) fn compile(pattern: &str) -> Self {
        let is_plain = is_plain_pattern(pattern);
        let regex = if is_plain {
            None
        } else {
            Regex::new(pattern).ok()
        };
        Self {
            source: pattern.to_string(),
            is_plain,
            regex,
        }
    }

    pub(crate) fn from_compiled(pattern: String, regex: Regex) -> Self {
        let is_plain = is_plain_pattern(&pattern);
        Self {
            source: pattern,
            is_plain,
            regex: if is_plain { None } else { Some(regex) },
        }
    }

    #[must_use]
    pub(crate) fn matches_if_same(&self, pattern: &str, value: &str) -> Option<bool> {
        if self.source != pattern {
            return None;
        }
        Some(if self.is_plain {
            value.contains(pattern)
        } else {
            self.regex
                .as_ref()
                .map_or_else(|| value.contains(pattern), |r| r.is_match(value))
        })
    }
}

/// Pre-compiled regex cache attached to [`WindowCriteria`]. Excluded from equality and serde
/// serialization so structural comparisons and config round-trips stay purely semantic.
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct CompiledCriteria {
    pub(crate) con_mark: Option<CachedPattern>,
    pub(crate) app_id: Option<CachedPattern>,
    pub(crate) title: Option<CachedPattern>,
    pub(crate) class: Option<CachedPattern>,
    pub(crate) shell: Option<CachedPattern>,
    pub(crate) workspace: Option<CachedPattern>,
}

impl PartialEq for CompiledCriteria {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for CompiledCriteria {}

/// Which of the windows that ask for attention `[urgent=...]` means, by when they began to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrgentPick {
    Oldest,
    Latest,
}

impl UrgentPick {
    /// The values of sway's `criteria.c`.
    fn parse(value: &str) -> Option<Self> {
        match value {
            "latest" | "newest" | "last" | "recent" => Some(Self::Latest),
            "oldest" | "first" => Some(Self::Oldest),
            _ => None,
        }
    }
}

/// What a command list in `[...]` applies to. All given fields must match.
///
/// Text fields are regular expressions that may match anywhere in the value, as in sway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowCriteria {
    pub con_id: Option<u64>,
    /// `[con_id=__focused__]`.
    pub con_focused: bool,
    pub con_mark: Option<String>,
    pub app_id: Option<String>,
    pub title: Option<String>,
    /// X11 `WM_CLASS` class (`[class="Steam"]`).
    pub class: Option<String>,
    /// X11 `WM_CLASS` instance. Never known here, so it matches nothing.
    pub instance: Option<String>,
    /// X11 window id. Never known here, so it matches nothing.
    pub id: Option<u64>,
    /// `[shell="xwayland"]` / `[shell="xdg_shell"]`.
    pub shell: Option<String>,
    pub workspace: Option<String>,
    pub pid: Option<i32>,
    /// `[urgent=latest]`: one window of all, before the other criteria count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent: Option<UrgentPick>,
    pub floating: bool,
    pub tiling: bool,
    /// `[all]`: every window.
    pub all: bool,
    #[doc(hidden)]
    #[serde(skip)]
    pub compiled: CompiledCriteria,
}

#[inline]
fn is_plain_pattern(pattern: &str) -> bool {
    !pattern.contains(|c: char| r".^$*+?()[]{}|\".contains(c))
}

fn cached_regex(pattern: &str) -> Option<Regex> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Regex>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = cache.lock() {
        if let Some(existing) = guard.get(pattern) {
            return existing.clone();
        }
        let compiled = Regex::new(pattern).ok();
        if guard.len() >= PATTERN_CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(pattern.to_string(), compiled.clone());
        return compiled;
    }
    Regex::new(pattern).ok()
}

/// Whether `pattern` matches somewhere in `value`. A pattern that is not a valid regular
/// expression is compared as plain text; commands refuse such patterns when they are parsed.
#[must_use]
pub fn pattern_matches(pattern: &str, value: &str) -> bool {
    if is_plain_pattern(pattern) {
        return value.contains(pattern);
    }
    cached_regex(pattern).map_or_else(|| value.contains(pattern), |r| r.is_match(value))
}

#[inline]
pub(crate) fn pattern_matches_cached(
    pattern: &str,
    cached: Option<&CachedPattern>,
    value: &str,
) -> bool {
    if let Some(entry) = cached
        && let Some(hit) = entry.matches_if_same(pattern, value)
    {
        return hit;
    }
    pattern_matches(pattern, value)
}

impl WindowCriteria {
    /// Parse the inside of the brackets.
    pub fn parse(body: &str) -> Result<Self, String> {
        let mut out = Self::default();
        let tokens = split_shell_tokens(&join_around_equals(body));
        if tokens.is_empty() {
            return Err("Criteria is empty".to_string());
        }
        for token in tokens {
            let (name, value) = match token.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (token.as_str(), None),
            };
            out.set(name, value)?;
        }
        Ok(out)
    }

    /// Pre-compile all regex fields so subsequent matches perform zero regex compilation.
    pub fn precompile(&mut self) {
        self.compiled.con_mark = self.con_mark.as_deref().map(CachedPattern::compile);
        self.compiled.app_id = self.app_id.as_deref().map(CachedPattern::compile);
        self.compiled.title = self.title.as_deref().map(CachedPattern::compile);
        self.compiled.class = self.class.as_deref().map(CachedPattern::compile);
        self.compiled.shell = self.shell.as_deref().map(CachedPattern::compile);
        self.compiled.workspace = self.workspace.as_deref().map(CachedPattern::compile);
    }

    fn set(&mut self, name: &str, value: Option<String>) -> Result<(), String> {
        match name {
            "all" => self.all = true,
            "floating" => self.floating = true,
            "tiling" => self.tiling = true,
            _ => {
                let (field, cache_slot) = match name {
                    "con_mark" => (&mut self.con_mark, Some(&mut self.compiled.con_mark)),
                    "app_id" => (&mut self.app_id, Some(&mut self.compiled.app_id)),
                    "title" => (&mut self.title, Some(&mut self.compiled.title)),
                    "class" => (&mut self.class, Some(&mut self.compiled.class)),
                    "instance" => (&mut self.instance, None),
                    "shell" => (&mut self.shell, Some(&mut self.compiled.shell)),
                    "workspace" => (&mut self.workspace, Some(&mut self.compiled.workspace)),
                    "con_id" | "id" | "pid" => {
                        let value =
                            value.ok_or_else(|| format!("Token '{name}' requires a value"))?;
                        return self.set_number(name, &value);
                    }
                    "urgent" => {
                        let value =
                            value.ok_or_else(|| format!("Token '{name}' requires a value"))?;
                        self.urgent = Some(UrgentPick::parse(&value).ok_or(
                            "The value for 'urgent' must be 'first', 'last', 'latest', \
                             'newest', 'oldest' or 'recent'",
                        )?);
                        return Ok(());
                    }
                    "window_role"
                    | "window_type"
                    | "tag"
                    | "sandbox_engine"
                    | "sandbox_app_id"
                    | "sandbox_instance_id" => {
                        return Err(format!("Token '{name}' {UNSUPPORTED}"));
                    }
                    _ => return Err(format!("Token '{name}' is not recognized")),
                };
                let value = value.ok_or_else(|| format!("Token '{name}' requires a value"))?;
                let compiled = Regex::new(&value)
                    .map_err(|_| format!("Invalid regular expression '{value}' for '{name}'"))?;
                if let Some(slot) = cache_slot {
                    *slot = Some(CachedPattern::from_compiled(value.clone(), compiled));
                }
                *field = Some(value);
            }
        }
        Ok(())
    }

    fn set_number(&mut self, name: &str, value: &str) -> Result<(), String> {
        if name == "con_id" && value == FOCUSED {
            self.con_focused = true;
            return Ok(());
        }
        let numeric = || match name {
            "con_id" => "The value for 'con_id' should be '__focused__' or numeric".to_string(),
            _ => format!("The value for '{name}' should be numeric"),
        };
        match name {
            "con_id" => self.con_id = Some(value.parse().map_err(|_| numeric())?),
            "id" => self.id = Some(value.parse().map_err(|_| numeric())?),
            _ => self.pid = Some(value.parse().map_err(|_| numeric())?),
        }
        Ok(())
    }

    /// Criteria that branches can match too; all others only match windows.
    const fn can_match_branches(&self) -> bool {
        self.con_id.is_some() || self.con_focused || self.con_mark.is_some()
    }
}

/// `app_id = "foot"` is written with spaces at times; sway accepts them.
fn join_around_equals(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut quoted = false;
    let mut escaped = false;
    for c in body.chars() {
        let was_escaped = std::mem::take(&mut escaped);
        match c {
            '\\' if quoted && !was_escaped => escaped = true,
            '"' if !was_escaped => quoted = !quoted,
            '=' if !quoted => out.truncate(out.trim_end().len()),
            c if c.is_whitespace() && !quoted && out.ends_with('=') => continue,
            _ => {}
        }
        out.push(c);
    }
    out
}

impl WmState {
    /// The containers that `criteria` selects, in tree order. Scratchpad containers included.
    #[must_use]
    pub fn match_criteria(&self, criteria: &WindowCriteria) -> Vec<NodeId> {
        self.all_nodes()
            .into_iter()
            .filter_map(|id| self.containers.get(&id))
            .filter(|c| self.container_matches(c, criteria))
            .map(|c| c.id)
            .collect()
    }

    /// Every container in tree order, and then what is hidden in the scratchpad.
    fn all_nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = Vec::new();
        for ws in self.workspaces.keys() {
            nodes.extend(self.workspace_nodes(*ws));
        }
        for &id in &self.scratchpad {
            if self.is_scratchpad_hidden(id) {
                nodes.extend(self.subtree(id));
            }
        }
        nodes
    }

    /// The window that began first, or last, to ask for attention. One that is hidden in the
    /// scratchpad counts, as in sway.
    fn urgent_window(&self, pick: UrgentPick) -> Option<NodeId> {
        let nodes = self.all_nodes().into_iter();
        let urgent = nodes.filter_map(|id| {
            let meta = self.containers.get(&id)?.as_leaf()?;
            meta.urgent.then_some((meta.urgent_order, id))
        });
        // Equal ones come in the order of the tree, as with sway's stable sort.
        match pick {
            UrgentPick::Oldest => urgent.min_by_key(|(order, _)| *order),
            UrgentPick::Latest => urgent.max_by_key(|(order, _)| *order),
        }
        .map(|(_, id)| id)
    }

    pub(crate) fn container_matches(&self, c: &Container, criteria: &WindowCriteria) -> bool {
        let id_ok = criteria
            .con_id
            .is_none_or(|wanted| wanted == c.id.raw() || wanted == c.id.raw() + IPC_CONTAINER_BASE);
        let mark_ok = criteria.con_mark.as_deref().is_none_or(|p| {
            c.marks
                .iter()
                .any(|m| pattern_matches_cached(p, criteria.compiled.con_mark.as_ref(), m))
        });
        if !id_ok || !mark_ok || (criteria.con_focused && self.focused_node != Some(c.id)) {
            return false;
        }
        let Some(meta) = c.as_leaf() else {
            return criteria.can_match_branches();
        };
        let focused = self.focused_node.and_then(|n| self.containers.get(&n));
        let text = |pattern: &Option<String>,
                    cached: Option<&CachedPattern>,
                    get: &dyn Fn(&Container) -> Option<String>| {
            pattern.as_deref().is_none_or(|p| {
                let value = get(c);
                if p == FOCUSED {
                    focused.is_some_and(|f| f.is_leaf() && get(f) == value)
                } else {
                    pattern_matches_cached(p, cached, &value.unwrap_or_default())
                }
            })
        };
        let leaf = |get: fn(&WindowMeta) -> Option<&str>| {
            move |c: &Container| c.as_leaf().and_then(get).map(str::to_string)
        };
        let is_floating = self.is_floating(c.id);
        text(
            &criteria.title,
            criteria.compiled.title.as_ref(),
            &leaf(|m| Some(&m.title)),
        ) && text(
            &criteria.app_id,
            criteria.compiled.app_id.as_ref(),
            &leaf(WindowMeta::wayland_app_id),
        ) && text(
            &criteria.class,
            criteria.compiled.class.as_ref(),
            &leaf(WindowMeta::x11_class),
        ) && text(
            &criteria.shell,
            criteria.compiled.shell.as_ref(),
            &leaf(|m| Some(m.shell.sway_name())),
        ) && text(
            &criteria.workspace,
            criteria.compiled.workspace.as_ref(),
            &|c| {
                (!self.is_scratchpad_hidden(c.id))
                    .then(|| self.workspaces.get(&c.workspace).map(|w| w.name.clone()))
                    .flatten()
            },
        ) && criteria.pid.is_none_or(|pid| meta.pid == Some(pid))
            && criteria.id.is_none()
            && criteria.instance.is_none()
            && criteria
                .urgent
                .is_none_or(|pick| meta.urgent && self.urgent_window(pick) == Some(c.id))
            && (!criteria.floating || is_floating)
            && (!criteria.tiling || !is_floating)
    }

    pub(crate) fn container_with_mark(&self, mark: &str) -> Option<NodeId> {
        self.containers
            .values()
            .find(|c| c.marks.iter().any(|m| m == mark))
            .map(|c| c.id)
    }

    /// A container by its raw id or its IPC id.
    pub(crate) fn container_by_con_id(&self, con_id: u64) -> Option<NodeId> {
        [Some(con_id), con_id.checked_sub(IPC_CONTAINER_BASE)]
            .into_iter()
            .flatten()
            .map(NodeId)
            .find(|id| self.containers.contains_key(id) && !self.is_workspace_root(*id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_spaces_and_flags() {
        let c = WindowCriteria::parse(r#"app_id = "^foo\.bar$" con_mark="a b" floating pid=12"#)
            .expect("valid");
        assert_eq!(c.con_mark.as_deref(), Some("a b"));
        assert_eq!(c.pid, Some(12));
        assert!(c.floating);
        assert!(pattern_matches(
            c.app_id.as_deref().expect("set"),
            "foo.bar"
        ));
    }

    #[test]
    fn rejects_what_it_cannot_honour() {
        for (body, message) in [
            ("", "Criteria is empty"),
            ("nope=1", "Token 'nope' is not recognized"),
            ("title", "Token 'title' requires a value"),
            ("pid=x", "The value for 'pid' should be numeric"),
            ("tag=x", "Token 'tag' is not supported by Poise"),
            ("urgent", "Token 'urgent' requires a value"),
            (
                "urgent=yes",
                "The value for 'urgent' must be 'first', 'last', 'latest', 'newest', 'oldest' or \
                 'recent'",
            ),
            ("title=\"(\"", "Invalid regular expression '(' for 'title'"),
        ] {
            assert_eq!(WindowCriteria::parse(body).expect_err(body), message);
        }
    }

    #[test]
    fn urgent_means_the_window_that_began_first_or_last_to_ask() {
        let mut wm = WmState::new();
        let area = poise_math::Rect::new(0.0, 0.0, 800.0, 600.0);
        wm.add_output("O", area, 1.0);
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| wm.open_window(name, name).0);
        let told = |wm: &WmState, body: &str| -> Vec<String> {
            let criteria = WindowCriteria::parse(body).expect(body);
            let nodes = wm.match_criteria(&criteria).into_iter();
            nodes
                .map(|id| wm.containers[&id].as_leaf().expect("window").title.clone())
                .collect()
        };
        assert_eq!(told(&wm, "urgent=latest"), [""; 0]);
        // Not in the order of the tree, and one of them on another workspace.
        for window in [b, c, a] {
            wm.set_urgent(window, true);
        }
        wm.run_commands("[title=b] move container to workspace 2");
        // Asking again does not make it newer.
        wm.set_urgent(b, true);
        for value in ["latest", "newest", "last", "recent"] {
            assert_eq!(told(&wm, &format!("urgent={value}")), ["a"], "{value}");
        }
        for value in ["oldest", "first"] {
            assert_eq!(told(&wm, &format!("urgent=\"{value}\"")), ["b"], "{value}");
        }
        // The other criteria do not choose among the urgent ones: both must fit one window.
        assert_eq!(told(&wm, "urgent=latest title=a"), ["a"]);
        assert_eq!(told(&wm, "urgent=latest title=b"), [""; 0]);

        // One in the scratchpad counts too, and the focus takes each in turn.
        wm.run_commands("[title=a] move scratchpad");
        assert_eq!(told(&wm, "urgent=latest"), ["a"]);
        for next in [a, c, b] {
            assert!(wm.run_commands("[urgent=latest] focus").1[0].is_ok());
            assert_eq!(wm.focused_window(), Some(next));
        }
        assert_eq!(told(&wm, "urgent=latest"), [""; 0]);
        let _ = d;
    }

    /// The order is in the state, so it holds over a live switch.
    #[test]
    fn the_order_of_urgent_windows_is_kept_in_the_state() {
        let mut wm = WmState::new();
        let area = poise_math::Rect::new(0.0, 0.0, 800.0, 600.0);
        wm.add_output("O", area, 1.0);
        let [a, b, _c] = ["a", "b", "c"].map(|name| wm.open_window(name, name).0);
        wm.set_urgent(b, true);
        wm.set_urgent(a, true);
        for node in wm.containers.values_mut() {
            let text = serde_json::to_string(node).expect("written");
            *node = serde_json::from_str(&text).expect("read");
        }
        wm.run_commands("[urgent=oldest] focus");
        assert_eq!(wm.focused_window(), Some(b));
    }

    #[test]
    fn patterns_match_anywhere_unless_anchored() {
        assert!(pattern_matches("foo", "a foo b"));
        assert!(pattern_matches("^foo$", "foo"));
        assert!(!pattern_matches("^foo$", "foot"));
        assert!(pattern_matches("fire|chrome", "google-chrome"));
        assert!(pattern_matches("(", "a(b"));
    }
}
