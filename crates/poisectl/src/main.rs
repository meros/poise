use std::io::{self, Write};
use std::path::PathBuf;

use poise_ai::{AiClient, SocketMcpBridge, WaitForWindowParams, base64, run_mcp_stdio};
use poise_ipc::{IpcClient, MessageType};

fn print_help() {
    println!(
        "poisectl — Sway-compatible IPC, AI control plane, and MCP client for Poise\n\n\
         USAGE:\n  \
           poisectl [-s SOCKET] [-t TYPE] [-r] [PAYLOAD...]\n  \
           poisectl [--ai-socket PATH] ai snapshot\n  \
           poisectl [--ai-socket PATH] ai capture <window_id> <out.png> [--max-width <px>]\n  \
           poisectl [--ai-socket PATH] ai undo\n  \
           poisectl [--ai-socket PATH] ai redo\n  \
           poisectl [--ai-socket PATH] ai recipe <name> [--workspace <ws>] [--target-window <id>] [--dry-run]\n  \
           poisectl [--ai-socket PATH] ai watch [--topics <window,workspace,focus,layout,annotation,layer,mode>]\n  \
           poisectl [--ai-socket PATH] ai wait-window [--app-id <id>] [--title-contains <str>] [--workspace <ws>] [--annotation-status <st>] [--timeout-ms <ms>] [--include-existing]\n  \
           poisectl [--ai-socket PATH] ai workspace create <name> [--owner <owner>] [--width <px>] [--height <px>]\n  \
           poisectl [--ai-socket PATH] ai workspace destroy <name>\n  \
           poisectl [--ai-socket PATH] ai peek <workspace|off> [--style <pip|split>]\n  \
           poisectl [--ai-socket PATH] ai preview [--commands <cmds> | --recipe <name> | --layout <mode>] [--workspace <ws>] [--target-window <id>] [--label <label>]\n  \
           poisectl [--ai-socket PATH] ai commit-preview\n  \
           poisectl [--ai-socket PATH] ai cancel-preview\n  \
           poisectl [--ai-socket PATH] mcp"
    );
}

fn connect_ai(ai_socket: Option<PathBuf>) -> AiClient {
    match ai_socket {
        Some(path) => AiClient::connect(path),
        None => AiClient::connect_env(),
    }
    .unwrap_or_else(|e| {
        eprintln!("poisectl ai: {e}");
        std::process::exit(1);
    })
}

fn run_ai_subcommand(ai_socket: Option<PathBuf>, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        std::process::exit(2);
    };
    let rest = &args[1..];
    let mut client = connect_ai(ai_socket);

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
        other => {
            eprintln!("unknown ai subcommand: {other}");
            print_help();
            std::process::exit(2);
        }
    }
}

fn run_mcp_subcommand(ai_socket: Option<PathBuf>) {
    let client = connect_ai(ai_socket);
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

    // Check for `--ai-socket <path>` prefix followed by `ai ...` or `mcp`.
    let mut ai_socket: Option<PathBuf> = None;
    let mut idx = 0;
    if raw_args.get(idx).map(String::as_str) == Some("--ai-socket") {
        let Some(p) = raw_args.get(idx + 1) else {
            eprintln!("missing argument for --ai-socket");
            std::process::exit(2);
        };
        ai_socket = Some(PathBuf::from(p));
        idx += 2;
    }

    match raw_args.get(idx).map(String::as_str) {
        Some("ai") => {
            run_ai_subcommand(ai_socket, &raw_args[idx + 1..]);
            return;
        }
        Some("mcp") => {
            run_mcp_subcommand(ai_socket);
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

    let payload = payload_parts.join(" ");
    let reply = client
        .send(msg_type, payload.as_bytes())
        .unwrap_or_else(|e| {
            eprintln!("poisectl: {e}");
            std::process::exit(1);
        });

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
