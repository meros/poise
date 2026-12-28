//! Sway-compatible `SWAYSOCK` IPC subcommands (`poisectl [-s] [-t] [-r] ...`, `debug dump`, `debug gpu-memory`, `ping`).

use std::path::PathBuf;

use poise_ipc::{IpcClient, MessageType};

use super::print_help;

pub fn run_sway_ipc(raw_args: Vec<String>) {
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
            // Options come before the command, which may have words like these of its own.
            "-V" | "-v" | "--version" if payload_parts.is_empty() => {
                println!("poisectl {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--" if payload_parts.is_empty() => payload_parts.extend(args.by_ref()),
            other if other.starts_with('-') && payload_parts.is_empty() => {
                eprintln!("poisectl: unknown option: {other} (see poisectl --help)");
                std::process::exit(2);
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
    // `debug gpu-memory` is the `backend.gpu_memory` part of the dump.
    let gpu_memory = words.as_slice() == ["debug", "gpu-memory"];
    let (msg_type, payload, ping) = match (msg_type, words.as_slice()) {
        (MessageType::RunCommand, ["debug", "gpu-memory"]) => {
            (MessageType::PoiseInspect, "dump".to_string(), false)
        }
        (MessageType::RunCommand, ["debug", what]) => {
            (MessageType::PoiseInspect, (*what).to_string(), false)
        }
        (MessageType::RunCommand, ["shortcuts"]) => {
            (MessageType::PoiseInspect, "shortcuts".to_string(), false)
        }
        (MessageType::RunCommand, ["ping"]) => (MessageType::GetVersion, String::new(), true),
        (ty, _) => (ty, payload_parts.join(" "), false),
    };
    let reply = match msg_type {
        MessageType::PoiseInspect => client.inspect(&payload),
        _ => client
            .send(msg_type, payload.as_bytes())
            .map(|reply| reply.payload_str().unwrap_or("").to_string()),
    };
    let reply = reply.unwrap_or_else(|e| {
        eprintln!("poisectl: {e}");
        std::process::exit(1);
    });

    if ping {
        println!("pong");
        return;
    }
    let text = reply.as_str();
    if gpu_memory {
        let dump = serde_json::from_str::<serde_json::Value>(text).unwrap_or_default();
        let memory = &dump["backend"]["gpu_memory"];
        println!(
            "{}",
            serde_json::to_string_pretty(memory).unwrap_or_default()
        );
        return;
    }
    // As swaymsg: a command that failed is a failure of this one too, once its reply is printed.
    let failed = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|reply| {
            if msg_type == MessageType::PoiseInspect {
                return Some(reply["success"] == false);
            }
            let results = reply.as_array()?;
            Some(results.iter().any(|r| r["success"] == false))
        })
        .unwrap_or(false);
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
    if failed {
        std::process::exit(2);
    }
}
