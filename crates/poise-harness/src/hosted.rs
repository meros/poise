//! A session under a real `poise-host` process, whose Poise tests can kill, hang and replace.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use poise_ai::AiClient;
use poise_golden::Golden as _;
use poise_ipc::{IpcClient, IpcTreeNode, IpcWorkspace};
use poise_render::RgbaFrame;
use serde_json::{Value, json};
use tempfile::TempDir;

/// How long a switch may take on a busy test machine.
const LIMIT: Duration = Duration::from_secs(30);

pub struct HostedDesk {
    tmp: TempDir,
    host: Child,
    log: Arc<Mutex<String>>,
    pub wayland_socket: PathBuf,
    pub ipc_socket: PathBuf,
    pub ai_socket: PathBuf,
}

impl HostedDesk {
    /// Every Poise that gets ready counts as good, so tests can kill as often as they like.
    #[must_use]
    pub fn start() -> Self {
        Self::start_with(&["--probation", "0"], &[])
    }

    /// `host_args` go to the host, `poise_args` to every Poise it starts.
    ///
    /// # Panics
    /// The session does not come up.
    #[must_use]
    pub fn start_with(host_args: &[&str], poise_args: &[&str]) -> Self {
        Self::start_in(&[], host_args, poise_args)
    }

    /// With a seat that nobody else has: `ctl session away` and `back` play the console switch, and
    /// each answer of its logind takes `slow`.
    #[must_use]
    pub fn start_with_seat(slow: Duration, host_args: &[&str], poise_args: &[&str]) -> Self {
        let slow = slow.as_millis().to_string();
        let env = [
            ("LIBSEAT_BACKEND", "noop"),
            ("POISE_TEST_SLOW_SEAT", slow.as_str()),
        ];
        let args = [&["--probation", "0", "--seat"], host_args].concat();
        Self::start_in(&env, &args, poise_args)
    }

    fn start_in(env: &[(&str, &str)], host_args: &[&str], poise_args: &[&str]) -> Self {
        let tmp = TempDir::new().expect("runtime dir");
        let wayland_socket = tmp.path().join("wayland-test");
        let ipc_socket = tmp.path().join("ipc.sock");
        let ai_socket = tmp.path().join("ai.sock");
        let mut cmd = Command::new(program("test-host"));
        cmd.arg("--socket")
            .arg(&wayland_socket)
            .args(host_args)
            .arg("--")
            .args(poise_command(tmp.path(), poise_args))
            .env("XDG_RUNTIME_DIR", tmp.path())
            .env("XDG_STATE_HOME", tmp.path())
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stderr(Stdio::piped());
        let mut host = cmd.spawn().expect("start test-host");
        let log = Arc::new(Mutex::new(String::new()));
        let stderr = host.stderr.take().expect("stderr");
        let copy = log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                // Shown by the test runner when the test fails.
                eprintln!("{line}");
                let mut log = copy.lock().expect("log");
                log.push_str(&line);
                log.push('\n');
            }
        });
        let desk = Self {
            tmp,
            host,
            log,
            wayland_socket,
            ipc_socket,
            ai_socket,
        };
        desk.wait_for(1);
        desk
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        self.tmp.path()
    }

    /// What the host and Poise have written so far.
    ///
    /// # Panics
    /// The reader has panicked.
    #[must_use]
    pub fn log(&self) -> String {
        self.log.lock().expect("log").clone()
    }

    #[must_use]
    pub fn host_pid(&self) -> i32 {
        self.host.id() as i32
    }

    /// The command for a Poise of this session, with other arguments.
    #[must_use]
    pub fn poise_command(&self, args: &[&str]) -> Vec<String> {
        poise_command(self.tmp.path(), args)
    }

    /// Ask the host, as `poise-host ctl` does. `None` when it is gone.
    #[must_use]
    pub fn ask(&self, request: &Value) -> Option<Value> {
        let mut sock = UnixStream::connect(self.wayland_socket.with_extension("host")).ok()?;
        sock.set_read_timeout(Some(Duration::from_secs(60))).ok()?;
        let frame = request.to_string();
        sock.write_all(&(frame.len() as u32).to_ne_bytes()).ok()?;
        sock.write_all(frame.as_bytes()).ok()?;
        let mut len = [0; 4];
        sock.read_exact(&mut len).ok()?;
        let mut reply = vec![0; u32::from_ne_bytes(len) as usize];
        sock.read_exact(&mut reply).ok()?;
        serde_json::from_slice(&reply).ok()
    }

    /// Run `poise-host ctl <args>` against this host; its exit status and output.
    ///
    /// # Panics
    /// The program does not run.
    #[must_use]
    pub fn ctl(&self, args: &[&str]) -> (bool, Value) {
        let out = Command::new(program("test-host"))
            .arg("--admin-socket")
            .arg(self.wayland_socket.with_extension("host"))
            .arg("ctl")
            .args(args)
            .output()
            .expect("run poise-host ctl");
        let reply = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.success(), reply)
    }

    /// Run `poise-host ctl <args>` with nobody who reads what it prints, as `| grep -q` does.
    ///
    /// # Panics
    /// The program does not run.
    #[must_use]
    pub fn ctl_unread(&self, args: &[&str]) -> Output {
        let (reader, writer) = std::os::unix::net::UnixStream::pair().expect("a pair of sockets");
        drop(reader);
        Command::new(program("test-host"))
            .arg("--admin-socket")
            .arg(self.wayland_socket.with_extension("host"))
            .arg("ctl")
            .args(args)
            .stdout(std::os::fd::OwnedFd::from(writer))
            .stderr(Stdio::piped())
            .output()
            .expect("run poise-host ctl")
    }

    /// # Panics
    /// The host is gone.
    #[must_use]
    pub fn status(&self) -> Value {
        self.ask(&json!({"cmd": "status"})).expect("host status")
    }

    /// # Panics
    /// No Poise runs.
    #[must_use]
    pub fn poise_pid(&self) -> i32 {
        self.status()["poise_pid"].as_i64().expect("poise pid") as i32
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.status()["generation"].as_u64().unwrap_or(0)
    }

    /// Wait until Poise number `generation` (or a later one) runs and has all apps.
    ///
    /// # Panics
    /// That takes too long.
    pub fn wait_for(&self, generation: u64) -> Value {
        let until = Instant::now() + LIMIT;
        loop {
            let status = self.ask(&json!({"cmd": "status"}));
            if let Some(status) = &status
                && status["ready"] == true
                && status["generation"].as_u64() >= Some(generation)
            {
                return status.clone();
            }
            assert!(
                Instant::now() < until,
                "Poise {generation} is not ready: {status:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `kill -9` the running Poise, without waiting.
    pub fn kill(&self) -> u64 {
        // Right after a kill there may be no Poise for a moment.
        let until = Instant::now() + LIMIT;
        loop {
            let status = self.status();
            if let Some(pid) = status["poise_pid"].as_i64() {
                signal(pid as i32, libc::SIGKILL);
                return status["generation"].as_u64().unwrap_or(0) + 1;
            }
            assert!(Instant::now() < until, "no Poise to kill");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `kill -9` the running Poise and wait for the next one.
    pub fn kill_and_wait(&self) -> Value {
        let next = self.kill();
        self.wait_for(next)
    }

    /// # Panics
    /// IPC does not work.
    #[must_use]
    pub fn ipc(&self) -> IpcClient {
        IpcClient::connect(&self.ipc_socket).expect("connect SWAYSOCK")
    }

    /// # Panics
    /// AI IPC does not work.
    #[must_use]
    pub fn ai(&self) -> AiClient {
        AiClient::connect(&self.ai_socket).expect("connect POISE_AI_SOCK")
    }

    /// # Panics
    /// IPC does not work.
    #[must_use]
    pub fn command(&self, cmd: &str) -> String {
        self.ipc().run_command(cmd).expect("run_command")
    }

    /// Let `ms` pass for a Poise with `--manual-clock`.
    ///
    /// # Panics
    /// Poise does not do it.
    pub fn tick(&self, ms: u64) {
        let reply = self.command(&format!("poise_tick {ms}"));
        assert!(reply.contains("tick_ms"), "{reply}");
    }

    /// Wait until the host has what the next Poise needs to know. Poise saves it a moment after it
    /// changed, and a kill before that loses the change.
    ///
    /// # Panics
    /// That takes too long.
    pub fn wait_until_saved(&self) {
        let until = Instant::now() + LIMIT;
        loop {
            let dump: Value = serde_json::from_str(&self.inspect("dump")).expect("json");
            let told = dump["host_is_told"].as_bool();
            if told.expect("the dump says what the host knows") {
                return;
            }
            assert!(Instant::now() < until, "the host is not told");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Look inside Poise ([`IpcClient::inspect`]).
    ///
    /// # Panics
    /// IPC does not work.
    #[must_use]
    pub fn inspect(&self, what: &str) -> String {
        self.ipc().inspect(what).expect("inspect")
    }

    /// # Panics
    /// IPC does not work.
    #[must_use]
    pub fn tree(&self) -> IpcTreeNode {
        let json = self.ipc().get_tree_json().expect("get_tree");
        serde_json::from_str(&json).expect("valid tree json")
    }

    /// # Panics
    /// IPC does not work.
    #[must_use]
    pub fn workspaces(&self) -> Vec<IpcWorkspace> {
        let json = self.ipc().get_workspaces_json().expect("get_workspaces");
        serde_json::from_str(&json).expect("valid workspaces json")
    }

    /// Windows as (name, node id, rectangle, focused), in tree order.
    #[must_use]
    pub fn windows(&self) -> Vec<(String, i64, [i64; 4], bool)> {
        let json = self.ipc().get_tree_json().expect("get_tree");
        let tree: Value = serde_json::from_str(&json).expect("valid tree json");
        let mut found = Vec::new();
        collect_windows(&tree, &mut found);
        found
    }

    /// The identifier of every window in the tree, with its title.
    #[must_use]
    pub fn identifiers(&self) -> BTreeMap<String, String> {
        fn walk(node: &Value, found: &mut BTreeMap<String, String>) {
            if let Some(id) = node["foreign_toplevel_identifier"].as_str() {
                let name = node["name"].as_str().unwrap_or_default();
                found.insert(id.to_owned(), name.to_owned());
            }
            for list in ["nodes", "floating_nodes"] {
                for child in node[list].as_array().into_iter().flatten() {
                    walk(child, found);
                }
            }
        }
        let json = self.ipc().get_tree_json().expect("get_tree");
        let mut found = BTreeMap::new();
        walk(&serde_json::from_str(&json).expect("tree json"), &mut found);
        found
    }

    /// What the screen shows. Needs a Poise with `--gles`. `None` when there is no Poise to ask.
    #[must_use]
    pub fn picture(&self) -> Option<RgbaFrame> {
        let path = self.tmp.path().join("screen.png");
        let cmd = format!("poise_capture_png {}", path.display());
        // Not `IpcClient`: it gives up after 5 s, and a software renderer that many tests share
        // can take longer.
        let mut sock = UnixStream::connect(&self.ipc_socket).ok()?;
        sock.set_read_timeout(Some(LIMIT)).ok()?;
        let mut frame = b"i3-ipc".to_vec();
        frame.extend((cmd.len() as u32).to_ne_bytes());
        frame.extend(0u32.to_ne_bytes()); // RUN_COMMAND
        frame.extend(cmd.as_bytes());
        sock.write_all(&frame).ok()?;
        let mut header = [0; 14];
        sock.read_exact(&mut header).ok()?;
        let len = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
        let mut reply = vec![0; len];
        sock.read_exact(&mut reply).ok()?;
        let reply: Value = serde_json::from_slice(&reply).ok()?;
        (reply["success"] == true).then(|| RgbaFrame::load_png(&path).expect("picture"))
    }

    /// Wait until the session has ended, and return the exit code of the host.
    ///
    /// # Panics
    /// The host does not end.
    pub fn wait_end(&mut self) -> Option<i32> {
        let until = Instant::now() + LIMIT;
        while Instant::now() < until {
            if let Ok(Some(status)) = self.host.try_wait() {
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the host did not end");
    }
}

fn collect_windows(node: &Value, found: &mut Vec<(String, i64, [i64; 4], bool)>) {
    if node["pid"].is_i64() && node["app_id"].is_string() {
        let r = &node["rect"];
        let side = |n: &str| r[n].as_i64().unwrap_or(-1);
        found.push((
            node["name"].as_str().unwrap_or_default().to_owned(),
            node["id"].as_i64().unwrap_or(-1),
            [side("x"), side("y"), side("width"), side("height")],
            node["focused"] == true,
        ));
    }
    for list in ["nodes", "floating_nodes"] {
        for child in node[list].as_array().into_iter().flatten() {
            collect_windows(child, found);
        }
    }
}

impl Drop for HostedDesk {
    fn drop(&mut self) {
        if matches!(self.host.try_wait(), Ok(None)) {
            let poise = self
                .ask(&json!({"cmd": "status"}))
                .and_then(|s| s["poise_pid"].as_i64());
            signal(self.host_pid(), libc::SIGTERM);
            let until = Instant::now() + Duration::from_secs(5);
            while matches!(self.host.try_wait(), Ok(None)) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if matches!(self.host.try_wait(), Ok(None)) {
                let _ = self.host.kill();
                let _ = self.host.wait();
                if let Some(pid) = poise {
                    signal(pid as i32, libc::SIGKILL);
                }
            }
        }
    }
}

pub fn signal(pid: i32, signal: i32) {
    assert!(pid > 1);
    // SAFETY: plain kill(2) on a process of this test.
    unsafe {
        libc::kill(pid, signal);
    }
}

fn poise_command(dir: &Path, args: &[&str]) -> Vec<String> {
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let mut command = vec![
        program("test-poise").to_string_lossy().into_owned(),
        "--ipc-socket".into(),
        path("ipc.sock"),
        "--ai-socket".into(),
        path("ai.sock"),
    ];
    command.extend(args.iter().map(|a| (*a).to_owned()));
    command
}

/// A binary of this package. Tests run from `target/<profile>/deps`, the binaries are one up.
pub fn program(name: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(format!("CARGO_BIN_EXE_{name}")) {
        return path.into();
    }
    let test = std::env::current_exe().expect("path of the test");
    let dirs = test.ancestors().skip(1).take(2);
    let found = dirs.map(|d| d.join(name)).find(|p| p.is_file());
    found.unwrap_or_else(|| panic!("{name} is not built"))
}
