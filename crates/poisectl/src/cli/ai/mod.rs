//! `poisectl ai ...` and `poisectl mcp` subcommand dispatch.

mod core;
mod governance;
mod input_workflow;
mod overlays;
mod rules_timeline;
mod sessions_layout;

use std::io;
use std::path::PathBuf;

use poise_ai::{
    AgentCapabilities, AgentRolePreset, AiClient, PaneConstraint, PaneRole, PinnedEdge,
    SocketMcpBridge, WindowId, run_mcp_stdio,
};

use super::print_help;

pub(super) fn connect_ai(ai_socket: Option<PathBuf>, token: Option<&str>) -> AiClient {
    let effective_token = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned)
        .or_else(AiClient::env_token);
    let mut client = match ai_socket {
        Some(path) => AiClient::connect(path),
        None => AiClient::connect_env(),
    }
    .unwrap_or_else(|e| {
        eprintln!("poisectl ai: {e}");
        std::process::exit(1);
    });
    if let Some(tok) = effective_token.as_deref()
        && let Err(e) = client.authenticate(tok)
    {
        eprintln!("poisectl ai authenticate: {e}");
        std::process::exit(1);
    }
    client
}

pub(super) fn parse_pane_spec(raw: &str) -> Result<PaneConstraint, String> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.is_empty() || parts[0].is_empty() {
        return Err(format!("invalid --pane spec `{raw}`"));
    }
    let window_id: u64 = parts[0]
        .parse()
        .map_err(|_| format!("invalid window_id in --pane `{raw}`"))?;
    let role = match parts.get(1).copied().filter(|s| !s.is_empty()) {
        Some(r) => {
            PaneRole::parse(r).ok_or_else(|| format!("invalid role `{r}` in --pane `{raw}`"))?
        }
        None => PaneRole::Secondary,
    };
    let weight = match parts.get(2).copied().filter(|s| !s.is_empty()) {
        Some(w) => w
            .parse::<f32>()
            .map_err(|_| format!("invalid weight `{w}` in --pane `{raw}`"))?,
        None => role.default_weight(),
    };
    let pinned_edge = match parts
        .get(3)
        .copied()
        .filter(|s| !s.is_empty() && *s != "none")
    {
        Some(e) => Some(
            PinnedEdge::parse(e)
                .ok_or_else(|| format!("invalid pinned_edge `{e}` in --pane `{raw}`"))?,
        ),
        None => None,
    };
    let min_width = match parts.get(4).copied().filter(|s| !s.is_empty()) {
        Some(v) => Some(
            v.parse::<f32>()
                .map_err(|_| format!("invalid min_width `{v}` in --pane `{raw}`"))?,
        ),
        None => None,
    };
    let min_height = match parts.get(5).copied().filter(|s| !s.is_empty()) {
        Some(v) => Some(
            v.parse::<f32>()
                .map_err(|_| format!("invalid min_height `{v}` in --pane `{raw}`"))?,
        ),
        None => None,
    };
    let preferred_aspect = match parts.get(6).copied().filter(|s| !s.is_empty()) {
        Some(v) => Some(
            v.parse::<f32>()
                .map_err(|_| format!("invalid preferred_aspect `{v}` in --pane `{raw}`"))?,
        ),
        None => None,
    };
    Ok(PaneConstraint {
        window_id: WindowId(window_id),
        role,
        weight,
        min_width,
        min_height,
        preferred_aspect,
        pinned_edge,
    })
}

pub(super) fn parse_capabilities_csv(raw: &str) -> Result<AgentCapabilities, String> {
    let mut caps = AgentCapabilities::none();
    for part in raw.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "all" | "full" => {
                caps.read_tree = true;
                caps.capture_window = true;
                caps.arrange_windows = true;
                caps.spawn = true;
                caps.annotate = true;
            }
            "read_tree" | "read" => caps.read_tree = true,
            "capture_window" | "capture" => caps.capture_window = true,
            "arrange_windows" | "arrange" => caps.arrange_windows = true,
            "spawn" => caps.spawn = true,
            "annotate" => caps.annotate = true,
            "inject_input" | "inject-input" | "input" => caps.inject_input = true,
            other => return Err(format!("unknown capability `{other}`")),
        }
    }
    Ok(caps)
}

pub(super) fn run_mcp_config_subcommand(
    ai_socket: Option<PathBuf>,
    token: Option<&str>,
    rest: &[String],
) {
    let mut explicit_token: Option<String> = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned);
    let mut preset: Option<AgentRolePreset> = None;
    let mut agent_id: Option<String> = None;
    let mut allowed_workspaces: Option<Vec<String>> = None;
    let mut ttl_ms: Option<u64> = None;
    let mut server_name = "poise".to_string();
    let mut bin_path = "poisectl".to_string();

    let mut idx = 0;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "--token" => {
                let Some(v) = rest.get(idx + 1) else {
                    eprintln!("missing value for --token");
                    std::process::exit(2);
                };
                explicit_token = Some(v.clone());
                idx += 2;
            }
            "--preset" => {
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
            "--agent" | "--agent-id" => {
                let Some(v) = rest.get(idx + 1) else {
                    eprintln!("missing value for --agent");
                    std::process::exit(2);
                };
                agent_id = Some(v.clone());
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
            "--server-name" => {
                let Some(v) = rest.get(idx + 1) else {
                    eprintln!("missing value for --server-name");
                    std::process::exit(2);
                };
                server_name = v.clone();
                idx += 2;
            }
            "--bin" | "--command" => {
                let Some(v) = rest.get(idx + 1) else {
                    eprintln!("missing value for --bin");
                    std::process::exit(2);
                };
                bin_path = v.clone();
                idx += 2;
            }
            other => {
                eprintln!("unknown argument for mcp-config: {other}");
                std::process::exit(2);
            }
        }
    }

    let resolved_token = if let Some(tok) = explicit_token {
        Some(tok)
    } else if let Some(p) = preset {
        let mut client = connect_ai(ai_socket.clone(), None);
        let agent = agent_id.unwrap_or_else(|| format!("mcp-{}", p.as_str()));
        let minted = client
            .mint_token_with_preset(&agent, p, None, allowed_workspaces, ttl_ms)
            .unwrap_or_else(|e| {
                eprintln!("poisectl ai mcp-config: failed to mint preset token: {e}");
                std::process::exit(1);
            });
        Some(minted.token)
    } else {
        AiClient::env_token()
    };

    let mut env_map = serde_json::Map::new();
    if let Some(sock) = ai_socket
        .map(|p| p.display().to_string())
        .or_else(|| std::env::var("POISE_AI_SOCK").ok())
        .filter(|s| !s.trim().is_empty())
    {
        env_map.insert("POISE_AI_SOCK".to_string(), serde_json::Value::String(sock));
    }
    if let Some(tok) = resolved_token {
        env_map.insert("POISE_AI_TOKEN".to_string(), serde_json::Value::String(tok));
    }

    let mut server_obj = serde_json::Map::new();
    server_obj.insert("command".to_string(), serde_json::Value::String(bin_path));
    server_obj.insert("args".to_string(), serde_json::json!(["mcp"]));
    if !env_map.is_empty() {
        server_obj.insert("env".to_string(), serde_json::Value::Object(env_map));
    }

    let mut servers = serde_json::Map::new();
    servers.insert(server_name, serde_json::Value::Object(server_obj));
    let snippet = serde_json::json!({
        "mcpServers": servers
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&snippet).unwrap_or_default()
    );
}

/// The subcommands that went with the features Poise 0.9 dropped.
const REMOVED: &[&str] = &["do", "intent", "palette"];

pub fn run_ai_subcommand(ai_socket: Option<PathBuf>, token: Option<&str>, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        std::process::exit(2);
    };
    let rest = &args[1..];
    if REMOVED.contains(&sub) {
        eprintln!("`poisectl ai {sub}` was removed in Poise 0.9");
        std::process::exit(2);
    }
    if matches!(sub, "mcp-config" | "mcp_config") {
        run_mcp_config_subcommand(ai_socket, token, rest);
        return;
    }
    let socket_label = ai_socket
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| std::env::var("POISE_AI_SOCK").ok());
    let mut client = connect_ai(ai_socket, token);

    if core::try_run(sub, rest, &mut client)
        || sessions_layout::try_run(sub, rest, &mut client)
        || input_workflow::try_run(sub, rest, &mut client)
        || rules_timeline::try_run(sub, rest, &mut client)
        || overlays::try_run(sub, rest, &mut client)
        || governance::try_run(sub, rest, &mut client, socket_label.as_deref())
    {
        return;
    }

    eprintln!("unknown ai subcommand: {sub}");
    print_help();
    std::process::exit(2);
}

pub fn run_mcp_subcommand(ai_socket: Option<PathBuf>, token: Option<&str>) {
    let client = connect_ai(ai_socket, token);
    let bridge = SocketMcpBridge::from_client(client);
    let stdin = io::stdin();
    let stdout = io::stdout();
    if let Err(err) = run_mcp_stdio(bridge, stdin.lock(), stdout.lock()) {
        eprintln!("poisectl mcp: {err}");
        std::process::exit(1);
    }
}
