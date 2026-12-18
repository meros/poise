//! Multi-agent scoped capability tokens and live session registry for `POISE_AI_SOCK`.
//!
//! Unauthenticated local Unix socket peers default to the backward-compatible local admin
//! session (`local-admin`). Multi-agent orchestrators mint scoped bearer tokens via
//! `ai.mint_token`, pass them to worker agents that call `ai.authenticate { token }`,
//! inspect active sessions & tokens via `ai.list_sessions`, and revoke tokens live via
//! `ai.revoke_token`.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use serde::{Deserialize, Serialize};

use crate::capabilities::{AgentCapabilities, Capability};

/// Audited least-privilege role presets for minted `POISE_AI_SOCK` agent tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRolePreset {
    /// Read-only inspection and window capture (`read_tree`, `capture_window`).
    Observer,
    /// Visual inspection, layout arrangement, previews, and spatial annotations — no `spawn` or
    /// `inject_input`.
    LayoutCopilot,
    /// Full automation including `inject_input` strictly scoped to explicit `allowed_workspaces`.
    SandboxedRunner,
    /// Full capabilities with compositor-native human approval gates on `inject_input` and
    /// `arrange_windows`.
    SupervisedOperator,
    /// Unrestricted operator/admin capabilities.
    Admin,
}

impl AgentRolePreset {
    pub const ALL: [Self; 5] = [
        Self::Observer,
        Self::LayoutCopilot,
        Self::SandboxedRunner,
        Self::SupervisedOperator,
        Self::Admin,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observer => "observer",
            Self::LayoutCopilot => "layout_copilot",
            Self::SandboxedRunner => "sandboxed_runner",
            Self::SupervisedOperator => "supervised_operator",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "observer" | "read_only" | "readonly" => Some(Self::Observer),
            "layout_copilot" | "layoutcopilot" | "copilot" => Some(Self::LayoutCopilot),
            "sandboxed_runner" | "sandboxedrunner" | "runner" => Some(Self::SandboxedRunner),
            "supervised_operator" | "supervisedoperator" | "supervised" | "operator" => {
                Some(Self::SupervisedOperator)
            }
            "admin" | "administrator" => Some(Self::Admin),
            _ => None,
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Observer => {
                "Read-only desktop inspection and per-window capture with zero mutation or input injection"
            }
            Self::LayoutCopilot => {
                "Read, capture, arrange windows, ghost previews, spatial callouts, and handoffs; no spawn or virtual input"
            }
            Self::SandboxedRunner => {
                "Full automation including virtual input injection strictly isolated to explicit allowed_workspaces"
            }
            Self::SupervisedOperator => {
                "Full capabilities with human-in-the-loop approval required for inject_input and arrange_windows"
            }
            Self::Admin => "Full unrestricted local operator capabilities",
        }
    }

    /// Whether minting a token with this preset requires a non-empty `allowed_workspaces` list.
    #[must_use]
    pub const fn requires_allowed_workspaces(self) -> bool {
        matches!(self, Self::SandboxedRunner)
    }

    /// Default least-privilege [`AgentCapabilities`] granted by this preset.
    #[must_use]
    pub fn capabilities(self) -> AgentCapabilities {
        match self {
            Self::Observer => AgentCapabilities::read_only(),
            Self::LayoutCopilot => AgentCapabilities {
                read_tree: true,
                capture_window: true,
                arrange_windows: true,
                spawn: false,
                annotate: true,
                inject_input: false,
                allowed_workspaces: None,
                require_approval_for: Vec::new(),
            },
            Self::SandboxedRunner => AgentCapabilities::full(),
            Self::SupervisedOperator => AgentCapabilities::full().with_require_approval_for(vec![
                Capability::InjectInput,
                Capability::ArrangeWindows,
            ]),
            Self::Admin => AgentCapabilities::full(),
        }
    }

    /// Structured summary returned in `ai.describe_capabilities`.
    #[must_use]
    pub fn summary(self) -> RolePresetSummary {
        RolePresetSummary {
            preset: self,
            name: self.as_str().to_string(),
            description: self.description().to_string(),
            requires_allowed_workspaces: self.requires_allowed_workspaces(),
            capabilities: self.capabilities(),
        }
    }
}

/// Public description of an [`AgentRolePreset`] returned by `ai.describe_capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePresetSummary {
    pub preset: AgentRolePreset,
    pub name: String,
    pub description: String,
    pub requires_allowed_workspaces: bool,
    pub capabilities: AgentCapabilities,
}

/// Default agent identifier for unauthenticated local Unix socket peers (e.g. `poisectl`).
pub const LOCAL_ADMIN_AGENT_ID: &str = "local-admin";

/// Scoped capability token issued by [`AgentSessionRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedAgentToken {
    pub token_id: String,
    pub secret: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub capabilities: AgentCapabilities,
    pub issued_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    pub revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
}

impl ScopedAgentToken {
    #[must_use]
    pub const fn is_expired(&self, now_ms: u64) -> bool {
        match self.expires_at_ms {
            Some(exp) => now_ms >= exp,
            None => false,
        }
    }

    #[must_use]
    pub const fn is_active(&self, now_ms: u64) -> bool {
        !self.revoked && !self.is_expired(now_ms)
    }

    /// Public summary omitting the bearer `secret`.
    #[must_use]
    pub fn summary(&self, now_ms: u64) -> AgentTokenSummary {
        AgentTokenSummary {
            token_id: self.token_id.clone(),
            agent_id: self.agent_id.clone(),
            preset: self.preset,
            capabilities: self.capabilities.clone(),
            issued_at_ms: self.issued_at_ms,
            expires_at_ms: self.expires_at_ms,
            revoked: self.revoked,
            expired: self.is_expired(now_ms),
            active: self.is_active(now_ms),
        }
    }
}

/// Public token metadata returned by `ai.list_sessions` (never exposes the raw bearer secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTokenSummary {
    pub token_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub capabilities: AgentCapabilities,
    pub issued_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    pub revoked: bool,
    pub expired: bool,
    pub active: bool,
}

/// Per-connection session identity attached to every `POISE_AI_SOCK` client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionIdentity {
    pub session_id: u64,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub is_admin: bool,
    pub capabilities: AgentCapabilities,
    pub connected_at_ms: u64,
}

impl SessionIdentity {
    /// Construct the backward-compatible default local admin session for an unauthenticated
    /// local Unix socket connection.
    #[must_use]
    pub fn local_admin(session_id: u64, connected_at_ms: u64) -> Self {
        Self {
            session_id,
            agent_id: LOCAL_ADMIN_AGENT_ID.to_string(),
            token_id: None,
            preset: Some(AgentRolePreset::Admin),
            is_admin: true,
            capabilities: AgentCapabilities::full(),
            connected_at_ms,
        }
    }

    /// Whether this session has administrative privileges to mint/revoke tokens and inspect
    /// cross-agent state.
    #[must_use]
    pub fn can_administer_tokens(&self) -> bool {
        self.is_admin && self.capabilities.allowed_workspaces.is_none()
    }
}

/// Result of `ai.mint_token` (includes the one-time bearer `token` secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MintedTokenResult {
    pub token_id: String,
    pub token: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub capabilities: AgentCapabilities,
    pub issued_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

/// Result of `ai.authenticate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticateResult {
    pub authenticated: bool,
    pub agent_id: String,
    pub token_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub capabilities: AgentCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

/// Result of `ai.revoke_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeTokenResult {
    pub token_id: String,
    pub revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// Result of `ai.list_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessionsResult {
    pub sessions: Vec<SessionIdentity>,
    pub tokens: Vec<AgentTokenSummary>,
}

/// Registry managing minted [`ScopedAgentToken`]s and live connected `POISE_AI_SOCK` sessions.
#[derive(Debug, Clone, Default)]
pub struct AgentSessionRegistry {
    next_token_seq: u64,
    next_session_id: u64,
    tokens: BTreeMap<String, ScopedAgentToken>,
    secret_to_id: BTreeMap<String, String>,
    active_sessions: BTreeMap<u64, SessionIdentity>,
}

impl AgentSessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_token_seq: 1,
            next_session_id: 1,
            tokens: BTreeMap::new(),
            secret_to_id: BTreeMap::new(),
            active_sessions: BTreeMap::new(),
        }
    }

    /// Allocate and register a new connected local admin session.
    pub fn register_session(&mut self, connected_at_ms: u64) -> SessionIdentity {
        if self.next_session_id == 0 {
            self.next_session_id = 1;
        }
        let id = self.next_session_id;
        self.next_session_id += 1;
        let session = SessionIdentity::local_admin(id, connected_at_ms);
        self.active_sessions.insert(id, session.clone());
        session
    }

    /// Sync updated session identity (e.g. after `ai.authenticate` or `poise.hello`).
    pub fn update_session(&mut self, session: &SessionIdentity) {
        self.active_sessions
            .insert(session.session_id, session.clone());
    }

    /// Remove a disconnected session from the live registry.
    pub fn unregister_session(&mut self, session_id: u64) {
        self.active_sessions.remove(&session_id);
    }

    /// Mint a new scoped capability token for `agent_id`.
    pub fn mint_token(
        &mut self,
        agent_id: impl Into<String>,
        capabilities: AgentCapabilities,
        allowed_workspaces: Option<Vec<String>>,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<MintedTokenResult, String> {
        self.mint_token_with_preset(
            agent_id,
            None,
            capabilities,
            allowed_workspaces,
            ttl_ms,
            now_ms,
        )
    }

    /// Mint a new scoped capability token for `agent_id`, optionally recording an audited
    /// [`AgentRolePreset`].
    pub fn mint_token_with_preset(
        &mut self,
        agent_id: impl Into<String>,
        preset: Option<AgentRolePreset>,
        mut capabilities: AgentCapabilities,
        allowed_workspaces: Option<Vec<String>>,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<MintedTokenResult, String> {
        let agent_id = agent_id.into();
        if agent_id.trim().is_empty() {
            return Err("agent_id must not be empty".to_string());
        }
        if let Some(ws_list) = allowed_workspaces {
            capabilities =
                capabilities.attenuate(AgentCapabilities::full().with_allowed_workspaces(ws_list));
        }
        if let Some(p) = preset
            && p.requires_allowed_workspaces()
            && capabilities
                .allowed_workspaces
                .as_deref()
                .is_none_or(<[String]>::is_empty)
        {
            return Err(format!(
                "role preset `{}` requires explicit non-empty `allowed_workspaces`",
                p.as_str()
            ));
        }

        if self.next_token_seq == 0 {
            self.next_token_seq = 1;
        }
        let seq = self.next_token_seq;
        self.next_token_seq += 1;

        let token_id = format!("tok-{seq}");
        let secret = generate_token_secret(seq, &agent_id, now_ms);
        let expires_at_ms = ttl_ms.map(|ttl| now_ms.saturating_add(ttl));

        let record = ScopedAgentToken {
            token_id: token_id.clone(),
            secret: secret.clone(),
            agent_id: agent_id.clone(),
            preset,
            capabilities: capabilities.clone(),
            issued_at_ms: now_ms,
            expires_at_ms,
            revoked: false,
            revoked_at_ms: None,
        };
        self.secret_to_id.insert(secret.clone(), token_id.clone());
        self.tokens.insert(token_id.clone(), record);

        Ok(MintedTokenResult {
            token_id,
            token: secret,
            agent_id,
            preset,
            capabilities,
            issued_at_ms: now_ms,
            expires_at_ms,
        })
    }

    /// Authenticate a bearer token secret at `now_ms`, returning the active token record.
    pub fn authenticate(&self, secret: &str, now_ms: u64) -> Result<&ScopedAgentToken, String> {
        let Some(token_id) = self.secret_to_id.get(secret) else {
            return Err("invalid agent token".to_string());
        };
        let Some(tok) = self.tokens.get(token_id) else {
            return Err("invalid agent token".to_string());
        };
        if tok.revoked {
            return Err(format!("agent token `{}` has been revoked", tok.token_id));
        }
        if tok.is_expired(now_ms) {
            return Err(format!("agent token `{}` has expired", tok.token_id));
        }
        Ok(tok)
    }

    /// Check whether a previously authenticated `token_id` is still active at `now_ms`.
    pub fn check_token_active(&self, token_id: &str, now_ms: u64) -> Result<(), String> {
        let Some(tok) = self.tokens.get(token_id) else {
            return Err(format!("agent token `{token_id}` is no longer valid"));
        };
        if tok.revoked {
            return Err(format!("agent token `{token_id}` has been revoked"));
        }
        if tok.is_expired(now_ms) {
            return Err(format!("agent token `{token_id}` has expired"));
        }
        Ok(())
    }

    /// Live-revoke a minted token by `token_id`. Any session bound to this token is rejected
    /// immediately on its very next RPC.
    pub fn revoke_token(&mut self, token_id: &str, now_ms: u64) -> RevokeTokenResult {
        if let Some(tok) = self.tokens.get_mut(token_id) {
            let was_active = !tok.revoked;
            tok.revoked = true;
            if tok.revoked_at_ms.is_none() {
                tok.revoked_at_ms = Some(now_ms);
            }
            RevokeTokenResult {
                token_id: tok.token_id.clone(),
                revoked: was_active || tok.revoked,
                agent_id: Some(tok.agent_id.clone()),
            }
        } else {
            RevokeTokenResult {
                token_id: token_id.to_string(),
                revoked: false,
                agent_id: None,
            }
        }
    }

    /// List active sessions and token summaries. Non-admin callers only see their own `agent_id`.
    #[must_use]
    pub fn list_sessions(&self, viewer: &SessionIdentity, now_ms: u64) -> ListSessionsResult {
        let show_all = viewer.can_administer_tokens();
        let sessions: Vec<SessionIdentity> = self
            .active_sessions
            .values()
            .filter(|s| show_all || s.agent_id == viewer.agent_id)
            .cloned()
            .collect();
        let tokens: Vec<AgentTokenSummary> = self
            .tokens
            .values()
            .filter(|t| show_all || t.agent_id == viewer.agent_id)
            .map(|t| t.summary(now_ms))
            .collect();
        ListSessionsResult { sessions, tokens }
    }

    /// Count currently connected non-admin scoped sessions whose token is still active at `now_ms`.
    #[must_use]
    pub fn active_scoped_session_count(&self, now_ms: u64) -> usize {
        self.active_sessions
            .values()
            .filter(|s| {
                !s.is_admin
                    && s.token_id
                        .as_deref()
                        .is_none_or(|tid| self.check_token_active(tid, now_ms).is_ok())
            })
            .count()
    }
}

fn generate_token_secret(seq: u64, agent_id: &str, now_ms: u64) -> String {
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(seq);
    h1.write_u64(now_ms);
    h1.write(agent_id.as_bytes());
    let part1 = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(part1 ^ 0x9E37_79B9_7F4A_7C15);
    h2.write_u32(std::process::id());
    h2.write_u64(seq.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    let part2 = h2.finish();

    format!("poise_tok_{seq}_{part1:016x}{part2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_authenticate_expire_and_live_revoke_token() {
        let mut reg = AgentSessionRegistry::new();
        let minted = reg
            .mint_token(
                "agent-alpha",
                AgentCapabilities::full(),
                Some(vec!["agent:alpha".to_string()]),
                Some(5_000),
                1_000,
            )
            .expect("mint token");

        assert_eq!(minted.token_id, "tok-1");
        assert!(minted.token.starts_with("poise_tok_1_"));
        assert_eq!(minted.expires_at_ms, Some(6_000));
        assert_eq!(
            minted.capabilities.allowed_workspaces.as_deref(),
            Some(&["agent:alpha".to_string()][..])
        );

        // Valid before expiry.
        let tok = reg.authenticate(&minted.token, 2_000).expect("valid auth");
        assert_eq!(tok.agent_id, "agent-alpha");
        assert!(reg.check_token_active(&minted.token_id, 5_999).is_ok());

        // Expired at expires_at_ms.
        assert!(reg.authenticate(&minted.token, 6_000).is_err());
        assert!(reg.check_token_active(&minted.token_id, 6_000).is_err());

        // Invalid secret rejected.
        assert!(reg.authenticate("poise_tok_fake", 2_000).is_err());

        // Live revocation immediately rejects even before expiry.
        let rev = reg.revoke_token(&minted.token_id, 2_500);
        assert!(rev.revoked);
        assert_eq!(rev.agent_id.as_deref(), Some("agent-alpha"));
        assert!(reg.authenticate(&minted.token, 2_600).is_err());
        assert!(reg.check_token_active(&minted.token_id, 2_600).is_err());
    }

    #[test]
    fn list_sessions_hides_secrets_and_scopes_non_admin_view() {
        let mut reg = AgentSessionRegistry::new();
        let admin = reg.register_session(0);
        let mut s_alpha = reg.register_session(10);
        let mut s_beta = reg.register_session(20);

        let t_alpha = reg
            .mint_token(
                "alpha",
                AgentCapabilities::full(),
                Some(vec!["agent:alpha".into()]),
                None,
                10,
            )
            .unwrap();
        let t_beta = reg
            .mint_token(
                "beta",
                AgentCapabilities::full(),
                Some(vec!["agent:beta".into()]),
                None,
                20,
            )
            .unwrap();

        s_alpha.agent_id = "alpha".into();
        s_alpha.token_id = Some(t_alpha.token_id.clone());
        s_alpha.is_admin = false;
        s_alpha.capabilities = t_alpha.capabilities.clone();
        reg.update_session(&s_alpha);

        s_beta.agent_id = "beta".into();
        s_beta.token_id = Some(t_beta.token_id.clone());
        s_beta.is_admin = false;
        s_beta.capabilities = t_beta.capabilities.clone();
        reg.update_session(&s_beta);

        // Admin sees all 3 sessions and both tokens, with zero bearer secrets serialized.
        let admin_list = reg.list_sessions(&admin, 30);
        assert_eq!(admin_list.sessions.len(), 3);
        assert_eq!(admin_list.tokens.len(), 2);
        let serialized = serde_json::to_string(&admin_list).unwrap();
        assert!(!serialized.contains(&t_alpha.token));
        assert!(!serialized.contains(&t_beta.token));

        // Scoped agent alpha sees only alpha's session & token.
        let alpha_list = reg.list_sessions(&s_alpha, 30);
        assert_eq!(alpha_list.sessions.len(), 1);
        assert_eq!(alpha_list.sessions[0].agent_id, "alpha");
        assert_eq!(alpha_list.tokens.len(), 1);
        assert_eq!(alpha_list.tokens[0].agent_id, "alpha");
    }

    #[test]
    fn role_presets_enforce_least_privilege_and_sandbox_requirements() {
        let obs = AgentRolePreset::Observer.capabilities();
        assert!(obs.read_tree && obs.capture_window);
        assert!(!obs.arrange_windows && !obs.spawn && !obs.annotate && !obs.inject_input);
        assert!(obs.require_approval_for.is_empty());

        let copilot = AgentRolePreset::LayoutCopilot.capabilities();
        assert!(
            copilot.read_tree
                && copilot.capture_window
                && copilot.arrange_windows
                && copilot.annotate
        );
        assert!(!copilot.spawn && !copilot.inject_input);

        let supervised = AgentRolePreset::SupervisedOperator.capabilities();
        assert!(supervised.inject_input && supervised.arrange_windows);
        assert!(supervised.requires_approval(Capability::InjectInput));
        assert!(supervised.requires_approval(Capability::ArrangeWindows));
        assert!(!supervised.requires_approval(Capability::Annotate));

        let mut reg = AgentSessionRegistry::new();
        // SandboxedRunner MUST reject missing or empty allowed_workspaces.
        assert!(
            reg.mint_token_with_preset(
                "runner",
                Some(AgentRolePreset::SandboxedRunner),
                AgentRolePreset::SandboxedRunner.capabilities(),
                None,
                None,
                100,
            )
            .is_err()
        );
        assert!(
            reg.mint_token_with_preset(
                "runner",
                Some(AgentRolePreset::SandboxedRunner),
                AgentRolePreset::SandboxedRunner.capabilities(),
                Some(vec![]),
                None,
                100,
            )
            .is_err()
        );

        let ok = reg
            .mint_token_with_preset(
                "runner",
                Some(AgentRolePreset::SandboxedRunner),
                AgentRolePreset::SandboxedRunner.capabilities(),
                Some(vec!["agent:runner".into()]),
                None,
                100,
            )
            .expect("mint sandboxed runner");
        assert_eq!(ok.preset, Some(AgentRolePreset::SandboxedRunner));
        assert!(ok.capabilities.inject_input);
        assert_eq!(
            ok.capabilities.allowed_workspaces.as_deref(),
            Some(&["agent:runner".to_string()][..])
        );

        assert_eq!(
            AgentRolePreset::parse("layout-copilot"),
            Some(AgentRolePreset::LayoutCopilot)
        );
        assert_eq!(
            AgentRolePreset::parse("supervised_operator"),
            Some(AgentRolePreset::SupervisedOperator)
        );
    }
}
