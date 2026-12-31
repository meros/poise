//! What the engine knows to be true: windows as their clients describe them, outputs, input
//! devices and the seat. The engine owns it and changes it in its protocol handlers; everybody
//! else gets `&World`.
//!
//! The engine also gives out the ids here: a [`WindowId`] at a window's initial commit, an
//! [`OutputId`] when an output appears. Neither is ever used twice in one process. A window keeps
//! its id over a live switch through the session ([`World::raise_window_ids`]); an output does
//! not, it is matched by name.

use std::collections::BTreeMap;

use poise_math::{Point, Rect};
use poise_types::{DisabledOutput, OutputId, OutputModeInfo, OutputTransform, WindowId};

use crate::{DecorationWish, KeySource, Modifiers};

/// The engine's description of everything a shell may read.
#[derive(Debug, Clone, Default)]
pub struct World {
    windows: BTreeMap<WindowId, WindowInfo>,
    outputs: BTreeMap<OutputId, OutputInfo>,
    heads: BTreeMap<OutputId, OutputHead>,
    disabled_outputs: Vec<DisabledOutput>,
    devices: Vec<InputDevice>,
    seat: Seat,
    /// Of the keyboards that hold any.
    modifiers: BTreeMap<KeySource, Modifiers>,
    now_ms: u64,
    /// See [`World::window_identifier`].
    window_token: String,
    next_window_id: u64,
    next_output_id: u64,
    names_rev: u64,
}

/// A window as its client describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowInfo {
    pub title: String,
    pub app_id: String,
    /// Set for a window of an X11 client (through `xwayland-satellite`).
    pub x11: Option<X11Properties>,
    pub pid: Option<i32>,
    /// `xdg_toplevel.set_parent`, when the parent is a window.
    pub parent: Option<WindowId>,
    /// The client named a parent, also one that is not a window (yet).
    pub has_parent: bool,
    /// The client said it blocks its parent (`_NET_WM_STATE_MODAL`; Wayland has no such hint
    /// yet, so this is `false` for every window today).
    pub modal: bool,
    /// In logical pixels; 0 means no limit in that direction, as in `xdg_toplevel.set_min_size`.
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    /// What the client asked for with `xdg-decoration`.
    pub decoration: DecorationWish,
    /// The client wants attention. Poise keeps no urgency yet, so this stays `false`.
    pub urgent: bool,
    /// The committed window geometry, in logical pixels.
    pub size: (i32, i32),
    /// The window has a buffer.
    pub has_content: bool,
    /// Where its app was started ([`crate::Shell::place`]), when the engine knows. Set before
    /// the window opens, and never changed after.
    pub started_at: Option<Place>,
    /// A drag of its app carries it when it opens, by this point of its content
    /// ([`crate::Request::Carry`]). Set before the window opens, and never changed after.
    pub carried: Option<(i32, i32)>,
}

/// Where a shell opens new windows at some moment. Only the shell reads it: the engine keeps it
/// with an app that starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub id: u64,
    /// To make the place again when it is gone.
    pub name: String,
    pub output: Option<OutputId>,
}

impl WindowInfo {
    /// The client asked for one exact size (`min == max`, both dimensions set).
    #[must_use]
    pub fn fixed_size(&self) -> Option<(i32, i32)> {
        let (min, max) = (self.min_size, self.max_size);
        (min == max && min.0 > 0 && min.1 > 0).then_some(min)
    }
}

/// What one commit of a window says, for [`World::commit_window`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowCommit {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub size: (i32, i32),
    pub has_content: bool,
}

/// What Poise knows of an X11 window. Satellite passes only `WM_CLASS`, as the app id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct X11Properties {
    pub class: String,
}

/// Facts about one window that changed, for [`crate::Event::WindowChanged`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowChanges {
    pub title: bool,
    pub app_id: bool,
    pub parent: bool,
    pub size_limits: bool,
    pub size: bool,
    /// The app chose the new size by itself; it was not asked for another one.
    pub resized_itself: bool,
    pub has_content: bool,
    pub decoration: bool,
    /// The client made the window a modal dialog or a plain one again (`xdg_dialog_v1`).
    pub modal: bool,
}

impl WindowChanges {
    #[must_use]
    pub const fn any(self) -> bool {
        self.title
            || self.app_id
            || self.parent
            || self.size_limits
            || self.size
            || self.resized_itself
            || self.has_content
            || self.decoration
            || self.modal
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputInfo {
    /// The connector name; the same in the next Poise, unlike the id.
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    /// Position and size in the global logical space.
    pub rect: Rect,
    /// What layer surfaces (panels, docks) leave of `rect` for windows; `rect` until the
    /// engine arranges them.
    pub usable: Rect,
    pub scale: f32,
    pub refresh_mhz: i32,
}

/// What the display behind an output offers, beside where it is: for the shell's IPC.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputHead {
    pub make: String,
    pub model: String,
    pub serial: String,
    pub modes: Vec<OutputModeInfo>,
    pub transform: OutputTransform,
    /// The refresh rate varies now, not only when something asks for it.
    pub adaptive_sync: bool,
    /// The current mode, in pixels, when the display has one.
    pub mode_size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Keyboard,
    Pointer,
    Touch,
    Tablet,
    Switch,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub name: String,
    /// Everything the device can do; a keyboard with a touchpad has both.
    pub kinds: Vec<DeviceKind>,
    /// A device of the backend itself (the nested window or a headless seat), not hardware.
    pub virtual_device: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seat {
    /// The session is locked, or a lock is being confirmed: shells see no keys then.
    pub locked: bool,
    /// The output that has the focus, as the last settle left it.
    pub focused_output: Option<OutputId>,
    pub pointer: Point,
    /// A layer surface has the keyboard (a launcher, a panel the user clicked): focus does not
    /// follow the mouse away from it.
    pub layer_focus: bool,
    /// Keys go to a layer surface, also to one that takes the keyboard without a click.
    pub layer_keys: bool,
    /// A client has the pointer to itself: a button went down in it, a menu is open, something
    /// is dragged and dropped, or it locked or confined the pointer (a game, a virtual machine).
    pub pointer_grabbed: bool,
}

/// Read access, for everybody.
impl World {
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowInfo> {
        self.windows.get(&id)
    }

    pub fn windows(&self) -> impl Iterator<Item = (WindowId, &WindowInfo)> {
        self.windows.iter().map(|(&id, w)| (id, w))
    }

    #[must_use]
    pub fn output(&self, id: OutputId) -> Option<&OutputInfo> {
        self.outputs.get(&id)
    }

    /// In id order.
    pub fn outputs(&self) -> impl Iterator<Item = (OutputId, &OutputInfo)> + Clone {
        self.outputs.iter().map(|(&id, o)| (id, o))
    }

    pub fn output_named(&self, name: &str) -> Option<OutputId> {
        self.outputs()
            .find(|(_, o)| o.name == name)
            .map(|(id, _)| id)
    }

    #[must_use]
    pub fn devices(&self) -> &[InputDevice] {
        &self.devices
    }

    #[must_use]
    pub const fn seat(&self) -> &Seat {
        &self.seat
    }

    /// The modifiers that are down on the keyboard `source` ([`crate::KeyId::SEAT`]: all the real
    /// ones together). During [`crate::Event::Key`] they count the key that went down or up.
    #[must_use]
    pub fn modifiers(&self, source: KeySource) -> Modifiers {
        self.modifiers.get(&source).copied().unwrap_or_default()
    }

    #[must_use]
    pub const fn locked(&self) -> bool {
        self.seat.locked
    }

    /// Milliseconds since the engine started (over a live switch: since the first Poise of the
    /// session).
    #[must_use]
    pub const fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// The name of window `id` for other programs: `foreign_toplevel_identifier` in the tree and
    /// `identifier` in `ext_foreign_toplevel_list_v1`, which must be the same string. The protocol
    /// allows 32 printable bytes and no string twice, also not from one Poise to the next: the
    /// token tells sessions apart, and the ids count up within one.
    #[must_use]
    pub fn window_identifier(&self, id: WindowId) -> String {
        format!("poise-{}-{}", self.window_token, id.0)
    }

    /// The window with this [`Self::window_identifier`], if it exists.
    #[must_use]
    pub fn window_by_identifier(&self, identifier: &str) -> Option<WindowId> {
        let rest = identifier.strip_prefix("poise-")?;
        let id = rest
            .strip_prefix(self.window_token.as_str())?
            .strip_prefix('-')?;
        let id = WindowId(id.parse().ok()?);
        self.windows.contains_key(&id).then_some(id)
    }

    /// What makes this session's window identifiers its own. For the session.
    #[must_use]
    pub fn window_token(&self) -> &str {
        &self.window_token
    }

    /// The id the next window will get. For the session, so the next Poise goes on from it.
    #[must_use]
    pub const fn next_window_id(&self) -> u64 {
        self.next_window_id
    }
}

/// Changes, for the engine only: shells get `&World`.
impl World {
    #[must_use]
    pub fn new() -> Self {
        Self {
            window_token: new_window_token(),
            next_window_id: 1,
            next_output_id: 1,
            ..Self::default()
        }
    }

    /// A window has made its initial commit: give it the next id.
    pub fn open_window(&mut self, info: WindowInfo) -> WindowId {
        let id = WindowId(self.next_window_id.max(1));
        self.next_window_id = id.0 + 1;
        self.windows.insert(id, info);
        self.names_rev += 1;
        id
    }

    /// A window that the last Poise gave `id` is back. The id is raised past, so it is never
    /// given out again.
    pub fn return_window(&mut self, id: WindowId, info: WindowInfo) {
        self.raise_window_ids(id.0 + 1);
        self.windows.insert(id, info);
        self.names_rev += 1;
    }

    /// No window gets an id below `next` from now on: a restored session named them.
    pub fn raise_window_ids(&mut self, next: u64) {
        self.next_window_id = self.next_window_id.max(next);
    }

    /// Go on with the window identifiers of a restored session. A token that would not make valid
    /// identifiers is left alone.
    pub fn keep_window_token(&mut self, token: &str) {
        if token.len() == TOKEN_LEN && token.bytes().all(|b| b.is_ascii_hexdigit()) {
            token.clone_into(&mut self.window_token);
        }
    }

    /// Change a window and say what changed. Nothing happens for an unknown id.
    pub fn update_window(
        &mut self,
        id: WindowId,
        change: impl FnOnce(&mut WindowInfo),
    ) -> WindowChanges {
        let Some(window) = self.windows.get_mut(&id) else {
            return WindowChanges::default();
        };
        let before = window.clone();
        change(window);
        if before.title != window.title || before.app_id != window.app_id {
            self.names_rev += 1;
        }
        WindowChanges {
            title: before.title != window.title,
            app_id: before.app_id != window.app_id,
            parent: before.parent != window.parent || before.has_parent != window.has_parent,
            size_limits: before.min_size != window.min_size || before.max_size != window.max_size,
            size: before.size != window.size,
            resized_itself: false,
            has_content: before.has_content != window.has_content,
            decoration: before.decoration != window.decoration,
            modal: before.modal != window.modal,
        }
    }

    /// A commit of a window: compare in place and say what changed, without copying the window.
    /// A title or app id of `None` leaves it as it is.
    pub fn commit_window(&mut self, id: WindowId, commit: WindowCommit) -> WindowChanges {
        let Some(w) = self.windows.get_mut(&id) else {
            return WindowChanges::default();
        };
        let mut changes = WindowChanges::default();
        if let Some(title) = commit.title.filter(|t| *t != w.title) {
            w.title = title;
            changes.title = true;
        }
        if let Some(app_id) = commit.app_id.filter(|a| *a != w.app_id) {
            w.app_id = app_id;
            changes.app_id = true;
        }
        if (commit.min_size, commit.max_size) != (w.min_size, w.max_size) {
            w.min_size = commit.min_size;
            w.max_size = commit.max_size;
            changes.size_limits = true;
        }
        if commit.size != w.size {
            w.size = commit.size;
            changes.size = true;
        }
        if commit.has_content != w.has_content {
            w.has_content = commit.has_content;
            changes.has_content = true;
        }
        if changes.title || changes.app_id {
            self.names_rev += 1;
        }
        changes
    }

    /// The window is gone; its last state goes with [`crate::Event::WindowClosed`].
    pub fn close_window(&mut self, id: WindowId) -> Option<WindowInfo> {
        let gone = self.windows.remove(&id);
        self.names_rev += u64::from(gone.is_some());
        gone
    }

    /// A number that changes when a window opens or closes, or its title or app id changes.
    #[must_use]
    pub const fn names_rev(&self) -> u64 {
        self.names_rev
    }

    pub fn add_output(&mut self, info: OutputInfo) -> OutputId {
        let id = OutputId(self.next_output_id.max(1));
        self.next_output_id = id.0 + 1;
        self.outputs.insert(id, info);
        id
    }

    /// An output that somebody else named (the WM's stand-in output while there is none). The
    /// counter is raised past it, so the engine never gives the id out again.
    pub fn adopt_output(&mut self, id: OutputId, info: OutputInfo) {
        self.next_output_id = self.next_output_id.max(id.0 + 1);
        self.outputs.insert(id, info);
    }

    /// Returns whether anything changed.
    pub fn update_output(&mut self, id: OutputId, change: impl FnOnce(&mut OutputInfo)) -> bool {
        let Some(output) = self.outputs.get_mut(&id) else {
            return false;
        };
        let before = output.clone();
        change(output);
        *output != before
    }

    pub fn remove_output(&mut self, id: OutputId) -> Option<OutputInfo> {
        self.heads.remove(&id);
        self.outputs.remove(&id)
    }

    /// What the display behind `id` offers, once the engine told.
    #[must_use]
    pub fn output_head(&self, id: OutputId) -> Option<&OutputHead> {
        self.heads.get(&id)
    }

    /// The displays that are connected but not enabled.
    #[must_use]
    pub fn disabled_outputs(&self) -> &[DisabledOutput] {
        &self.disabled_outputs
    }

    /// The engine's whole picture of displays: what each enabled output offers, and the
    /// connected displays that are off (followed by [`crate::Event::OutputHeadsChanged`]).
    pub fn set_output_heads(
        &mut self,
        heads: BTreeMap<OutputId, OutputHead>,
        disabled: Vec<DisabledOutput>,
    ) {
        self.heads = heads;
        self.heads.retain(|id, _| self.outputs.contains_key(id));
        self.disabled_outputs = disabled;
    }

    pub fn add_device(&mut self, device: InputDevice) {
        self.devices.push(device);
    }

    /// Removes the first device with that name.
    pub fn remove_device(&mut self, name: &str) -> Option<InputDevice> {
        let at = self.devices.iter().position(|d| d.name == name)?;
        Some(self.devices.remove(at))
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.seat.locked = locked;
    }

    pub fn set_focused_output(&mut self, output: Option<OutputId>) {
        self.seat.focused_output = output;
    }

    pub fn set_pointer(&mut self, at: Point) {
        self.seat.pointer = at;
    }

    pub fn set_modifiers(&mut self, source: KeySource, held: Modifiers) {
        if held == Modifiers::NONE {
            self.modifiers.remove(&source);
        } else {
            self.modifiers.insert(source, held);
        }
    }

    pub fn set_layer_focus(&mut self, on: bool) {
        self.seat.layer_focus = on;
    }

    pub fn set_layer_keys(&mut self, on: bool) {
        self.seat.layer_keys = on;
    }

    pub fn set_pointer_grabbed(&mut self, on: bool) {
        self.seat.pointer_grabbed = on;
    }

    pub fn set_now_ms(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
    }
}

/// Room for an id of 13 digits in an identifier of 32 bytes.
const TOKEN_LEN: usize = 12;

fn new_window_token() -> String {
    // The standard library's hash keys are random, and need no crate.
    let random = std::hash::BuildHasher::hash_one(
        &std::collections::hash_map::RandomState::new(),
        (std::process::id(), std::time::SystemTime::now()),
    );
    format!("{:0TOKEN_LEN$x}", random >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(name: &str) -> OutputInfo {
        OutputInfo {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            usable: Rect::new(0.0, 0.0, 100.0, 100.0),
            scale: 1.0,
            refresh_mhz: 60_000,
        }
    }

    #[test]
    fn ids_are_never_given_twice() {
        let mut world = World::new();
        let a = world.open_window(WindowInfo::default());
        world.close_window(a);
        let b = world.open_window(WindowInfo::default());
        assert_eq!((a, b), (WindowId(1), WindowId(2)));

        let o = world.add_output(output("A"));
        world.remove_output(o);
        assert_eq!(world.add_output(output("A")), OutputId(2));
        world.adopt_output(OutputId(7), output("headless-0"));
        assert_eq!(world.add_output(output("B")), OutputId(8));
    }

    #[test]
    fn identifiers_are_valid_and_differ_between_sessions() {
        let (a, mut b) = (World::new(), World::new());
        let far = WindowId(9_999_999_999_999);
        for id in [WindowId(1), far] {
            let name = a.window_identifier(id);
            assert!(name.len() <= 32 && name.bytes().all(|c| c.is_ascii_graphic()));
        }
        assert_ne!(
            a.window_identifier(WindowId(1)),
            b.window_identifier(WindowId(1))
        );
        b.keep_window_token("no token");
        assert_ne!(a.window_token(), b.window_token());
        b.keep_window_token(a.window_token());
        assert_eq!(a.window_identifier(far), b.window_identifier(far));
    }

    #[test]
    fn a_restored_session_raises_window_ids() {
        let mut world = World::new();
        world.raise_window_ids(5);
        world.return_window(WindowId(9), WindowInfo::default());
        assert_eq!(world.open_window(WindowInfo::default()), WindowId(10));
        world.raise_window_ids(3);
        assert_eq!(world.next_window_id(), 11);
    }

    #[test]
    fn changes_say_what_changed() {
        let mut world = World::new();
        let w = world.open_window(WindowInfo::default());
        let changed = world.update_window(w, |w| w.title = "a".into());
        assert!(changed.title && !changed.app_id && changed.any());
        assert!(!world.update_window(w, |w| w.title = "a".into()).any());
        assert!(
            !world
                .update_window(WindowId(99), |w| w.title = "b".into())
                .any()
        );

        let commit = WindowCommit {
            title: Some("a".into()),
            size: (10, 20),
            ..WindowCommit::default()
        };
        let changed = world.commit_window(w, commit.clone());
        assert!(changed.size && !changed.title && !changed.app_id && !changed.has_content);
        assert!(!world.commit_window(w, commit).any());
    }
}
