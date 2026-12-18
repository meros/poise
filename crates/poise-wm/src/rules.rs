//! Pure-Rust deterministic semantic window auto-routing & focus-isolation rule engine.
//!
//! Zero regex, Wayland, Smithay, OS, or GPU dependencies.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::tree::AgentAnnotation;

/// Errors returned when validating or mutating semantic routing rules.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RuleError {
    #[error("rule id must not be empty")]
    EmptyId,
    #[error("rule matcher must specify at least one of `app_id_glob` or `title_contains`")]
    EmptyMatcher,
    #[error("semantic rule `{0}` not found")]
    NotFound(String),
}

/// Focus policy applied when a semantic rule matches a newly opened window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusPolicy {
    /// Standard compositor focus behavior (focus window if on the active user workspace).
    #[default]
    Focus,
    /// Never steal human focus (even when routed onto the active workspace or an agent workspace).
    NoFocus,
    /// Never steal human focus, and non-destructively peek the target workspace (e.g. PiP mirror).
    Peek,
}

impl FocusPolicy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::NoFocus => "no_focus",
            Self::Peek => "peek",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "focus" => Some(Self::Focus),
            "no_focus" | "nofocus" | "no-focus" | "none" => Some(Self::NoFocus),
            "peek" => Some(Self::Peek),
            _ => None,
        }
    }
}

/// Pure-Rust `*` / `?` wildcard glob + substring matcher (zero regex dependencies).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMatcher {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id_glob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    #[serde(default)]
    pub initial_only: bool,
}

impl RuleMatcher {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.app_id_glob.as_deref().is_none_or(str::is_empty)
            && self.title_contains.as_deref().is_none_or(str::is_empty)
    }

    #[must_use]
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let app_ok = self
            .app_id_glob
            .as_deref()
            .filter(|s| !s.is_empty())
            .is_none_or(|pat| glob_match(pat, app_id));
        let title_ok = self
            .title_contains
            .as_deref()
            .filter(|s| !s.is_empty())
            .is_none_or(|sub| title.contains(sub));
        app_ok && title_ok
    }
}

/// Declarative action executed when a [`SemanticRule`] matches a window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assign_workspace: Option<String>,
    #[serde(default)]
    pub auto_create_agent_workspace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<AgentAnnotation>,
    #[serde(default)]
    pub focus_policy: FocusPolicy,
}

/// Persisted semantic auto-routing and focus-isolation rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticRule {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub matcher: RuleMatcher,
    pub action: RuleAction,
    #[serde(default)]
    pub priority: i32,
}

/// Combined deterministic result of evaluating all matching [`SemanticRule`]s for a window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EvaluatedRuleAction {
    pub matched_rule_ids: Vec<String>,
    pub assign_workspace: Option<String>,
    pub auto_create_agent_workspace: bool,
    pub floating: Option<bool>,
    pub marks: Vec<String>,
    pub annotation: Option<AgentAnnotation>,
    pub focus_policy: FocusPolicy,
}

impl EvaluatedRuleAction {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.matched_rule_ids.is_empty()
    }
}

/// Pure-Rust deterministic semantic rule store and evaluator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticRuleEngine {
    rules: Vec<SemanticRule>,
    #[serde(default = "default_next_rule_seq")]
    next_seq: u64,
}

const fn default_next_rule_seq() -> u64 {
    1
}

impl SemanticRuleEngine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            rules: Vec::new(),
            next_seq: 1,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    #[must_use]
    pub fn list_rules(&self) -> Vec<SemanticRule> {
        self.rules.clone()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&SemanticRule> {
        self.rules.iter().find(|r| r.id == id)
    }

    /// Generate a unique deterministic rule id (`rule-1`, `rule-2`, ...).
    pub fn next_rule_id(&mut self) -> String {
        loop {
            let candidate = format!("rule-{}", self.next_seq);
            self.next_seq = self.next_seq.saturating_add(1);
            if !self.rules.iter().any(|r| r.id == candidate) {
                return candidate;
            }
        }
    }

    /// Validate and insert (or upsert by `id`) a [`SemanticRule`].
    ///
    /// Rules are kept in deterministic priority order (lower priority applied first, higher
    /// priority applied last so higher-priority rules win overrides; ties preserve insertion order).
    pub fn add_rule(&mut self, mut rule: SemanticRule) -> Result<SemanticRule, RuleError> {
        let trimmed = rule.id.trim();
        if trimmed.is_empty() {
            return Err(RuleError::EmptyId);
        }
        if rule.matcher.is_empty() {
            return Err(RuleError::EmptyMatcher);
        }
        rule.id = trimmed.to_string();

        if let Some(pos) = self.rules.iter().position(|r| r.id == rule.id) {
            self.rules[pos] = rule.clone();
        } else {
            self.rules.push(rule.clone());
        }
        self.sort_rules();
        Ok(rule)
    }

    /// Remove a rule by `id`, returning the removed rule or [`RuleError::NotFound`].
    pub fn remove_rule(&mut self, id: &str) -> Result<SemanticRule, RuleError> {
        let Some(pos) = self.rules.iter().position(|r| r.id == id) else {
            return Err(RuleError::NotFound(id.to_string()));
        };
        Ok(self.rules.remove(pos))
    }

    /// Remove all semantic rules.
    pub fn clear(&mut self) {
        self.rules.clear();
    }

    /// Replace all rules atomically after validating every rule in `rules`.
    pub fn replace_all(&mut self, rules: Vec<SemanticRule>) -> Result<usize, RuleError> {
        for r in &rules {
            if r.id.trim().is_empty() {
                return Err(RuleError::EmptyId);
            }
            if r.matcher.is_empty() {
                return Err(RuleError::EmptyMatcher);
            }
        }
        self.rules.clear();
        let mut count = 0usize;
        for rule in rules {
            self.add_rule(rule)?;
            count += 1;
        }
        Ok(count)
    }

    /// Merge (upsert by `id`) a batch of rules after validating every rule first.
    pub fn merge_rules(&mut self, rules: Vec<SemanticRule>) -> Result<usize, RuleError> {
        for r in &rules {
            if r.id.trim().is_empty() {
                return Err(RuleError::EmptyId);
            }
            if r.matcher.is_empty() {
                return Err(RuleError::EmptyMatcher);
            }
        }
        let mut count = 0usize;
        for rule in rules {
            self.add_rule(rule)?;
            count += 1;
        }
        Ok(count)
    }

    /// Deterministically evaluate all rules matching `(app_id, title)`.
    ///
    /// When `is_initial` is `false` (i.e. subsequent title/app_id updates), rules with
    /// `matcher.initial_only == true` are skipped.
    #[must_use]
    pub fn evaluate(&self, app_id: &str, title: &str, is_initial: bool) -> EvaluatedRuleAction {
        let mut result = EvaluatedRuleAction::default();
        for rule in &self.rules {
            if !is_initial && rule.matcher.initial_only {
                continue;
            }
            if !rule.matcher.matches(app_id, title) {
                continue;
            }
            result.matched_rule_ids.push(rule.id.clone());
            if let Some(ws) = &rule.action.assign_workspace {
                result.assign_workspace = Some(ws.clone());
                result.auto_create_agent_workspace = rule.action.auto_create_agent_workspace;
            } else if rule.action.auto_create_agent_workspace {
                result.auto_create_agent_workspace = true;
            }
            if let Some(floating) = rule.action.floating {
                result.floating = Some(floating);
            }
            if let Some(mark) = &rule.action.mark
                && !mark.is_empty()
                && !result.marks.contains(mark)
            {
                result.marks.push(mark.clone());
            }
            if let Some(ann) = &rule.action.annotation {
                merge_annotation(&mut result.annotation, ann);
            }
            if rule.action.focus_policy != FocusPolicy::Focus {
                result.focus_policy = rule.action.focus_policy;
            }
        }
        result
    }

    fn sort_rules(&mut self) {
        // Stable sort by ascending priority so higher-priority rules apply last and win overrides.
        self.rules.sort_by_key(|r| r.priority);
    }
}

fn merge_annotation(slot: &mut Option<AgentAnnotation>, incoming: &AgentAnnotation) {
    let target = slot.get_or_insert_with(AgentAnnotation::default);
    if let Some(badge) = &incoming.badge {
        target.badge = Some(badge.clone());
    }
    if let Some(status) = &incoming.status {
        target.status = Some(status.clone());
    }
    if let Some(owner) = &incoming.owner {
        target.owner = Some(owner.clone());
    }
    if !incoming.tags.is_empty() {
        let mut merged: BTreeMap<String, String> = target.tags.clone();
        for (k, v) in &incoming.tags {
            merged.insert(k.clone(), v.clone());
        }
        target.tags = merged;
    }
}

/// Pure-Rust `*` (zero or more chars) and `?` (single char) glob matcher.
///
/// Runs in deterministic O(N * M) worst-case time and O(N + M) memory with zero recursion.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();

    let (mut p_idx, mut t_idx) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while t_idx < txt.len() {
        if p_idx < pat.len() && (pat[p_idx] == '?' || pat[p_idx] == txt[t_idx]) {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < pat.len() && pat[p_idx] == '*' {
            star_idx = Some(p_idx);
            match_idx = t_idx;
            p_idx += 1;
        } else if let Some(star_p) = star_idx {
            p_idx = star_p + 1;
            match_idx += 1;
            t_idx = match_idx;
        } else {
            return false;
        }
    }

    while p_idx < pat.len() && pat[p_idx] == '*' {
        p_idx += 1;
    }
    p_idx == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_match_handles_wildcards_and_edges() {
        assert!(glob_match("agent-*", "agent-browser"));
        assert!(glob_match("agent-*", "agent-"));
        assert!(!glob_match("agent-*", "human-browser"));
        assert!(glob_match("app-?-*", "app-1-foo"));
        assert!(!glob_match("app-?-*", "app-12-foo"));
        assert!(glob_match("*browser*", "my-agent-browser-v2"));
        assert!(glob_match("***", ""));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "nonempty"));
        assert!(glob_match("org.mozilla.*", "org.mozilla.firefox"));
    }

    #[test]
    fn rule_engine_evaluates_initial_only_and_priority() {
        let mut engine = SemanticRuleEngine::new();
        engine
            .add_rule(SemanticRule {
                id: "agent-route".to_string(),
                description: Some("Route agent apps offscreen".to_string()),
                matcher: RuleMatcher {
                    app_id_glob: Some("agent-*".to_string()),
                    title_contains: None,
                    initial_only: true,
                },
                action: RuleAction {
                    assign_workspace: Some("agent:web".to_string()),
                    auto_create_agent_workspace: true,
                    floating: Some(false),
                    mark: Some("agent-web".to_string()),
                    annotation: Some(AgentAnnotation {
                        badge: Some("WEB".to_string()),
                        status: Some("working".to_string()),
                        owner: Some("browser-agent".to_string()),
                        tags: BTreeMap::new(),
                    }),
                    focus_policy: FocusPolicy::NoFocus,
                },
                priority: 10,
            })
            .expect("add rule");

        engine
            .add_rule(SemanticRule {
                id: "urgent-title".to_string(),
                description: None,
                matcher: RuleMatcher {
                    app_id_glob: Some("agent-*".to_string()),
                    title_contains: Some("Needs Approval".to_string()),
                    initial_only: false,
                },
                action: RuleAction {
                    assign_workspace: None,
                    auto_create_agent_workspace: false,
                    floating: None,
                    mark: Some("needs-approval".to_string()),
                    annotation: Some(AgentAnnotation {
                        badge: None,
                        status: Some("needs_approval".to_string()),
                        owner: None,
                        tags: BTreeMap::new(),
                    }),
                    focus_policy: FocusPolicy::Peek,
                },
                priority: 20,
            })
            .expect("add urgent rule");

        let init = engine.evaluate("agent-browser", "Loading page", true);
        assert_eq!(init.matched_rule_ids, vec!["agent-route"]);
        assert_eq!(init.assign_workspace.as_deref(), Some("agent:web"));
        assert!(init.auto_create_agent_workspace);
        assert_eq!(init.focus_policy, FocusPolicy::NoFocus);
        assert_eq!(
            init.annotation.as_ref().and_then(|a| a.status.as_deref()),
            Some("working")
        );

        // Subsequent title change skips `initial_only: true` rule and matches `urgent-title`.
        let update = engine.evaluate("agent-browser", "Checkout - Needs Approval", false);
        assert_eq!(update.matched_rule_ids, vec!["urgent-title"]);
        assert_eq!(update.focus_policy, FocusPolicy::Peek);
        assert_eq!(
            update.annotation.as_ref().and_then(|a| a.status.as_deref()),
            Some("needs_approval")
        );
    }

    #[test]
    fn rule_engine_rejects_empty_id_and_empty_matcher() {
        let mut engine = SemanticRuleEngine::new();
        assert_eq!(
            engine.add_rule(SemanticRule {
                id: "   ".to_string(),
                description: None,
                matcher: RuleMatcher {
                    app_id_glob: Some("foo".to_string()),
                    title_contains: None,
                    initial_only: false,
                },
                action: RuleAction::default(),
                priority: 0,
            }),
            Err(RuleError::EmptyId)
        );
        assert_eq!(
            engine.add_rule(SemanticRule {
                id: "empty-matcher".to_string(),
                description: None,
                matcher: RuleMatcher::default(),
                action: RuleAction::default(),
                priority: 0,
            }),
            Err(RuleError::EmptyMatcher)
        );
    }
}
