//! Spatial callouts, spotlight focus dimming, and guided walkthrough overlays.

use std::io::{self, Read};

use poise_ai::{
    AiClient, CalloutAccent, CalloutKind, ClearCalloutsParams, SetCalloutsParams,
    SetSpotlightParams, SpatialCallout, StartWalkthroughParams, StepWalkthroughParams,
    WalkthroughDirection, WindowId,
};
use poise_math::Rect;

#[allow(clippy::too_many_lines)]
pub(super) fn try_run(sub: &str, rest: &[String], client: &mut AiClient) -> bool {
    match sub {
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
        _ => return false,
    }
    true
}
