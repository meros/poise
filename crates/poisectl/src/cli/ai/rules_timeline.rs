//! Semantic auto-routing rules, visual-diff watching, config export/import, timeline, telemetry, intents, and palette.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Duration;

use poise_ai::{
    AgentAnnotation, AiClient, CompileIntentParams, ConfigFormat, FocusPolicy, RuleAction,
    RuleMatcher, SemanticRule, TimelineListParams,
};

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(sub: &str, rest: &[String], client: &mut AiClient) -> bool {
    match sub {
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
        _ => return false,
    }
    true
}
