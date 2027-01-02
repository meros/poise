//! Who may bring a window forward (`xdg_activation_v1`), and where an app was started.
//!
//! An app gets a token, hands it to another, and that one asks with it that its window come
//! forward. The shell hears whether the user stands behind the token
//! ([`Request::Activate`]). It does when Poise started the app itself, or when the client that
//! made the token names a serial of a key, a button, a touch or the pen that it got a short while
//! ago. A client that only wants attention names no serial (as niri reads it too).
//!
//! A token also says where its app was started ([`Place`]). The first window that comes with it
//! opens there, as in sway. An app that hands over no token is known by its process: the one that
//! Poise started, or a child of it.
//!
//! A token is good for one window, once.

use std::collections::{HashMap, VecDeque};

use poise_shell::{Event, Place, Request};
use poise_types::SurfaceId;
use poise_wayland::{ClientId, Serial, ShellEvent, Token};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::state::PoiseState;

/// How long a click counts: from the click to the token, and from the token to the request.
const USER_ACT_MS: u64 = 10_000;

/// How long an app may take to open its window where it was started. Sway gives it 30 s.
const START_MS: u64 = 60_000;

/// More of one client's presses than anybody makes in [`USER_ACT_MS`].
const ACTS_KEPT: usize = 1024;

/// A key, button, finger or pen that went down on a client.
#[derive(Debug)]
struct Act {
    client: ClientId,
    serial: Serial,
    at_ms: u64,
}

/// What Poise knows about a token.
#[derive(Debug)]
struct Origin {
    by_user: bool,
    at_ms: u64,
    place: Option<Place>,
}

/// An app that Poise started.
#[derive(Debug)]
struct Start {
    pid: i32,
    token: Token,
}

#[derive(Debug, Default)]
pub(crate) struct Activation {
    acts: VecDeque<Act>,
    /// The tokens that are good for something. A word that is not here is no token.
    tokens: HashMap<Token, Origin>,
    starts: Vec<Start>,
    /// Tokens that came for a surface that is not a window yet.
    early: HashMap<SurfaceId, Token>,
}

impl Activation {
    pub(crate) fn forget_surface(&mut self, surface: SurfaceId) {
        self.early.remove(&surface);
    }
}

/// The parent of a process, from the line in `/proc/<pid>/stat`. The name in it, in parentheses,
/// may hold anything.
fn parent_in_stat(stat: &str) -> Option<i32> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

pub(crate) fn parent_of(pid: i32) -> Option<i32> {
    parent_in_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

impl PoiseState {
    /// The user pressed something on `surface`, which heard of it with `serial`.
    pub(crate) fn user_acted_on(
        &mut self,
        surface: Option<&WlSurface>,
        serial: smithay::utils::Serial,
    ) {
        let (Some(client), Some(serial)) = (
            surface.and_then(Resource::client),
            Serial::new(serial.into()),
        ) else {
            return;
        };
        let now = self.now_ms();
        let acts = &mut self.activation.acts;
        acts.retain(|a| now.saturating_sub(a.at_ms) <= USER_ACT_MS);
        if acts.len() == ACTS_KEPT {
            acts.pop_front();
        }
        acts.push_back(Act {
            client: client.id(),
            serial,
            at_ms: now,
        });
    }

    /// Whether `serial` shows that the user did something in `client` a short while ago: it is
    /// not older than that act. Some name the serial with which they got the keyboard instead
    /// (Firefox, Xwayland), which counts while they have it, and only with an act as well.
    fn user_stands_behind(&self, client: &ClientId, serial: Serial) -> bool {
        let now = self.now_ms();
        let first = self
            .activation
            .acts
            .iter()
            .find(|a| a.client == *client && now.saturating_sub(a.at_ms) <= USER_ACT_MS);
        let Some(first) = first else {
            return false;
        };
        if Serial::next().is_before(serial) {
            return false;
        }
        if !serial.is_before(first.serial) {
            return true;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return false;
        };
        let has_it = keyboard
            .current_focus()
            .and_then(|s| s.client())
            .is_some_and(|c| c.id() == *client);
        has_it && keyboard.last_enter().map(u32::from) == Some(serial.raw())
    }

    /// Where a new window would open now.
    fn place_now(&mut self) -> Option<Place> {
        self.with_shell(|shell, _| shell.place())
    }

    /// What is known about `token`, and how many milliseconds ago it was made.
    fn origin(&self, token: &Token) -> Option<(&Origin, u64)> {
        let origin = self.activation.tokens.get(token)?;
        Some((origin, self.now_ms().saturating_sub(origin.at_ms)))
    }

    /// `token` is good from now on. Those that are too old go.
    fn keep_token(&mut self, token: Token, by_user: bool, place: Option<Place>) {
        let now = self.now_ms();
        let Activation { tokens, starts, .. } = &mut self.activation;
        tokens.retain(|_, origin| now.saturating_sub(origin.at_ms) <= START_MS);
        starts.retain(|s| tokens.contains_key(&s.token));
        let origin = Origin {
            by_user,
            at_ms: now,
            place,
        };
        tokens.insert(token, origin);
    }

    /// A token for an app that Poise starts, whose windows open at `place`.
    pub(crate) fn start_token(&mut self, place: Option<Place>) -> Token {
        let token = Token::random();
        self.keep_token(token.clone(), true, place);
        token
    }

    /// The app that got `token` runs as `pid`.
    pub(crate) fn app_started(&mut self, pid: u32, token: Token) {
        if let Ok(pid) = i32::try_from(pid) {
            self.activation.starts.push(Start { pid, token });
        }
    }

    /// The window of `surface` opens with `token`, as if its app had handed it over.
    pub(crate) fn token_for_window(&mut self, surface: &WlSurface, token: Token) {
        let surface = self.clients.surfaces.name(surface);
        self.activation.early.insert(surface, token);
    }

    /// The token of the app that opens a window: the one it handed over, else that of the
    /// process that Poise started.
    fn token_of(&self, surface: &WlSurface, pid: Option<i32>) -> Option<Token> {
        let known = |t: &&Token| self.origin(t).is_some_and(|(_, age)| age <= START_MS);
        let id = self.clients.surfaces.id(surface);
        let early = id.and_then(|id| self.activation.early.get(&id));
        if let Some(token) = early.filter(known) {
            return Some(token.clone());
        }
        if self.activation.starts.is_empty() {
            return None;
        }
        let mut pid = pid?;
        while pid > 1 {
            // A process id can come back: the newest one is meant.
            let mut starts = self.activation.starts.iter().rev();
            if let Some(start) = starts.find(|s| s.pid == pid) {
                return Some(&start.token).filter(known).cloned();
            }
            pid = parent_of(pid)?;
        }
        None
    }

    /// Where the app that opens a window was started. `take`: the window opens now, and what
    /// comes after it goes where the user is.
    pub(crate) fn started_at(
        &mut self,
        surface: &WlSurface,
        pid: Option<i32>,
        take: bool,
    ) -> Option<Place> {
        let token = self.token_of(surface, pid);
        let place = (token.as_ref()).and_then(|t| self.origin(t)?.0.place.clone());
        if take {
            if let Some(id) = self.clients.surfaces.id(surface) {
                self.activation.forget_surface(id);
            }
            if let Some(token) = token {
                self.use_up(&token);
            }
        }
        place
    }

    fn use_up(&mut self, token: &Token) {
        self.activation.tokens.remove(token);
        self.activation.starts.retain(|s| s.token != *token);
    }

    pub(crate) fn shell_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::TokenMade {
                token,
                client,
                serial,
            } => {
                let by_user = serial.is_some_and(|s| self.user_stands_behind(&client, s));
                let place = self.place_now();
                self.keep_token(token, by_user, place);
            }
            ShellEvent::Activate { surface, token } => self.activate(surface, token),
            ShellEvent::WindowWished { window, wish } => self.window_wished(window, wish),
            ShellEvent::WorkspacesAsked(all) => {
                for workspace in all {
                    self.deliver(&poise_shell::Event::WorkspaceAsked { workspace });
                }
            }
            ShellEvent::ShortcutsAsked {
                session,
                app,
                shortcuts,
            } => self.ask_for_shortcuts(session, app, shortcuts),
            ShellEvent::ShortcutsGone { session } => {
                self.deliver(&Event::ShortcutsGone { session })
            }
        }
    }

    fn activate(&mut self, surface: SurfaceId, token: Token) {
        let Some((origin, age)) = self.origin(&token) else {
            return;
        };
        let by_user = origin.by_user && age <= USER_ACT_MS;
        let Some(&window) = self.surface_to_window.get(&surface) else {
            // It says where the window opens. A new window gets the focus there by itself.
            self.activation.early.insert(surface, token);
            return;
        };
        self.use_up(&token);
        self.deliver(&Event::Request {
            window,
            request: Request::Activate { by_user },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_name_hides_no_parent() {
        assert_eq!(parent_in_stat("12 (sh) S 7 12 12 0"), Some(7));
        assert_eq!(parent_in_stat("12 (a ) S 1 (b) R 34 12"), Some(34));
        assert_eq!(parent_in_stat("12"), None);
        assert_eq!(parent_of(i32::MAX), None);
        let me = std::process::id() as i32;
        assert_eq!(
            parent_of(me),
            i32::try_from(std::os::unix::process::parent_id()).ok()
        );
    }
}
