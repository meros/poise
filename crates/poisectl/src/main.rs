use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use poise_ai::{
    AgentAnnotation, AgentCapabilities, AgentRolePreset, AiClient, AuditOutcome, AuditQueryParams,
    CalloutAccent, CalloutKind, Capability, ClearCalloutsParams, CompileIntentParams,
    CompleteHandoffParams, ConfigFormat, CreateHandoffParams, FocusPolicy, HandoffItem, KeyAction,
    ListHandoffsParams, PaneConstraint, PaneRole, PinnedEdge, PointerAction, RuleAction,
    RuleMatcher, SemanticRule, SetCalloutsParams, SetFocusGuardParams, SetSpotlightParams,
    SocketMcpBridge, SolveLayoutParams, SpatialCallout, StartWalkthroughParams,
    StepWalkthroughParams, TimelineListParams, VirtualPointerButton, WaitForWindowParams,
    WalkthroughDirection, WindowId, WorkflowPlan, base64, run_mcp_stdio,
};
use poise_ipc::{IpcClient, MessageType};
use poise_math::Rect;

fn print_help() {
    println!(
        "poisectl — Sway-compatible IPC, AI control plane, and MCP client for Poise\n\n\
         USAGE:\n  \
           poisectl [-s SOCKET] [-t TYPE] [-r] [PAYLOAD...]\n  \
           poisectl [-s SOCKET] debug dump    Tree, outputs, DRM planes and frame stats\n  \
           poisectl [-s SOCKET] ping          Exit 0 when the compositor answers IPC\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai snapshot\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai capture <window_id> <out.png> [--max-width <px>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai undo\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai redo\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai recipe <name> [--workspace <ws>] [--target-window <id>] [--dry-run]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch [--topics <window,workspace,focus,layout,annotation,layer,mode,input>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai wait-window [--app-id <id>] [--title-contains <str>] [--workspace <ws>] [--annotation-status <st>] [--timeout-ms <ms>] [--include-existing]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workspace create <name> [--owner <owner>] [--width <px>] [--height <px>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workspace destroy <name>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai peek <workspace|off> [--style <pip|split>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai preview [--commands <cmds> | --recipe <name> | --layout <mode>] [--workspace <ws>] [--target-window <id>] [--label <label>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai commit-preview\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai cancel-preview\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token mint --agent <id> [--preset <observer|layout_copilot|sandboxed_runner|supervised_operator|admin>] [--workspaces <w1,w2>] [--caps <list>] [--read-only] [--inject-input] [--require-approval <c1,c2>] [--ttl-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token revoke <token_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai audit [--agent <id>] [--outcome <allowed|denied|dry_run|failed>] [--since-seq <n>] [--limit <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai solve [--workspace <ws>] [--constraints <json> | --pane <id:role[:weight[:edge[:min_w:min_h:aspect]]]> ...] [--gap <px>] [--dry-run] [--preview] [--label <label>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai key <window_id> <key> [--modifiers <ctrl,shift,alt,super>] [--action <tap|press|release>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai type <window_id> <text...>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai click <window_id> <x> <y> [--button <left|right|middle>] [--action <click|double_click|press|release|move>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai scroll <window_id> <x> <y> <dy> [--dx <dx>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workflow run <plan.json|->\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile save <name> [--workspace <ws>] [--description <desc>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile apply <name> [--workspace <ws>] [--dry-run] [--preview]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile delete <name>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai hud [on|off|toggle]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule add [--id <id>] [--app-id <glob>] [--title-contains <str>] [--initial-only] [--workspace <ws>] [--auto-create-agent-workspace] [--floating <true|false>] [--mark <m>] [--badge <b>] [--status <s>] [--owner <o>] [--focus-policy <focus|no_focus|peek>] [--priority <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule remove <id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch-visual <window_id> [--since-hash <hex>] [--min-change-ratio <0..1>] [--timeout-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai config export [--format <json|toml>] [--output <path>] [--include-builtins]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai config import <path|-> [--format <json|toml>] [--replace]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline list [--since-seq <n>] [--actor <actor>] [--limit <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline diff <from_seq> <to_seq>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline mark <label...>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline restore <seq> [--dry-run] [--preview]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline scrub [on|off|toggle] [--seq <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai telemetry\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai do \"<intent>\" [--preview|--dry-run]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai palette [query] [--on|--off]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout set <window_id> <x> <y> <w> <h> [--id <id>] [--kind <highlight|bounding_box|pointer_beacon|callout_card>] [--accent <info|warning|success|urgent>] [--label <text>] [--step <n>] [--expires-ms <ms>] [--replace]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout clear [--window <id>] [--ids <id1,id2>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight on [--window <id> ...] [--region <win:x,y,w,h> ...] [--dim <0..0.95>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight off\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight status\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai walkthrough start <guide.json|->\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai walkthrough next|prev|goto <index>|stop|status\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approvals [--status <pending|approved|rejected|expired>] [--agent <id>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approve <approval_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai reject <approval_id> [--reason <text>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai focus-guard [status | enable | disable] [--cooldown-ms <ms>] [--protect-focused <true|false>] [--protect-workspace <ws> ...]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai describe\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai doctor\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai mcp-config [--token <tok>] [--preset <name>] [--agent <id>] [--workspaces <w1,w2>] [--ttl-ms <ms>] [--server-name <name>] [--bin <path>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff create --workspace <ws> --summary <text> [--to <agent>] [--windows <id1,id2>] [--item <label> ...]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff list [--to <agent>] [--workspace <ws>] [--state <open|claimed|completed|cancelled>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff claim <handoff_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff complete <handoff_id> [--resolution <text>] [--cancel]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] mcp"
    );
}

fn connect_ai(ai_socket: Option<PathBuf>, token: Option<&str>) -> AiClient {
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

fn parse_pane_spec(raw: &str) -> Result<PaneConstraint, String> {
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

fn parse_capabilities_csv(raw: &str) -> Result<AgentCapabilities, String> {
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

fn run_mcp_config_subcommand(ai_socket: Option<PathBuf>, token: Option<&str>, rest: &[String]) {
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

fn run_ai_subcommand(ai_socket: Option<PathBuf>, token: Option<&str>, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        std::process::exit(2);
    };
    let rest = &args[1..];
    if matches!(sub, "mcp-config" | "mcp_config") {
        run_mcp_config_subcommand(ai_socket, token, rest);
        return;
    }
    let socket_label = ai_socket
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| std::env::var("POISE_AI_SOCK").ok());
    let mut client = connect_ai(ai_socket, token);

    match sub {
        "snapshot" => {
            let snap = client.get_desktop().unwrap_or_else(|e| {
                eprintln!("poisectl ai snapshot: {e}");
                std::process::exit(1);
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).unwrap_or_default()
            );
        }
        "capture" => {
            if rest.len() < 2 {
                eprintln!("usage: poisectl ai capture <window_id> <out.png> [--max-width <px>]");
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let out_path = PathBuf::from(&rest[1]);
            let mut max_width: Option<u32> = None;
            let mut idx = 2;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--max-width" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --max-width");
                            std::process::exit(2);
                        };
                        max_width = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --max-width: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for capture: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let cap = client
                .capture_window(window_id, max_width)
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai capture: {e}");
                    std::process::exit(1);
                });
            let png_bytes = base64::decode(&cap.png_base64).unwrap_or_else(|e| {
                eprintln!("poisectl ai capture: invalid base64 PNG: {e}");
                std::process::exit(1);
            });
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&out_path, &png_bytes).unwrap_or_else(|e| {
                eprintln!(
                    "poisectl ai capture: failed to write {}: {e}",
                    out_path.display()
                );
                std::process::exit(1);
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "window_id": cap.window_id,
                    "path": out_path.display().to_string(),
                    "width": cap.width,
                    "height": cap.height,
                    "original_width": cap.original_width,
                    "original_height": cap.original_height,
                    "bytes": png_bytes.len(),
                    "from_frozen_snapshot": cap.from_frozen_snapshot,
                    "dhash64": cap.dhash64,
                    "unchanged": cap.unchanged,
                }))
                .unwrap_or_default()
            );
        }
        "undo" => {
            let res = client.undo().unwrap_or_else(|e| {
                eprintln!("poisectl ai undo: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "redo" => {
            let res = client.redo().unwrap_or_else(|e| {
                eprintln!("poisectl ai redo: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "recipe" => {
            let Some(name) = rest.first() else {
                eprintln!(
                    "usage: poisectl ai recipe <name> [--workspace <ws>] [--target-window <id>] [--dry-run]"
                );
                std::process::exit(2);
            };
            let mut workspace: Option<String> = None;
            let mut target_window: Option<u64> = None;
            let mut dry_run = false;
            let mut idx = 1;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--workspace" => {
                        let Some(ws) = rest.get(idx + 1) else {
                            eprintln!("missing value for --workspace");
                            std::process::exit(2);
                        };
                        workspace = Some(ws.clone());
                        idx += 2;
                    }
                    "--target-window" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --target-window");
                            std::process::exit(2);
                        };
                        target_window = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --target-window: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        idx += 1;
                    }
                    other => {
                        eprintln!("unknown argument for recipe: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client
                .apply_recipe(name, workspace.as_deref(), target_window, dry_run)
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai recipe: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "watch" => {
            let mut topics: Vec<String> = Vec::new();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--topics" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --topics");
                            std::process::exit(2);
                        };
                        for part in raw.split(',') {
                            let t = part.trim();
                            if !t.is_empty() {
                                topics.push(t.to_string());
                            }
                        }
                        idx += 2;
                    }
                    other => {
                        for part in other.split(',') {
                            let t = part.trim();
                            if !t.is_empty() {
                                topics.push(t.to_string());
                            }
                        }
                        idx += 1;
                    }
                }
            }
            let topic_refs: Vec<&str> = topics.iter().map(String::as_str).collect();
            let _ = client.subscribe(&topic_refs).unwrap_or_else(|e| {
                eprintln!("poisectl ai watch: {e}");
                std::process::exit(1);
            });
            let _ = client.set_read_timeout(None);
            let mut stdout = io::stdout();
            loop {
                match client.next_event() {
                    Ok(ev) => {
                        if let Ok(line) = serde_json::to_string(&ev) {
                            let _ = writeln!(stdout, "{line}");
                            let _ = stdout.flush();
                        }
                    }
                    Err(e) => {
                        eprintln!("poisectl ai watch: {e}");
                        break;
                    }
                }
            }
        }
        "wait-window" => {
            let mut params = WaitForWindowParams::default();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--app-id" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --app-id");
                            std::process::exit(2);
                        };
                        params.app_id = Some(v.clone());
                        idx += 2;
                    }
                    "--title-contains" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --title-contains");
                            std::process::exit(2);
                        };
                        params.title_contains = Some(v.clone());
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
                    "--annotation-status" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --annotation-status");
                            std::process::exit(2);
                        };
                        params.annotation_status = Some(v.clone());
                        idx += 2;
                    }
                    "--timeout-ms" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --timeout-ms");
                            std::process::exit(2);
                        };
                        params.timeout_ms = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --timeout-ms: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--include-existing" => {
                        params.include_existing = true;
                        idx += 1;
                    }
                    other => {
                        eprintln!("unknown argument for wait-window: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client.wait_for_window(&params).unwrap_or_else(|e| {
                eprintln!("poisectl ai wait-window: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
            if !res.matched {
                std::process::exit(1);
            }
        }
        "workspace" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!(
                    "usage: poisectl ai workspace <create|destroy> <name> [--owner <owner>] [--width <px>] [--height <px>]"
                );
                std::process::exit(2);
            };
            match action {
                "create" => {
                    let Some(name) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai workspace create <name> [--owner <owner>] [--width <px>] [--height <px>]"
                        );
                        std::process::exit(2);
                    };
                    let mut owner = "agent".to_string();
                    let mut width = 1280.0_f32;
                    let mut height = 720.0_f32;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--owner" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --owner");
                                    std::process::exit(2);
                                };
                                owner = v.clone();
                                idx += 2;
                            }
                            "--width" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --width");
                                    std::process::exit(2);
                                };
                                width = raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --width: {raw}");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            "--height" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --height");
                                    std::process::exit(2);
                                };
                                height = raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --height: {raw}");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for workspace create: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .create_agent_workspace(name, &owner, width, height)
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai workspace create: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "destroy" => {
                    let Some(name) = rest.get(1) else {
                        eprintln!("usage: poisectl ai workspace destroy <name>");
                        std::process::exit(2);
                    };
                    let res = client.destroy_agent_workspace(name).unwrap_or_else(|e| {
                        eprintln!("poisectl ai workspace destroy: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown ai workspace action: {other} (expected create or destroy)");
                    std::process::exit(2);
                }
            }
        }
        "peek" => {
            let Some(target) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai peek <workspace|off> [--style <pip|split>]");
                std::process::exit(2);
            };
            let mut style: Option<String> = None;
            let mut idx = 1;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--style" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --style");
                            std::process::exit(2);
                        };
                        style = Some(v.clone());
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for peek: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let ws_arg = if target.eq_ignore_ascii_case("off")
                || target.eq_ignore_ascii_case("none")
                || target.eq_ignore_ascii_case("clear")
            {
                None
            } else {
                Some(target)
            };
            let res = client
                .peek_workspace(ws_arg, style.as_deref())
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai peek: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "preview" => {
            let mut commands: Option<String> = None;
            let mut recipe: Option<String> = None;
            let mut workspace: Option<String> = None;
            let mut layout: Option<String> = None;
            let mut engine: Option<String> = None;
            let mut target_window: Option<u64> = None;
            let mut label: Option<String> = None;
            let mut positional: Vec<String> = Vec::new();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--commands" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --commands");
                            std::process::exit(2);
                        };
                        commands = Some(v.clone());
                        idx += 2;
                    }
                    "--recipe" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --recipe");
                            std::process::exit(2);
                        };
                        recipe = Some(v.clone());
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
                    "--layout" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --layout");
                            std::process::exit(2);
                        };
                        layout = Some(v.clone());
                        idx += 2;
                    }
                    "--engine" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --engine");
                            std::process::exit(2);
                        };
                        engine = Some(v.clone());
                        idx += 2;
                    }
                    "--target-window" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --target-window");
                            std::process::exit(2);
                        };
                        target_window = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --target-window: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--label" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --label");
                            std::process::exit(2);
                        };
                        label = Some(v.clone());
                        idx += 2;
                    }
                    other => {
                        positional.push(other.to_string());
                        idx += 1;
                    }
                }
            }
            if commands.is_none() && recipe.is_none() && layout.is_none() && engine.is_none() {
                if !positional.is_empty() {
                    commands = Some(positional.join(" "));
                } else {
                    eprintln!(
                        "usage: poisectl ai preview [--commands <cmds> | --recipe <name> | --layout <mode>] [--workspace <ws>] [--target-window <id>] [--label <label>]"
                    );
                    std::process::exit(2);
                }
            }
            let mut params = serde_json::Map::new();
            if let Some(c) = commands {
                params.insert("commands".to_string(), serde_json::json!(c));
            }
            if let Some(r) = recipe {
                params.insert("recipe".to_string(), serde_json::json!(r));
            }
            if let Some(ws) = workspace {
                params.insert("workspace".to_string(), serde_json::json!(ws));
            }
            if let Some(l) = layout {
                params.insert("layout".to_string(), serde_json::json!(l));
            }
            if let Some(e) = engine {
                params.insert("engine".to_string(), serde_json::json!(e));
            }
            if let Some(tw) = target_window {
                params.insert("target_window".to_string(), serde_json::json!(tw));
            }
            if let Some(lbl) = label {
                params.insert("label".to_string(), serde_json::json!(lbl));
            }
            let res = client
                .preview_layout_raw(serde_json::Value::Object(params))
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai preview: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "commit-preview" => {
            let res = client.commit_preview().unwrap_or_else(|e| {
                eprintln!("poisectl ai commit-preview: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "cancel-preview" => {
            let res = client.cancel_preview().unwrap_or_else(|e| {
                eprintln!("poisectl ai cancel-preview: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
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
        "key" => {
            if rest.len() < 2 {
                eprintln!(
                    "usage: poisectl ai key <window_id> <key> [--modifiers <ctrl,shift,alt,super>] [--action <tap|press|release>]"
                );
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let key = &rest[1];
            let mut modifiers: Vec<String> = Vec::new();
            let mut action = KeyAction::Tap;
            let mut idx = 2;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--modifiers" | "--mods" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --modifiers");
                            std::process::exit(2);
                        };
                        for part in raw.split(',') {
                            let m = part.trim();
                            if !m.is_empty() {
                                modifiers.push(m.to_string());
                            }
                        }
                        idx += 2;
                    }
                    "--action" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --action");
                            std::process::exit(2);
                        };
                        action = KeyAction::parse(raw).unwrap_or_else(|e| {
                            eprintln!("poisectl ai key: {e}");
                            std::process::exit(2);
                        });
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for key: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let mod_refs: Vec<&str> = modifiers.iter().map(String::as_str).collect();
            let res = client
                .send_key(window_id, key, &mod_refs, action)
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai key: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "type" => {
            if rest.len() < 2 {
                eprintln!("usage: poisectl ai type <window_id> <text...>");
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let text = rest[1..].join(" ");
            let res = client.type_text(window_id, &text).unwrap_or_else(|e| {
                eprintln!("poisectl ai type: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "click" => {
            if rest.len() < 3 {
                eprintln!(
                    "usage: poisectl ai click <window_id> <x> <y> [--button <left|right|middle>] [--action <click|double_click|press|release|move>]"
                );
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let x: f64 = rest[1].parse().unwrap_or_else(|_| {
                eprintln!("invalid x coordinate: {}", rest[1]);
                std::process::exit(2);
            });
            let y: f64 = rest[2].parse().unwrap_or_else(|_| {
                eprintln!("invalid y coordinate: {}", rest[2]);
                std::process::exit(2);
            });
            let mut button = VirtualPointerButton::Left;
            let mut action = PointerAction::Click;
            let mut idx = 3;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--button" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --button");
                            std::process::exit(2);
                        };
                        button = VirtualPointerButton::parse(raw).unwrap_or_else(|e| {
                            eprintln!("poisectl ai click: {e}");
                            std::process::exit(2);
                        });
                        idx += 2;
                    }
                    "--action" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --action");
                            std::process::exit(2);
                        };
                        action = PointerAction::parse(raw).unwrap_or_else(|e| {
                            eprintln!("poisectl ai click: {e}");
                            std::process::exit(2);
                        });
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for click: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let res = client
                .click_window(window_id, x, y, button, action)
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai click: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "scroll" => {
            if rest.len() < 4 {
                eprintln!("usage: poisectl ai scroll <window_id> <x> <y> <dy> [--dx <dx>]");
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let x: f64 = rest[1].parse().unwrap_or_else(|_| {
                eprintln!("invalid x coordinate: {}", rest[1]);
                std::process::exit(2);
            });
            let y: f64 = rest[2].parse().unwrap_or_else(|_| {
                eprintln!("invalid y coordinate: {}", rest[2]);
                std::process::exit(2);
            });
            let mut dx = 0.0_f64;
            let mut dy: Option<f64> = None;
            let mut idx = 3;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--dx" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --dx");
                            std::process::exit(2);
                        };
                        dx = raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --dx: {raw}");
                            std::process::exit(2);
                        });
                        idx += 2;
                    }
                    "--dy" => {
                        let Some(raw) = rest.get(idx + 1) else {
                            eprintln!("missing value for --dy");
                            std::process::exit(2);
                        };
                        dy = Some(raw.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --dy: {raw}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    other => {
                        if dy.is_none() {
                            dy = Some(other.parse().unwrap_or_else(|_| {
                                eprintln!("invalid dy scroll delta: {other}");
                                std::process::exit(2);
                            }));
                            idx += 1;
                        } else {
                            eprintln!("unknown argument for scroll: {other}");
                            std::process::exit(2);
                        }
                    }
                }
            }
            let Some(dy) = dy else {
                eprintln!("usage: poisectl ai scroll <window_id> <x> <y> <dy> [--dx <dx>]");
                std::process::exit(2);
            };
            let res = client
                .scroll_window(window_id, x, y, dx, dy)
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai scroll: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "workflow" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai workflow run <plan.json|->");
                std::process::exit(2);
            };
            match action {
                "run" => {
                    let Some(path) = rest.get(1) else {
                        eprintln!("usage: poisectl ai workflow run <plan.json|->");
                        std::process::exit(2);
                    };
                    let raw = if path == "-" {
                        let mut s = String::new();
                        io::stdin().read_to_string(&mut s).unwrap_or_else(|e| {
                            eprintln!("poisectl ai workflow run: stdin read failed: {e}");
                            std::process::exit(1);
                        });
                        s
                    } else {
                        std::fs::read_to_string(path).unwrap_or_else(|e| {
                            eprintln!("poisectl ai workflow run: failed to read {path}: {e}");
                            std::process::exit(1);
                        })
                    };
                    let plan: WorkflowPlan = serde_json::from_str(&raw).unwrap_or_else(|e| {
                        eprintln!("poisectl ai workflow run: invalid workflow plan JSON: {e}");
                        std::process::exit(2);
                    });
                    let report = client.run_workflow(&plan).unwrap_or_else(|e| {
                        eprintln!("poisectl ai workflow run: {e}");
                        std::process::exit(1);
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                    if !report.succeeded {
                        std::process::exit(1);
                    }
                }
                other => {
                    eprintln!("unknown workflow subcommand: {other} (expected `run`)");
                    std::process::exit(2);
                }
            }
        }
        "profile" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai profile <list|save|apply|delete> ...");
                std::process::exit(2);
            };
            match action {
                "list" => {
                    let res = client.list_profiles().unwrap_or_else(|e| {
                        eprintln!("poisectl ai profile list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "save" => {
                    let Some(name) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai profile save <name> [--workspace <ws>] [--description <desc>]"
                        );
                        std::process::exit(2);
                    };
                    let mut workspace: Option<String> = None;
                    let mut description: Option<String> = None;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--workspace" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspace");
                                    std::process::exit(2);
                                };
                                workspace = Some(v.clone());
                                idx += 2;
                            }
                            "--description" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --description");
                                    std::process::exit(2);
                                };
                                description = Some(v.clone());
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for profile save: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .save_profile(name, description.as_deref(), workspace.as_deref())
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai profile save: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "apply" => {
                    let Some(name) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai profile apply <name> [--workspace <ws>] [--dry-run] [--preview]"
                        );
                        std::process::exit(2);
                    };
                    let mut workspace: Option<String> = None;
                    let mut dry_run = false;
                    let mut preview = false;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--workspace" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspace");
                                    std::process::exit(2);
                                };
                                workspace = Some(v.clone());
                                idx += 2;
                            }
                            "--dry-run" => {
                                dry_run = true;
                                idx += 1;
                            }
                            "--preview" => {
                                preview = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for profile apply: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .apply_profile(name, workspace.as_deref(), dry_run, preview)
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai profile apply: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "delete" => {
                    let Some(name) = rest.get(1) else {
                        eprintln!("usage: poisectl ai profile delete <name>");
                        std::process::exit(2);
                    };
                    let res = client.delete_profile(name).unwrap_or_else(|e| {
                        eprintln!("poisectl ai profile delete: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!(
                        "unknown profile subcommand: {other} (expected list, save, apply, or delete)"
                    );
                    std::process::exit(2);
                }
            }
        }
        "hud" => {
            let enabled = match rest.first().map(String::as_str) {
                None | Some("toggle") => None,
                Some("on" | "show" | "enable" | "true") => Some(true),
                Some("off" | "hide" | "disable" | "false") => Some(false),
                Some(other) => {
                    eprintln!("unknown argument for hud: {other} (expected on, off, or toggle)");
                    std::process::exit(2);
                }
            };
            let res = client.toggle_agent_hud(enabled).unwrap_or_else(|e| {
                eprintln!("poisectl ai hud: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "rule" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai rule <add|remove|list> ...");
                std::process::exit(2);
            };
            match action {
                "list" => {
                    let res = client.list_rules().unwrap_or_else(|e| {
                        eprintln!("poisectl ai rule list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "remove" => {
                    let Some(id) = rest.get(1) else {
                        eprintln!("usage: poisectl ai rule remove <id>");
                        std::process::exit(2);
                    };
                    let res = client.remove_rule(id).unwrap_or_else(|e| {
                        eprintln!("poisectl ai rule remove: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "add" => {
                    let mut id: Option<String> = None;
                    let mut description: Option<String> = None;
                    let mut app_id_glob: Option<String> = None;
                    let mut title_contains: Option<String> = None;
                    let mut initial_only = false;
                    let mut assign_workspace: Option<String> = None;
                    let mut auto_create_agent_workspace = false;
                    let mut floating: Option<bool> = None;
                    let mut mark: Option<String> = None;
                    let mut badge: Option<String> = None;
                    let mut status: Option<String> = None;
                    let mut owner: Option<String> = None;
                    let mut focus_policy = FocusPolicy::Focus;
                    let mut priority: i32 = 0;

                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--id" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --id");
                                    std::process::exit(2);
                                };
                                id = Some(v.clone());
                                idx += 2;
                            }
                            "--description" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --description");
                                    std::process::exit(2);
                                };
                                description = Some(v.clone());
                                idx += 2;
                            }
                            "--app-id" | "--app-id-glob" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --app-id");
                                    std::process::exit(2);
                                };
                                app_id_glob = Some(v.clone());
                                idx += 2;
                            }
                            "--title-contains" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --title-contains");
                                    std::process::exit(2);
                                };
                                title_contains = Some(v.clone());
                                idx += 2;
                            }
                            "--initial-only" => {
                                initial_only = true;
                                idx += 1;
                            }
                            "--workspace" | "--assign-workspace" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --workspace");
                                    std::process::exit(2);
                                };
                                assign_workspace = Some(v.clone());
                                idx += 2;
                            }
                            "--auto-create-agent-workspace" => {
                                auto_create_agent_workspace = true;
                                idx += 1;
                            }
                            "--floating" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --floating");
                                    std::process::exit(2);
                                };
                                floating = Some(v.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --floating boolean: {v}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--mark" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --mark");
                                    std::process::exit(2);
                                };
                                mark = Some(v.clone());
                                idx += 2;
                            }
                            "--badge" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --badge");
                                    std::process::exit(2);
                                };
                                badge = Some(v.clone());
                                idx += 2;
                            }
                            "--status" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --status");
                                    std::process::exit(2);
                                };
                                status = Some(v.clone());
                                idx += 2;
                            }
                            "--owner" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --owner");
                                    std::process::exit(2);
                                };
                                owner = Some(v.clone());
                                idx += 2;
                            }
                            "--focus-policy" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --focus-policy");
                                    std::process::exit(2);
                                };
                                focus_policy = FocusPolicy::parse(v).unwrap_or_else(|| {
                                    eprintln!(
                                        "invalid --focus-policy `{v}` (expected focus, no_focus, or peek)"
                                    );
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            "--priority" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --priority");
                                    std::process::exit(2);
                                };
                                priority = v.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --priority: {v}");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for rule add: {other}");
                                std::process::exit(2);
                            }
                        }
                    }

                    let annotation = if badge.is_some() || status.is_some() || owner.is_some() {
                        Some(AgentAnnotation {
                            badge,
                            status,
                            owner,
                            tags: BTreeMap::new(),
                        })
                    } else {
                        None
                    };
                    let rule = SemanticRule {
                        id: id.unwrap_or_default(),
                        description,
                        matcher: RuleMatcher {
                            app_id_glob,
                            title_contains,
                            initial_only,
                        },
                        action: RuleAction {
                            assign_workspace,
                            auto_create_agent_workspace,
                            floating,
                            mark,
                            annotation,
                            focus_policy,
                        },
                        priority,
                    };
                    let res = client.add_rule(&rule).unwrap_or_else(|e| {
                        eprintln!("poisectl ai rule add: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown rule subcommand: {other} (expected add, remove, or list)");
                    std::process::exit(2);
                }
            }
        }
        "watch-visual" => {
            let Some(raw_win) = rest.first() else {
                eprintln!(
                    "usage: poisectl ai watch-visual <window_id> [--since-hash <hex>] [--min-change-ratio <0..1>] [--timeout-ms <ms>]"
                );
                std::process::exit(2);
            };
            let window_id: u64 = raw_win.parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {raw_win}");
                std::process::exit(2);
            });
            let mut since_hash: Option<String> = None;
            let mut min_change_ratio: Option<f32> = None;
            let mut timeout_ms: Option<u64> = None;
            let mut idx = 1;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--since-hash" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --since-hash");
                            std::process::exit(2);
                        };
                        since_hash = Some(v.clone());
                        idx += 2;
                    }
                    "--min-change-ratio" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --min-change-ratio");
                            std::process::exit(2);
                        };
                        min_change_ratio = Some(v.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --min-change-ratio: {v}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    "--timeout-ms" => {
                        let Some(v) = rest.get(idx + 1) else {
                            eprintln!("missing value for --timeout-ms");
                            std::process::exit(2);
                        };
                        timeout_ms = Some(v.parse().unwrap_or_else(|_| {
                            eprintln!("invalid --timeout-ms: {v}");
                            std::process::exit(2);
                        }));
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for watch-visual: {other}");
                        std::process::exit(2);
                    }
                }
            }
            if let Some(ms) = timeout_ms {
                let _ =
                    client.set_read_timeout(Some(Duration::from_millis(ms.saturating_add(5_000))));
            }
            let res = client
                .wait_for_visual_change(
                    window_id,
                    since_hash.as_deref(),
                    min_change_ratio,
                    timeout_ms,
                )
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai watch-visual: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "config" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai config <export|import> ...");
                std::process::exit(2);
            };
            match action {
                "export" => {
                    let mut format = ConfigFormat::Json;
                    let mut output: Option<PathBuf> = None;
                    let mut include_builtins = false;
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--format" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --format");
                                    std::process::exit(2);
                                };
                                format = ConfigFormat::parse(v).unwrap_or_else(|| {
                                    eprintln!("invalid --format `{v}` (expected json or toml)");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            "--output" | "-o" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --output");
                                    std::process::exit(2);
                                };
                                output = Some(PathBuf::from(v));
                                idx += 2;
                            }
                            "--include-builtins" => {
                                include_builtins = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for config export: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .export_config(format, include_builtins)
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai config export: {e}");
                            std::process::exit(1);
                        });
                    if let Some(out_path) = output {
                        if let Some(parent) = out_path.parent()
                            && !parent.as_os_str().is_empty()
                        {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        std::fs::write(&out_path, &res.encoded).unwrap_or_else(|e| {
                            eprintln!(
                                "poisectl ai config export: failed to write {}: {e}",
                                out_path.display()
                            );
                            std::process::exit(1);
                        });
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "path": out_path.display().to_string(),
                                "format": res.format,
                                "profile_count": res.profile_count,
                                "rule_count": res.rule_count,
                            }))
                            .unwrap_or_default()
                        );
                    } else {
                        println!("{}", res.encoded);
                    }
                }
                "import" => {
                    let Some(source) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai config import <path|-> [--format <json|toml>] [--replace]"
                        );
                        std::process::exit(2);
                    };
                    let mut format: Option<ConfigFormat> = None;
                    let mut replace = false;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--format" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --format");
                                    std::process::exit(2);
                                };
                                format = Some(ConfigFormat::parse(v).unwrap_or_else(|| {
                                    eprintln!("invalid --format `{v}` (expected json or toml)");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--replace" => {
                                replace = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for config import: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let raw = if source == "-" {
                        let mut buf = String::new();
                        io::stdin().read_to_string(&mut buf).unwrap_or_else(|e| {
                            eprintln!("poisectl ai config import: failed to read stdin: {e}");
                            std::process::exit(1);
                        });
                        buf
                    } else {
                        std::fs::read_to_string(source).unwrap_or_else(|e| {
                            eprintln!("poisectl ai config import: failed to read {source}: {e}");
                            std::process::exit(1);
                        })
                    };
                    let res = client
                        .import_config_text(&raw, format, replace)
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai config import: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown config subcommand: {other} (expected export or import)");
                    std::process::exit(2);
                }
            }
        }
        "timeline" => {
            let Some(action) = rest.first().map(String::as_str) else {
                eprintln!("usage: poisectl ai timeline <list|diff|mark|restore|scrub> ...");
                std::process::exit(2);
            };
            match action {
                "list" => {
                    let mut params = TimelineListParams::default();
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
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
                            "--actor" => {
                                let Some(v) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --actor");
                                    std::process::exit(2);
                                };
                                params.actor = Some(v.clone());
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
                                eprintln!("unknown argument for timeline list: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client.timeline_list(&params).unwrap_or_else(|e| {
                        eprintln!("poisectl ai timeline list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "diff" => {
                    if rest.len() != 3 {
                        eprintln!("usage: poisectl ai timeline diff <from_seq> <to_seq>");
                        std::process::exit(2);
                    }
                    let from_seq: u64 = rest[1].parse().unwrap_or_else(|_| {
                        eprintln!("invalid from_seq: {}", rest[1]);
                        std::process::exit(2);
                    });
                    let to_seq: u64 = rest[2].parse().unwrap_or_else(|_| {
                        eprintln!("invalid to_seq: {}", rest[2]);
                        std::process::exit(2);
                    });
                    let res = client.timeline_diff(from_seq, to_seq).unwrap_or_else(|e| {
                        eprintln!("poisectl ai timeline diff: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "mark" => {
                    if rest.len() < 2 {
                        eprintln!("usage: poisectl ai timeline mark <label...>");
                        std::process::exit(2);
                    }
                    let label = rest[1..].join(" ");
                    let res = client.timeline_mark(&label).unwrap_or_else(|e| {
                        eprintln!("poisectl ai timeline mark: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "restore" => {
                    let Some(raw_seq) = rest.get(1) else {
                        eprintln!(
                            "usage: poisectl ai timeline restore <seq> [--dry-run] [--preview]"
                        );
                        std::process::exit(2);
                    };
                    let seq: u64 = raw_seq.parse().unwrap_or_else(|_| {
                        eprintln!("invalid seq: {raw_seq}");
                        std::process::exit(2);
                    });
                    let mut dry_run = false;
                    let mut preview = false;
                    let mut idx = 2;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "--dry-run" => {
                                dry_run = true;
                                idx += 1;
                            }
                            "--preview" => {
                                preview = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for timeline restore: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .timeline_restore(seq, dry_run, preview)
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai timeline restore: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "scrub" => {
                    let mut enabled: Option<bool> = None;
                    let mut seq: Option<u64> = None;
                    let mut idx = 1;
                    while idx < rest.len() {
                        match rest[idx].as_str() {
                            "on" | "enable" | "true" => {
                                enabled = Some(true);
                                idx += 1;
                            }
                            "off" | "disable" | "false" => {
                                enabled = Some(false);
                                idx += 1;
                            }
                            "toggle" => {
                                enabled = None;
                                idx += 1;
                            }
                            "--seq" => {
                                let Some(raw) = rest.get(idx + 1) else {
                                    eprintln!("missing value for --seq");
                                    std::process::exit(2);
                                };
                                seq = Some(raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --seq: {raw}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for timeline scrub: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client.scrub_timeline(enabled, seq).unwrap_or_else(|e| {
                        eprintln!("poisectl ai timeline scrub: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!(
                        "unknown timeline subcommand: {other} (expected list, diff, mark, restore, or scrub)"
                    );
                    std::process::exit(2);
                }
            }
        }
        "telemetry" => {
            let res = client.get_telemetry().unwrap_or_else(|e| {
                eprintln!("poisectl ai telemetry: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "do" | "intent" => {
            let mut dry_run = false;
            let mut preview = false;
            let mut words: Vec<String> = Vec::new();
            for arg in rest {
                match arg.as_str() {
                    "--dry-run" => dry_run = true,
                    "--preview" => preview = true,
                    _ => words.push(arg.clone()),
                }
            }
            if words.is_empty() {
                eprintln!("usage: poisectl ai do \"<intent>\" [--preview|--dry-run]");
                std::process::exit(2);
            }
            let text = words.join(" ");
            let params = CompileIntentParams {
                text,
                dry_run,
                preview,
                execute: Some(!dry_run && !preview),
            };
            let res = client.compile_intent(&params).unwrap_or_else(|e| {
                eprintln!("poisectl ai do: {e}");
                std::process::exit(1);
            });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "palette" => {
            let mut enabled: Option<bool> = None;
            let mut query_parts: Vec<String> = Vec::new();
            for arg in rest {
                match arg.as_str() {
                    "--on" | "on" | "enable" => enabled = Some(true),
                    "--off" | "off" | "disable" => enabled = Some(false),
                    "--toggle" | "toggle" => enabled = None,
                    _ => query_parts.push(arg.clone()),
                }
            }
            let initial_query = if query_parts.is_empty() {
                None
            } else {
                Some(query_parts.join(" "))
            };
            let res = client
                .toggle_command_palette(enabled, initial_query.as_deref())
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai palette: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "callout" | "callouts" => {
            let sub_cmd = rest.first().map(String::as_str).unwrap_or("list");
            let sub_rest = if rest.is_empty() { &[] } else { &rest[1..] };
            match sub_cmd {
                "list" => {
                    let res = client.list_overlays().unwrap_or_else(|e| {
                        eprintln!("poisectl ai callout list: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "clear" => {
                    let mut window_id: Option<WindowId> = None;
                    let mut ids: Option<Vec<String>> = None;
                    let mut idx = 0;
                    while idx < sub_rest.len() {
                        match sub_rest[idx].as_str() {
                            "--window" => {
                                let Some(raw) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --window");
                                    std::process::exit(2);
                                };
                                let id: u64 = raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --window: {raw}");
                                    std::process::exit(2);
                                });
                                window_id = Some(WindowId(id));
                                idx += 2;
                            }
                            "--ids" => {
                                let Some(raw) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --ids");
                                    std::process::exit(2);
                                };
                                ids = Some(
                                    raw.split(',')
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect(),
                                );
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for callout clear: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .clear_callouts(&ClearCalloutsParams { window_id, ids })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai callout clear: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "set" => {
                    if sub_rest.len() < 5 {
                        eprintln!(
                            "usage: poisectl ai callout set <window_id> <x> <y> <w> <h> [--id <id>] [--kind <highlight|bounding_box|pointer_beacon|callout_card>] [--accent <info|warning|success|urgent>] [--label <text>] [--step <n>] [--expires-ms <ms>] [--replace]"
                        );
                        std::process::exit(2);
                    }
                    let win_id: u64 = sub_rest[0].parse().unwrap_or_else(|_| {
                        eprintln!("invalid window_id: {}", sub_rest[0]);
                        std::process::exit(2);
                    });
                    let x: f32 = sub_rest[1].parse().unwrap_or_else(|_| {
                        eprintln!("invalid x: {}", sub_rest[1]);
                        std::process::exit(2);
                    });
                    let y: f32 = sub_rest[2].parse().unwrap_or_else(|_| {
                        eprintln!("invalid y: {}", sub_rest[2]);
                        std::process::exit(2);
                    });
                    let w: f32 = sub_rest[3].parse().unwrap_or_else(|_| {
                        eprintln!("invalid w: {}", sub_rest[3]);
                        std::process::exit(2);
                    });
                    let h: f32 = sub_rest[4].parse().unwrap_or_else(|_| {
                        eprintln!("invalid h: {}", sub_rest[4]);
                        std::process::exit(2);
                    });
                    let mut id = format!("callout-{win_id}");
                    let mut kind = CalloutKind::BoundingBox;
                    let mut accent = CalloutAccent::Info;
                    let mut label: Option<String> = None;
                    let mut step_index: Option<usize> = None;
                    let mut expires_at_ms: Option<u64> = None;
                    let mut replace = false;
                    let mut idx = 5;
                    while idx < sub_rest.len() {
                        match sub_rest[idx].as_str() {
                            "--id" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --id");
                                    std::process::exit(2);
                                };
                                id = v.clone();
                                idx += 2;
                            }
                            "--kind" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --kind");
                                    std::process::exit(2);
                                };
                                kind = CalloutKind::parse(v).unwrap_or_else(|| {
                                    eprintln!("invalid --kind: {v}");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            "--accent" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --accent");
                                    std::process::exit(2);
                                };
                                accent = CalloutAccent::parse(v).unwrap_or_else(|| {
                                    eprintln!("invalid --accent: {v}");
                                    std::process::exit(2);
                                });
                                idx += 2;
                            }
                            "--label" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --label");
                                    std::process::exit(2);
                                };
                                label = Some(v.clone());
                                idx += 2;
                            }
                            "--step" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --step");
                                    std::process::exit(2);
                                };
                                step_index = Some(v.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --step: {v}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--expires-ms" => {
                                let Some(v) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --expires-ms");
                                    std::process::exit(2);
                                };
                                expires_at_ms = Some(v.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --expires-ms: {v}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--replace" => {
                                replace = true;
                                idx += 1;
                            }
                            other => {
                                eprintln!("unknown argument for callout set: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let params = SetCalloutsParams {
                        callouts: vec![SpatialCallout {
                            id,
                            window_id: WindowId(win_id),
                            region: Rect::new(x, y, w, h),
                            kind,
                            accent,
                            label,
                            step_index,
                            expires_at_ms,
                        }],
                        replace,
                    };
                    let res = client.set_callouts(&params).unwrap_or_else(|e| {
                        eprintln!("poisectl ai callout set: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown callout subcommand `{other}` (expected set|clear|list)");
                    std::process::exit(2);
                }
            }
        }
        "spotlight" => {
            let sub_cmd = rest.first().map(String::as_str).unwrap_or("status");
            let sub_rest = if rest.is_empty() { &[] } else { &rest[1..] };
            match sub_cmd {
                "status" | "list" => {
                    let res = client.list_overlays().unwrap_or_else(|e| {
                        eprintln!("poisectl ai spotlight status: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "off" | "clear" | "disable" => {
                    let res = client
                        .set_spotlight(&SetSpotlightParams {
                            enabled: false,
                            dim_opacity: None,
                            focus_windows: Some(Vec::new()),
                            focus_regions: Some(Vec::new()),
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai spotlight off: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "on" | "enable" => {
                    let mut dim_opacity: Option<f32> = None;
                    let mut focus_windows: Vec<WindowId> = Vec::new();
                    let mut focus_regions: Vec<(WindowId, Rect)> = Vec::new();
                    let mut idx = 0;
                    while idx < sub_rest.len() {
                        match sub_rest[idx].as_str() {
                            "--window" => {
                                let Some(raw) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --window");
                                    std::process::exit(2);
                                };
                                for part in raw.split(',') {
                                    let wid: u64 = part.trim().parse().unwrap_or_else(|_| {
                                        eprintln!("invalid --window: {part}");
                                        std::process::exit(2);
                                    });
                                    focus_windows.push(WindowId(wid));
                                }
                                idx += 2;
                            }
                            "--dim" | "--opacity" => {
                                let Some(raw) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --dim");
                                    std::process::exit(2);
                                };
                                dim_opacity = Some(raw.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid --dim: {raw}");
                                    std::process::exit(2);
                                }));
                                idx += 2;
                            }
                            "--region" => {
                                let Some(raw) = sub_rest.get(idx + 1) else {
                                    eprintln!("missing value for --region (expected win:x,y,w,h)");
                                    std::process::exit(2);
                                };
                                let Some((wpart, rpart)) = raw.split_once(':') else {
                                    eprintln!("invalid --region `{raw}` (expected win:x,y,w,h)");
                                    std::process::exit(2);
                                };
                                let wid: u64 = wpart.parse().unwrap_or_else(|_| {
                                    eprintln!("invalid window id in --region `{raw}`");
                                    std::process::exit(2);
                                });
                                let coords: Vec<f32> = rpart
                                    .split(',')
                                    .filter_map(|s| s.trim().parse::<f32>().ok())
                                    .collect();
                                if coords.len() != 4 {
                                    eprintln!(
                                        "invalid rect in --region `{raw}` (expected x,y,w,h)"
                                    );
                                    std::process::exit(2);
                                }
                                focus_regions.push((
                                    WindowId(wid),
                                    Rect::new(coords[0], coords[1], coords[2], coords[3]),
                                ));
                                idx += 2;
                            }
                            other => {
                                eprintln!("unknown argument for spotlight on: {other}");
                                std::process::exit(2);
                            }
                        }
                    }
                    let res = client
                        .set_spotlight(&SetSpotlightParams {
                            enabled: true,
                            dim_opacity,
                            focus_windows: Some(focus_windows),
                            focus_regions: Some(focus_regions),
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai spotlight on: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!("unknown spotlight subcommand `{other}` (expected on|off|status)");
                    std::process::exit(2);
                }
            }
        }
        "walkthrough" => {
            let sub_cmd = rest.first().map(String::as_str).unwrap_or("status");
            let sub_rest = if rest.is_empty() { &[] } else { &rest[1..] };
            match sub_cmd {
                "status" => {
                    let res = client.list_overlays().unwrap_or_else(|e| {
                        eprintln!("poisectl ai walkthrough status: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "start" => {
                    let Some(path) = sub_rest.first() else {
                        eprintln!("usage: poisectl ai walkthrough start <guide.json|->");
                        std::process::exit(2);
                    };
                    let raw = if path == "-" {
                        let mut buf = String::new();
                        io::stdin().read_to_string(&mut buf).unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough start: stdin read failed: {e}");
                            std::process::exit(1);
                        });
                        buf
                    } else {
                        std::fs::read_to_string(path).unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough start: failed to read {path}: {e}");
                            std::process::exit(1);
                        })
                    };
                    let params: StartWalkthroughParams =
                        serde_json::from_str(&raw).unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough start: invalid JSON: {e}");
                            std::process::exit(2);
                        });
                    let res = client.start_walkthrough(&params).unwrap_or_else(|e| {
                        eprintln!("poisectl ai walkthrough start: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "next" => {
                    let res = client
                        .step_walkthrough(&StepWalkthroughParams {
                            direction: WalkthroughDirection::Next,
                            index: None,
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough next: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "prev" => {
                    let res = client
                        .step_walkthrough(&StepWalkthroughParams {
                            direction: WalkthroughDirection::Prev,
                            index: None,
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough prev: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "goto" => {
                    let Some(raw) = sub_rest.first() else {
                        eprintln!("usage: poisectl ai walkthrough goto <index>");
                        std::process::exit(2);
                    };
                    let idx: usize = raw.parse().unwrap_or_else(|_| {
                        eprintln!("invalid step index: {raw}");
                        std::process::exit(2);
                    });
                    let res = client
                        .step_walkthrough(&StepWalkthroughParams {
                            direction: WalkthroughDirection::Goto,
                            index: Some(idx),
                        })
                        .unwrap_or_else(|e| {
                            eprintln!("poisectl ai walkthrough goto: {e}");
                            std::process::exit(1);
                        });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                "stop" => {
                    let res = client.stop_walkthrough().unwrap_or_else(|e| {
                        eprintln!("poisectl ai walkthrough stop: {e}");
                        std::process::exit(1);
                    });
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                }
                other => {
                    eprintln!(
                        "unknown walkthrough subcommand `{other}` (expected start|next|prev|goto|stop|status)"
                    );
                    std::process::exit(2);
                }
            }
        }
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
        other => {
            eprintln!("unknown ai subcommand: {other}");
            print_help();
            std::process::exit(2);
        }
    }
}

fn run_mcp_subcommand(ai_socket: Option<PathBuf>, token: Option<&str>) {
    let client = connect_ai(ai_socket, token);
    let bridge = SocketMcpBridge::from_client(client);
    let stdin = io::stdin();
    let stdout = io::stdout();
    if let Err(err) = run_mcp_stdio(bridge, stdin.lock(), stdout.lock()) {
        eprintln!("poisectl mcp: {err}");
        std::process::exit(1);
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();

    // Check for `--ai-socket <path>` / `--token <tok>` prefix followed by `ai ...` or `mcp`.
    let mut ai_socket: Option<PathBuf> = None;
    let mut ai_token: Option<String> = None;
    let mut idx = 0;
    loop {
        match raw_args.get(idx).map(String::as_str) {
            Some("--ai-socket") => {
                let Some(p) = raw_args.get(idx + 1) else {
                    eprintln!("missing argument for --ai-socket");
                    std::process::exit(2);
                };
                ai_socket = Some(PathBuf::from(p));
                idx += 2;
            }
            Some("--token") => {
                let Some(t) = raw_args.get(idx + 1) else {
                    eprintln!("missing argument for --token");
                    std::process::exit(2);
                };
                ai_token = Some(t.clone());
                idx += 2;
            }
            _ => break,
        }
    }

    match raw_args.get(idx).map(String::as_str) {
        Some("ai") => {
            run_ai_subcommand(ai_socket, ai_token.as_deref(), &raw_args[idx + 1..]);
            return;
        }
        Some("mcp") => {
            run_mcp_subcommand(ai_socket, ai_token.as_deref());
            return;
        }
        _ => {}
    }

    let mut socket: Option<PathBuf> = None;
    let mut msg_type = MessageType::RunCommand;
    let mut raw = false;
    let mut payload_parts: Vec<String> = Vec::new();

    let mut args = raw_args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--socket" => {
                socket = args.next().map(PathBuf::from);
            }
            "-t" | "--type" => {
                let Some(t) = args.next() else {
                    eprintln!("missing argument for --type");
                    std::process::exit(2);
                };
                msg_type = match t.to_ascii_lowercase().as_str() {
                    "command" | "run_command" => MessageType::RunCommand,
                    "get_workspaces" => MessageType::GetWorkspaces,
                    "get_outputs" => MessageType::GetOutputs,
                    "get_tree" => MessageType::GetTree,
                    "get_marks" => MessageType::GetMarks,
                    "get_version" => MessageType::GetVersion,
                    "get_binding_modes" => MessageType::GetBindingModes,
                    "get_binding_state" => MessageType::GetBindingState,
                    "get_inputs" => MessageType::GetInputs,
                    "get_seats" => MessageType::GetSeats,
                    "get_config" => MessageType::GetConfig,
                    "subscribe" => MessageType::Subscribe,
                    "send_tick" => MessageType::SendTick,
                    other => {
                        eprintln!("unknown IPC message type: {other}");
                        std::process::exit(2);
                    }
                };
            }
            "-r" | "--raw" => raw = true,
            "-h" | "--help" => {
                print_help();
                return;
            }
            other => payload_parts.push(other.to_string()),
        }
    }

    let mut client = match socket {
        Some(path) => IpcClient::connect(path),
        None => IpcClient::connect_env(),
    }
    .unwrap_or_else(|e| {
        eprintln!("poisectl: {e}");
        std::process::exit(1);
    });

    let words: Vec<&str> = payload_parts.iter().map(String::as_str).collect();
    let (msg_type, payload, ping) = match (msg_type, words.as_slice()) {
        (MessageType::RunCommand, ["debug", "dump"]) => (
            MessageType::RunCommand,
            "poise_debug_dump".to_string(),
            false,
        ),
        (MessageType::RunCommand, ["ping"]) => (MessageType::GetVersion, String::new(), true),
        (ty, _) => (ty, payload_parts.join(" "), false),
    };
    let reply = client
        .send(msg_type, payload.as_bytes())
        .unwrap_or_else(|e| {
            eprintln!("poisectl: {e}");
            std::process::exit(1);
        });

    if ping {
        println!("pong");
        return;
    }
    let text = reply.payload_str().unwrap_or("");
    if raw {
        println!("{text}");
    } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
        println!(
            "{}",
            serde_json::to_string_pretty(&val).unwrap_or_else(|_| text.to_string())
        );
    } else {
        println!("{text}");
    }
}
