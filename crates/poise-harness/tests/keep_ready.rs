//! `poise_keep_ready`: a program is started ahead of time, and its window opens when its command
//! runs.

use std::path::Path;
use std::time::{Duration, Instant};

use poise_harness::common::{find_app, run};
use poise_harness::hosted::{HostedDesk, program};
use poise_harness::{HeadlessCompositor, wait};
use poise_ipc::IpcTreeNode;

/// A command that opens the window `busy` and writes its process id to `pids`. It connects to the
/// path in `socket`, once a test has written that ([`listens_at`]).
fn command(dir: &Path) -> String {
    let script = dir.join("app");
    let text = format!(
        "echo $$ >> {0}\nwhile [ ! -s {1} ]; do sleep 0.02; done\n\
         export XDG_RUNTIME_DIR=/ WAYLAND_DISPLAY=$(cat {1})\nsleep 600 | {2}\n",
        dir.join("pids").display(),
        dir.join("socket").display(),
        program("busy-window").display()
    );
    std::fs::write(&script, text).expect("script");
    format!("sh {}", script.display())
}

fn listens_at(dir: &Path, socket: &Path) {
    std::fs::write(dir.join("socket"), socket.to_str().expect("path")).expect("socket");
}

fn started(dir: &Path) -> Vec<String> {
    let pids = std::fs::read_to_string(dir.join("pids")).unwrap_or_default();
    pids.lines().map(str::to_owned).collect()
}

/// Ends what the test started, also what never got a window.
struct Ends<'a>(&'a Path);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        for pid in started(self.0) {
            let _ = std::process::Command::new("pkill")
                .args(["-P", &pid])
                .status();
        }
    }
}

fn start(commands: Vec<String>) -> HeadlessCompositor {
    let mut config = HeadlessCompositor::plain_config();
    config.keep_ready = commands;
    HeadlessCompositor::start_with_config(1000, 800, config)
}

fn count(comp: &HeadlessCompositor) -> usize {
    fn walk(n: &IpcTreeNode) -> usize {
        let below: usize = n.nodes.iter().chain(&n.floating_nodes).map(walk).sum();
        below + usize::from(n.app_id.as_deref() == Some("busy"))
    }
    walk(&comp.get_tree())
}

/// Long enough for a window that would map to be in the tree.
fn let_it_draw() {
    std::thread::sleep(Duration::from_millis(400));
}

#[test]
fn a_window_is_ready_before_its_command_runs() {
    let dir = tempfile::tempdir().expect("temp dir");
    let _ends = Ends(dir.path());
    let command = command(dir.path());
    let comp = start(vec![command.clone()]);
    listens_at(dir.path(), &comp.wayland_socket);
    wait::wait_for("the program to start", || started(dir.path()).len() == 1);
    let_it_draw();
    assert!(find_app(&comp.get_tree(), "busy").is_none(), "nobody asked");

    run(&comp, "workspace 7");
    let asked = Instant::now();
    run(&comp, &format!("exec {command}"));
    wait::wait_for("the window", || {
        find_app(&comp.get_tree(), "busy").is_some()
    });
    let took = asked.elapsed();
    let tree = comp.get_tree();
    let window = find_app(&tree, "busy").expect("window");
    assert!(window.focused);
    assert_eq!((window.rect.width, window.rect.height), (1000, 800));
    let here = comp.get_workspaces().into_iter().find(|w| w.focused);
    assert_eq!(here.expect("workspace").name, "7");
    // The next one starts a second after this one opened: so this one was the first.
    if took < Duration::from_millis(900) {
        assert_eq!(
            started(dir.path()).len(),
            1,
            "no program was started for it"
        );
    }

    wait::wait_for("the next one", || started(dir.path()).len() == 2);
    let_it_draw();
    assert_eq!(count(&comp), 1);
    run(&comp, &format!("exec {command}"));
    wait::wait_for("the second window", || count(&comp) == 2);
}

#[test]
fn another_command_starts_its_own_program() {
    let dir = tempfile::tempdir().expect("temp dir");
    let _ends = Ends(dir.path());
    let command = command(dir.path());
    let comp = start(vec![command.clone()]);
    listens_at(dir.path(), &comp.wayland_socket);
    wait::wait_for("the program to start", || started(dir.path()).len() == 1);
    let_it_draw();
    run(&comp, &format!("exec {command} other"));
    wait::wait_for("its window", || {
        find_app(&comp.get_tree(), "busy").is_some()
    });
    assert_eq!(started(dir.path()).len(), 2);
}

#[test]
fn a_ready_window_stays_ready_over_a_live_switch() {
    let dir = tempfile::tempdir().expect("temp dir");
    let _ends = Ends(dir.path());
    let command = command(dir.path());
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--keep-ready", &command]);
    listens_at(dir.path(), &desk.wayland_socket);
    wait::wait_for("the program to start", || started(dir.path()).len() == 1);
    let_it_draw();
    let (switched, reply) = desk.ctl(&["switch"]);
    assert!(switched, "{reply}");
    let_it_draw();
    assert!(desk.windows().is_empty(), "nobody asked");
    let reply = desk.command(&format!("exec {command}"));
    assert!(reply.contains("true"), "{reply}");
    wait::wait_for("the window", || desk.windows().len() == 1);
}
