//! Compositor-native Human-in-the-Loop Approval Queue for capability-gated and Focus-Guard-deferred
//! AI agent actions on `POISE_AI_SOCK`.
//!
//! Strict dependency quarantine: pure Rust with ZERO Smithay, Wayland, DRM, or GPU dependencies.

use std::collections::{BTreeMap, VecDeque};

use poise_wm::AgentAnnotation;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::AgentCapabilities;

/// Default bounded capacity retained by [`ApprovalQueue`].
pub const DEFAULT_APPROVAL_CAPACITY: usize = 256;

/// Lifecycle state of a queued human-in-the-loop [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl ApprovalStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" | "denied" => Some(Self::Rejected),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// One queued human-in-the-loop approval request stored by [`ApprovalQueue`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    pub method: String,
    pub params_json: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_windows: Vec<u64>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    pub status: ApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    /// Previous window annotations saved before applying the temporary `NeedsApproval` tag,
    /// restored cleanly when the request is approved, rejected, or expired.
    #[serde(skip)]
    pub previous_annotations: BTreeMap<u64, AgentAnnotation>,
    /// Requester's capability mask captured at enqueue time so approved replays preserve
    /// workspace sandbox scoping while bypassing approval re-prompting.
    #[serde(skip)]
    pub requester_capabilities: Option<AgentCapabilities>,
}

impl ApprovalRequest {
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self.status, ApprovalStatus::Pending)
    }

    #[must_use]
    pub const fn is_expired_at(&self, now_ms: u64) -> bool {
        match self.expires_at_ms {
            Some(exp) => now_ms >= exp,
            None => false,
        }
    }
}

/// Response returned to an AI agent when its RPC is queued for human sign-off instead of
/// executing immediately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalQueuedResult {
    pub queued: bool,
    pub approval_id: String,
    pub status: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Filter parameters for `ai.list_approvals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListApprovalsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// Result returned by `ai.list_approvals` and MCP resource `poise://desktop/approvals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalListResult {
    pub pending_count: usize,
    pub total_count: usize,
    pub approvals: Vec<ApprovalRequest>,
}

/// Parameters for `ai.approve_request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveRequestParams {
    pub id: String,
}

/// Parameters for `ai.reject_request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectRequestParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result returned by `ai.approve_request` and `ai.reject_request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResolveResult {
    pub id: String,
    pub status: ApprovalStatus,
    pub method: String,
    pub agent_id: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_result: Option<Value>,
}

/// Parameters for `ai.set_focus_guard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFocusGuardParams {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_focused_window: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_workspaces: Option<Vec<String>>,
}

/// Bounded queue of human-in-the-loop [`ApprovalRequest`] records.
#[derive(Debug, Clone)]
pub struct ApprovalQueue {
    capacity: usize,
    next_seq: u64,
    requests: VecDeque<ApprovalRequest>,
    /// Pictures the owner said yes to, until their agents fetch them: the id of the request, when
    /// it was taken, and the picture.
    pictures: VecDeque<(String, u64, Value)>,
}

/// How many approved pictures wait for their agents, and for how long.
const MAX_PICTURES: usize = 4;
const PICTURE_MS: u64 = 120_000;

impl Default for ApprovalQueue {
    fn default() -> Self {
        Self::new(DEFAULT_APPROVAL_CAPACITY)
    }
}

impl ApprovalQueue {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            requests: VecDeque::new(),
            pictures: VecDeque::new(),
        }
    }

    /// Keep the picture that the owner said yes to in request `id`, for the agent that asked.
    pub fn keep_picture(&mut self, id: &str, picture: Value, now_ms: u64) {
        self.drop_old_pictures(now_ms);
        while self.pictures.len() >= MAX_PICTURES {
            self.pictures.pop_front();
        }
        self.pictures.push_back((id.to_owned(), now_ms, picture));
    }

    /// The picture of request `id`, once.
    pub fn take_picture(&mut self, id: &str, now_ms: u64) -> Option<Value> {
        self.drop_old_pictures(now_ms);
        let at = self.pictures.iter().position(|(of, ..)| of == id)?;
        self.pictures.remove(at).map(|(.., picture)| picture)
    }

    fn drop_old_pictures(&mut self, now_ms: u64) {
        self.pictures
            .retain(|(_, taken, _)| now_ms.saturating_sub(*taken) < PICTURE_MS);
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.requests.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.requests.iter().filter(|r| r.is_pending()).count()
    }

    /// Enqueue a new `Pending` approval request, evicting the oldest resolved entry first if the
    /// queue is at capacity (or the oldest entry if all entries are pending).
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &mut self,
        agent_id: impl Into<String>,
        token_id: Option<String>,
        method: impl Into<String>,
        params_json: impl Into<String>,
        summary: impl Into<String>,
        target_workspace: Option<String>,
        mut target_windows: Vec<u64>,
        created_at_ms: u64,
        expires_at_ms: Option<u64>,
        reason: Option<String>,
        previous_annotations: BTreeMap<u64, AgentAnnotation>,
        requester_capabilities: Option<AgentCapabilities>,
    ) -> ApprovalRequest {
        target_windows.sort_unstable();
        target_windows.dedup();

        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let id = format!("apr-{seq}");

        while self.requests.len() >= self.capacity {
            if let Some(resolved_pos) = self.requests.iter().position(|r| !r.is_pending()) {
                self.requests.remove(resolved_pos);
            } else {
                self.requests.pop_front();
            }
        }

        let req = ApprovalRequest {
            id,
            agent_id: agent_id.into(),
            token_id,
            method: method.into(),
            params_json: params_json.into(),
            summary: summary.into(),
            target_workspace,
            target_windows,
            created_at_ms,
            expires_at_ms,
            status: ApprovalStatus::Pending,
            reason,
            resolved_at_ms: None,
            resolved_by: None,
            previous_annotations,
            requester_capabilities,
        };
        self.requests.push_back(req.clone());
        req
    }

    /// Mark any `Pending` requests whose `expires_at_ms <= now_ms` as `Expired` and return them.
    pub fn expire_stale(&mut self, now_ms: u64) -> Vec<ApprovalRequest> {
        let mut expired = Vec::new();
        for req in &mut self.requests {
            if req.is_pending() && req.is_expired_at(now_ms) {
                req.status = ApprovalStatus::Expired;
                req.resolved_at_ms = Some(now_ms);
                if req.reason.is_none() {
                    req.reason = Some("approval request expired".to_string());
                }
                expired.push(req.clone());
            }
        }
        expired
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ApprovalRequest> {
        self.requests.iter().find(|r| r.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ApprovalRequest> {
        self.requests.iter_mut().find(|r| r.id == id)
    }

    /// The requests that wait for an answer, the oldest first.
    pub fn pending(&self) -> impl Iterator<Item = &ApprovalRequest> {
        self.requests.iter().filter(|r| r.is_pending())
    }

    /// Whether another `Pending` request (other than `exclude_id`) still targets `window_id`.
    #[must_use]
    pub fn has_other_pending_for_window(&self, window_id: u64, exclude_id: &str) -> bool {
        self.requests
            .iter()
            .any(|r| r.is_pending() && r.id != exclude_id && r.target_windows.contains(&window_id))
    }

    /// Query requests matching optional `status`, `agent_id`, and optional mandatory
    /// `restrict_agent_id` (enforced for non-admin scoped viewers).
    #[must_use]
    pub fn list(
        &self,
        status: Option<ApprovalStatus>,
        agent_id: Option<&str>,
        restrict_agent_id: Option<&str>,
    ) -> ApprovalListResult {
        let approvals: Vec<ApprovalRequest> = self
            .requests
            .iter()
            .filter(|r| restrict_agent_id.is_none_or(|a| r.agent_id == a))
            .filter(|r| agent_id.is_none_or(|a| r.agent_id == a))
            .filter(|r| status.is_none_or(|s| r.status == s))
            .cloned()
            .collect();
        let pending_count = self
            .requests
            .iter()
            .filter(|r| restrict_agent_id.is_none_or(|a| r.agent_id == a))
            .filter(|r| r.is_pending())
            .count();
        ApprovalListResult {
            pending_count,
            total_count: approvals.len(),
            approvals,
        }
    }

    /// Transition a `Pending` request to `Approved`.
    pub fn mark_approved(
        &mut self,
        id: &str,
        resolved_by: impl Into<String>,
        now_ms: u64,
    ) -> Result<ApprovalRequest, String> {
        let Some(req) = self.get_mut(id) else {
            return Err(format!("approval request `{id}` not found"));
        };
        if !req.is_pending() {
            return Err(format!(
                "approval request `{id}` is already {}",
                req.status.as_str()
            ));
        }
        req.status = ApprovalStatus::Approved;
        req.resolved_at_ms = Some(now_ms);
        req.resolved_by = Some(resolved_by.into());
        Ok(req.clone())
    }

    /// Transition a `Pending` request to `Rejected`.
    pub fn mark_rejected(
        &mut self,
        id: &str,
        reason: Option<String>,
        resolved_by: impl Into<String>,
        now_ms: u64,
    ) -> Result<ApprovalRequest, String> {
        let Some(req) = self.get_mut(id) else {
            return Err(format!("approval request `{id}` not found"));
        };
        if !req.is_pending() {
            return Err(format!(
                "approval request `{id}` is already {}",
                req.status.as_str()
            ));
        }
        req.status = ApprovalStatus::Rejected;
        req.resolved_at_ms = Some(now_ms);
        req.resolved_by = Some(resolved_by.into());
        if reason.is_some() {
            req.reason = reason;
        }
        Ok(req.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_bounds_capacity_expires_stale_and_resolves_cleanly() {
        let mut q = ApprovalQueue::new(3);
        let r1 = q.enqueue(
            "agent-a",
            Some("tok-1".into()),
            "ai.click_window",
            r#"{"window_id":1,"x":20,"y":30}"#,
            "Click window #1 at (20, 30)",
            Some("agent:a".into()),
            vec![1, 1],
            1_000,
            Some(2_000),
            None,
            BTreeMap::new(),
            None,
        );
        assert_eq!(r1.id, "apr-1");
        assert_eq!(r1.target_windows, vec![1]);
        assert_eq!(q.pending_count(), 1);

        let r2 = q.enqueue(
            "agent-b",
            Some("tok-2".into()),
            "ai.type_text",
            r#"{"window_id":2,"text":"hi"}"#,
            "Type text into window #2",
            Some("agent:b".into()),
            vec![2],
            1_100,
            None,
            None,
            BTreeMap::new(),
            None,
        );
        assert_eq!(r2.id, "apr-2");
        assert_eq!(q.pending().last().map(|r| r.id.as_str()), Some("apr-2"));

        // Expire r1 at t=2_000.
        let expired = q.expire_stale(2_000);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, "apr-1");
        assert_eq!(expired[0].status, ApprovalStatus::Expired);
        assert_eq!(q.pending_count(), 1);

        // Cannot approve an already expired request.
        assert!(q.mark_approved("apr-1", "human", 2_050).is_err());

        // Reject r2.
        let rejected = q
            .mark_rejected("apr-2", Some("not now".into()), "human", 2_100)
            .expect("reject");
        assert_eq!(rejected.status, ApprovalStatus::Rejected);
        assert_eq!(rejected.reason.as_deref(), Some("not now"));
        assert_eq!(q.pending_count(), 0);

        // Eviction prefers resolved entries when at capacity.
        let _r3 = q.enqueue(
            "agent-a",
            None,
            "ai.run_commands",
            "{}",
            "Solve layout",
            Some("1".into()),
            vec![3],
            3_000,
            None,
            None,
            BTreeMap::new(),
            None,
        );
        let _r4 = q.enqueue(
            "agent-a",
            None,
            "ai.run_commands",
            "{}",
            "Run commands",
            Some("1".into()),
            vec![4],
            3_100,
            None,
            None,
            BTreeMap::new(),
            None,
        );
        assert_eq!(q.len(), 3);
        assert_eq!(q.pending_count(), 2);
        assert!(q.get("apr-1").is_none());
        assert!(q.get("apr-3").is_some());
        assert!(q.get("apr-4").is_some());
    }
}
