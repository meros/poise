//! A lock screen, with three ways out: a key or a click, a limit of ten seconds, and another
//! process that unlocks when this one dies.

use std::io::Read as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::{A, RawClient, Window};
use crate::stage::{App, Stage};

pub static CASE: Case = Case {
    name: "lock",
    group: Group::Picture,
    title: "A lock screen",
    to_do: "Press a key or click. After ten seconds it unlocks by itself.",
    expect: "The screen shows only the lock. Then the window has the keyboard again.",
    needs: &[Need::Global("ext_session_lock_manager_v1", 1)],
    changes: Some("It locks the screen for ten seconds at most. Any key or click unlocks it."),
    run,
};

const LIMIT: Duration = Duration::from_secs(10);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A window", "")?;
    s.focus(app, window)?;
    let locker = s.app("lock screen")?;
    s.keyboard(locker)?;
    s.pointer(locker)?;
    let manager = s.global(locker, "ext_session_lock_manager_v1")?;
    let guard = guard();
    let lock = s[locker].call(manager, "lock", vec![]);
    let locked = locked(s, (app, window), locker, lock);
    // Whatever happened: also when somebody stopped the case, or an answer was wrong.
    // The answer decides how the lock may be ended.
    s[locker].wait(|c| c.count(lock, "locked") + c.count(lock, "finished") > 0);
    let held = s[locker].count(lock, "locked") > 0;
    let ended = s[locker].count(lock, "finished") > 0;
    if held || ended {
        let end = if held {
            "unlock_and_destroy"
        } else {
            "destroy"
        };
        s[locker].call(lock, end, vec![]);
    }
    let free = (held || ended) && s[locker].try_roundtrip();
    // Otherwise it goes to work when this function ends, since its pipe breaks then.
    if free && let Some(mut guard) = guard {
        let _ = guard.kill();
        let _ = guard.wait();
    }
    locked?;
    s.expect("The window has the keyboard again", |s| {
        s.has_focus(app, window)
    })
}

fn locked(s: &mut Stage, (app, window): (App, Window), locker: App, lock: u32) -> Outcome {
    // A lock may only hold when each screen has a picture of it.
    let (screen, _) = s[locker].globals["wl_output"][0];
    let screens: Vec<(u32, u32)> = s[locker].globals["wl_output"].clone();
    let mut faces = Vec::new();
    for (name, version) in screens {
        let output = if name == screen {
            s.global(locker, "wl_output")?
        } else {
            s[locker].bind("wl_output", name, version.min(4))
        };
        let surface = s[locker].surface();
        let of = vec![A::O(surface), A::O(output)];
        let role = s[locker].call(lock, "get_lock_surface", of);
        faces.push(Window {
            surface,
            xdg: role,
            role,
        });
    }
    for face in &faces {
        s.pump_until(s.options.answer, |s| {
            s[locker].count(face.role, "configure") > 0
        })?;
        let last = s[locker].of(face.role, "configure").last();
        let size = last.map(|e| (e.int(1), e.int(2)));
        let Some((w, h)) = size.filter(|(w, h)| *w > 0 && *h > 0) else {
            return Err(Stop::Failed("A screen gives no size to its lock.".into()));
        };
        let picture = crate::stage::face((w, h), "Locked", "Press a key or click to unlock.");
        s[locker].draw_pixels(face.surface, w, h, &picture);
    }
    s.expect("The screen is locked", |s| {
        s[locker].count(lock, "locked") > 0
    })?;
    s.expect("The window does not have the keyboard", |s| {
        !s.has_focus(app, window)
    })?;
    s.expect("The lock screen has it", |s| {
        faces.iter().any(|f| s.has_focus(locker, *f))
    })?;
    if s.has_hands() {
        return Ok(());
    }
    let keyboard = s.keyboard(locker)?;
    let touched = s.pump_until(LIMIT, |s| {
        s[locker].count(keyboard, "key") > 0 || !s.presses(locker).is_empty()
    })?;
    s.note(if touched {
        "Somebody unlocked it"
    } else {
        "The time was over"
    });
    Ok(())
}

/// The other process. None in a test of Poise, which has no `fussy` to start.
fn guard() -> Option<Child> {
    let own = std::env::current_exe().ok()?;
    if own.file_name()? != "fussy" {
        return None;
    }
    let mut command = Command::new(own);
    command.arg("unlock-when-gone").stdin(Stdio::piped());
    // Ctrl+C in the terminal is not for it.
    command.process_group(0).spawn().ok()
}

/// What the other process does: wait until the pipe from the first one breaks. A lock whose app
/// has died can be taken over, and then ended.
pub fn unlock_when_gone() {
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    for _ in 0..50 {
        let socket = crate::offers::display().and_then(|d| UnixStream::connect(d).ok());
        let Some(socket) = socket else { return };
        let mut client = RawClient::on(socket);
        if client.try_roundtrip() && client.globals.contains_key("ext_session_lock_manager_v1") {
            let manager = client.global("ext_session_lock_manager_v1");
            let lock = client.call(manager, "lock", vec![]);
            client.wait(|c| c.count(lock, "locked") + c.count(lock, "finished") > 0);
            if client.count(lock, "locked") > 0 {
                client.call(lock, "unlock_and_destroy", vec![]);
                client.try_roundtrip();
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
