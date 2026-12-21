//! `poise-compare`: the client, sampler and report of dev/compare (docs/COMPARE.md).
//!
//! ```text
//! poise-compare scene <name> [options]   serve one scene and print its measurements as JSON
//! poise-compare plan [--seed N] [--runs N] [--scenes a,b]   the fixed random order, one "scene rep" a line
//! poise-compare report [--ref SETUP] DIR...   one Markdown table from run folders
//! poise-compare beep-wav FILE           write the end-of-run beep
//! poise-compare scenes                   list the scenes
//! ```

mod client;
mod procfs;
mod report;
mod stats;
mod uinput;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage:
  poise-compare scene <name> [--rep N] [--duration S] [--settle S] [--pid PID] [--out FILE]
                [--uinput] [--mover none|uinput|sway-ipc:SOCKET] [--translucent]
                [--battery DIR] [--at-start CMD] [--at-end CMD] [--motion-hz N] [--seed N]
  poise-compare plan [--seed N] [--runs N] [--scenes a,b,...]
  poise-compare report [--ref SETUP] DIR...
  poise-compare beep-wav FILE
  poise-compare scenes";

fn take<'a>(args: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<String, String> {
    args.next()
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn num<T: std::str::FromStr>(s: &str, flag: &str) -> Result<T, String> {
    s.parse().map_err(|_| format!("{flag}: not a number: {s}"))
}

fn scene(args: &[String]) -> Result<(), String> {
    let mut it = args.iter();
    let name = it.next().ok_or("scene: name missing")?.clone();
    let mut o = client::Opts {
        scene: name,
        rep: 0,
        duration: Duration::from_secs(60),
        settle: Duration::from_secs(3),
        pid: None,
        out: None,
        uinput: false,
        mover: client::Mover::None,
        translucent: false,
        battery: PathBuf::from("/sys/class/power_supply/BAT0"),
        at_start: None,
        at_end: None,
        motion_hz: 250,
        seed: 1,
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--rep" => o.rep = num(&take(&mut it, a)?, a)?,
            "--duration" => o.duration = Duration::from_secs_f64(num(&take(&mut it, a)?, a)?),
            "--settle" => o.settle = Duration::from_secs_f64(num(&take(&mut it, a)?, a)?),
            "--pid" => o.pid = Some(num(&take(&mut it, a)?, a)?),
            "--out" => o.out = Some(take(&mut it, a)?.into()),
            "--uinput" => o.uinput = true,
            "--translucent" => o.translucent = true,
            "--battery" => o.battery = take(&mut it, a)?.into(),
            "--at-start" => o.at_start = Some(take(&mut it, a)?),
            "--at-end" => o.at_end = Some(take(&mut it, a)?),
            "--motion-hz" => o.motion_hz = num(&take(&mut it, a)?, a)?,
            "--seed" => o.seed = num(&take(&mut it, a)?, a)?,
            "--mover" => {
                let v = take(&mut it, a)?;
                o.mover = match v.as_str() {
                    "none" => client::Mover::None,
                    "uinput" => client::Mover::Uinput,
                    s if s.starts_with("sway-ipc:") => {
                        client::Mover::SwayIpc(s["sway-ipc:".len()..].into())
                    }
                    s => return Err(format!("--mover: unknown {s}")),
                };
            }
            other => return Err(format!("scene: unknown argument {other}")),
        }
    }
    if matches!(o.mover, client::Mover::Uinput) && !o.uinput {
        return Err("--mover uinput needs --uinput".into());
    }
    let result = client::run(&o)?;
    let text = serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?;
    match &o.out {
        Some(p) => std::fs::write(p, text + "\n").map_err(|e| format!("{}: {e}", p.display()))?,
        None => println!("{text}"),
    }
    Ok(())
}

fn plan(args: &[String]) -> Result<(), String> {
    let mut seed = 1u64;
    let mut runs = 5u32;
    // "name" or "name:runs" (runs overrides --runs for that scene).
    let mut scenes: Vec<String> = client::SCENES.iter().map(|s| (*s).to_string()).collect();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--seed" => seed = num(&take(&mut it, a)?, a)?,
            "--runs" => runs = num(&take(&mut it, a)?, a)?,
            "--scenes" => scenes = take(&mut it, a)?.split(',').map(str::to_string).collect(),
            other => return Err(format!("plan: unknown argument {other}")),
        }
    }
    let mut order: Vec<(String, u32)> = Vec::new();
    for s in &scenes {
        let (name, n) = match s.split_once(':') {
            Some((name, n)) => (name, num::<u32>(n, "--scenes")?),
            None => (s.as_str(), runs),
        };
        if !client::SCENES.contains(&name) {
            return Err(format!("plan: unknown scene {name}"));
        }
        order.extend((0..n).map(|r| (name.to_string(), r)));
    }
    stats::Rng::new(seed).shuffle(&mut order);
    for (s, r) in order {
        println!("{s} {r}");
    }
    Ok(())
}

/// Three short 880 Hz beeps as a 16-bit mono WAV, for the end of a run.
fn beep_wav() -> Vec<u8> {
    const RATE: u32 = 22050;
    let mut samples = Vec::new();
    for _ in 0..3 {
        for i in 0..RATE / 4 {
            let t = f64::from(i) / f64::from(RATE);
            samples.push(((t * 880.0 * std::f64::consts::TAU).sin() * 12000.0) as i16);
        }
        samples.extend(std::iter::repeat_n(0i16, (RATE / 8) as usize));
    }
    let data_len = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("scene") => scene(&args[1..]),
        Some("plan") => plan(&args[1..]),
        Some("report") => {
            let mut reference = None;
            let mut dirs = Vec::new();
            let mut it = args[1..].iter();
            let mut r = Ok(());
            while let Some(a) = it.next() {
                if a == "--ref" {
                    match take(&mut it, a) {
                        Ok(v) => reference = Some(v),
                        Err(e) => r = Err(e),
                    }
                } else {
                    dirs.push(PathBuf::from(a));
                }
            }
            r.and_then(|()| report::main(&dirs, reference.as_deref()))
                .map(|s| print!("{s}"))
        }
        Some("beep-wav") => match args.get(1) {
            Some(p) => std::fs::write(p, beep_wav()).map_err(|e| format!("{p}: {e}")),
            None => Err("beep-wav: file missing".into()),
        },
        Some("scenes") => {
            for s in client::SCENES {
                println!("{s}");
            }
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("poise-compare: {e}");
            ExitCode::FAILURE
        }
    }
}
