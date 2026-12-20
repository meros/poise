//! Approval queue, Focus Guard, capability discovery, doctor diagnostics, and multi-agent handoffs.

use poise_ai::{
    AiClient, CompleteHandoffParams, CreateHandoffParams, HandoffItem, ListHandoffsParams,
    SetFocusGuardParams, WindowId,
};

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(
    sub: &str,
    rest: &[String],
    client: &mut AiClient,
    socket_label: Option<&str>,
) -> bool {
    match sub {
        "approvals" => {
            let mut status: Option<String> = None;
            let mut agent_id: Option<String> = None;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--status" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --status");
                            std::process::exit(2);
                        };
                        status = Some(v.clone());
                        idx += 2;
                    }
                    "--agent" | "--agent-id" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --agent");
                            std::process::exit(2);
                        };
                        agent_id = Some(v.clone());
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for approvals: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client
                .list_approvals(status.as_deref(), agent_id.as_deref())
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai approvals: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "approve" => {
            let Some(id) = rest.first() else {
                eprintln!("usage: poisectl ai approve <approval_id>");
                std::process::exit(2);
            };
            let res = client.approve_request(id).unwrap_or_else(|e| {
                eprintln!("poisectl ai approve: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "reject" => {
            let Some(id) = rest.first() else {
                eprintln!("usage: poisectl ai reject <approval_id> [--reason <text>]");
                std::process::exit(2);
            };
            let mut reason: Option<String> = None;
            let mut idx = 1;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--reason" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --reason");
                            std::process::exit(2);
                        };
                        reason = Some(v.clone());
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for reject: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client
                .reject_request(id, reason.as_deref())
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai reject: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "focus-guard" | "focus_guard" => {
            let action = rest.first().map(String::as_str).unwrap_or("status");
            match action {
                "status" | "get" => {
                    let res = client.get_focus_guard().unwrap_or_else(|e| {
                        eprintln!("poisectl ai focus-guard: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "enable" | "on" | "disable" | "off" => {
                    let enabled = matches!(action, "enable" | "on");
                    let mut cooldown_ms: Option<u64> = None;
                    let mut protect_focused_window: Option<bool> = None;
                    let mut protected_workspaces: Option<Vec<String>> = None;
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--cooldown-ms" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --cooldown-ms");
                                    std::process::exit(2);
                                };
                                cooldown_ms = Some(raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --cooldown-ms: {raw}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--protect-focused" | "--protect-focused-window" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --protect-focused");
                                    std::process::exit(2);
                                };
                                let val = match raw.to_ascii_lowercase().as_str() {
                                    "true" | "1" | "yes" | "on" => true,
                                    "false" | "0" | "no" | "off" => false,
                                    _ => {
                                        eprintln!("invalid boolean for --protect-focused: {raw}");
                                        std::process::exit(2);
                                    }
                                };
                                protect_focused_window = Some(val);
                                idx += 2;
                            }
                            "--protect-workspace" | "--protected-workspaces" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --protect-workspace");
                                    std::process::exit(2);
                                };
                                let list = protected_workspaces.get_or_insert_with(Vec::new);
                                for ws in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                    list.push(ws.to_string());
                                }
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for focus-guard: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .set_focus_guard(&SetFocusGuardParams {
                            enabled,
                            cooldown_ms,
                            protect_focused_window,
                            protected_workspaces,
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai focus-guard: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!(
                        "unknown focus-guard subcommand `{other}` (expected status|enable|disable)"
                    );
                    std::process::exit(2);
                }
            }
        }
        "describe" | "capabilities" => {
            let res = client.describe_capabilities().unwrap_or_else(|e| {
                eprintln!("poisectl ai describe: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "doctor" => {
            let caps = client.describe_capabilities().unwrap_or_else(|e| {
                eprintln!("poisectl ai doctor (describe_capabilities): {e}");
                std::process::exit(1);
            });
            let desktop = client.get_desktop().ok();
            let approvals = client.list_approvals(Some("pending"), None).ok();
            let handoffs = client.list_handoffs(&ListHandoffsParams::default()).ok();
            let telemetry = client.get_telemetry().ok();
            let agent_workspaces: Vec<serde_json::Value> = desktop
                .as_ref()
                .map(|snap| {
                    snap.workspaces
                        .iter()
                        .filter(|ws| ws.kind == "agent")
                        .map(|ws| {
                            serde_json::json!({
                                "name": ws.name,
                                "owner": ws.owner,
                                "window_count": ws.window_ids.len(),
                                "window_ids": ws.window_ids,
                                "logical_size": ws.logical_size,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let report = serde_json::json!({
                "ok": true,
                "socket": socket_label,
                "protocol_version": caps.protocol_version,
                "mcp_protocol_version": caps.mcp_protocol_version,
                "server_version": caps.server_version,
                "session": {
                    "agent_id": caps.agent_id,
                    "token_id": caps.token_id,
                    "preset": caps.preset,
                    "is_admin": caps.is_admin,
                    "capabilities": caps.capabilities,
                    "allowed_workspaces": caps.allowed_workspaces,
                    "require_approval_for": caps.require_approval_for,
                },
                "focus_guard": caps.focus_guard,
                "pending_approvals": approvals.as_ref().map_or(caps.pending_approvals, |a| a.pending_count),
                "approvals": approvals.map(|a| a.approvals).unwrap_or_default(),
                "open_handoffs": handoffs.as_ref().map_or(caps.open_handoffs, |h| h.open_count),
                "claimed_handoffs": handoffs.as_ref().map_or(caps.claimed_handoffs, |h| h.claimed_count),
                "agent_workspaces": agent_workspaces,
                "desktop_summary": desktop.as_ref().map(|d| serde_json::json!({
                    "composition_mode": d.composition_mode,
                    "outputs": d.outputs.len(),
                    "workspaces": d.workspaces.len(),
                    "windows": d.windows.len(),
                    "undo_depth": d.history.undo_depth,
                    "redo_depth": d.history.redo_depth,
                })),
                "telemetry": telemetry,
                "mcp": {
                    "tool_count": caps.mcp_tool_count,
                    "resource_count": caps.mcp_resource_count,
                },
                "profiles": caps.profiles,
                "recipes": caps.recipes,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
        }
        "handoff" | "handoffs" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai handoff <create|list|claim|complete> ...");
                std::process::exit(2);
            };
            match action {
                "create" => {
                    let mut to_agent: Option<String> = None;
                    let mut workspace: Option<String> = None;
                    let mut windows: Vec<WindowId> = Vec::new();
                    let mut summary: Option<String> = None;
                    let mut checklist: Vec<HandoffItem> = Vec::new();
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--to" | "--to-agent" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --to");
                                    std::process::exit(2);
                                };
                                to_agent = Some(v.clone());
                                idx += 2;
                            }
                            "--workspace" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspace");
                                    std::process::exit(2);
                                };
                                workspace = Some(v.clone());
                                idx += 2;
                            }
                            "--windows" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --windows");
                                    std::process::exit(2);
                                };
                                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty())
                                {
                                    let wid: u64 = part.parse().unwrap_or_else(|_| {
                                        eprintln!("invalid window id in --windows: {part}");
                                        std::process::exit(2);
                                    });
                                    windows.push(WindowId(wid));
                                }
                                idx += 2;
                            }
                            "--summary" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --summary");
                                    std::process::exit(2);
                                };
                                summary = Some(v.clone());
                                idx += 2;
                            }
                            "--item" | "--checklist" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --item");
                                    std::process::exit(2);
                                };
                                checklist.push(HandoffItem::new(v.clone()));
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for handoff create: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let (Some(workspace), Some(summary)) = (workspace, summary) else {
                        eprintln!(
                            "usage: poisectl ai handoff create --workspace <ws> --summary <text> [--to <agent>] [--windows <id1,id2>] [--item <label> ...]"
                        );
                        std::process::exit(2);
                    };
                    let res = client
                        .create_handoff(&CreateHandoffParams {
                            to_agent,
                            workspace,
                            windows,
                            summary,
                            checklist,
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai handoff create: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "list" => {
                    let mut params = ListHandoffsParams::default();
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--to" | "--to-agent" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --to");
                                    std::process::exit(2);
                                };
                                params.to_agent = Some(v.clone());
                                idx += 2;
                            }
                            "--workspace" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspace");
                                    std::process::exit(2);
                                };
                                params.workspace = Some(v.clone());
                                idx += 2;
                            }
                            "--state" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --state");
                                    std::process::exit(2);
                                };
                                params.state = Some(v.clone());
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for handoff list: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client.list_handoffs(&params).unwrap_or_else(|e| {
                        eprintln!("poisectl ai handoff list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "claim" => {
                    let Some(id) = rest.get(1) else {
                        eprintln!("usage: poisectl ai handoff claim <handoff_id>");
                        std::process::exit(2);
                    };
                    let res = client.claim_handoff(id).unwrap_or_else(|e| {
                        eprintln!("poisectl ai handoff claim: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "complete" => {
                    let Some(id) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai handoff complete <handoff_id> [--resolution <text>] [--cancel]"
                        );
                        std::process::exit(2);
                    };
                    let mut resolution: Option<String> = None;
                    let mut cancel = false;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--resolution" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --resolution");
                                    std::process::exit(2);
                                };
                                resolution = Some(v.clone());
                                idx += 2;
                            }
                            "--cancel" => {
                                cancel = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for handoff complete: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .complete_handoff(&CompleteHandoffParams {
                            id: id.clone(),
                            resolution,
                            cancel,
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai handoff complete: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!(
                        "unknown handoff subcommand `{other}` (expected create, list, claim, or complete)"
                    );
                    std::process::exit(2);
                }
            }
        }
        _ => return false,
    }
    true
}
