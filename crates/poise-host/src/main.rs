use std::path::PathBuf;
use std::time::Duration;

use poise_host::host::{Host, Options};

const USAGE: &str = "\
poise-host: owns the connections of all apps, so that Poise can restart under them

USAGE:
  poise-host [OPTIONS] -- <poise> [ARGS]

OPTIONS:
  --socket <name>        Wayland socket name or path (default: the first free wayland-<n>)
  --admin-socket <path>  Socket for poise-switch (default: beside the Wayland socket)
  --hang-limit <s>       Restart Poise when it does not answer for so long; 0 = never (default: 20)
  --version              Print the version";

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        socket: None,
        admin: None,
        hang_limit: Duration::from_secs(20),
        command: Vec::new(),
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--socket" => options.socket = Some(value()?),
            "--admin-socket" => options.admin = Some(PathBuf::from(value()?)),
            "--hang-limit" => {
                let seconds: f32 = value()?.parse().map_err(|_| "bad --hang-limit")?;
                options.hang_limit =
                    Duration::try_from_secs_f32(seconds).map_err(|_| "bad --hang-limit")?;
            }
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

fn main() {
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
            poise_host::sys::log(&e);
            std::process::exit(2);
        }
    }
}
