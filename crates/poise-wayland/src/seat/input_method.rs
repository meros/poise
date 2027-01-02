//! `zwp_input_method_v2`: an app such as fcitx5 makes text of the keys, and writes it into the text field of
//! another. There is one at a time.
//!
//! It can take the keyboard. Then it gets the keys that the host has for the app with the keyboard, and hands
//! on what it does not want with a virtual keyboard.

use std::collections::BTreeSet;

use poise_types::SurfaceId;
use smithay::wayland::compositor::{get_role, give_role};
use wayland_server::protocol::wl_keyboard::KeyState;
use wayland_server::{DataInit, Resource};

use super::keyboard::KeyModifiers;
use super::keymap::{For, Keymap};
use super::text_input::{Text, say};
use super::writing::Area;
use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, InputEvent, Serial};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_misc::zwp_input_method_v2::server::{
        zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
        zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
        zwp_input_method_v2::{self, ZwpInputMethodV2},
        zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
    };
}

/// What a surface is that shows what there is to choose from. Said to the copy, which refuses a second role.
const ROLE: &str = "zwp_input_popup_surface_v2";

#[derive(Debug, Default)]
pub(crate) struct InputMethod {
    method: Option<Method>,
    keys: Option<Keys>,
    /// The keys that it heard go down. If it is gone when they come up, nobody hears of them.
    down: BTreeSet<u32>,
    choosers: Vec<(wire::ZwpInputPopupSurfaceV2, SurfaceId)>,
}

#[derive(Debug)]
struct Method {
    object: wire::ZwpInputMethodV2,
    /// How often it was told `done`. It names the number when it writes.
    rounds: u32,
}

/// It has the keyboard.
#[derive(Debug)]
struct Keys {
    object: wire::ZwpInputMethodKeyboardGrabV2,
    /// What it heard last. `None`: nothing for the keymap that it has.
    modifiers: Option<KeyModifiers>,
}

impl Keys {
    fn keymap(&mut self, keymap: &Keymap) {
        self.modifiers = None;
        keymap.send(For::One, |format, fd, size| {
            self.object.keymap(format, fd, size)
        });
    }

    fn modifiers(&mut self, now: KeyModifiers, serial: Serial) {
        if self.modifiers.replace(now) != Some(now) {
            let [held, latched, locked, layout] = now.words();
            (self.object).modifiers(serial.raw(), held, latched, locked, layout);
        }
    }
}

impl InputMethod {
    fn is(&self, object: &wire::ZwpInputMethodV2) -> bool {
        self.method.as_ref().is_some_and(|m| m.object == *object)
    }

    pub(super) fn turn(&self, on: bool) {
        match &self.method {
            Some(method) if on => method.object.activate(),
            Some(method) => method.object.deactivate(),
            None => {}
        }
    }

    pub(super) fn text(
        &self,
        Text {
            around,
            cause,
            kind,
        }: Text,
    ) {
        let Some(Method { object, .. }) = &self.method else {
            return;
        };
        if let Some((text, cursor, anchor)) = around {
            object.surrounding_text(text, cursor as u32, anchor as u32);
        }
        if let Some(cause) = cause {
            object.text_change_cause(cause);
        }
        if let Some((hint, purpose)) = kind {
            object.content_type(hint, purpose);
        }
    }

    pub(super) fn cursor(&self, ((x, y), (w, h)): Area) {
        for (object, _) in &self.choosers {
            object.text_input_rectangle(x, y, w, h);
        }
    }

    pub(super) fn done(&mut self) {
        if let Some(method) = &mut self.method {
            method.object.done();
            method.rounds = method.rounds.wrapping_add(1);
        }
    }

    /// It has the keyboard: it hears the keys instead of the app.
    pub(super) const fn has_keys(&self) -> bool {
        self.keys.is_some()
    }

    /// The keyboard has another keymap, and these modifiers in it.
    pub(super) fn keymap_changed(&mut self, keymap: &Keymap, modifiers: KeyModifiers) {
        if let Some(keys) = &mut self.keys {
            keys.keymap(keymap);
            keys.modifiers(modifiers, Serial::next());
        }
    }

    pub(super) fn repeat_changed(&self, (rate, delay): (i32, i32)) {
        if let Some(keys) = &self.keys {
            keys.object.repeat_info(rate, delay);
        }
    }

    pub(super) fn modifiers_changed(&mut self, now: KeyModifiers) {
        if let Some(keys) = &mut self.keys {
            keys.modifiers(now, Serial::next());
        }
    }
}

impl<H> Clients<H> {
    /// A key, by the kernel's code, goes to the input method if that has the keyboard. `false`: it does not
    /// want it, and the key is for the app with the keyboard.
    ///
    /// Who heard a key go down hears it come up. Behind the lock the app gets them all: they are a password.
    pub(super) fn key_to_input_method(
        &mut self,
        key: u32,
        pressed: bool,
        serial: Serial,
        time_ms: u32,
    ) -> bool {
        let locked = self.is_locked();
        let method = &mut self.input_method;
        if pressed {
            if method.keys.is_none() || locked {
                return false;
            }
            method.down.insert(key);
        } else if !method.down.remove(&key) {
            return false;
        }
        if let Some(keys) = &mut method.keys {
            if !locked {
                keys.modifiers(self.keyboard.modifiers(), serial);
            }
            let state = if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            };
            keys.object.key(serial.raw(), time_ms, key, state);
        }
        true
    }

    /// The surfaces that show what the input method has to choose from. Their place is at the
    /// [`text_cursor`](Self::text_cursor), and without one they do not show.
    pub fn choosers(&self) -> impl Iterator<Item = SurfaceId> {
        self.input_method
            .choosers
            .iter()
            .map(|(_, surface)| *surface)
    }
}

impl Global for wire::ZwpInputMethodManagerV2 {
    const VERSION: u32 = 1;
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwpInputMethodManagerV2 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_input_method_manager_v2::Request;
        let Request::GetInputMethod { input_method, .. } = request else {
            return None;
        };
        let object = H::init(new, input_method, ());
        let clients = call.clients;
        if clients.input_method.method.is_some() {
            object.unavailable();
            return None;
        }
        clients.input_method.method = Some(Method { object, rounds: 0 });
        let (surfaces, method) = (&clients.surfaces, &mut clients.input_method);
        let writing = &mut clients.text_fields.writing;
        writing.method_came(|word| say(surfaces, method, word));
        None
    }
}

impl Interface for wire::ZwpInputMethodV2 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_input_method_v2::Request;
        let clients = call.clients;
        // One that came second does nothing, but what it asks for has to be there.
        let is_it = clients.input_method.is(call.object);
        let field = clients.text_fields.writing.on().filter(|_| is_it);
        match request {
            Request::CommitString { text } => field?.0.commit_string(Some(text)),
            Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => (field?.0).preedit_string(Some(text), cursor_begin, cursor_end),
            Request::DeleteSurroundingText {
                before_length,
                after_length,
            } => (field?.0).delete_surrounding_text(before_length, after_length),
            Request::Commit { serial } => {
                let (field, commits) = field?;
                let rounds = clients.input_method.method.as_ref()?.rounds;
                field.done(if serial == rounds { commits } else { OLD });
            }
            Request::GetInputPopupSurface { id, surface } => {
                let object = H::init(new, id, ());
                if get_role(&surface) != Some(ROLE) && give_role(&surface, ROLE).is_err() {
                    // The protocol asks for an error and names none.
                    call.object.post_error(0u32, "the surface has another role");
                    return None;
                }
                if is_it {
                    let surface = clients.surfaces.name(&surface);
                    clients.input_method.choosers.push((object, surface));
                    return Some(InputEvent::ChooserOpened(surface).into());
                }
            }
            Request::GrabKeyboard { keyboard } => {
                let object = H::init(new, keyboard, ());
                if is_it {
                    let (rate, delay) = clients.keyboard.repeat();
                    object.repeat_info(rate, delay);
                    let mut keys = Keys {
                        object,
                        modifiers: None,
                    };
                    if let Some(keymap) = clients.keyboard.keymap() {
                        keys.keymap(keymap);
                    }
                    keys.modifiers(clients.keyboard.modifiers(), Serial::next());
                    clients.input_method.keys = Some(keys);
                }
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        if !clients.input_method.is(object) {
            return None;
        }
        clients.input_method.method = None;
        clients.input_method.keys = None;
        let was_on = clients.text_cursor().is_some();
        let (surfaces, method) = (&clients.surfaces, &mut clients.input_method);
        let writing = &mut clients.text_fields.writing;
        writing.method_gone(|word| say(surfaces, method, word));
        was_on.then(|| InputEvent::TextCursorMoved.into())
    }
}

/// What a text field is told of text that was written for an older state of it. It has made one commit at
/// least, so this is none of its numbers.
const OLD: u32 = 0;

impl Interface for wire::ZwpInputMethodKeyboardGrabV2 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        // It can have asked for another one meanwhile.
        (clients.input_method.keys).take_if(|keys| keys.object == *object);
        None
    }
}

impl Interface for wire::ZwpInputPopupSurfaceV2 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        let all = &mut clients.input_method.choosers;
        let at = all.iter().position(|(chooser, _)| chooser == object)?;
        Some(InputEvent::ChooserClosed(all.remove(at).1).into())
    }
}
