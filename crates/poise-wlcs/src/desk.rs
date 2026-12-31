//! The headless Poise of one test, and how WLCS's wishes reach it: through its Wayland socket and
//! its IPC, as an app and a user do.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use poise_config::sway::parse_sway_config;
use poise_harness::HeadlessCompositor;
use poise_ipc::IpcTreeNode;

/// Powers of two: a touchscreen gives its places as parts of the screen, and these parts are exact.
const WIDTH: u32 = 2048;
const HEIGHT: u32 = 1024;

const TOUCHSCREEN: &str = "1:1:wlcs";

/// WLCS says where each window goes and counts from the window's own corner. So windows are where
/// they belong at once, and [`Desk::place`] takes their title bars away. They are on a floating desktop,
/// where each is as large as its app makes it. Their corners are square: outside a round one nothing of the
/// window is there to hit. No change waits for an app to draw (`settle_hold_ms`):
/// the app is WLCS, which waits for us.
const CONFIG: &str = "\
xwayland disable
animation_duration_ms 0
floating_snap off
corner_radius 0
settle_hold_ms 0
";

/// An app of WLCS, which Poise knows by its process.
struct App {
    pid: libc::pid_t,
    /// Its `wl_surface` ids, and the windows they turned out to be.
    windows: HashMap<u32, u64>,
}

pub struct Desk {
    poise: HeadlessCompositor,
    /// By the app's end of its connection.
    apps: HashMap<RawFd, App>,
    /// The process of every app so far. They have ended, and are only waited for at the end, so that
    /// no process id comes twice.
    pids: Vec<libc::pid_t>,
    touches: u32,
}

impl Desk {
    pub fn start() -> Self {
        let config = parse_sway_config(CONFIG);
        let poise = HeadlessCompositor::start_with_config(WIDTH, HEIGHT, config);
        let desk = Self {
            poise,
            apps: HashMap::new(),
            pids: Vec::new(),
            touches: 0,
        };
        desk.run("poise_engine floating");
        desk.run(&format!("poise_test_screen_device add touch {TOUCHSCREEN}"));
        // Out of the way of windows that open in the middle: WLCS counts what the pointer enters.
        desk.run(&format!("poise_motion_abs {} {}", WIDTH - 1, HEIGHT - 1));
        desk
    }

    /// Run a command. When this returns, Poise has done it.
    fn run(&self, command: &str) {
        let reply = self.poise.run_command(command);
        if !reply.replace(' ', "").contains("\"success\":true") {
            eprintln!("poise-wlcs: `{command}` failed: {reply}");
        }
    }

    /// Bring the scene up to date, as the next frame would. Input goes to what the scene shows, and a
    /// person acts on what is on the screen.
    fn show(&self) {
        self.run("poise_tick 0");
    }

    /// Run a command that acts as a pointer.
    pub fn point(&self, command: &str) {
        self.show();
        self.run(command);
    }

    pub fn new_app(&mut self) -> io::Result<RawFd> {
        let (socket, pid) = connect_as_process(&self.poise.wayland_socket)?;
        self.pids.push(pid);
        let app = App {
            pid,
            windows: HashMap::new(),
        };
        // WLCS closes it.
        let fd = std::os::fd::IntoRawFd::into_raw_fd(socket);
        self.apps.insert(fd, app);
        Ok(fd)
    }

    /// Put the window of `surface`, of the app on `fd`, at this place.
    pub fn place(&mut self, fd: RawFd, surface: u32, x: i32, y: i32) {
        let tree = self.poise.get_tree();
        let Some(app) = self.apps.get_mut(&fd) else {
            eprintln!("poise-wlcs: no app is on file {fd}");
            return;
        };
        let mut there = Vec::new();
        windows_of(&tree, app.pid, &mut there);
        app.windows.retain(|_, window| there.contains(window));
        let window = app.windows.get(&surface).copied().or_else(|| {
            there.retain(|window| !app.windows.values().any(|known| known == window));
            // The newest: most tests place a window right after they made it. Which window has which
            // surface is not in the IPC, so for a test that makes several first this is a guess.
            if there.len() > 1 {
                eprintln!("poise-wlcs: surface {surface} may be any of the windows {there:?}");
            }
            there.into_iter().max()
        });
        let Some(window) = window else {
            eprintln!("poise-wlcs: surface {surface} has no window to place");
            return;
        };
        app.windows.insert(surface, window);
        self.run(&format!(
            "[con_id={window}] border none, move absolute position {x} {y}"
        ));
        self.show();
    }

    /// A finger that is not down yet.
    pub fn new_touch(&mut self) -> u32 {
        self.touches += 1;
        self.touches - 1
    }

    pub fn touch(&self, what: &str, slot: u32, place: Option<(f64, f64)>) {
        self.show();
        let place = place.map_or_else(String::new, |(x, y)| {
            format!(" {} {}", x / f64::from(WIDTH), y / f64::from(HEIGHT))
        });
        self.run(&format!(
            "poise_test_touch {TOUCHSCREEN} {what} {slot}{place}"
        ));
        self.run(&format!("poise_test_touch {TOUCHSCREEN} frame"));
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        for pid in &self.pids {
            // SAFETY: our own child, which nothing else waits for.
            unsafe { libc::waitpid(*pid, std::ptr::null_mut(), 0) };
        }
    }
}

fn windows_of(node: &IpcTreeNode, pid: i32, found: &mut Vec<u64>) {
    if node.pid == Some(pid) {
        found.push(node.id);
    }
    for child in node.nodes.iter().chain(&node.floating_nodes) {
        windows_of(child, pid, found);
    }
}

/// Connect to the socket at `path` as a process of its own. All apps of WLCS are in one process, and
/// Poise asks the kernel who connected: this way it can tell them apart, as it can real apps.
fn connect_as_process(path: &Path) -> io::Result<(OwnedFd, libc::pid_t)> {
    // SAFETY: plain system calls. `address` is as large as we say, and what runs between `fork` and
    // `_exit` in the child, where other threads may have held any lock, takes none and allocates
    // nothing.
    unsafe {
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = path.as_os_str().as_bytes();
        if bytes.len() >= address.sun_path.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for (to, from) in address.sun_path.iter_mut().zip(bytes) {
            *to = *from as libc::c_char;
        }
        let socket = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = OwnedFd::from_raw_fd(socket);
        let raw = socket.as_raw_fd();
        let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        let pid = libc::fork();
        if pid == 0 {
            let done = libc::connect(raw, (&raw const address).cast(), size);
            libc::_exit(i32::from(done != 0));
        }
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut info: libc::siginfo_t = std::mem::zeroed();
        // It has ended after this, and keeps its process id.
        while libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        ) != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if info.si_status() != 0 {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        Ok((socket, pid))
    }
}
