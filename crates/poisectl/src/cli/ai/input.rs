//! Injected keyboard and pointer input for one window.

use poise_ai::{AiClient, KeyAction, PointerAction, VirtualPointerButton};

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(sub: &str, rest: &[String], client: &mut AiClient) -> bool {
    match sub {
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
        _ => return false,
    }
    true
}
