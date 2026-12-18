//! Pure-Rust Human-Priority Focus Guard protecting active human interactions from AI disruption.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

use serde::{Deserialize, Serialize};

use crate::id::WindowId;

/// Default human keyboard/pointer activity cooldown in milliseconds.
pub const DEFAULT_FOCUS_GUARD_COOLDOWN_MS: u64 = 2_000;

const fn default_cooldown_ms() -> u64 {
    DEFAULT_FOCUS_GUARD_COOLDOWN_MS
}

const fn default_protect_focused_window() -> bool {
    true
}

/// Decision produced by [`FocusGuard::check_agent_action`] before executing a mutating or
/// input-injecting AI RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", content = "reason", rename_all = "snake_case")]
pub enum FocusGuardVerdict {
    /// Safe to execute immediately without disturbing the human user.
    Allow,
    /// Defer execution into the human-in-the-loop approval queue with a clear reason.
    DeferToApproval(String),
    /// Immediately block the AI action during active human interaction cooldown.
    Block(String),
}

impl FocusGuardVerdict {
    #[must_use]
    pub const fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Pure-Rust Human-Priority Focus Guard preventing AI agents from stealing focus, rearranging
/// the human's actively focused window, or injecting input during human interaction cooldowns
/// or against explicitly protected workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusGuard {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: u64,
    #[serde(default = "default_protect_focused_window")]
    pub protect_focused_window: bool,
    /// Timestamp (ms since compositor boot) of the most recent human keyboard/pointer input
    /// (`0` indicates no human input has been recorded yet).
    #[serde(default)]
    pub last_human_input_ms: u64,
    /// Workspaces explicitly shielded from autonomous AI mutation (deferred to human approval,
    /// or blocked outright during active human interaction cooldown).
    #[serde(default)]
    pub protected_workspaces: Vec<String>,
}

impl Default for FocusGuard {
    fn default() -> Self {
        Self {
            enabled: false,
            cooldown_ms: DEFAULT_FOCUS_GUARD_COOLDOWN_MS,
            protect_focused_window: true,
            last_human_input_ms: 0,
            protected_workspaces: Vec::new(),
        }
    }
}

/// Live computed Focus Guard status exposed in `SemanticDesktopSnapshot`, `Telemetry`,
/// `ai.get_focus_guard`, and `ai.set_focus_guard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusGuardStatus {
    pub enabled: bool,
    pub cooldown_ms: u64,
    pub protect_focused_window: bool,
    pub last_human_input_ms: u64,
    #[serde(default)]
    pub protected_workspaces: Vec<String>,
    pub in_cooldown: bool,
    pub cooldown_remaining_ms: u64,
}

impl Default for FocusGuardStatus {
    fn default() -> Self {
        FocusGuard::default().status(0)
    }
}

impl FocusGuard {
    /// Record a real human keyboard or pointer interaction at `now_ms`.
    pub fn record_human_input(&mut self, now_ms: u64) {
        // Store at least `1` so `0` cleanly distinguishes "never interacted yet" even if input
        // arrives at boot millisecond 0.
        self.last_human_input_ms = now_ms.max(1);
    }

    /// Whether the human user is currently within `cooldown_ms` of their last recorded input.
    #[must_use]
    pub const fn is_in_cooldown(&self, now_ms: u64) -> bool {
        if !self.enabled || self.last_human_input_ms == 0 || self.cooldown_ms == 0 {
            return false;
        }
        now_ms.saturating_sub(self.last_human_input_ms) <= self.cooldown_ms
    }

    /// Remaining cooldown duration in milliseconds (`0` when not in cooldown).
    #[must_use]
    pub const fn cooldown_remaining_ms(&self, now_ms: u64) -> u64 {
        if !self.is_in_cooldown(now_ms) {
            return 0;
        }
        self.cooldown_ms
            .saturating_sub(now_ms.saturating_sub(self.last_human_input_ms))
    }

    /// Whether `workspace` is listed in `protected_workspaces`.
    #[must_use]
    pub fn is_workspace_protected(&self, workspace: &str) -> bool {
        self.protected_workspaces.iter().any(|w| w == workspace)
    }

    /// Normalize and replace `protected_workspaces` (trimmed, non-empty, deduplicated).
    pub fn set_protected_workspaces(&mut self, workspaces: Vec<String>) {
        let mut out = Vec::new();
        for ws in workspaces {
            let trimmed = ws.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        self.protected_workspaces = out;
    }

    /// Compute a serializable [`FocusGuardStatus`] snapshot at `now_ms`.
    #[must_use]
    pub fn status(&self, now_ms: u64) -> FocusGuardStatus {
        FocusGuardStatus {
            enabled: self.enabled,
            cooldown_ms: self.cooldown_ms,
            protect_focused_window: self.protect_focused_window,
            last_human_input_ms: self.last_human_input_ms,
            protected_workspaces: self.protected_workspaces.clone(),
            in_cooldown: self.is_in_cooldown(now_ms),
            cooldown_remaining_ms: self.cooldown_remaining_ms(now_ms),
        }
    }

    /// Evaluate whether an autonomous AI agent action targeting `target_workspace` and/or
    /// `target_windows` may execute immediately, should be deferred to human approval, or must
    /// be blocked outright while the human is actively interacting.
    #[must_use]
    pub fn check_agent_action(
        &self,
        now_ms: u64,
        focused_window: Option<WindowId>,
        target_workspace: Option<&str>,
        target_windows: &[WindowId],
    ) -> FocusGuardVerdict {
        if !self.enabled {
            return FocusGuardVerdict::Allow;
        }

        let in_cooldown = self.is_in_cooldown(now_ms);
        let elapsed_ms = now_ms.saturating_sub(self.last_human_input_ms);

        // 1. Explicitly protected workspace check.
        if let Some(ws) = target_workspace
            && self.is_workspace_protected(ws)
        {
            if in_cooldown {
                return FocusGuardVerdict::Block(format!(
                    "Focus Guard active: workspace `{ws}` is protected during human interaction cooldown ({elapsed_ms}ms / {}ms)",
                    self.cooldown_ms
                ));
            }
            return FocusGuardVerdict::DeferToApproval(format!(
                "Focus Guard: workspace `{ws}` is protected and requires human approval"
            ));
        }

        // 2. Active human interaction cooldown protecting the human's focused window.
        if in_cooldown
            && self.protect_focused_window
            && let Some(fw) = focused_window
        {
            let touches_focused = target_windows.contains(&fw)
                || (target_windows.is_empty() && target_workspace.is_none());
            if touches_focused {
                return FocusGuardVerdict::Block(format!(
                    "Focus Guard active: human interacted {elapsed_ms}ms ago (cooldown {}ms); focused window {} is protected",
                    self.cooldown_ms,
                    fw.raw()
                ));
            }
        }

        FocusGuardVerdict::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_guard_always_allows() {
        let mut guard = FocusGuard::default();
        guard.record_human_input(1_000);
        guard.set_protected_workspaces(vec!["1".into()]);
        assert_eq!(
            guard.check_agent_action(1_100, Some(WindowId(1)), Some("1"), &[WindowId(1)]),
            FocusGuardVerdict::Allow
        );
    }

    #[test]
    fn cooldown_blocks_focused_window_but_allows_offscreen_agent_sandbox() {
        let mut guard = FocusGuard {
            enabled: true,
            cooldown_ms: 2_000,
            protect_focused_window: true,
            last_human_input_ms: 0,
            protected_workspaces: Vec::new(),
        };

        // Before any human input is recorded, cooldown is inactive.
        assert!(!guard.is_in_cooldown(500));
        assert_eq!(
            guard.check_agent_action(500, Some(WindowId(1)), Some("1"), &[WindowId(1)]),
            FocusGuardVerdict::Allow
        );

        // Human types at t=1_000ms.
        guard.record_human_input(1_000);
        assert!(guard.is_in_cooldown(1_500));
        assert_eq!(guard.cooldown_remaining_ms(1_500), 1_500);

        // Agent touching the focused window during cooldown is blocked.
        let verdict = guard.check_agent_action(1_500, Some(WindowId(1)), Some("1"), &[WindowId(1)]);
        assert!(matches!(verdict, FocusGuardVerdict::Block(_)));

        // Agent targeting its own offscreen sandbox window is unaffected!
        assert_eq!(
            guard.check_agent_action(
                1_500,
                Some(WindowId(1)),
                Some("agent:alpha"),
                &[WindowId(42)]
            ),
            FocusGuardVerdict::Allow
        );

        // After cooldown expires (t=3_001ms), focused window action is allowed again.
        assert!(!guard.is_in_cooldown(3_001));
        assert_eq!(
            guard.check_agent_action(3_001, Some(WindowId(1)), Some("1"), &[WindowId(1)]),
            FocusGuardVerdict::Allow
        );
    }

    #[test]
    fn protected_workspace_defers_outside_cooldown_and_blocks_during_cooldown() {
        let mut guard = FocusGuard {
            enabled: true,
            cooldown_ms: 1_500,
            protect_focused_window: true,
            last_human_input_ms: 0,
            protected_workspaces: vec!["1".into(), "work".into()],
        };

        // Outside cooldown -> DeferToApproval.
        let v_defer = guard.check_agent_action(5_000, Some(WindowId(1)), Some("1"), &[WindowId(2)]);
        assert!(matches!(v_defer, FocusGuardVerdict::DeferToApproval(_)));

        // During cooldown -> Block.
        guard.record_human_input(5_000);
        let v_block = guard.check_agent_action(5_200, Some(WindowId(1)), Some("1"), &[WindowId(2)]);
        assert!(matches!(v_block, FocusGuardVerdict::Block(_)));

        // Non-protected workspace without touching focused window -> Allow.
        assert_eq!(
            guard.check_agent_action(5_200, Some(WindowId(1)), Some("agent:beta"), &[WindowId(9)]),
            FocusGuardVerdict::Allow
        );
    }
}
