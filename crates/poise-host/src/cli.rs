//! The command line of `poise-host`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::host::{Host, Options};
use crate::{logger, read_ahead, steady, sys};

/// In place of std's, which panics when nobody reads any more (`poise-host ctl status | grep -q x`). The
/// program goes on without the output, to the exit code it would have had.
macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

const USAGE: &str = "\
poise-host: owns the connections of all apps, so that Poise can restart under them

USAGE:
  poise-host [OPTIONS] -- <poise> [ARGS]
  poise-host ctl status | switch [-- <poise> [ARGS]] | back | vt <n> | session away|back [--untold]

  ctl talks to the host of $WAYLAND_DISPLAY (or --admin-socket <path> before ctl): `switch` starts
  a new Poise (without a command: the one the host was started with, looked up again, so a
  rebuilt binary or a `nix profile upgrade` is picked up), `back` returns to the build before. A
  crashed Poise restarts as the same build. Both first read that build into memory, for 3 s at most,
  and answer when it has run for as long as the probation; if it fails before, the old one comes
  back by itself. A locked screen stays locked. A switch is refused in the moment before a lock
  holds, while another one runs, and when the new build rejects the config. `vt` switches VT,
  `session` acts as if the session went away or came back (test seats only). With --untold the
  devices are taken as in a console switch that nobody hears of.

OPTIONS:
  --socket <name>        Wayland socket name or path (default: the first free wayland-<n>)
  --admin-socket <path>  Socket that ctl talks to (default: beside the Wayland socket)
  --hang-limit <s>       Restart Poise when it does not answer for so long; 0 = never (default: 20)
  --switch-limit <s>     Go back to the old build when a new one is not ready by then (default: 20)
  --start-limit <s>      End when the first Poise of the session is not ready by then (default: 60)
  --probation <s>        A build that runs this long is good (default: 10)
  --seat                 Own the libseat session and hand its devices to Poise (for poise --drm)
  --allow-device <path>  With --seat: the only DRM card(s) the host opens (repeatable)
  --udev-seat <name>     With --seat: open only devices that udev puts on this seat
  --version              Print the version

EXIT STATUS of ctl:
  0  done
  1  refused, or the new build failed and the old one is back
  2  wrong arguments, no host, or the new build does not run or does not accept the config

EXIT STATUS of poise-host:
  0  the user logged out, or the host was asked to stop
  1  Poise stopped working after it had run well, also as the build before
  2  the host could not start: bad arguments, no seat, no socket
  3  no Poise ran for as long as the probation: try without the host";

fn seconds(text: &str) -> Result<Duration, String> {
    text.parse()
        .ok()
        .and_then(|s| Duration::try_from_secs_f32(s).ok())
        .ok_or(format!("{text} is not a number of seconds"))
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        socket: None,
        admin: None,
        hang_limit: Duration::from_secs(20),
        switch_limit: Duration::from_secs(20),
        start_limit: Duration::from_secs(60),
        probation: Duration::from_secs(10),
        command: Vec::new(),
        seat: false,
        seat_rules: crate::seat::Rules::default(),
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--socket" => options.socket = Some(value()?),
            "--admin-socket" => options.admin = Some(PathBuf::from(value()?)),
            "--hang-limit" => options.hang_limit = seconds(&value()?)?,
            "--probation" => options.probation = seconds(&value()?)?,
            "--switch-limit" => options.switch_limit = seconds(&value()?)?,
            "--start-limit" => options.start_limit = seconds(&value()?)?,
            "--seat" => options.seat = true,
            "--allow-device" => {
                let path = value()?;
                let path = std::fs::canonicalize(&path).map_err(|e| format!("{path}: {e}"))?;
                options.seat_rules.cards.push(path);
            }
            "--udev-seat" => options.seat_rules.udev_seat = Some(value()?),
            "--" => {
                options.command = args.collect();
                break;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if options.command.is_empty() {
        return Err("no command for Poise after --".into());
    }
    let rules = &options.seat_rules;
    if !options.seat && (!rules.cards.is_empty() || rules.udev_seat.is_some()) {
        return Err("--allow-device and --udev-seat need --seat".into());
    }
    Ok(options)
}

/// The admin socket of the host whose Wayland socket is `$WAYLAND_DISPLAY`.
fn admin_socket() -> Result<PathBuf, String> {
    let display = std::env::var_os("WAYLAND_DISPLAY").ok_or("WAYLAND_DISPLAY is not set")?;
    let mut path = PathBuf::from(display);
    if path.is_relative() {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        path = PathBuf::from(runtime).join(path);
    }
    Ok(path.with_extension("host"))
}

/// Ask a running host.
fn ask(path: &Path, request: &serde_json::Value) -> std::io::Result<serde_json::Value> {
    let mut sock = UnixStream::connect(path)?;
    let frame = request.to_string();
    let len = u32::try_from(frame.len()).map_err(std::io::Error::other)?;
    sock.write_all(&len.to_ne_bytes())?;
    sock.write_all(frame.as_bytes())?;
    let mut len = [0; 4];
    sock.read_exact(&mut len)?;
    let mut reply = vec![0; u32::from_ne_bytes(len) as usize];
    sock.read_exact(&mut reply)?;
    Ok(serde_json::from_slice(&reply)?)
}

/// Whether the new build runs at all and can read the config, before the old one is stopped:
/// under a host a Poise that cannot read it starts with the defaults.
fn check_config(command: &[String]) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("no command to switch to")?;
    let out = std::process::Command::new(program)
        .args(args)
        .arg("--check-config")
        .output()
        .map_err(|e| format!("not switching: cannot run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "not switching: the new Poise does not accept the config\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// So that the picture stands still for a shorter time ([`crate::read_ahead`]).
fn read_ahead(status: &serde_json::Value, next: &[String]) {
    let pid = status["poise_pid"].as_i64().and_then(|p| p.try_into().ok());
    let (Some(pid), Some(program)) = (pid, next.first()) else {
        return;
    };
    let files = read_ahead::files(pid, program);
    if !read_ahead::read(files, read_ahead::LIMIT) {
        sys::log("the disk is busy: the picture may stand still for longer than usual");
    }
}

/// `poise-host ctl ...`: one request to a running host; prints its answer.
fn ctl(socket: Option<PathBuf>, args: &[String]) -> Result<bool, String> {
    let request = match args.first().map(String::as_str) {
        Some("status") => serde_json::json!({"cmd": "status"}),
        Some("back") => serde_json::json!({"cmd": "switch", "back": true}),
        Some("switch") => match args.get(1).map(String::as_str) {
            None => serde_json::json!({"cmd": "switch"}),
            Some("--") if args.len() > 2 => {
                serde_json::json!({"cmd": "switch", "command": &args[2..]})
            }
            Some(other) => return Err(format!("unknown argument: {other}")),
        },
        Some("vt") => {
            let vt: i32 = args
                .get(1)
                .and_then(|v| v.parse().ok())
                .ok_or("vt needs a number")?;
            serde_json::json!({"cmd": "vt", "vt": vt})
        }
        Some("session") => match args.get(1).map(String::as_str) {
            Some(to @ ("away" | "back")) => serde_json::json!({
                "cmd": "session",
                "active": to == "back",
                "untold": args.get(2).is_some_and(|a| a == "--untold"),
            }),
            _ => return Err("session needs away or back".into()),
        },
        _ => return Err("ctl needs status, switch, back, vt or session".into()),
    };
    let path = socket.map_or_else(admin_socket, Ok)?;
    let fail = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            return format!("{}: this session has no poise-host", path.display());
        }
        format!("{}: {e}", path.display())
    };
    if request["cmd"] == "switch" {
        let mut status = ask(&path, &serde_json::json!({"cmd": "status"})).map_err(fail)?;
        let back = request["back"] == true;
        let next = if back {
            status["previous"].take()
        } else if request["command"].is_array() {
            request["command"].clone()
        } else {
            status["given"].take()
        };
        let next: Option<Vec<String>> = serde_json::from_value(next).map_err(|e| e.to_string())?;
        if !back {
            check_config(next.as_deref().unwrap_or_default())?;
        }
        // Refused otherwise, so there is nothing to read for.
        if status["lock"] != "pending" && status["switching"] == false {
            read_ahead(&status, next.as_deref().unwrap_or_default());
        }
    }
    let reply = ask(&path, &request).map_err(fail)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&reply).unwrap_or_default()
    );
    Ok(reply["ok"] == true)
}

/// The program: read the arguments, run the session and exit with its code.
pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("poise-host {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help" | "-h") | None => {
            println!("{USAGE}");
            return;
        }
        _ => {}
    }
    let (socket, rest) = match args.first().map(String::as_str) {
        Some("--admin-socket") if args.get(2).is_some_and(|a| a == "ctl") => {
            (Some(PathBuf::from(&args[1])), &args[3..])
        }
        Some("ctl") => (None, &args[1..]),
        _ => (None, &[][..]),
    };
    if socket.is_some() || args.first().is_some_and(|a| a == "ctl") {
        match ctl(socket, rest) {
            Ok(ok) => std::process::exit(if ok { 0 } else { 1 }),
            Err(e) => {
                sys::log(&e);
                std::process::exit(2);
            }
        }
    }
    logger::start();
    // The usual handler writes to stderr itself, and that may wait.
    std::panic::set_hook(Box::new(|info| sys::log(&info.to_string())));
    let host = parse(args.into_iter()).and_then(|options| {
        steady::begin();
        Host::new(options).map_err(|e| e.to_string())
    });
    let code = match host {
        Ok(mut host) => {
            steady::hold_memory();
            let code = host.run();
            drop(host);
            code
        }
        Err(e) => {
            sys::log(&e);
            2
        }
    };
    logger::finish(Duration::from_secs(1));
    std::process::exit(code);
}
