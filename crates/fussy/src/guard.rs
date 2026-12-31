//! The last way out of a case that would leave the screen locked or dark: another process, which puts
//! that right when this one dies.

use std::io::Read as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::client::{A, RawClient};

/// The hidden command of `fussy` for it.
pub const COMMAND: &str = "undo-when-gone";

/// What it puts right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undo {
    Lock,
    DarkScreen,
}

impl Undo {
    const fn name(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::DarkScreen => "dark-screen",
        }
    }
}

/// The other process. It goes to work when this is dropped, or when this process dies.
pub struct Guard(Option<Child>);

impl Guard {
    /// In a test of Poise there is no `fussy` to start, and then nothing guards.
    #[must_use]
    pub fn start(undo: Undo) -> Self {
        let own = std::env::current_exe().ok();
        let own = own.filter(|p| p.file_name().is_some_and(|n| n == "fussy"));
        Self(own.and_then(|own| {
            let mut command = Command::new(own);
            command.args([COMMAND, undo.name()]).stdin(Stdio::piped());
            // Ctrl+C in the terminal is not for it.
            command.process_group(0).spawn().ok()
        }))
    }

    /// All is right again.
    pub fn done(mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What the other process does: wait until the pipe from the first one breaks, and then try for a
/// few seconds. Returns whether it knows what to do.
#[must_use]
pub fn wait_and_undo(what: &str) -> bool {
    let all = [Undo::Lock, Undo::DarkScreen];
    let Some(undo) = all.into_iter().find(|u| u.name() == what) else {
        return false;
    };
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    for _ in 0..50 {
        let socket = crate::offers::display().and_then(|d| UnixStream::connect(d).ok());
        let Some(socket) = socket else { break };
        let mut client = RawClient::on(socket);
        let done = client.try_roundtrip()
            && match undo {
                Undo::Lock => unlock(&mut client),
                Undo::DarkScreen => light(&mut client),
            };
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// A lock whose app has died can be taken over, and then ended.
fn unlock(client: &mut RawClient) -> bool {
    if !client.globals.contains_key("ext_session_lock_manager_v1") {
        return false;
    }
    let manager = client.global("ext_session_lock_manager_v1");
    let lock = client.call(manager, "lock", vec![]);
    client.wait(|c| c.count(lock, "locked") + c.count(lock, "finished") > 0);
    if client.count(lock, "locked") == 0 {
        return false;
    }
    client.call(lock, "unlock_and_destroy", vec![]);
    client.try_roundtrip()
}

/// Every screen on.
fn light(client: &mut RawClient) -> bool {
    let known = |c: &RawClient, name: &str| c.globals.contains_key(name);
    if !known(client, "zwlr_output_power_manager_v1") || !known(client, "wl_output") {
        return false;
    }
    let manager = client.global("zwlr_output_power_manager_v1");
    for (name, _) in client.globals["wl_output"].clone() {
        let output = client.bind("wl_output", name, 1);
        let power = client.call(manager, "get_output_power", vec![A::O(output)]);
        client.call(power, "set_mode", vec![A::U(1)]);
    }
    client.try_roundtrip()
}
