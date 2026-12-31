//! The command line of `fussy`. Without a command it opens the window.

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fussy::case::Case;
use fussy::cases;
use fussy::client::Way;
use fussy::compare::differences;
use fussy::guard;
use fussy::offers::Offers;
use fussy::record::{Mark, Record};
use fussy::run::{Report, exit_code, run};
use fussy::stage::Options;
use serde_json::{Value, json};

const HELP: &str = "\
fussy acts as the apps that are hard to please, and says what the compositor or the shell answered.

  fussy                       open the window
  fussy list [--json]         the cases, and whether each can run here
  fussy run NAME...           run cases by name or by group, or `all`
  fussy compare A.json B.json what differs between two runs with --json
  fussy session -- COMMAND    a shell or a terminal on buses of its own, for the cases that play a
                              service of the system: Wi-Fi, Bluetooth, the battery, passwords

For `run`:
  --json                      everything that happened, as JSON
  --messages                  each message that was sent and came
  --wait SECONDS              wait so long for a person to click or press. Default: do not wait
  --limit SECONDS             how long an answer may take. Default: 5
  --test-session              nobody uses this session: fussy moves the pointer and types by itself,
                              and `all` has also the cases that change something

Exit code: 0 passed, 1 one failed, 2 wrong command, 3 one needs a person, 4 nothing is offered here.
";

fn main() -> ExitCode {
    // What a client panics about is the answer of a case, not a crash of fussy.
    std::panic::set_hook(Box::new(|info| {
        if std::thread::current().name() != Some("case") {
            eprintln!("{info}");
        }
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.split_first() {
        None => fussy::ui::open().map(|()| 0),
        Some((&("help" | "--help" | "-h"), _)) => say(HELP).map(|()| 0),
        Some((&("--version" | "-V"), _)) => {
            say(&format!("fussy {}\n", env!("CARGO_PKG_VERSION"))).map(|()| 0)
        }
        Some((&"list", rest)) => list(rest),
        Some((&"run", rest)) => run_cases(rest),
        Some((&"compare", rest)) => compare(rest),
        Some((&"session", rest)) => {
            let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
            fussy::private_session::run(rest)
        }
        // For fussy itself: a case that locks the screen or makes it dark starts it.
        Some((&guard::COMMAND, [what])) if guard::wait_and_undo(what) => Ok(0),
        Some((other, _)) => Err(format!(
            "There is no command \"{other}\". See fussy --help."
        )),
    };
    match done {
        Ok(code) => ExitCode::from(code),
        Err(why) => {
            eprintln!("fussy: {why}");
            ExitCode::from(2)
        }
    }
}

/// Print, and do not mind a reader that has gone (`fussy list | head`).
fn say(text: &str) -> Result<(), String> {
    let _ = std::io::stdout().write_all(text.as_bytes());
    Ok(())
}

fn list(args: &[&str]) -> Result<u8, String> {
    let as_json = match args {
        [] => false,
        ["--json"] => true,
        _ => return Err("list takes only --json.".into()),
    };
    let offers = Offers::look(fussy::offers::display().as_deref(), None)
        .and_system(fussy::offers::system().as_deref());
    let mut text = String::new();
    let mut all = Vec::new();
    let mut group = None;
    for case in cases::ALL {
        let missing = offers.missing(case);
        if as_json {
            let found = offers.of(case);
            let needs = found.iter().map(
                |f| json!({ "name": f.need.name(), "version": f.version, "enough": f.enough() }),
            );
            all.push(json!({
                "name": case.name,
                "group": case.group.name(),
                "title": case.title,
                "to_do": case.to_do,
                "expect": case.expect,
                "changes": case.changes,
                "offered": missing.is_none(),
                "needs": needs.collect::<Vec<_>>(),
            }));
            continue;
        }
        if group != Some(case.group) {
            group = Some(case.group);
            text += &format!("\n{} ({})\n", case.group.title(), case.group.name());
        }
        text += &format!("  {:<22} {}\n", case.name, case.title);
        if let Some(missing) = missing {
            text += &format!("  {:<22} {missing}\n", "");
        }
    }
    if as_json {
        text = format!(
            "{:#}\n",
            json!({ "compositor": offers.compositor, "cases": all })
        );
    }
    say(text.trim_start_matches('\n')).map(|()| 0)
}

fn run_cases(args: &[&str]) -> Result<u8, String> {
    let mut options = Options {
        person: Duration::ZERO,
        ..Options::here()
    };
    let (mut as_json, mut messages) = (false, false);
    let mut wanted: Vec<&str> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut seconds = || {
            let value = args.next().and_then(|v| v.parse::<f32>().ok());
            let value = value.and_then(|v| Duration::try_from_secs_f32(v).ok());
            value.ok_or(format!("{arg} needs a number of seconds."))
        };
        match *arg {
            "--json" => as_json = true,
            "--messages" => messages = true,
            "--test-session" => options.test_session = true,
            "--wait" => options.person = seconds()?,
            "--limit" => options.answer = seconds()?,
            other if other.starts_with('-') => {
                return Err(format!("run has no option {other}. See fussy --help."));
            }
            name => wanted.push(name),
        }
    }
    if wanted.is_empty() {
        return Err("Which case? `fussy list` names them, and `all` is all of them.".into());
    }
    let mut chosen: Vec<&'static Case> = Vec::new();
    for name in wanted {
        for case in cases::named(name)? {
            // By its own name a case runs always. Otherwise only one that changes nothing.
            let harmless = case.changes.is_none() || options.test_session;
            if !harmless && case.name != name {
                if let Some(changes) = case.changes {
                    eprintln!("Left out: {}. {changes}", case.name);
                }
            } else if chosen.iter().all(|c| c.name != case.name) {
                chosen.push(case);
            }
        }
    }
    let offers =
        Offers::look(options.display.as_deref(), None).and_system(options.system.as_deref());
    let mut reports = Vec::new();
    for case in chosen {
        let report = watched(case, &offers, &options);
        if !as_json {
            say(&in_words(&report, messages))?;
        }
        reports.push(report);
    }
    if as_json {
        let all: Vec<Value> = reports.iter().map(Report::to_json).collect();
        let run = json!({ "compositor": offers.compositor, "cases": all });
        say(&format!("{run:#}\n"))?;
    }
    let verdicts: Vec<_> = reports.iter().map(|r| r.verdict).collect();
    Ok(exit_code(&verdicts))
}

/// Run a case, and tell a person what to do meanwhile.
fn watched(case: &'static Case, offers: &Offers, options: &Options) -> Report {
    let record = Record::default();
    let (watching, seen) = (Arc::new(AtomicBool::new(true)), record.clone());
    let watch = watching.clone();
    let watcher = std::thread::spawn(move || {
        let mut last = None;
        while watch.load(Ordering::Relaxed) {
            let ask = seen.read().ask.clone();
            if ask != last {
                if let Some(ask) = &ask {
                    eprintln!("Now: {ask}");
                }
                last = ask;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let report = std::thread::scope(|scope| {
        let work = || run(case, offers, options, record, cancel);
        let thread = std::thread::Builder::new().name("case".into());
        let thread = thread.spawn_scoped(scope, work).expect("a thread");
        thread.join().expect("a report")
    });
    watching.store(false, Ordering::Relaxed);
    let _ = watcher.join();
    report
}

fn in_words(report: &Report, messages: bool) -> String {
    let mut text = format!("{}: {}\n", report.case.name, report.verdict.title());
    let happened = report.record.read();
    for step in &happened.steps {
        let mark = match step.mark {
            Mark::Passed => "+",
            Mark::Failed => "x",
            Mark::Note => " ",
        };
        text += &format!("  {mark} {}\n", step.text);
    }
    if let Some(why) = &report.why {
        text += &format!("  {why}\n");
    }
    if messages {
        for line in &happened.lines {
            let way = if line.way == Way::Sent { "->" } else { "<-" };
            let times = if line.times > 1 {
                format!(" ({} times)", line.times)
            } else {
                String::new()
            };
            text += &format!(
                "    {way} {}: {}({}){times}\n",
                line.who, line.what, line.args
            );
        }
    }
    text
}

fn compare(args: &[&str]) -> Result<u8, String> {
    let [a, b] = args else {
        return Err("compare takes two files that `fussy run --json` wrote.".into());
    };
    let read = |path: &str| -> Result<Value, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))
    };
    let found = differences(&read(a)?, &read(b)?);
    if found.is_empty() {
        say("Every case ended the same.\n")?;
    }
    for line in &found {
        say(&format!("{line}\n"))?;
    }
    Ok(u8::from(!found.is_empty()))
}
