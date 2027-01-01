//! A headless Poise as its own process, so that tests can kill it. See `poise_harness::hosted`.

use poise_buffer::CardFile;
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::Duration;

use poise_backend::headless::run_headless;
use poise_backend::host::{Pretend, take_host_fd};
use poise_backend::{HeadlessConfig, RendererPreference};
use poise_config::sway::parse_sway_config;
use poise_config::{DeviceSettings, InputAction, Keybinding, LookKind, PoiseConfig, XwaylandMode};
use poise_input::Modifiers;
use poise_wm::WmCommand;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("POISE_LOG").unwrap_or_else(|_| "info,smithay=warn".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    // As in the real program: SIGTERM ends Poise in order.
    poise_backend::safety::install_signal_handlers();
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.animate_layout = false;
    // Pictures must be quick on a software renderer that many tests share.
    config.appearance.blur.enabled = false;
    config.appearance.shadow.enabled = false;
    config.appearance.corner_radius = 0.0;
    config.xwayland = XwaylandMode::Disable;
    let mut cfg = HeadlessConfig {
        test_screen_input: true,
        ..HeadlessConfig::default()
    };
    let mut float_shell = false;
    let mut slow_exit = Duration::ZERO;
    let mut slow_crash = Duration::ZERO;
    let mut pretend = Pretend::default();
    let mut without_features = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--host-fd" => cfg.host = Some(take_host_fd(value()?.parse()?)?),
            "--ipc-socket" => cfg.ipc_socket = PathBuf::from(value()?),
            "--ai-socket" => cfg.ai_socket = Some(PathBuf::from(value()?)),
            "--keep-ready" => config.keep_ready.push(value()?),
            "--exec" => cfg.exec_on_start = Some(value()?),
            "--gles" => cfg.enable_offscreen_gles = true,
            // Pictures come from Lavapipe instead, with `--gles`.
            "--vulkan" => cfg.renderer = RendererPreference::Vulkan,
            // Draw every frame on the graphics card, at most once per refresh, as on a screen. For
            // measuring; nothing is read back, so a picture taken of it is black.
            "--draw" => {
                let renderer = value()?;
                cfg.renderer = RendererPreference::parse(&renderer)
                    .ok_or(format!("unknown renderer {renderer}"))?;
                cfg.render_gles = true;
                cfg.gles_hardware = true;
            }
            "--size" => {
                let size = value()?;
                let (w, h) = size.split_once('x').ok_or("--size takes 1920x1080")?;
                (cfg.width, cfg.height) = (w.parse()?, h.parse()?);
            }
            // A config as somebody would have it, in place of the plain one of the tests.
            "--config" => config = parse_sway_config(&std::fs::read_to_string(value()?)?),
            // Explicit sync on this render node.
            "--render-node" => {
                let file = OpenOptions::new().read(true).write(true).open(value()?)?;
                cfg.syncobj_device = Some(CardFile::new(OwnedFd::from(file)));
            }
            "--xwayland" => config.xwayland = XwaylandMode::default(),
            "--shell-float" => float_shell = true,
            "--look" => {
                let look = value()?;
                config.appearance.look =
                    LookKind::parse(&look).ok_or(format!("unknown look {look}"))?;
            }
            // Time stands still, also for idleness, but for `HostedDesk::tick`.
            "--manual-clock" => cfg.manual_clock = true,
            "--second-output" => cfg.more_outputs = vec![("HEADLESS-2".into(), 800, 600)],
            // The screen that every touchscreen and pen belongs to.
            "--map-input" => {
                let set = DeviceSettings {
                    map_to_output: Some(value()?),
                    ..DeviceSettings::default()
                };
                config.input.set_for("*", &set);
            }
            "--inner-gap" => config.layout.inner_gap = value()?.parse()?,
            // A config with a binding mode: Escape leaves it.
            "--binding-mode" => config.custom_keybindings.push(Keybinding {
                mode: value()?,
                ..Keybinding::simple(
                    Modifiers::default(),
                    "escape",
                    InputAction::Wm(WmCommand::SetBindingMode("default".into())),
                )
            }),
            // Seconds from the close of the apps' sockets to the end of the process, as when a
            // busy machine or a GPU driver takes long.
            "--slow-exit" => slow_exit = Duration::from_secs_f32(value()?.parse()?),
            // Seconds from the close of all sockets to the end after a panic: the real Poise writes
            // its log out then.
            "--slow-crash" => slow_crash = Duration::from_secs_f32(value()?.parse()?),
            // Seconds a fading lock may take to its first frame.
            "--lock-first-frame" => {
                cfg.lock_first_frame_limit = Some(Duration::from_secs_f32(value()?.parse()?));
            }
            "--without" => pretend.without.push(value()?),
            // A name that `poise_features` does not have.
            "--without-feature" => without_features.push(value()?),
            "--snapshot-format" => pretend.snapshot_format = Some(value()?.parse()?),
            "--protocol" => pretend.protocol = Some(value()?.parse()?),
            "--check-config" => return Ok(()),
            // A build that does not work.
            "--crash" => std::process::abort(),
            // A fault that an app sets off with a window of this title.
            "--crash-on-title" => {
                let _ = poise_backend::host::CRASH_ON_TITLE.set(value()?);
            }
            "--hang" => std::thread::sleep(Duration::from_secs(3600)),
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    cfg.pretend = pretend;
    poise_ipc::features::pretend_without(without_features);
    cfg.shell = if float_shell {
        poise_shell_float::FloatShell::factory(config.engine_config(), config.terminal.clone())
    } else {
        let state = std::env::var_os("XDG_STATE_HOME").map(|_| poise_backend::safety::state_dir());
        poise_shell_i3::ShellI3::factory_with_look(None, config, None, state)
    };
    // The host sees the end of this Poise when its control socket closes.
    let host = cfg.host.clone();
    let result = catch_unwind(AssertUnwindSafe(|| run_headless(cfg)));
    let Ok(result) = result else {
        drop(host);
        std::thread::sleep(slow_crash);
        std::process::exit(101);
    };
    std::thread::sleep(slow_exit);
    drop(host);
    result
}
