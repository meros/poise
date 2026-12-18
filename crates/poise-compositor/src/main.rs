use std::path::PathBuf;

use poise_backend::{
    DrmConfig, HeadlessConfig, NestedConfig, run_drm, run_headless, run_nested, run_offscreen_gles,
};
use poise_config::PoiseConfig;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendMode {
    Auto,
    Drm,
    Nested,
    OffscreenGles,
    Headless,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,smithay=warn")),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let mut mode = BackendMode::Auto;
    let mut width: u32 = 1280;
    let mut height: u32 = 720;
    let mut wayland_socket: Option<String> = None;
    let mut ipc_socket: Option<PathBuf> = None;
    let mut ai_socket: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut exec_on_start: Option<String> = None;
    let mut run_config_exec = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--drm" | "--bare-metal" => mode = BackendMode::Drm,
            "--nested" => mode = BackendMode::Nested,
            "--offscreen" | "--offscreen-gles" => mode = BackendMode::OffscreenGles,
            "--headless" => mode = BackendMode::Headless,
            "--run-startup" => run_config_exec = true,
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
            "--socket" => wayland_socket = args.next(),
            "--ipc-socket" => ipc_socket = args.next().map(PathBuf::from),
            "--ai-socket" => ai_socket = args.next().map(PathBuf::from),
            "--config" => config_path = args.next().map(PathBuf::from),
            "--exec" => exec_on_start = args.next(),
            "--help" | "-h" => {
                println!(
                    "poise — modern Wayland tiling compositor with Liquid Glass\n\n\
                     USAGE:\n  poise [OPTIONS]\n\n\
                     OPTIONS:\n  \
                       --drm, --bare-metal           Run on bare-metal DRM/KMS + libinput + libseat\n  \
                       --nested                      Run inside a nested winit window\n  \
                       --offscreen, --offscreen-gles Run with offscreen EGL/GLES3 Liquid Glass pipeline\n  \
                       --headless                    Run headlessly (isolated Wayland + SWAYSOCK)\n  \
                       --run-startup                 Also execute config exec/exec_always in nested/offscreen mode\n  \
                       --width <px>                  Output width (default: 1280)\n  \
                       --height <px>                 Output height (default: 720)\n  \
                       --socket <name>               Wayland socket name\n  \
                       --ipc-socket <path>           SWAYSOCK Unix socket path\n  \
                       --ai-socket <path>            POISE_AI_SOCK Unix socket path\n  \
                       --config <path>               Poise TOML or Sway/SwayFX config file\n  \
                       --exec <cmd>                  Command to run once compositor is ready"
                );
                return Ok(());
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let resolved_mode = match mode {
        BackendMode::Auto => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var_os("DISPLAY").is_some()
            {
                BackendMode::Nested
            } else {
                BackendMode::Drm
            }
        }
        explicit => explicit,
    };

    let (config, loaded_config_path) = PoiseConfig::load_auto(config_path.as_deref())?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    // SAFETY: `getuid` is always safe and side-effect free.
    let uid = unsafe { libc::getuid() };
    let default_ipc =
        PathBuf::from(&runtime).join(format!("sway-ipc.{uid}.{}.sock", std::process::id()));
    let default_ai =
        PathBuf::from(&runtime).join(format!("poise-ai.{uid}.{}.sock", std::process::id()));
    let ipc_socket = ipc_socket.unwrap_or(default_ipc);
    let ai_socket = Some(ai_socket.unwrap_or(default_ai));

    match resolved_mode {
        BackendMode::Drm => {
            let cfg = DrmConfig {
                wayland_socket,
                ipc_socket,
                ai_socket,
                config,
                config_path: loaded_config_path,
                exec_on_start,
            };
            run_drm(cfg)
        }
        BackendMode::Nested => {
            let cfg = NestedConfig {
                width,
                height,
                wayland_socket,
                ipc_socket,
                ai_socket,
                config,
                config_path: loaded_config_path,
                exec_on_start,
                run_config_exec,
            };
            run_nested(cfg)
        }
        BackendMode::OffscreenGles => {
            let cfg = NestedConfig {
                width,
                height,
                wayland_socket,
                ipc_socket,
                ai_socket,
                config,
                config_path: loaded_config_path,
                exec_on_start,
                run_config_exec,
            };
            run_offscreen_gles(cfg)
        }
        BackendMode::Headless => {
            let cfg = HeadlessConfig {
                width,
                height,
                wayland_socket,
                ipc_socket,
                ai_socket,
                config,
                config_path: loaded_config_path,
                exec_on_start,
                ..HeadlessConfig::default()
            };
            run_headless(cfg)
        }
        BackendMode::Auto => unreachable!(),
    }
}
