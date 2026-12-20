//! Scoped virtual input injection, declarative workflows, desktop profiles, and Agent HUD.

use std::io::{self, Read};

use poise_ai::{AiClient, KeyAction, PointerAction, VirtualPointerButton, WorkflowPlan};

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
        _ => return false,
    }
    true
}
