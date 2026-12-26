//! `poisectl report`: what a bug report needs, in one file that stays on this computer.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What Poise and its host are called: the kernel cuts names at 15 characters, and the packaged
/// binary behind Nix's wrapper is `.poise-wrapped`.
const NAMES: [&str; 4] = ["poise", ".poise-wrapped", "poise-host", ".poise-host-wra"];

/// Lines of the kernel about screens, graphics and sleep.
const KERNEL: [&str; 14] = [
    "drm", "xe ", "xe:", "i915", "amdgpu", "nouveau", "nvidia", "gpu", "hang", "edp", "mst",
    "suspend", "resume", "pm:",
];

const ABOUT: &str = "\
A report about Poise, made with `poisectl report`. It was sent to nobody.

poise.*.log, run-tty-*.log  what Poise wrote in the last 24 hours: titles of windows, names of apps
crash-*.log                 where Poise crashed, if it did
journal-poise.txt           what the system's journal has of Poise
journal-kernel.txt          what the kernel said about screens, graphics and sleep
journal-logind.txt          logins, sleep, and the lid
coredumps.txt               crashes that the system kept (a list, not the memory)
desktop.json                the running Poise: windows with their titles, screens, frame times
config-check.txt            what is wrong in the config, line by line (not the whole config)
installed.txt               which Poise runs, and which ones are installed
computer.txt                kernel, versions, graphics cards, screens, logins with user names
";

/// The output of a program, or why there is none. Never waits long: a Poise that hangs is a
/// reason for a report.
fn output_of(program: &str, args: &[&str]) -> String {
    let out = Command::new("timeout")
        .args(["20", program])
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            text
        }
        Err(err) => format!("{program}: {err}\n"),
    }
}

fn state_dir() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|dir| !dir.is_empty());
    let state = set("XDG_STATE_HOME").map(PathBuf::from);
    let state = state.or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/state")))?;
    Some(state.join("poise"))
}

fn is_log(name: &str) -> bool {
    let within = |start: &str| name.starts_with(start) && name.ends_with("log");
    within("poise.") || within("run-tty-")
}

fn copy_logs(from: &Path, to: &Path) {
    let Ok(files) = fs::read_dir(from) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let text = name.to_string_lossy();
        let new = || {
            let changed = file.metadata().and_then(|m| m.modified()).ok()?;
            Some(changed.elapsed().unwrap_or_default() < DAY)
        };
        let crash = text.starts_with("crash-") && text.ends_with(".log");
        if crash || (is_log(&text) && new() == Some(true)) {
            let _ = fs::copy(file.path(), to.join(&name));
        }
    }
}

fn journal(since: &str) -> [(&'static str, String); 3] {
    let read = |args: &[&str]| {
        let common = ["--no-pager", "-o", "short-precise", "--since", since];
        output_of("journalctl", &[&common, args].concat())
    };
    // One query, so that a line that several of these match comes once and in its place.
    let mut of_poise = vec![
        "SYSLOG_IDENTIFIER=poise".to_string(),
        "+".to_string(),
        "SYSLOG_IDENTIFIER=poise-session".to_string(),
    ];
    for name in NAMES {
        of_poise.extend(["+".to_string(), format!("_COMM={name}")]);
    }
    let of_poise: Vec<&str> = of_poise.iter().map(String::as_str).collect();
    let kernel = read(&["-k"]);
    let kernel = kernel.lines().filter(|line| {
        let line = line.to_ascii_lowercase();
        KERNEL.iter().any(|word| line.contains(word))
    });
    [
        ("journal-poise.txt", read(&of_poise)),
        (
            "journal-kernel.txt",
            kernel.flat_map(|line| [line, "\n"]).collect(),
        ),
        ("journal-logind.txt", read(&["-u", "systemd-logind"])),
    ]
}

fn computer() -> String {
    let mut text = output_of("uname", &["-srm"]);
    text.push_str(&format!("poisectl {}\n", env!("CARGO_PKG_VERSION")));
    text.push_str(&output_of("poise", &["--version"]));
    let read = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    let cards = fs::read_dir("/sys/class/drm").into_iter().flatten();
    let mut cards: Vec<PathBuf> = cards.flatten().map(|card| card.path()).collect();
    cards.sort();
    for card in cards {
        let name = card.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("card") && name.contains('-') {
            let (status, enabled) = (read(card.join("status")), read(card.join("enabled")));
            text.push_str(&format!("{name} {} {}\n", status.trim(), enabled.trim()));
        } else if name.starts_with("card") {
            for line in read(card.join("device/uevent")).lines() {
                if line.starts_with("DRIVER=") || line.starts_with("PCI_ID=") {
                    text.push_str(&format!("{name} {line}\n"));
                }
            }
        }
    }
    text.push_str(&output_of("loginctl", &["list-sessions", "--no-pager"]));
    text
}

/// Which Poise runs and which are installed, and what is wrong with that.
fn installed() -> (String, Vec<String>) {
    let host = output_of("poise-host", &["ctl", "status"]);
    let host = serde_json::from_str(&host).unwrap_or_default();
    super::installed::installed(&std::env::var_os("PATH").unwrap_or_default(), &host)
}

/// Fill `dir`, pack it as `<dir>.tar.gz` and take `dir` away.
fn collect(
    state: &Path,
    dir: &Path,
    since: &str,
    (installed, notes): &(String, Vec<String>),
) -> std::io::Result<PathBuf> {
    // For the owner's eyes only.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    copy_logs(state, dir);
    let write = |name: &str, text: &str| fs::write(dir.join(name), text);
    write("ABOUT.txt", ABOUT)?;
    for (name, text) in journal(since) {
        write(name, &text)?;
    }
    let list = [&["--no-pager", "list"], NAMES.as_slice()].concat();
    write("coredumps.txt", &output_of("coredumpctl", &list))?;
    let me = std::env::current_exe()?;
    let dump = output_of(&me.to_string_lossy(), &["debug", "dump"]);
    write("desktop.json", &dump)?;
    let check = output_of("poise", &["--check-config"]);
    write("config-check.txt", &check)?;
    write("computer.txt", &computer())?;
    write(
        "installed.txt",
        &format!("{installed}{}\n", notes.join("\n")),
    )?;

    let file = dir.with_extension("tar.gz");
    fs::File::create(&file)?.set_permissions(fs::Permissions::from_mode(0o600))?;
    let packed = Command::new("tar")
        .arg("-czf")
        .args([&file, Path::new("-C"), dir, Path::new(".")])
        .status()?;
    if !packed.success() {
        return Err(std::io::Error::other(format!("tar: {packed}")));
    }
    fs::remove_dir_all(dir)?;
    Ok(file)
}

pub fn run_report(args: &[String]) {
    let since = match args {
        [] => "3 hours ago",
        [since] if !since.starts_with('-') => since,
        _ => {
            eprintln!("usage: poisectl report [SINCE]     (default: \"3 hours ago\")");
            std::process::exit(2);
        }
    };
    let Some(state) = state_dir() else {
        eprintln!("poisectl: neither XDG_STATE_HOME nor HOME is set");
        std::process::exit(1);
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default().as_secs();
    let dir = state.join(format!("poise-report-{now}"));
    let installed = installed();
    for note in &installed.1 {
        eprintln!("{note}\n");
    }
    match collect(&state, &dir, since, &installed) {
        Ok(file) => {
            println!("{}", file.display());
            eprintln!(
                "\nIt stays on this computer: nothing was sent. It holds window titles and app names, \
                 so look\nthrough it before you give it to anybody; ABOUT.txt in it says what is \
                 where:\n\n  tar -xzf {} --one-top-level",
                file.display()
            );
        }
        Err(err) => {
            eprintln!("poisectl: no report: {err}");
            if dir.exists() {
                eprintln!("what there is of it: {}", dir.display());
            }
            std::process::exit(1);
        }
    }
}
