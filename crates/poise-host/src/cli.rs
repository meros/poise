//! The command line of `poise-host`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use crate::host::{Host, Options};
use crate::sys;

const USAGE: &str = "\
poise-host: owns the connections of all apps, so that Poise can restart under them

USAGE:
  poise-host [OPTIONS] -- <poise> [ARGS]
  poise-host ctl status | switch [-- <poise> [ARGS]] | back | vt <n> | session away|back

  ctl talks to the host of $WAYLAND_DISPLAY (or --admin-socket <path> before ctl): `switch` starts
  a new Poise (without a command: the one the host was started with, looked up again, so a
  rebuilt binary or a `nix profile upgrade` is picked up), `back` returns to the build before. A
  crashed Poise restarts as the same build. `vt` switches VT, `session` acts as if the session
  went away or came back (test seats only).

OPTIONS:
  --socket <name>        Wayland socket name or path (default: the first free wayland-<n>)
  --admin-socket <path>  Socket for poise-switch (default: beside the Wayland socket)
  --hang-limit <s>       Restart Poise when it does not answer for so long; 0 = never (default: 20)
  --switch-limit <s>     Go back to the old build when a new one is not ready by then (default: 20)
  --probation <s>        A build that runs this long is good (default: 10)
  --seat                 Own the libseat session and hand its devices to Poise (for poise --drm)
  --allow-device <path>  With --seat: the only DRM card(s) the host opens (repeatable)
  --udev-seat <name>     With --seat: open only devices that udev puts on this seat
  --version              Print the version";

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
            Some("away") => serde_json::json!({"cmd": "session", "active": false}),
            Some("back") => serde_json::json!({"cmd": "session", "active": true}),
            _ => return Err("session needs away or back".into()),
        },
        _ => return Err("ctl needs status, switch, back, vt or session".into()),
    };
    let path = socket.map_or_else(admin_socket, Ok)?;
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut sock = UnixStream::connect(&path).map_err(fail)?;
    let frame = request.to_string();
    let len = u32::try_from(frame.len()).map_err(|e| e.to_string())?;
    sock.write_all(&len.to_ne_bytes()).map_err(fail)?;
    sock.write_all(frame.as_bytes()).map_err(fail)?;
    let mut len = [0; 4];
    sock.read_exact(&mut len).map_err(fail)?;
    let mut reply = vec![0; u32::from_ne_bytes(len) as usize];
    sock.read_exact(&mut reply).map_err(fail)?;
    let reply: serde_json::Value = serde_json::from_slice(&reply).map_err(|e| e.to_string())?;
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
    let host =
        parse(args.into_iter()).and_then(|options| Host::new(options).map_err(|e| e.to_string()));
    match host {
        Ok(mut host) => std::process::exit(host.run()),
        Err(e) => {
            sys::log(&e);
            std::process::exit(2);
        }
    }
}
