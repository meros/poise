//! The program `poise`: reads the command line, chooses a backend and gives it the i3 shell.

mod check_config;
mod logging;

use std::io::ErrorKind;
use std::path::PathBuf;

use poise_backend::host::{host_pid, take_host_fd};
use poise_backend::safety;
use poise_backend::{
    DrmConfig, HeadlessConfig, NestedConfig, RendererPreference, run_drm, run_headless, run_nested,
    run_offscreen_gles,
};
use poise_config::{ConfigError, PoiseConfig, RendererBackendConfig};
use tracing::{error, info};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendMode {
    Auto,
    Drm,
    Nested,
    OffscreenGles,
    Headless,
}

fn main() {
    let state_dir = safety::state_dir();
    // `--check-config`, `--default-config` and `--version` must not touch logging sinks or the VT.
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|a| a == "--check-config") {
        let explicit = raw_args
            .iter()
            .position(|a| a == "--config")
            .and_then(|i| raw_args.get(i + 1))
            .map(PathBuf::from);
        std::process::exit(check_config::run(explicit.as_deref()));
    }
    if raw_args.iter().any(|a| a == "--default-config") {
        print!("{}", poise_config::first_run::default_config_text());
        return;
    }
    if raw_args.iter().any(|a| a == "--version" || a == "-V") {
        println!("poise {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // Before any thread starts (logging and font loading start some): on a software renderer,
    // ask llvmpipe for fewer rasterizer threads, which all wake on every frame.
    let raster_threads = software_raster_plan(&raw_args);
    // SAFETY: no other thread runs yet.
    unsafe { poise_backend::software_render::apply(&raster_threads) };
    // SAFETY: as above; nothing has loaded Vulkan yet.
    unsafe { poise_backend::driver_env::apply() };

    let mut sinks = logging::init(&state_dir);
    // Flushed at the end of `main` and before `safety::leave` (which skips drops), each time
    // waiting at most `logging::FLUSH_LIMIT`.
    let log_guards = std::mem::take(&mut sinks.guards);
    safety::install_signal_handlers();
    let on_vt = safety::remember_controlling_vt();
    safety::install_panic_hook(state_dir.clone());
    info!(
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        filter = %sinks.filter,
        log_dir = ?sinks.file_dir,
        journald = sinks.journald,
        on_vt,
        "poise starting"
    );

    raster_threads.log();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || run(raw_args)));
    match result {
        Ok(Ok(())) => {
            info!("poise exited cleanly");
            logging::flush(log_guards, logging::FLUSH_LIMIT);
            safety::leave(0);
        }
        Ok(Err(err)) => {
            error!("poise exited with error: {err}");
            safety::restore_vt();
            eprintln!("poise: {err}");
            logging::flush(log_guards, logging::FLUSH_LIMIT);
            safety::leave(1);
        }
        Err(_) => {
            // The panic hook already logged, wrote the crash report and restored the VT;
            // unwinding dropped the DRM devices and the libseat session.
            safety::restore_vt();
            logging::flush(log_guards, logging::FLUSH_LIMIT);
            safety::leave(101);
        }
    }
}

/// The `LP_NUM_THREADS` plan for the backend `raw_args` select, resolved as [`run`] does: DRM
/// and nested sessions only, never headless or offscreen.
fn software_raster_plan(raw_args: &[String]) -> poise_backend::software_render::ThreadPlan {
    // Auto resolves to DRM or nested, both sessions.
    let session = !raw_args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--offscreen" | "--offscreen-gles" | "--headless"
        )
    });
    let devices: Vec<PathBuf> = raw_args
        .windows(2)
        .filter(|w| w[0] == "--drm-device")
        .map(|w| PathBuf::from(&w[1]))
        .collect();
    poise_backend::software_render::plan(session, &devices)
}

fn run(raw_args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut args = raw_args.into_iter();
    let mut mode = BackendMode::Auto;
    let mut width: u32 = 1280;
    let mut height: u32 = 720;
    let mut wayland_socket: Option<String> = None;
    let mut ipc_socket: Option<PathBuf> = None;
    let mut ai_socket: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut exec_on_start: Option<String> = None;
    let mut look_override: Option<poise_config::LookKind> = None;
    let mut float_shell = false;
    let mut run_config_exec = false;
    let mut no_startup = false;
    let mut seat: Option<String> = None;
    let mut drm_devices: Vec<PathBuf> = Vec::new();
    let mut libinput = true;
    let mut record_input: Option<PathBuf> = None;
    let mut renderer_override: Option<RendererPreference> = None;
    let mut host = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--drm" | "--bare-metal" => mode = BackendMode::Drm,
            "--nested" => mode = BackendMode::Nested,
            "--offscreen" | "--offscreen-gles" => mode = BackendMode::OffscreenGles,
            "--headless" => mode = BackendMode::Headless,
            "--run-startup" => run_config_exec = true,
            "--no-startup" => no_startup = true,
            "--no-libinput" => libinput = false,
            "--record-input" => {
                let file = args.next().ok_or("--record-input requires a file")?;
                record_input = Some(PathBuf::from(file));
            }
            "--seat" => seat = args.next(),
            "--drm-device" => drm_devices.extend(args.next().map(PathBuf::from)),
            "--renderer" => {
                let val = args
                    .next()
                    .ok_or("--renderer requires auto|vulkan|software|gles")?;
                renderer_override = Some(RendererPreference::parse(&val).ok_or_else(|| {
                    format!("unknown --renderer '{val}' (expected auto|vulkan|software|gles)")
                })?);
            }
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
            "--host-fd" => {
                let fd = args.next().ok_or("--host-fd requires a descriptor")?;
                host = Some(take_host_fd(fd.parse()?)?);
            }
            "--socket" => wayland_socket = args.next(),
            "--ipc-socket" => ipc_socket = args.next().map(PathBuf::from),
            "--ai-socket" => ai_socket = args.next().map(PathBuf::from),
            "--config" => config_path = args.next().map(PathBuf::from),
            "--look" => {
                let val = args.next().ok_or("--look requires edge|retro")?;
                look_override = Some(
                    poise_config::LookKind::parse(&val)
                        .ok_or_else(|| format!("unknown look {val:?}; expected edge or retro"))?,
                );
            }
            "--shell" => {
                float_shell = match args.next().as_deref() {
                    Some("i3") => false,
                    Some("float") => true,
                    other => {
                        return Err(
                            format!("unknown --shell {other:?}; expected i3 or float").into()
                        );
                    }
                };
            }
            "--exec" => exec_on_start = args.next(),
            "--help" | "-h" => {
                println!(
                    "poise: a tiling Wayland compositor that reads sway's config\n\n\
                     USAGE:\n  poise [OPTIONS]\n\n\
                     Without --drm, --nested, --offscreen or --headless: nested when WAYLAND_DISPLAY or\n\
                     DISPLAY is set, else on the screens.\n\n\
                     OPTIONS:\n  \
                       --drm, --bare-metal           Run on the screens of this computer\n  \
                       --nested                      Run in a window of another desktop\n  \
                       --offscreen, --offscreen-gles Draw, but show nothing (for tests)\n  \
                       --headless                    Draw nothing (for tests)\n  \
                       --run-startup                 Run the config's exec lines also with --nested and --offscreen\n  \
                       --no-startup                  Skip the config's exec lines with --drm\n  \
                       --seat <name>                 udev seat whose GPUs --drm drives (default: the libseat seat)\n  \
                       --drm-device <path>           Only open this DRM node on --drm (repeatable; e.g. a vkms card)\n  \
                       --no-libinput                 Open no input devices on --drm (input via IPC/virtual input)\n  \
                       --record-input <file>         Write what the input devices do to a file, every typed\n                                key too, to report a fault of a device\n  \
                       --renderer <auto|vulkan|software|gles> What draws (default: the config's renderer, else auto)\n  \
                                                     auto: Vulkan on a real GPU, else GLES; always GLES while\n  \
                                                     ~/.config/poise/no-vulkan exists\n  \
                       --width <px>                  Width without a real screen (default: 1280)\n  \
                       --height <px>                 Height without a real screen (default: 720)\n  \
                       --socket <name>               Wayland socket name\n  \
                       --ipc-socket <path>           Where the socket for swaymsg goes (SWAYSOCK)\n  \
                       --ai-socket <path>            Open the socket for AI agents (POISE_AI_SOCK) here.\n                                Without this, only when the config has poise_ai_socket on\n  \
                       --config <path>               Config file (default: poise/config.toml, poise/config or\n                                sway/config in ~/.config, the first that exists)\n  \
                       --look <edge|retro>           Which look draws the desktop (default: config, else edge)\n  \
                       --shell <i3|float>            The shell: i3 (tiling, sway's config and IPC; default) or float\n  \
                       --exec <cmd>                  Run this command when Poise is ready\n  \
                       --host-fd <fd>                Run under poise-host, which passes this (see docs/LIVE_SWITCH.md)\n  \
                       --check-config                Parse and check the config, then exit\n  \
                       --default-config              Print the config of somebody without one, as a start\n  \
                       --version                     Print the version\n\n\
                     ENVIRONMENT:\n  \
                       POISE_LOG                     Log filter (tracing env-filter syntax, default info,smithay=warn)\n  \
                       POISE_LOG_FILE=0              Disable the rotating log in $XDG_STATE_HOME/poise/\n  \
                       POISE_LOG_JOURNAL=0           Disable logging to the systemd journal\n\n\
                     EMERGENCY EXIT (DRM backend): Ctrl+Alt+Shift+Escape"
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

    let (mut config, loaded_config_path) = match PoiseConfig::load_auto(config_path.as_deref()) {
        Ok(loaded) => loaded,
        // A file that was named and is not there is a slip in the command.
        Err(ConfigError::Io(err))
            if host.is_none() && config_path.is_some() && err.kind() == ErrorKind::NotFound =>
        {
            return Err(err.into());
        }
        // A broken config must not end a session, nor keep a login from starting: the screen says
        // what is wrong with the file, and `reload` reads it again.
        Err(err) => {
            error!("the config cannot be read, using the built-in settings");
            let path = PoiseConfig::find_auto(config_path.as_deref());
            (PoiseConfig::unreadable(path.as_deref(), &err), path)
        }
    };
    if let Some(look) = look_override {
        config.appearance.look = look;
    }
    info!("look: {}", config.appearance.look.as_str());
    poise_shell_i3::config::log_problems(&config.parse_warnings);
    // Title and tab text use the host's fonts and sway's `font`; the font database loads on a
    // helper thread while the backend starts.
    poise_backend::configure_fonts(poise_backend::FontSettings {
        source: poise_backend::FontSource::System,
        description: config.appearance.font.clone(),
    });
    // Sway's `seat * xcursor_theme`, for the cursor and for every program Poise starts.
    poise_backend::xcursor::configure_theme(
        config
            .input
            .xcursor_theme
            .as_ref()
            .map(|t| (t.name.clone(), t.size)),
    );
    let renderer = renderer_override.unwrap_or(match config.renderer {
        RendererBackendConfig::Auto => RendererPreference::Auto,
        RendererBackendConfig::Gles => RendererPreference::Gles,
        RendererBackendConfig::Vulkan => RendererPreference::Vulkan,
        RendererBackendConfig::Software => RendererPreference::Software,
    });
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    // SAFETY: `getuid` is always safe and side-effect free.
    let uid = unsafe { libc::getuid() };
    // With a host the paths stay the same for the whole session, so that the next Poise has them too.
    let pid = host
        .as_deref()
        .and_then(host_pid)
        .and_then(|pid| u32::try_from(pid).ok())
        .unwrap_or_else(std::process::id);
    let default_ipc = PathBuf::from(&runtime).join(format!("sway-ipc.{uid}.{pid}.sock"));
    let ipc_socket = ipc_socket.unwrap_or(default_ipc);
    let shell = if float_shell {
        info!("shell: float");
        poise_shell_float::FloatShell::factory(config.engine_config(), config.terminal.clone())
    } else {
        poise_shell_i3::ShellI3::factory_with_look(
            look_override,
            config.clone(),
            loaded_config_path.clone(),
            Some(safety::state_dir()),
        )
    };

    match resolved_mode {
        BackendMode::Drm => {
            let cfg = DrmConfig {
                wayland_socket,
                host,
                ipc_socket,
                ai_socket,
                shell: shell.clone(),
                exec_on_start,
                run_startup: !no_startup,
                seat,
                devices: drm_devices,
                libinput,
                record_input,
                renderer,
            };
            run_drm(cfg)
        }
        BackendMode::Nested => {
            let cfg = NestedConfig {
                width,
                height,
                wayland_socket,
                host,
                ipc_socket,
                ai_socket,
                shell: shell.clone(),
                exec_on_start,
                run_config_exec,
                renderer,
            };
            run_nested(cfg)
        }
        BackendMode::OffscreenGles => {
            let cfg = NestedConfig {
                width,
                height,
                wayland_socket,
                host,
                ipc_socket,
                ai_socket,
                shell: shell.clone(),
                exec_on_start,
                run_config_exec,
                renderer,
            };
            run_offscreen_gles(cfg)
        }
        BackendMode::Headless => {
            let cfg = HeadlessConfig {
                width,
                height,
                wayland_socket,
                host,
                ipc_socket,
                ai_socket,
                shell: shell.clone(),
                exec_on_start,
                ..HeadlessConfig::default()
            };
            run_headless(cfg)
        }
        BackendMode::Auto => unreachable!(),
    }
}
