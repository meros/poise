//! `zwp_text_input_v3`: an app has a text field that an input method can write to.

use poise_math::Rect;
use poise_types::SurfaceId;
use wayland_server::{DataInit, WEnum};

use super::input_method::InputMethod;
use super::writing::{Word, Writing};
use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, ClientId, Clients, InputEvent, Surfaces};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::text_input::zv3::server::{
        zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
        zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
    };
}

/// What an app says of the text around the cursor, for the input method.
#[derive(Debug, Default)]
pub(super) struct Text {
    /// And where in it the cursor and the other end of the selection are.
    pub(super) around: Option<(String, i32, i32)>,
    pub(super) cause: Option<wire::ChangeCause>,
    pub(super) kind: Option<(wire::ContentHint, wire::ContentPurpose)>,
}

/// The text fields of all apps, and which one is on.
#[derive(Debug, Default)]
pub(crate) struct TextFields {
    pub(super) writing: Writing<wire::ZwpTextInputV3, ClientId, Text>,
}

/// Where somebody writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextCursor {
    pub surface: SurfaceId,
    /// From the corner of the surface. It may be a line without a width. `None`: the app did not say.
    pub place: Option<Rect>,
}

/// To the one that it is for.
pub(super) fn say(
    surfaces: &Surfaces,
    method: &mut InputMethod,
    word: Word<wire::ZwpTextInputV3, Text>,
) {
    match word {
        Word::Enter(field, surface) => {
            if let Some(surface) = surfaces.object(surface) {
                field.enter(surface);
            }
        }
        Word::Leave(field, surface) => {
            // Without the surface, the app knows.
            if let Some(surface) = surfaces.object(surface) {
                field.leave(surface);
            }
        }
        Word::On => method.turn(true),
        Word::Off => method.turn(false),
        Word::Text(text) => method.text(text),
        Word::Cursor(area) => method.cursor(area),
        Word::Done => method.done(),
    }
}

impl<H> Clients<H> {
    /// The text cursor of the app with the keyboard. `None`: no input method writes there.
    #[must_use]
    pub fn text_cursor(&self) -> Option<TextCursor> {
        let (surface, area) = self.text_fields.writing.cursor()?;
        let place = area.map(|((x, y), (w, h))| {
            let [x, y, w, h] = [x, y, w, h].map(|n| n as f32);
            Rect::new(x, y, w, h)
        });
        Some(TextCursor { surface, place })
    }

    /// The keyboard went to `to`.
    pub(crate) fn focus_text(&mut self, to: Option<(SurfaceId, ClientId)>) {
        let (surfaces, method) = (&self.surfaces, &mut self.input_method);
        let writing = &mut self.text_fields.writing;
        writing.focus(to, |word| say(surfaces, method, word));
    }
}

impl Global for wire::ZwpTextInputManagerV3 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZwpTextInputManagerV3 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_text_input_manager_v3::Request;
        if let Request::GetTextInput { id, .. } = request {
            let field = H::init(new, id, ());
            let clients = call.clients;
            let (surfaces, method) = (&clients.surfaces, &mut clients.input_method);
            let writing = &mut clients.text_fields.writing;
            writing.field_came(field, call.client.id(), |word| say(surfaces, method, word));
        }
        None
    }
}

/// An app may say what a later version of the protocol knows. It gets what comes closest.
fn known<T>(value: WEnum<T>, otherwise: T) -> T {
    value.into_result().unwrap_or(otherwise)
}

impl Interface for wire::ZwpTextInputV3 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_text_input_v3::Request;
        let (clients, field) = (call.clients, call.object);
        let writing = &mut clients.text_fields.writing;
        if matches!(request, Request::Commit) {
            let before = writing.cursor();
            let (surfaces, method) = (&clients.surfaces, &mut clients.input_method);
            writing.commit(field, |word| say(surfaces, method, word));
            let moved = writing.cursor() != before;
            return moved.then(|| InputEvent::TextCursorMoved.into());
        }
        let next = writing.next(field)?;
        match request {
            Request::Enable => next.on = Some(true),
            Request::Disable => next.on = Some(false),
            Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => next.text.around = Some((text, cursor, anchor)),
            Request::SetTextChangeCause { cause } => {
                next.text.cause = Some(known(cause, wire::ChangeCause::Other));
            }
            Request::SetContentType { hint, purpose } => {
                let hint = wire::ContentHint::from_bits_truncate(hint.into());
                let purpose = known(purpose, wire::ContentPurpose::Normal);
                next.text.kind = Some((hint, purpose));
            }
            Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                // It can be a line, but not nothing.
                let is_there = width >= 0 && height >= 0 && (width > 0 || height > 0);
                next.cursor = is_there.then_some(((x, y), (width, height)));
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, field: &Self, (): &Plain) -> Option<ClientEvent> {
        let writing = &mut clients.text_fields.writing;
        let was_on = writing.cursor().is_some();
        let (surfaces, method) = (&clients.surfaces, &mut clients.input_method);
        writing.field_gone(field, |word| say(surfaces, method, word));
        let went_off = was_on && writing.cursor().is_none();
        went_off.then(|| InputEvent::TextCursorMoved.into())
    }
}
