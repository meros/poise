//! The program `poisectl`: talks to a Poise that runs.

/// In place of std's, which panics when nobody reads any more (`poisectl | grep -q x`). The
/// program goes on without the output, to the exit code it would have had.
macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod cli;

use std::path::PathBuf;

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();

    // Check for `--ai-socket <path>` / `--token <tok>` prefix followed by `ai ...` or `mcp`.
    let mut ai_socket: Option<PathBuf> = None;
    let mut ai_token: Option<String> = None;
    let mut idx = 0;
    loop {
        match raw_args.get(idx).map(String::as_str) {
            Some("--ai-socket") => {
                let Some(p) = raw_args.get(idx + 1) else {
                    eprintln!("missing argument for --ai-socket");
                    std::process::exit(2);
                };
                ai_socket = Some(PathBuf::from(p));
                idx += 2;
            }
            Some("--token") => {
                let Some(t) = raw_args.get(idx + 1) else {
                    eprintln!("missing argument for --token");
                    std::process::exit(2);
                };
                ai_token = Some(t.clone());
                idx += 2;
            }
            _ => break,
        }
    }

    match raw_args.get(idx).map(String::as_str) {
        Some("ai") => {
            cli::ai::run_ai_subcommand(ai_socket, ai_token.as_deref(), &raw_args[idx + 1..]);
            return;
        }
        Some("report") => {
            cli::report::run_report(&raw_args[idx + 1..]);
            return;
        }
        Some("mcp") => {
            cli::ai::run_mcp_subcommand(ai_socket, ai_token.as_deref());
            return;
        }
        _ => {}
    }

    cli::sway::run_sway_ipc(raw_args);
}
