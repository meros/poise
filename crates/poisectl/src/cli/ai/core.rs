//! The desktop snapshot, window captures, undo and redo, and waiting for events and changes.

use std::io::{self, Write};
use std::path::PathBuf;

use poise_ai::{AiClient, WaitForWindowParams, base64};

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(sub: &str, rest: &[String], client: &mut AiClient) -> bool {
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
                eprintln!(
                    "usage: poisectl ai capture <window_id> <out.png> [--max-width <px>] [--approval-id <id>]"
                );
                std::process::exit(2);
            }
            let window_id: u64 = rest[0].parse().unwrap_or_else(|_| {
                eprintln!("invalid window_id: {}", rest[0]);
                std::process::exit(2);
            });
            let out_path = PathBuf::from(&rest[1]);
            let mut max_width: Option<u32> = None;
            let mut approval_id: Option<String> = None;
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
                    "--approval-id" => {
                        let Some(value) = rest.get(idx + 1) else {
                            eprintln!("missing value for --approval-id");
                            std::process::exit(2);
                        };
                        approval_id = Some(value.clone());
                        idx += 2;
                    }
                    other => {
                        eprintln!("unknown argument for capture: {other}");
                        std::process::exit(2);
                    }
                }
            }
            let params = serde_json::json!({
                "window_id": window_id, "max_width": max_width, "approval_id": approval_id,
            });
            let fail = |e: &dyn std::fmt::Display| -> ! {
                eprintln!("poisectl ai capture: {e}");
                std::process::exit(1);
            };
            let reply = (client.call_raw("ai.capture_window", params)).unwrap_or_else(|e| fail(&e));
            if let Some(waits) = reply["approval_id"].as_str() {
                fail(&format!(
                    "waits for the owner's yes; then run the same again with --approval-id {waits}"
                ));
            }
            let cap: poise_ai::WindowCaptureResult =
                serde_json::from_value(reply).unwrap_or_else(|e| fail(&e));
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
            // As it comes: with a token it can also be "waits for approval".
            let res = client
                .call_raw("ai.undo", serde_json::json!({}))
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai undo: {e}");
                    std::process::exit(1);
                });
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "redo" => {
            // As it comes: with a token it can also be "waits for approval".
            let res = client
                .call_raw("ai.redo", serde_json::json!({}))
                .unwrap_or_else(|e| {
                    eprintln!("poisectl ai redo: {e}");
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
                            // Nobody reads any more.
                            if writeln!(stdout, "{line}").is_err() || stdout.flush().is_err() {
                                break;
                            }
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
                let _ = client.set_read_timeout(Some(std::time::Duration::from_millis(
                    ms.saturating_add(5_000),
                )));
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
        _ => return false,
    }
    true
}
