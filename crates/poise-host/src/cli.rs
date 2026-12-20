//! The command line of `poise-host`.

use std::path::PathBuf;
use std::time::Duration;

use crate::host::{Host, Options};
use crate::sys;

const USAGE: &str = "\
poise-host: owns the connections of all apps, so that Poise can restart under them

USAGE:
  poise-host [OPTIONS] -- <poise> [ARGS]

OPTIONS:
  --socket <name>        Wayland socket name or path (default: the first free wayland-<n>)
  --admin-socket <path>  Socket for poise-switch (default: beside the Wayland socket)
  --hang-limit <s>       Restart Poise when it does not answer for so long; 0 = never (default: 20)
  --switch-limit <s>     Go back to the old build when a new one is not ready by then (default: 20)
  --probation <s>        A build that runs this long is good (default: 10)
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
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--socket" => options.socket = Some(value()?),
            "--admin-socket" => options.admin = Some(PathBuf::from(value()?)),
            "--hang-limit" => options.hang_limit = seconds(&value()?)?,
            "--probation" => options.probation = seconds(&value()?)?,
            "--switch-limit" => options.switch_limit = seconds(&value()?)?,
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
    Ok(options)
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
