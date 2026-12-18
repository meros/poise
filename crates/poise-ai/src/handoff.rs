//! Multi-agent structured Handoff Protocol (`AgentHandoffStore` & `HandoffPacket`).
//!
//! Enables collaborating AI agents (and human operators) to transfer workspace context,
//! target windows, summaries, and checklists cleanly across `POISE_AI_SOCK` and MCP
//! (`poise://desktop/handoffs`) with strict workspace-sandbox scoping and full auditability.
//!
//! Strict dependency quarantine: pure Rust with ZERO Smithay, Wayland, DRM, or GPU dependencies.

use std::collections::VecDeque;

use poise_wm::WindowId;
use serde::{Deserialize, Serialize};

/// Default bounded capacity retained by [`AgentHandoffStore`].
pub const DEFAULT_HANDOFF_CAPACITY: usize = 256;

/// Lifecycle state of a multi-agent [`HandoffPacket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffState {
    Open,
    Claimed,
    Completed,
    Cancelled,
}

impl HandoffState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Claimed => "claimed",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "claimed" => Some(Self::Claimed),
            "completed" | "complete" | "done" => Some(Self::Completed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// One checklist item attached to a [`HandoffPacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffItem {
    pub label: String,
    #[serde(default)]
    pub done: bool,
}

impl HandoffItem {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            done: false,
        }
    }

    #[must_use]
    pub fn completed(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            done: true,
        }
    }
}

/// One structured multi-agent handoff packet stored in [`AgentHandoffStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPacket {
    pub id: String,
    pub from_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowId>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checklist: Vec<HandoffItem>,
    pub state: HandoffState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Request parameters for `ai.create_handoff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateHandoffParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_agent: Option<String>,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowId>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checklist: Vec<HandoffItem>,
}

/// Filter parameters for `ai.list_handoffs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListHandoffsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Response returned by `ai.list_handoffs` and MCP resource `poise://desktop/handoffs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffListResult {
    pub open_count: usize,
    pub claimed_count: usize,
    pub total_count: usize,
    pub handoffs: Vec<HandoffPacket>,
}

/// Request parameters for `ai.claim_handoff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimHandoffParams {
    pub id: String,
}

/// Request parameters for `ai.complete_handoff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteHandoffParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default)]
    pub cancel: bool,
}

/// Error returned by [`AgentHandoffStore`] mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    InvalidParams(String),
    NotFound(String),
    PermissionDenied(String),
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidParams(msg) | Self::NotFound(msg) | Self::PermissionDenied(msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for HandoffError {}

/// Bounded store retaining structured multi-agent [`HandoffPacket`]s.
#[derive(Debug, Clone)]
pub struct AgentHandoffStore {
    capacity: usize,
    next_seq: u64,
    packets: VecDeque<HandoffPacket>,
}

impl Default for AgentHandoffStore {
    fn default() -> Self {
        Self::new(DEFAULT_HANDOFF_CAPACITY)
    }
}

impl AgentHandoffStore {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            packets: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.packets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    #[must_use]
    pub fn open_count(&self) -> usize {
        self.packets
            .iter()
            .filter(|p| p.state == HandoffState::Open)
            .count()
    }

    #[must_use]
    pub fn claimed_count(&self) -> usize {
        self.packets
            .iter()
            .filter(|p| p.state == HandoffState::Claimed)
            .count()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&HandoffPacket> {
        self.packets.iter().find(|p| p.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut HandoffPacket> {
        self.packets.iter_mut().find(|p| p.id == id)
    }

    /// Create and enqueue a new `Open` [`HandoffPacket`], evicting the oldest terminal entry
    /// first if at capacity (or the oldest entry if all packets are still active).
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &mut self,
        from_agent: impl Into<String>,
        to_agent: Option<String>,
        workspace: impl Into<String>,
        mut windows: Vec<WindowId>,
        summary: impl Into<String>,
        checklist: Vec<HandoffItem>,
        now_ms: u64,
    ) -> Result<HandoffPacket, HandoffError> {
        let workspace = workspace.into();
        if workspace.trim().is_empty() {
            return Err(HandoffError::InvalidParams(
                "handoff workspace must not be empty".to_string(),
            ));
        }
        let summary = summary.into();
        if summary.trim().is_empty() {
            return Err(HandoffError::InvalidParams(
                "handoff summary must not be empty".to_string(),
            ));
        }
        let to_agent = to_agent.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

        windows.sort_unstable();
        windows.dedup();

        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let id = format!("hof-{seq}");

        while self.packets.len() >= self.capacity {
            if let Some(pos) = self.packets.iter().position(|p| p.state.is_terminal()) {
                self.packets.remove(pos);
            } else {
                self.packets.pop_front();
            }
        }

        let packet = HandoffPacket {
            id,
            from_agent: from_agent.into(),
            to_agent,
            claimed_by: None,
            workspace,
            windows,
            summary,
            checklist,
            state: HandoffState::Open,
            resolution: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.packets.push_back(packet.clone());
        Ok(packet)
    }

    /// Query handoffs matching optional `to_agent`, `workspace`, `state`, and optional
    /// workspace sandbox restriction (`allowed_workspaces`).
    #[must_use]
    pub fn list(
        &self,
        to_agent: Option<&str>,
        workspace: Option<&str>,
        state: Option<HandoffState>,
        allowed_workspaces: Option<&[String]>,
    ) -> HandoffListResult {
        let ws_visible = |ws: &str| {
            allowed_workspaces.is_none_or(|allowed| allowed.iter().any(|candidate| candidate == ws))
        };

        let open_count = self
            .packets
            .iter()
            .filter(|p| ws_visible(&p.workspace))
            .filter(|p| p.state == HandoffState::Open)
            .count();
        let claimed_count = self
            .packets
            .iter()
            .filter(|p| ws_visible(&p.workspace))
            .filter(|p| p.state == HandoffState::Claimed)
            .count();

        let handoffs: Vec<HandoffPacket> = self
            .packets
            .iter()
            .filter(|p| ws_visible(&p.workspace))
            .filter(|p| {
                to_agent.is_none_or(|target| {
                    p.to_agent.as_deref() == Some(target) || p.claimed_by.as_deref() == Some(target)
                })
            })
            .filter(|p| workspace.is_none_or(|ws| p.workspace == ws))
            .filter(|p| state.is_none_or(|st| p.state == st))
            .cloned()
            .collect();

        HandoffListResult {
            open_count,
            claimed_count,
            total_count: handoffs.len(),
            handoffs,
        }
    }

    /// Claim an `Open` handoff packet on behalf of `claimer_agent_id`.
    pub fn claim(
        &mut self,
        id: &str,
        claimer_agent_id: &str,
        is_admin: bool,
        now_ms: u64,
    ) -> Result<HandoffPacket, HandoffError> {
        let Some(packet) = self.get_mut(id) else {
            return Err(HandoffError::NotFound(format!(
                "handoff packet `{id}` not found"
            )));
        };
        if packet.state != HandoffState::Open {
            return Err(HandoffError::InvalidParams(format!(
                "handoff packet `{id}` cannot be claimed in state `{}`",
                packet.state.as_str()
            )));
        }
        if !is_admin
            && let Some(target) = packet.to_agent.as_deref()
            && target != claimer_agent_id
        {
            return Err(HandoffError::PermissionDenied(format!(
                "handoff packet `{id}` is targeted to agent `{target}`, not `{claimer_agent_id}`"
            )));
        }
        packet.state = HandoffState::Claimed;
        packet.claimed_by = Some(claimer_agent_id.to_string());
        packet.updated_at_ms = now_ms;
        Ok(packet.clone())
    }

    /// Complete (or cancel) an active (`Open` or `Claimed`) handoff packet.
    pub fn complete(
        &mut self,
        id: &str,
        actor_agent_id: &str,
        is_admin: bool,
        resolution: Option<String>,
        cancel: bool,
        now_ms: u64,
    ) -> Result<HandoffPacket, HandoffError> {
        let Some(packet) = self.get_mut(id) else {
            return Err(HandoffError::NotFound(format!(
                "handoff packet `{id}` not found"
            )));
        };
        if packet.state.is_terminal() {
            return Err(HandoffError::InvalidParams(format!(
                "handoff packet `{id}` is already {}",
                packet.state.as_str()
            )));
        }
        if !is_admin {
            match packet.state {
                HandoffState::Claimed => {
                    let is_claimer = packet.claimed_by.as_deref() == Some(actor_agent_id);
                    let is_creator = packet.from_agent == actor_agent_id;
                    if !is_claimer && !is_creator {
                        return Err(HandoffError::PermissionDenied(format!(
                            "handoff packet `{id}` is claimed by `{}` and cannot be resolved by `{actor_agent_id}`",
                            packet.claimed_by.as_deref().unwrap_or("<unknown>")
                        )));
                    }
                }
                HandoffState::Open => {
                    if let Some(target) = packet.to_agent.as_deref()
                        && target != actor_agent_id
                        && packet.from_agent != actor_agent_id
                    {
                        return Err(HandoffError::PermissionDenied(format!(
                            "handoff packet `{id}` is targeted to agent `{target}` and cannot be resolved by `{actor_agent_id}`"
                        )));
                    }
                }
                HandoffState::Completed | HandoffState::Cancelled => unreachable!(),
            }
        }
        if cancel {
            packet.state = HandoffState::Cancelled;
        } else {
            packet.state = HandoffState::Completed;
            if packet.claimed_by.is_none() {
                packet.claimed_by = Some(actor_agent_id.to_string());
            }
            for item in &mut packet.checklist {
                item.done = true;
            }
        }
        packet.resolution = resolution.and_then(|r| {
            let trimmed = r.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        packet.updated_at_ms = now_ms;
        Ok(packet.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_lifecycle_bounding_and_targeting() {
        let mut store = AgentHandoffStore::new(2);

        let p1 = store
            .create(
                "agent-alpha",
                Some("agent-beta".into()),
                "agent:shared",
                vec![WindowId(9), WindowId(3), WindowId(9)],
                "Review failing build in terminal",
                vec![
                    HandoffItem::new("Inspect test log"),
                    HandoffItem::new("Apply fix"),
                ],
                1_000,
            )
            .expect("create p1");
        assert_eq!(p1.id, "hof-1");
        assert_eq!(p1.windows, vec![WindowId(3), WindowId(9)]);
        assert_eq!(p1.state, HandoffState::Open);
        assert_eq!(store.open_count(), 1);
        assert_eq!(store.claimed_count(), 0);

        // Wrong recipient cannot claim targeted handoff.
        assert!(matches!(
            store.claim("hof-1", "agent-gamma", false, 1_100),
            Err(HandoffError::PermissionDenied(_))
        ));

        // Intended recipient claims cleanly.
        let claimed = store
            .claim("hof-1", "agent-beta", false, 1_200)
            .expect("claim p1");
        assert_eq!(claimed.state, HandoffState::Claimed);
        assert_eq!(claimed.claimed_by.as_deref(), Some("agent-beta"));
        assert_eq!(store.open_count(), 0);
        assert_eq!(store.claimed_count(), 1);

        // Double claim fails.
        assert!(matches!(
            store.claim("hof-1", "agent-beta", false, 1_250),
            Err(HandoffError::InvalidParams(_))
        ));

        // Unrelated agent cannot complete a claimed packet.
        assert!(matches!(
            store.complete("hof-1", "agent-gamma", false, None, false, 1_300),
            Err(HandoffError::PermissionDenied(_))
        ));

        // Claimer completes cleanly.
        let done = store
            .complete(
                "hof-1",
                "agent-beta",
                false,
                Some("Patched parser and verified green tests".into()),
                false,
                1_400,
            )
            .expect("complete p1");
        assert_eq!(done.state, HandoffState::Completed);
        assert_eq!(
            done.resolution.as_deref(),
            Some("Patched parser and verified green tests")
        );
        assert!(done.checklist.iter().all(|item| item.done));

        // Bounded eviction prefers terminal packets over active packets.
        let _p2 = store
            .create(
                "agent-alpha",
                None,
                "agent:shared",
                vec![WindowId(4)],
                "Open handoff 2",
                vec![],
                1_500,
            )
            .expect("create p2");
        let _p3 = store
            .create(
                "agent-alpha",
                None,
                "agent:other",
                vec![WindowId(5)],
                "Open handoff 3",
                vec![],
                1_600,
            )
            .expect("create p3");
        assert_eq!(store.len(), 2);
        assert!(store.get("hof-1").is_none(), "completed hof-1 evicted");
        assert!(store.get("hof-2").is_some());
        assert!(store.get("hof-3").is_some());

        // Workspace sandbox filtering only reveals permitted workspaces.
        let scoped = store.list(None, None, None, Some(&["agent:shared".to_string()]));
        assert_eq!(scoped.total_count, 1);
        assert_eq!(scoped.open_count, 1);
        assert_eq!(scoped.handoffs[0].id, "hof-2");
    }
}
