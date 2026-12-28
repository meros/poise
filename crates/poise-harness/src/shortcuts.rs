//! What a portal does for an app that wants global shortcuts (`poise_global_shortcuts_v1`).

use std::path::Path;

use serde_json::json;

use crate::raw_client::{A, RawClient};

/// (name, description, trigger)
pub type Wish<'a> = (&'a str, &'a str, &'a str);

/// The shortcuts of an app, in the order it asked for them.
#[derive(Debug, Clone)]
pub struct AppSession {
    pub session: u32,
    pub shortcuts: Vec<u32>,
}

/// Ask for `wishes` in the name of `app`, without waiting for the answer.
pub fn ask(client: &mut RawClient, app: &str, wishes: &[Wish<'_>]) -> AppSession {
    let manager = client.global("poise_global_shortcuts_manager_v1");
    let session = client.call(manager, "create_session", vec![A::S(app)]);
    let shortcuts = wishes
        .iter()
        .map(|(name, description, trigger)| {
            let args = vec![A::S(name), A::S(description), A::S(trigger)];
            client.call(session, "add_shortcut", args)
        })
        .collect();
    client.call(session, "bind", vec![]);
    client.flush();
    AppSession { session, shortcuts }
}

/// The `pressed` and `released` that `shortcut` has heard, in order.
#[must_use]
pub fn heard(client: &RawClient, shortcut: u32) -> Vec<String> {
    let of = client.events.iter().filter(|e| e.object == shortcut);
    of.filter(|e| e.name != "keys")
        .map(|e| e.name.clone())
        .collect()
}

/// The keys that `shortcut` was last told, and their state.
#[must_use]
pub fn keys(client: &RawClient, shortcut: u32) -> Option<(String, u32)> {
    let mut of = client.events.iter().rev().filter(|e| e.object == shortcut);
    of.find(|e| e.name == "keys")
        .map(|e| (e.text(0), e.word(1)))
}

/// Write the memory of a Poise whose user allowed `wishes` to `app`. `state_home` is its
/// `XDG_STATE_HOME`.
///
/// # Panics
/// The file cannot be written.
pub fn allowed_before(state_home: &Path, app: &str, wishes: &[Wish<'_>]) {
    let list: Vec<_> = wishes
        .iter()
        .map(|(name, description, trigger)| {
            json!({ "name": name, "description": description, "trigger": trigger })
        })
        .collect();
    let dir = state_home.join("poise");
    std::fs::create_dir_all(&dir).expect("state folder");
    let text = json!({ "apps": { app: list } }).to_string();
    std::fs::write(dir.join(poise_shell_i3::app_shortcuts::FILE), text).expect("write the memory");
}
