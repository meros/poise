//! Capability-scoped session permissions for `POISE_AI_SOCK`.

use serde::{Deserialize, Serialize};

/// Individual capability flags enforced on every `POISE_AI_SOCK` RPC request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadTree,
    CaptureWindow,
    ArrangeWindows,
    Spawn,
    Annotate,
    InjectInput,
}

impl Capability {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadTree => "read_tree",
            Self::CaptureWindow => "capture_window",
            Self::ArrangeWindows => "arrange_windows",
            Self::Spawn => "spawn",
            Self::Annotate => "annotate",
            Self::InjectInput => "inject_input",
        }
    }

    /// Whether what needs this right can wait for the owner's yes (`require_approval_for`).
    #[must_use]
    pub const fn can_wait_for_approval(self) -> bool {
        match self {
            Self::ArrangeWindows | Self::Spawn | Self::InjectInput | Self::CaptureWindow => true,
            Self::ReadTree | Self::Annotate => false,
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_tree" | "read-tree" => Some(Self::ReadTree),
            "capture_window" | "capture-window" => Some(Self::CaptureWindow),
            "arrange_windows" | "arrange-windows" => Some(Self::ArrangeWindows),
            "spawn" => Some(Self::Spawn),
            "annotate" => Some(Self::Annotate),
            "inject_input" | "inject-input" => Some(Self::InjectInput),
            _ => None,
        }
    }
}

/// Explicit per-session capability grant mask with optional workspace sandbox scoping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub read_tree: bool,
    #[serde(default)]
    pub capture_window: bool,
    #[serde(default)]
    pub arrange_windows: bool,
    #[serde(default)]
    pub spawn: bool,
    #[serde(default)]
    pub annotate: bool,
    /// Explicit opt-in gate for window-targeted virtual keyboard/pointer input injection
    /// (`ai.send_key`, `ai.type_text`, `ai.click_window`, `ai.scroll_window`).
    ///
    /// Defaults to `false` when deserialized or when minting scoped tokens via `ai.mint_token`
    /// (`AgentCapabilities::scoped_default()`). Local admin Unix socket peers (`poisectl` /
    /// local operator sessions using `AgentCapabilities::full()`) retain local admin opt-in
    /// access and may still attenuate `inject_input: false` via `poise.hello`.
    #[serde(default)]
    pub inject_input: bool,
    /// Optional workspace sandbox restriction: when `Some(list)`, mutating and input RPCs may
    /// only target workspaces listed here (and windows living inside them). `None` allows all
    /// workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_workspaces: Option<Vec<String>>,
    /// Capabilities that are granted only with compositor-native human-in-the-loop approval.
    /// Defaults to empty for 100% backward compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_approval_for: Vec<Capability>,
}

impl Default for AgentCapabilities {
    fn default() -> Self {
        Self::full()
    }
}

impl AgentCapabilities {
    /// Full local-session capabilities for unrestricted local admin Unix socket peers
    /// (includes local-admin opt-in for `inject_input`).
    #[must_use]
    pub const fn full() -> Self {
        Self {
            read_tree: true,
            capture_window: true,
            arrange_windows: true,
            spawn: true,
            annotate: true,
            inject_input: true,
            allowed_workspaces: None,
            require_approval_for: Vec::new(),
        }
    }

    /// Default capability mask for newly minted scoped agent tokens (`inject_input` is `false`
    /// by default and must be explicitly opted into via `ai.mint_token` or
    /// `poisectl ai token mint --inject-input`).
    #[must_use]
    pub const fn scoped_default() -> Self {
        Self {
            read_tree: true,
            capture_window: true,
            arrange_windows: true,
            spawn: true,
            annotate: true,
            inject_input: false,
            allowed_workspaces: None,
            require_approval_for: Vec::new(),
        }
    }

    /// Read-only inspection + visual capture without layout mutation, command spawning, or input injection.
    #[must_use]
    pub const fn read_only() -> Self {
        Self {
            read_tree: true,
            capture_window: true,
            arrange_windows: false,
            spawn: false,
            annotate: false,
            inject_input: false,
            allowed_workspaces: None,
            require_approval_for: Vec::new(),
        }
    }

    /// Minimal empty capability set.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            read_tree: false,
            capture_window: false,
            arrange_windows: false,
            spawn: false,
            annotate: false,
            inject_input: false,
            allowed_workspaces: None,
            require_approval_for: Vec::new(),
        }
    }

    /// Explicitly enable or disable virtual input injection capability.
    #[must_use]
    pub const fn with_inject_input(mut self, enabled: bool) -> Self {
        self.inject_input = enabled;
        self
    }

    /// Restrict mutating and input operations to the given workspace names.
    #[must_use]
    pub fn with_allowed_workspaces(mut self, workspaces: Vec<String>) -> Self {
        self.allowed_workspaces = Some(workspaces);
        self
    }

    /// Require human-in-the-loop approval before executing RPCs needing any of `caps`.
    #[must_use]
    pub fn with_require_approval_for(mut self, caps: Vec<Capability>) -> Self {
        for cap in caps {
            if !self.require_approval_for.contains(&cap) {
                self.require_approval_for.push(cap);
            }
        }
        self
    }

    /// Whether executing an action requiring `cap` must pause in the approval queue.
    #[must_use]
    pub fn requires_approval(&self, cap: Capability) -> bool {
        self.require_approval_for.contains(&cap)
    }

    #[must_use]
    pub const fn has(&self, cap: Capability) -> bool {
        match cap {
            Capability::ReadTree => self.read_tree,
            Capability::CaptureWindow => self.capture_window,
            Capability::ArrangeWindows => self.arrange_windows,
            Capability::Spawn => self.spawn,
            Capability::Annotate => self.annotate,
            Capability::InjectInput => self.inject_input,
        }
    }

    /// Check whether this session is permitted to mutate `workspace`.
    #[must_use]
    pub fn allows_workspace(&self, workspace: &str) -> bool {
        match &self.allowed_workspaces {
            None => true,
            Some(allowed) => allowed.iter().any(|w| w == workspace),
        }
    }

    /// Verify that `workspace` falls within `allowed_workspaces`, returning a human-readable
    /// permission error otherwise.
    pub fn require_workspace(&self, workspace: &str) -> Result<(), String> {
        if self.allows_workspace(workspace) {
            Ok(())
        } else {
            let allowed = self.allowed_workspaces.as_deref().unwrap_or(&[]);
            Err(format!(
                "session workspace scope denies mutation of workspace `{workspace}` (allowed: {allowed:?})"
            ))
        }
    }

    /// Attenuate `self` by intersecting with `requested` (a session can narrow its permissions
    /// and workspace scope, never escalate beyond its granted ceiling).
    #[must_use]
    pub fn attenuate(&self, requested: Self) -> Self {
        let allowed_workspaces = match (&self.allowed_workspaces, requested.allowed_workspaces) {
            (None, None) => None,
            (None, Some(req)) => Some(req),
            (Some(cur), None) => Some(cur.clone()),
            (Some(cur), Some(req)) => Some(
                cur.iter()
                    .filter(|w| req.iter().any(|r| r == *w))
                    .cloned()
                    .collect(),
            ),
        };
        let mut require_approval_for = self.require_approval_for.clone();
        for cap in requested.require_approval_for {
            if !require_approval_for.contains(&cap) {
                require_approval_for.push(cap);
            }
        }
        Self {
            read_tree: self.read_tree && requested.read_tree,
            capture_window: self.capture_window && requested.capture_window,
            arrange_windows: self.arrange_windows && requested.arrange_windows,
            spawn: self.spawn && requested.spawn,
            annotate: self.annotate && requested.annotate,
            inject_input: self.inject_input && requested.inject_input,
            allowed_workspaces,
            require_approval_for,
        }
    }

    /// Verify that `cap` is enabled, returning a human-readable error message otherwise.
    pub fn require(&self, cap: Capability) -> Result<(), String> {
        if self.has(cap) {
            Ok(())
        } else {
            Err(format!(
                "session lacks required capability `{}`",
                cap.as_str()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attenuation_only_narrows_permissions() {
        let ro = AgentCapabilities::read_only();
        let attempted = ro.attenuate(AgentCapabilities::full());
        assert_eq!(attempted, ro);
        assert!(attempted.require(Capability::ReadTree).is_ok());
        assert!(attempted.require(Capability::CaptureWindow).is_ok());
        assert!(attempted.require(Capability::ArrangeWindows).is_err());
        assert!(attempted.require(Capability::Spawn).is_err());
        assert!(attempted.require(Capability::Annotate).is_err());
        assert!(attempted.require(Capability::InjectInput).is_err());
    }

    #[test]
    fn scoped_default_disables_inject_input_unless_explicitly_opted_in() {
        let scoped = AgentCapabilities::scoped_default();
        assert!(!scoped.inject_input);
        assert!(scoped.require(Capability::InjectInput).is_err());

        // Attempting to escalate scoped_default via attenuate(full) cannot enable inject_input.
        let attempted = scoped.attenuate(AgentCapabilities::full());
        assert!(!attempted.inject_input);

        let opted_in = scoped.with_inject_input(true);
        assert!(opted_in.inject_input);
        assert!(opted_in.require(Capability::InjectInput).is_ok());

        // Deserializing partial capabilities JSON leaves inject_input false by default.
        let parsed: AgentCapabilities =
            serde_json::from_str(r#"{"read_tree":true,"arrange_windows":true}"#).unwrap();
        assert!(!parsed.inject_input);
    }

    #[test]
    fn workspace_scope_attenuation_only_narrows() {
        let full = AgentCapabilities::full();
        let scoped = full.attenuate(
            AgentCapabilities::full()
                .with_allowed_workspaces(vec!["agent-1".into(), "agent-2".into()]),
        );
        assert!(scoped.allows_workspace("agent-1"));
        assert!(scoped.allows_workspace("agent-2"));
        assert!(!scoped.allows_workspace("1"));

        // Attempting to remove workspace restriction via attenuate(full) fails to escalate.
        let escaped = scoped.attenuate(AgentCapabilities::full());
        assert_eq!(
            escaped.allowed_workspaces,
            Some(vec!["agent-1".into(), "agent-2".into()])
        );
        assert!(escaped.require_workspace("1").is_err());

        // Narrowing further intersects sets.
        let narrower = scoped.attenuate(
            AgentCapabilities::full().with_allowed_workspaces(vec!["agent-2".into(), "1".into()]),
        );
        assert_eq!(narrower.allowed_workspaces, Some(vec!["agent-2".into()]));
        assert!(narrower.allows_workspace("agent-2"));
        assert!(!narrower.allows_workspace("agent-1"));
        assert!(!narrower.allows_workspace("1"));
    }
}
