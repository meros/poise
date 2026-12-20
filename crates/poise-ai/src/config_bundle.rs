//! Persistent JSON / TOML export & import bundle for Poise AI desktop profiles and semantic rules.
//!
//! Strict dependency quarantine: pure Rust with ZERO Smithay, Wayland, DRM, or GPU dependencies.

use serde::{Deserialize, Serialize};

use crate::profile::DesktopProfile;
use crate::rules::SemanticRule;

/// Serialization format supported by [`AiStateBundle`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFormat {
    #[default]
    Json,
    Toml,
}

impl ConfigFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Toml => "toml",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "toml" => Some(Self::Toml),
            _ => None,
        }
    }
}

/// Portable configuration bundle containing curated [`DesktopProfile`]s and [`SemanticRule`]s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiStateBundle {
    #[serde(default)]
    pub profiles: Vec<DesktopProfile>,
    #[serde(default)]
    pub rules: Vec<SemanticRule>,
}

impl AiStateBundle {
    #[must_use]
    pub fn new(profiles: Vec<DesktopProfile>, rules: Vec<SemanticRule>) -> Self {
        Self { profiles, rules }
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize AiStateBundle as JSON: {e}"))
    }

    pub fn to_toml_pretty(&self) -> Result<String, String> {
        toml::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize AiStateBundle as TOML: {e}"))
    }

    pub fn encode(&self, format: ConfigFormat) -> Result<String, String> {
        match format {
            ConfigFormat::Json => self.to_json_pretty(),
            ConfigFormat::Toml => self.to_toml_pretty(),
        }
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| format!("failed to parse AiStateBundle JSON: {e}"))
    }

    pub fn from_toml(raw: &str) -> Result<Self, String> {
        toml::from_str(raw).map_err(|e| format!("failed to parse AiStateBundle TOML: {e}"))
    }

    /// Decode an [`AiStateBundle`] from JSON or TOML text, auto-detecting format when `format` is
    /// `None`.
    pub fn decode(raw: &str, format: Option<ConfigFormat>) -> Result<Self, String> {
        match format {
            Some(ConfigFormat::Json) => Self::from_json(raw),
            Some(ConfigFormat::Toml) => Self::from_toml(raw),
            None => {
                let trimmed = raw.trim_start();
                if trimmed.starts_with('{') {
                    Self::from_json(raw)
                } else {
                    Self::from_toml(raw)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use poise_wm::{AgentAnnotation, LayoutEngineKind, LayoutMode};

    use crate::profile::WindowProfileSlot;
    use crate::rules::{FocusPolicy, RuleAction, RuleMatcher};
    use crate::solver::PaneRole;

    use super::*;

    fn sample_bundle() -> AiStateBundle {
        AiStateBundle {
            profiles: vec![DesktopProfile {
                name: "review-focus".to_string(),
                description: "Custom PR review setup".to_string(),
                builtin: false,
                workspace: Some("1".to_string()),
                layout_engine: LayoutEngineKind::ManualTree,
                layout_mode: LayoutMode::SplitH,
                inner_gap: Some(6.0),
                outer_gap: Some(8.0),
                focused_window: None,
                slots: vec![WindowProfileSlot {
                    window_id: None,
                    app_id: Some("zed".to_string()),
                    title_contains: None,
                    role: PaneRole::Primary,
                    weight: 1.5,
                    min_width: Some(400.0),
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                    floating: false,
                    floating_rect: None,
                    marks: vec!["code".to_string()],
                    annotation: AgentAnnotation::default(),
                }],
                peek_agent_workspace: false,
            }],
            rules: vec![SemanticRule {
                id: "route-agent-web".to_string(),
                description: Some("Isolate agent browsers".to_string()),
                matcher: RuleMatcher {
                    app_id_glob: Some("agent-*".to_string()),
                    title_contains: None,
                    initial_only: true,
                },
                action: RuleAction {
                    assign_workspace: Some("agent:web".to_string()),
                    auto_create_agent_workspace: true,
                    floating: Some(false),
                    mark: Some("web-agent".to_string()),
                    annotation: Some(AgentAnnotation {
                        badge: Some("WEB".to_string()),
                        status: Some("working".to_string()),
                        owner: Some("agent-1".to_string()),
                        tags: BTreeMap::from([("tier".to_string(), "sandbox".to_string())]),
                    }),
                    focus_policy: FocusPolicy::NoFocus,
                },
                priority: 10,
            }],
        }
    }

    #[test]
    fn json_and_toml_roundtrip() {
        let bundle = sample_bundle();

        let json_str = bundle.encode(ConfigFormat::Json).expect("encode json");
        let from_json = AiStateBundle::decode(&json_str, None).expect("decode json");
        assert_eq!(from_json, bundle);

        let toml_str = bundle.encode(ConfigFormat::Toml).expect("encode toml");
        let from_toml = AiStateBundle::decode(&toml_str, None).expect("decode toml");
        assert_eq!(from_toml, bundle);
    }
}
