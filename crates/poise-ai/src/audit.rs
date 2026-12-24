//! Bounded structured AI audit journal recording every `POISE_AI_SOCK` control-plane RPC.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Default ring-buffer capacity retained by [`AuditJournal`].
pub const DEFAULT_AUDIT_CAPACITY: usize = 1024;

/// Authorization & execution outcome of one AI control-plane RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Allowed,
    Denied,
    DryRun,
    PendingApproval,
    Failed,
}

impl AuditOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::DryRun => "dry_run",
            Self::PendingApproval => "pending_approval",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allowed" => Some(Self::Allowed),
            "denied" => Some(Self::Denied),
            "dry_run" | "dry-run" | "dryrun" => Some(Self::DryRun),
            "pending_approval" | "pending-approval" | "pending" => Some(Self::PendingApproval),
            "failed" | "error" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One structured audit record captured for a `POISE_AI_SOCK` JSON-RPC invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<u64>,
    pub outcome: AuditOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Filter parameters for `ai.audit_log`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditQueryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<AuditOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Response returned by `ai.audit_log` and `poise://desktop/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogResult {
    pub total_recorded: u64,
    pub capacity: usize,
    pub entries: Vec<AuditEntry>,
}

/// Bounded ring-buffer audit log recording every AI control-plane RPC.
#[derive(Debug, Clone)]
pub struct AuditJournal {
    capacity: usize,
    next_seq: u64,
    entries: VecDeque<AuditEntry>,
}

impl Default for AuditJournal {
    fn default() -> Self {
        Self::new(DEFAULT_AUDIT_CAPACITY)
    }
}

impl AuditJournal {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            entries: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Append one structured record to the ring buffer, evicting the oldest entry if full.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        timestamp_ms: u64,
        agent_id: impl Into<String>,
        token_id: Option<String>,
        method: impl Into<String>,
        workspace: Option<String>,
        mut windows: Vec<u64>,
        outcome: AuditOutcome,
        detail: Option<String>,
    ) -> &AuditEntry {
        windows.sort_unstable();
        windows.dedup();
        let seq = self.next_seq;
        self.next_seq += 1;
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(AuditEntry {
            seq,
            timestamp_ms,
            agent_id: agent_id.into(),
            token_id,
            method: method.into(),
            workspace,
            windows,
            outcome,
            detail,
        });
        self.entries.back().expect("just pushed")
    }

    /// Query entries matching `params` (and optional mandatory `restrict_agent_id` for non-admin
    /// scoped viewers), ordered ascending by `seq`. When `limit` is provided, returns the most
    /// recent `limit` matching entries in ascending order.
    #[must_use]
    pub fn query(
        &self,
        params: &AuditQueryParams,
        restrict_agent_id: Option<&str>,
    ) -> AuditLogResult {
        let mut matched: Vec<AuditEntry> = self
            .entries
            .iter()
            .filter(|e| restrict_agent_id.is_none_or(|a| e.agent_id == a))
            .filter(|e| params.agent_id.as_deref().is_none_or(|a| e.agent_id == a))
            .filter(|e| params.outcome.is_none_or(|o| e.outcome == o))
            .filter(|e| params.since_seq.is_none_or(|s| e.seq > s))
            .cloned()
            .collect();

        if let Some(limit) = params.limit
            && matched.len() > limit
        {
            let drain_count = matched.len() - limit;
            matched.drain(..drain_count);
        }

        AuditLogResult {
            total_recorded: self.total_recorded(),
            capacity: self.capacity,
            entries: matched,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_bounds_capacity_and_filters_accurately() {
        let mut journal = AuditJournal::new(3);
        journal.record(
            10,
            "alpha",
            Some("tok-1".into()),
            "ai.run_commands",
            Some("agent:alpha".into()),
            vec![2, 1, 2],
            AuditOutcome::Allowed,
            None,
        );
        journal.record(
            20,
            "alpha",
            Some("tok-1".into()),
            "poise.capture_window",
            Some("agent:beta".into()),
            vec![5],
            AuditOutcome::Denied,
            Some("workspace scope denied".into()),
        );
        journal.record(
            30,
            "beta",
            Some("tok-2".into()),
            "ai.run_commands",
            Some("agent:beta".into()),
            vec![5, 6],
            AuditOutcome::DryRun,
            None,
        );
        journal.record(
            40,
            "beta",
            Some("tok-2".into()),
            "poise.annotate_window",
            Some("agent:beta".into()),
            vec![5],
            AuditOutcome::Allowed,
            None,
        );

        // Ring buffer evicted seq 1, retains seq 2..=4.
        assert_eq!(journal.len(), 3);
        assert_eq!(journal.total_recorded(), 4);

        let all = journal.query(&AuditQueryParams::default(), None);
        assert_eq!(all.entries.len(), 3);
        assert_eq!(all.entries[0].seq, 2);
        assert_eq!(all.entries[2].seq, 4);

        // Filter by outcome = Denied.
        let denied = journal.query(
            &AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            },
            None,
        );
        assert_eq!(denied.entries.len(), 1);
        assert_eq!(denied.entries[0].agent_id, "alpha");
        assert_eq!(denied.entries[0].seq, 2);

        // Filter by since_seq & limit.
        let recent = journal.query(
            &AuditQueryParams {
                since_seq: Some(2),
                limit: Some(1),
                ..AuditQueryParams::default()
            },
            None,
        );
        assert_eq!(recent.entries.len(), 1);
        assert_eq!(recent.entries[0].seq, 4);

        // Restricted viewer only sees own agent entries.
        let beta_only = journal.query(&AuditQueryParams::default(), Some("beta"));
        assert_eq!(beta_only.entries.len(), 2);
        assert!(beta_only.entries.iter().all(|e| e.agent_id == "beta"));
    }
}
