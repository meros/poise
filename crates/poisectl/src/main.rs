use std::path::PathBuf;

use poise_ipc::{IpcClient, MessageType};

fn main() {
    let mut socket: Option<PathBuf> = None;
    let mut msg_type = MessageType::RunCommand;
    let mut raw = false;
    let mut payload_parts: Vec<String> = Vec::new();

    let mut args = std::env::args().skip(1);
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
                println!(
                    "poisectl — Sway-compatible IPC client for Poise\n\n\
                     USAGE:\n  poisectl [-s SOCKET] [-t TYPE] [-r] [PAYLOAD...]"
                );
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
