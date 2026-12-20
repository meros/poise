//! Sway criteria: `[app_id="foot" con_mark=x] <command>` and the matching part of `for_window`.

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
}

/// Whether `pattern` matches somewhere in `value`. A pattern that is not a valid regular
/// expression is compared as plain text; commands refuse such patterns when they are parsed.
#[must_use]
pub fn pattern_matches(pattern: &str, value: &str) -> bool {
    let is_plain = !pattern.contains(|c: char| r".^$*+?()[]{}|\".contains(c));
    if is_plain {
        return value.contains(pattern);
    }
    Regex::new(pattern).map_or_else(|_| value.contains(pattern), |r| r.is_match(value))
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

    fn set(&mut self, name: &str, value: Option<String>) -> Result<(), String> {
        match name {
            "all" => self.all = true,
            "floating" => self.floating = true,
            "tiling" => self.tiling = true,
            _ => {
                let field = match name {
                    "con_mark" => &mut self.con_mark,
                    "app_id" => &mut self.app_id,
                    "title" => &mut self.title,
                    "class" => &mut self.class,
                    "instance" => &mut self.instance,
                    "shell" => &mut self.shell,
                    "workspace" => &mut self.workspace,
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
                Regex::new(&value)
                    .map_err(|_| format!("Invalid regular expression '{value}' for '{name}'"))?;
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
        let mark_ok = criteria
            .con_mark
            .as_deref()
            .is_none_or(|p| c.marks.iter().any(|m| pattern_matches(p, m)));
        if !id_ok || !mark_ok || (criteria.con_focused && self.focused_node != Some(c.id)) {
            return false;
        }
        let Some(meta) = c.as_leaf() else {
            return criteria.can_match_branches();
        };
        let focused = self.focused_node.and_then(|n| self.containers.get(&n));
        let text = |pattern: &Option<String>, get: &dyn Fn(&Container) -> Option<String>| {
            pattern.as_deref().is_none_or(|p| {
                let value = get(c);
                if p == FOCUSED {
                    focused.is_some_and(|f| f.is_leaf() && get(f) == value)
                } else {
                    pattern_matches(p, &value.unwrap_or_default())
                }
            })
        };
        let leaf = |get: fn(&WindowMeta) -> Option<&str>| {
            move |c: &Container| c.as_leaf().and_then(get).map(str::to_string)
        };
        text(&criteria.title, &leaf(|m| Some(&m.title)))
            && text(&criteria.app_id, &leaf(WindowMeta::wayland_app_id))
            && text(&criteria.class, &leaf(WindowMeta::x11_class))
            && text(&criteria.shell, &leaf(|m| Some(m.shell.sway_name())))
            && text(&criteria.workspace, &|c| {
                (!self.is_scratchpad_hidden(c.id))
                    .then(|| self.workspaces.get(&c.workspace).map(|w| w.name.clone()))
                    .flatten()
            })
            && criteria.pid.is_none_or(|pid| meta.pid == Some(pid))
            && criteria.id.is_none()
            && criteria.instance.is_none()
            && (!criteria.floating || c.floating)
            && (!criteria.tiling || !c.floating)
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
