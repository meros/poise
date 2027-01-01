use std::{
    collections::HashSet,
    fmt,
    sync::{Arc, Mutex},
};

use tracing::warn;
use wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_keyboard_grab_v2::{
    self, ZwpInputMethodKeyboardGrabV2,
};
use wayland_server::{backend::ClientId, protocol::wl_keyboard::KeymapFormat};
use wayland_server::Dispatch;

use crate::input::{
    keyboard::{
        GrabStartData as KeyboardGrabStartData, KeyboardGrab, KeyboardHandle, KeyboardInnerHandle,
        KeymapFileId, ModifiersState, SerializedMods,
    },
    SeatHandler,
};
use crate::wayland::text_input::TextInputHandle;
use crate::{
    backend::input::{KeyState, Keycode},
    utils::Serial,
};

use super::InputMethodManagerState;

#[derive(Default, Debug)]
pub(crate) struct InputMethodKeyboard {
    pub grab: Option<ZwpInputMethodKeyboardGrabV2>,
    pub text_input_handle: TextInputHandle,
    /// The keymap that the client was told last.
    pub keymap_id: Option<KeymapFileId>,
    /// Keys go to the focus, past the input method: behind the lock they are a password.
    pub bypassed: bool,
    /// Keys that the input method knows as held, which it also hears come up.
    down: HashSet<Keycode>,
}

/// Handle to an input method instance
#[derive(Default, Debug, Clone)]
pub struct InputMethodKeyboardGrab {
    pub(crate) inner: Arc<Mutex<InputMethodKeyboard>>,
}

impl<D> KeyboardGrab<D> for InputMethodKeyboardGrab
where
    D: SeatHandler + 'static,
{
    fn input(
        &mut self,
        data: &mut D,
        handle: &mut KeyboardInnerHandle<'_, D>,
        keycode: Keycode,
        key_state: KeyState,
        modifiers: Option<ModifiersState>,
        serial: Serial,
        time: u32,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let is_its_own = match key_state {
            KeyState::Pressed if inner.bypassed => false,
            KeyState::Pressed => {
                inner.down.insert(keycode);
                true
            }
            KeyState::Released => inner.down.remove(&keycode) || !inner.bypassed,
        };
        if !is_its_own {
            drop(inner);
            handle.input(data, keycode, key_state, modifiers, serial, time);
            return;
        }

        // The keymap can change during the grab, and the keycodes are read with it.
        let keymap_changed = handle.with_keymap_file(|keymap_file| {
            let id = keymap_file.id();
            if inner.keymap_id == Some(id) {
                return false;
            }
            let keyboard = inner.grab.as_ref().unwrap();
            let res = keymap_file.with_fd(false, |fd, size| {
                keyboard.keymap(KeymapFormat::XkbV1, fd, size as u32);
            });
            if let Err(err) = res {
                warn!(err = ?err, "Failed to send keymap to client");
                return false;
            }
            inner.keymap_id = Some(id);
            true
        });

        // A client resets its state on a new keymap, so it needs the modifiers before the key.
        let (mods_before_key, mods_after_key) = if keymap_changed {
            (Some(handle.modifier_state().serialized), None)
        } else {
            (None, modifiers.map(|m| m.serialized))
        };

        let keyboard = inner.grab.as_ref().unwrap();
        let send_modifiers = |serial, serialized: SerializedMods| {
            keyboard.modifiers(
                serial,
                serialized.depressed,
                serialized.latched,
                serialized.locked,
                serialized.layout_effective,
            )
        };
        inner
            .text_input_handle
            .active_text_input_serial_or_default(serial.0, |serial| {
                if let Some(serialized) = mods_before_key {
                    send_modifiers(serial, serialized);
                }
                keyboard.key(serial, time, keycode.raw() - 8, key_state.into());
                if let Some(serialized) = mods_after_key {
                    send_modifiers(serial, serialized);
                }
            });
    }

    fn set_focus(
        &mut self,
        data: &mut D,
        handle: &mut KeyboardInnerHandle<'_, D>,
        focus: Option<<D as SeatHandler>::KeyboardFocus>,
        serial: crate::utils::Serial,
    ) {
        handle.set_focus(data, focus, serial)
    }

    fn start_data(&self) -> &KeyboardGrabStartData<D> {
        &KeyboardGrabStartData { focus: None }
    }

    fn unset(&mut self, _data: &mut D) {}
}

/// User data of ZwpInputKeyboardGrabV2 object
pub struct InputMethodKeyboardUserData<D: SeatHandler> {
    pub(super) handle: InputMethodKeyboardGrab,
    pub(crate) keyboard_handle: KeyboardHandle<D>,
}

impl<D: SeatHandler> fmt::Debug for InputMethodKeyboardUserData<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputMethodKeyboardUserData")
            .field("handle", &self.handle)
            .field("keyboard_handle", &self.keyboard_handle)
            .finish()
    }
}

impl<D: SeatHandler + 'static> Dispatch<ZwpInputMethodKeyboardGrabV2, InputMethodKeyboardUserData<D>, D>
    for InputMethodManagerState
{
    fn destroyed(
        state: &mut D,
        _client: ClientId,
        object: &ZwpInputMethodKeyboardGrabV2,
        data: &InputMethodKeyboardUserData<D>,
    ) {
        let mut inner = data.handle.inner.lock().unwrap();
        // One that was replaced, or never held the keyboard, ends nothing.
        if inner.grab.as_ref() != Some(object) {
            return;
        }
        inner.grab = None;
        inner.keymap_id = None;
        inner.down.clear();
        drop(inner);
        data.keyboard_handle.unset_grab(state);
    }

    fn request(
        _state: &mut D,
        _client: &wayland_server::Client,
        _resource: &ZwpInputMethodKeyboardGrabV2,
        request: zwp_input_method_keyboard_grab_v2::Request,
        _data: &InputMethodKeyboardUserData<D>,
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut wayland_server::DataInit<'_, D>,
    ) {
        match request {
            zwp_input_method_keyboard_grab_v2::Request::Release => {
                // Nothing to do
            }
            _ => unreachable!(),
        }
    }
}
