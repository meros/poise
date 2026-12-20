//! Sway criteria: `[app_id="foot" con_mark=x] <command>` and the matching part of `for_window`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::command::split_shell_tokens;
use crate::id::NodeId;
use crate::state::WmState;
use crate::tree::{Container, WindowMeta, WindowShell};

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
                    "urgent"
                    | "window_role"
                    | "window_type"
                    | "tag"
                    | "sandbox_engine"
                    | "sandbox_app_id"
                    | "sandbox_instance_id" => {
                        return Err(format!("Token '{name}' is not supported by Poise"));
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

/// Window fields shared by `for_window [...]` rules and criteria. At least one must be given.
///
/// Follows sway: `app_id` only matches Wayland-native windows and `class` only X11 windows.
#[must_use]
pub fn criteria_match(
    meta: &WindowMeta,
    app_id: Option<&str>,
    class: Option<&str>,
    title: Option<&str>,
    shell: Option<WindowShell>,
) -> bool {
    let ok = |pattern: Option<&str>, value: Option<&str>| {
        pattern.is_none_or(|p| value.is_some_and(|v| pattern_matches(p, v)))
    };
    (app_id.is_some() || class.is_some() || title.is_some() || shell.is_some())
        && ok(app_id, meta.wayland_app_id())
        && ok(class, meta.x11_class())
        && ok(title, Some(&meta.title))
        && shell.is_none_or(|s| s == meta.shell)
}

impl WmState {
    /// The containers that `criteria` selects, in tree order. Scratchpad containers included.
    #[must_use]
    pub fn match_criteria(&self, criteria: &WindowCriteria) -> Vec<NodeId> {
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
            .into_iter()
            .filter_map(|id| self.containers.get(&id))
            .filter(|c| self.container_matches(c, criteria))
            .map(|c| c.id)
            .collect()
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
            ("urgent=latest", "Token 'urgent' is not supported by Poise"),
            ("title=\"(\"", "Invalid regular expression '(' for 'title'"),
        ] {
            assert_eq!(WindowCriteria::parse(body).expect_err(body), message);
        }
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
