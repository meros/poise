//! Scoped capability tokens, audit journal queries, and constraint spatial layout solving.

use poise_ai::{
    AgentCapabilities, AgentRolePreset, AiClient, AuditOutcome, AuditQueryParams, Capability,
    PaneConstraint, SolveLayoutParams,
};

use super::{parse_capabilities_csv, parse_pane_spec};

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(sub: &str, rest: &[String], client: &mut AiClient) -> bool {
    match sub {
        "token" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai token <mint|revoke|list> ...");
                std::process::exit(2);
            };
            match action {
                "mint" => {
                    let mut agent_id: Option<String> = None;
                    let mut preset: Option<AgentRolePreset> = None;
                    let mut allowed_workspaces: Option<Vec<String>> = None;
                    let mut caps: Option<AgentCapabilities> = None;
                    let mut inject_input = false;
                    let mut require_approval: Vec<Capability> = Vec::new();
                    let mut ttl_ms: Option<u64> = None;
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--agent" | "--agent-id" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --agent");
                                    std::process::exit(2);
                                };
                                agent_id = Some(v.clone());
                                idx += 2;
                            }
                            "--preset" | "--role" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --preset");
                                    std::process::exit(2);
                                };
                                preset = Some(AgentRolePreset::parse(raw).unwrap_or_else(|| {
                                    eprintln!(
                                        "invalid --preset `{raw}` (expected observer, layout_copilot, sandboxed_runner, supervised_operator, or admin)"
                                    );
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--workspaces" | "--allowed-workspaces" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspaces");
                                    std::process::exit(2);
                                };
                                let list: Vec<String> = raw
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                                    .collect();
                                allowed_workspaces = Some(list);
                                idx += 2;
                            }
                            "--caps" | "--capabilities" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --caps");
                                    std::process::exit(2);
                                };
                                caps = Some(parse_capabilities_csv(raw).unwrap_or_else(|e| {
                                    eprintln!("poisectl ai token mint: {e}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--read-only" => {
                                caps = Some(AgentCapabilities::read_only());
                                idx += 1;
                            }
                            "--inject-input" => {
                                inject_input = true;
                                idx += 1;
                            }
                            "--require-approval" | "--require-approval-for" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --require-approval");
                                    std::process::exit(2);
                                };
                                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty())
                                {
                                    let Some(cap) = Capability::parse(part) else {
                                        eprintln!(
                                            "invalid capability `{part}` for --require-approval (expected read_tree, capture_window, arrange_windows, spawn, annotate, inject_input)"
                                        );
                                        std::process::exit(2);
                                    };
                                    if !require_approval.contains(&cap) {
                                        require_approval.push(cap);
                                    }
                                }
                                idx += 2;
                            }
                            "--ttl-ms" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --ttl-ms");
                                    std::process::exit(2);
                                };
                                ttl_ms = Some(raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --ttl-ms: {raw}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            other => {
                                if agent_id.is_none() && !other.starts_with('-') {
                                    agent_id = Some(other.to_string());
                                    idx += 1;
                                } else {
                                    eprintln!("unknown argument for token mint: {other}");
                                    std::process::exit(2);
                                }
                            }
                        }
                    }
                    let Some(agent_id) = agent_id else {
                        eprintln!(
                            "usage: poisectl ai token mint --agent <id> [--preset <name>] [--workspaces <w1,w2>] [--caps <list>] [--read-only] [--inject-input] [--require-approval <c1,c2>] [--ttl-ms <ms>]"
                        );
                        std::process::exit(2);
                    };
                    if inject_input || !require_approval.is_empty() {
                        let mut c = caps.unwrap_or_else(|| {
                            preset.map_or_else(
                                AgentCapabilities::scoped_default,
                                AgentRolePreset::capabilities,
                            )
                        });
                        if inject_input {
                            c.inject_input = true;
                        }
                        if !require_approval.is_empty() {
                            c = c.with_require_approval_for(require_approval);
                        }
                        caps = Some(c);
                    }
                    let res = match preset {
                        Some(p) => client.mint_token_with_preset(
                            &agent_id,
                            p,
                            caps,
                            allowed_workspaces,
                            ttl_ms,
                        ),
                        None => client.mint_token(&agent_id, caps, allowed_workspaces, ttl_ms),
                    }
                    .unwrap_or_else(|e| {
                        eprintln!("poisectl ai token mint: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "revoke" => {
                    let Some(token_id) = rest.get(1) else {
                        eprintln!("usage: poisectl ai token revoke <token_id>");
                        std::process::exit(2);
                    };
                    let res = client.revoke_token(token_id).unwrap_or_else(|e| {
                        eprintln!("poisectl ai token revoke: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "list" => {
                    let res = client.list_sessions().unwrap_or_else(|e| {
                        eprintln!("poisectl ai token list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown ai token action: {other} (expected mint, revoke, or list)");
                    std::process::exit(2);
                }
            }
        }
        "audit" => {
            let mut params = AuditQueryParams::default();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--agent" | "--agent-id" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --agent");
                            std::process::exit(2);
                        };
                        params.agent_id = Some(v.clone());
                        idx += 2;
                    }
                    "--outcome" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --outcome");
                            std::process::exit(2);
                        };
                        params.outcome = Some(AuditOutcome::parse(raw).unwrap_or_else(|| {
                            eprintln!(
                                "invalid --outcome `{raw}` (expected allowed, denied, dry_run, or failed)"
                            );
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--since-seq" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --since-seq");
                            std::process::exit(2);
                        };
                        params.since_seq = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --since-seq: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--limit" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --limit");
                            std::process::exit(2);
                        };
                        params.limit = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --limit: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for audit: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client.audit_log(&params).unwrap_or_else(|e| {
                eprintln!("poisectl ai audit: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "solve" => {
            let mut params = SolveLayoutParams::default();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--workspace" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --workspace");
                            std::process::exit(2);
                        };
                        params.workspace = Some(v.clone());
                        idx += 2;
                    }
                    "--constraints" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --constraints");
                            std::process::exit(2);
                        };
                        let parsed: Vec<PaneConstraint> =
                            serde_json::from_str(raw).unwrap_or_else(|e| {
                                eprintln!("invalid --constraints JSON: {e}");
                                std::process::exit(2);
                            });
                        params.constraints.extend(parsed);
                        idx += 2;
                    }
                    "--pane" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --pane");
                            std::process::exit(2);
                        };
                        let pane = parse_pane_spec(raw).unwrap_or_else(|e| {
                            eprintln!("poisectl ai solve: {e}");
                            std::process::exit(2);
                        });
                        params.constraints.push(pane);
                        idx += 2;
                    }
                    "--gap" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --gap");
                            std::process::exit(2);
                        };
                        params.gap = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --gap: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--dry-run" => {
                        params.dry_run = true;
                        idx += 1;
                    }
                    "--preview" => {
                        params.preview = true;
                        idx += 1;
                    }
                    "--label" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --label");
                            std::process::exit(2);
                        };
                        params.label = Some(v.clone());
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for solve: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client.solve_layout(&params).unwrap_or_else(|e| {
                eprintln!("poisectl ai solve: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        _ => return false,
    }
    true
}
