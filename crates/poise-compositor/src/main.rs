use std::path::PathBuf;

use poise_backend::{HeadlessConfig, NestedConfig, run_nested};
use poise_config::PoiseConfig;
use tracing_subscriber::EnvFilter;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("poise=info")),
        )
        .init();

    let mut headless = false;
    let mut width: u32 = 1280;
    let mut height: u32 = 720;
    let mut wayland_socket: Option<String> = None;
    let mut ipc_socket: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut exec_on_start: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--nested" => headless = false,
            "--width" => {
                if let Some(v) = args.next() {
                    width = v.parse()?;
                }
            }
            "--height" => {
                if let Some(v) = args.next() {
                    height = v.parse()?;
                }
            }
            "--socket" | "--wayland-display" => {
                wayland_socket = args.next();
            }
            "--ipc-socket" => {
                ipc_socket = args.next().map(PathBuf::from);
            }
            "--config" | "-c" => {
                config_path = args.next().map(PathBuf::from);
            }
            "--exec" | "-e" => {
                exec_on_start = args.next();
            }
            "--help" | "-h" => {
                println!(
                    "poise 0.1.0-alpha\n\n\
                     USAGE:\n  poise [--headless | --nested] [--width W] [--height H] \
                     [--socket NAME] [--ipc-socket PATH] [--config FILE] [--exec CMD]"
                );
                return Ok(());
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let config = match config_path {
        Some(p) => PoiseConfig::load_file(p)?,
        None => PoiseConfig::default(),
    };

    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let resolved_ipc = ipc_socket.unwrap_or_else(|| {
        PathBuf::from(runtime).join(format!("poise-ipc-{}.sock", std::process::id()))
    });

    if headless {
        poise_backend::run_headless(HeadlessConfig {
            width,
            height,
            output_name: "HEADLESS-1".to_string(),
            wayland_socket,
            wayland_socket_path: None,
            ipc_socket: resolved_ipc,
            config,
            exec_on_start,
            stop_flag: None,
        })
    } else {
        run_nested(NestedConfig {
            width,
            height,
            wayland_socket,
            ipc_socket: resolved_ipc,
            config,
            exec_on_start,
        })
    }
}
