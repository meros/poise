//! Pure: names no Wayland type.
//!
//! Who writes to whom: the input method to the text field that is on, in the app with the keyboard.
//!
//! Nobody hears of text fields as long as there is no input method: apps then write without one.

use poise_types::SurfaceId;

/// A place in a surface: its corner and its size.
pub(super) type Area = ((i32, i32), (i32, i32));

/// What is said. To a text field: it has the keyboard, or has it no more. The rest to the input method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Word<F, T> {
    Enter(F, SurfaceId),
    Leave(F, SurfaceId),
    On,
    Text(T),
    Cursor(Area),
    Off,
    /// What came before this is to be read as one.
    Done,
}

/// What an app said of a text field since its last commit. `T` is what of it nobody looks at here.
#[derive(Debug, Default)]
pub(super) struct Next<T> {
    pub(super) on: Option<bool>,
    pub(super) cursor: Option<Area>,
    pub(super) text: T,
}

#[derive(Debug)]
struct Field<F, A, T> {
    name: F,
    app: A,
    commits: u32,
    next: Next<T>,
}

/// `F` names a text field and `A` an app.
#[derive(Debug)]
pub(super) struct Writing<F, A, T> {
    has_method: bool,
    /// What has the keyboard.
    focus: Option<(SurfaceId, A)>,
    fields: Vec<Field<F, A, T>>,
    /// The one that the input method writes to. It is one of `focus`.
    on: Option<F>,
    /// Where its text cursor is, if it said.
    cursor: Option<Area>,
}

impl<F, A, T> Default for Writing<F, A, T> {
    fn default() -> Self {
        Self {
            has_method: false,
            focus: None,
            fields: Vec::new(),
            on: None,
            cursor: None,
        }
    }
}

impl<F: Clone + PartialEq, A: PartialEq, T: Default> Writing<F, A, T> {
    /// The keyboard went there.
    pub(super) fn focus(&mut self, to: Option<(SurfaceId, A)>, mut say: impl FnMut(Word<F, T>)) {
        if self.focus == to {
            return;
        }
        self.leave(&mut say);
        self.turn_off(&mut say);
        self.focus = to;
        self.enter(&mut say);
    }

    pub(super) fn method_came(&mut self, mut say: impl FnMut(Word<F, T>)) {
        self.has_method = true;
        self.enter(&mut say);
    }

    /// It hears nothing more.
    pub(super) fn method_gone(&mut self, mut say: impl FnMut(Word<F, T>)) {
        self.leave(&mut say);
        self.has_method = false;
        self.on = None;
        self.cursor = None;
    }

    pub(super) fn field_came(&mut self, name: F, app: A, mut say: impl FnMut(Word<F, T>)) {
        if self.has_method
            && let Some((surface, _)) = self.focus.as_ref().filter(|(_, has_it)| *has_it == app)
        {
            say(Word::Enter(name.clone(), *surface));
        }
        self.fields.push(Field {
            name,
            app,
            commits: 0,
            next: Next::default(),
        });
    }

    pub(super) fn field_gone(&mut self, name: &F, mut say: impl FnMut(Word<F, T>)) {
        self.fields.retain(|f| f.name != *name);
        if self.on.as_ref() == Some(name) {
            self.turn_off(&mut say);
        }
    }

    /// What the app says of `name` goes there. `None`: it does not count, as the app was not told that it
    /// has the keyboard.
    pub(super) fn next(&mut self, name: &F) -> Option<&mut Next<T>> {
        let (_, app) = self.focus.as_ref().filter(|_| self.has_method)?;
        let field = self.fields.iter_mut().find(|f| f.name == *name)?;
        (field.app == *app).then_some(&mut field.next)
    }

    /// What was said of `name` counts from now on.
    pub(super) fn commit(&mut self, name: &F, mut say: impl FnMut(Word<F, T>)) {
        if let Some(field) = self.fields.iter_mut().find(|f| f.name == *name) {
            // The app counts also those that nobody hears.
            field.commits = field.commits.wrapping_add(1);
        }
        let Some(next) = self.next(name).map(std::mem::take) else {
            return;
        };
        if self.on.as_ref().is_some_and(|on| on != name) {
            // One at a time. It has to turn off the other one first.
            return;
        }
        match next.on {
            Some(true) => {
                self.on = Some(name.clone());
                self.cursor = None;
                say(Word::On);
            }
            Some(false) => return self.turn_off(&mut say),
            None if self.on.is_none() => return,
            None => {}
        }
        say(Word::Text(next.text));
        if let Some(cursor) = next.cursor {
            self.cursor = Some(cursor);
            say(Word::Cursor(cursor));
        }
        say(Word::Done);
    }

    /// The text field that is on, and how many commits it has made.
    pub(super) fn on(&self) -> Option<(&F, u32)> {
        let name = self.on.as_ref()?;
        let field = self.fields.iter().find(|f| f.name == *name)?;
        Some((&field.name, field.commits))
    }

    /// The surface with the text field that is on, and where its text cursor is.
    pub(super) fn cursor(&self) -> Option<(SurfaceId, Option<Area>)> {
        self.on.as_ref()?;
        Some((self.focus.as_ref()?.0, self.cursor))
    }

    fn enter(&self, say: &mut impl FnMut(Word<F, T>)) {
        for (field, surface) in self.in_front() {
            say(Word::Enter(field.name.clone(), surface));
        }
    }

    fn leave(&mut self, say: &mut impl FnMut(Word<F, T>)) {
        for (field, surface) in self.in_front() {
            say(Word::Leave(field.name.clone(), surface));
        }
        for field in &mut self.fields {
            field.next = Next::default();
        }
    }

    /// The text fields that know that they have the keyboard.
    fn in_front(&self) -> impl Iterator<Item = (&Field<F, A, T>, SurfaceId)> {
        let focus = self.focus.as_ref().filter(|_| self.has_method);
        focus.into_iter().flat_map(|(surface, app)| {
            let fields = self.fields.iter().filter(move |f| f.app == *app);
            fields.map(|f| (f, *surface))
        })
    }

    fn turn_off(&mut self, say: &mut impl FnMut(Word<F, T>)) {
        self.cursor = None;
        if self.on.take().is_some() {
            say(Word::Off);
            say(Word::Done);
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    type Words = Vec<Word<u8, u8>>;

    const MAIL: Option<(SurfaceId, u8)> = Some((SurfaceId(1), 1));
    const CHAT: Option<(SurfaceId, u8)> = Some((SurfaceId(2), 2));

    fn words(act: impl FnOnce(&mut dyn FnMut(Word<u8, u8>))) -> Words {
        let mut all = Vec::new();
        act(&mut |word| all.push(word));
        all
    }

    fn turn(writing: &mut Writing<u8, u8, u8>, field: u8, on: bool) -> Words {
        if let Some(next) = writing.next(&field) {
            next.on = Some(on);
        }
        words(|say| writing.commit(&field, say))
    }

    /// An input method, two text fields of the app in front and one of another.
    fn mail_in_front() -> Writing<u8, u8, u8> {
        let mut writing = Writing::default();
        for (field, app) in [(10, 1), (11, 1), (20, 2)] {
            writing.field_came(field, app, |_| {});
        }
        writing.method_came(|_| {});
        writing.focus(MAIL, |_| {});
        writing
    }

    #[test]
    fn the_old_one_leaves_before_the_new_one_enters() {
        let mut writing = mail_in_front();
        assert_eq!(turn(&mut writing, 10, true)[0], Word::On);
        let (one, two) = (SurfaceId(1), SurfaceId(2));
        let want = [
            Word::Leave(10, one),
            Word::Leave(11, one),
            Word::Off,
            Word::Done,
            Word::Enter(20, two),
        ];
        assert_eq!(words(|say| writing.focus(CHAT, say)), want);
        assert_eq!(words(|say| writing.focus(CHAT, say)), []);
        // Nothing was on, so nothing goes off.
        let want = [
            Word::Leave(20, two),
            Word::Enter(10, one),
            Word::Enter(11, one),
        ];
        assert_eq!(words(|say| writing.focus(MAIL, say)), want);
    }

    #[test]
    fn only_the_app_in_front_turns_one_on_and_only_one() {
        let mut writing = mail_in_front();
        assert_eq!(turn(&mut writing, 20, true), []);
        assert_eq!(turn(&mut writing, 11, false), [], "it was not on");
        let on = [Word::On, Word::Text(0), Word::Done];
        assert_eq!(turn(&mut writing, 10, true), on);
        assert_eq!(turn(&mut writing, 11, true), [], "another is");
        assert_eq!(turn(&mut writing, 11, false), []);
        assert_eq!(writing.on(), Some((&10, 1)));
        assert_eq!(
            words(|say| writing.field_gone(&10, say)),
            [Word::Off, Word::Done]
        );
        assert_eq!(turn(&mut writing, 11, true), on);
        assert_eq!(writing.on(), Some((&11, 4)), "it counts all its commits");
    }

    #[test]
    fn what_was_said_before_the_keyboard_went_does_not_count() {
        let mut writing = mail_in_front();
        writing.next(&10).expect("in front").on = Some(true);
        writing.focus(CHAT, |_| {});
        assert!(writing.next(&10).is_none());
        writing.focus(MAIL, |_| {});
        assert_eq!(words(|say| writing.commit(&10, say)), []);
    }

    #[test]
    fn the_text_cursor_is_that_of_the_field_that_is_on() {
        let mut writing = mail_in_front();
        assert_eq!(writing.cursor(), None);
        turn(&mut writing, 10, true);
        assert_eq!(writing.cursor(), Some((SurfaceId(1), None)));
        let place = ((3, 4), (1, 20));
        writing.next(&10).expect("in front").cursor = Some(place);
        let want = [Word::Text(0), Word::Cursor(place), Word::Done];
        assert_eq!(words(|say| writing.commit(&10, say)), want);
        words(|say| writing.commit(&10, say));
        assert_eq!(writing.cursor(), Some((SurfaceId(1), Some(place))));
        turn(&mut writing, 10, true);
        assert_eq!(writing.cursor(), Some((SurfaceId(1), None)), "a new text");
        turn(&mut writing, 10, false);
        assert_eq!(writing.cursor(), None);
    }

    #[derive(Debug, Clone)]
    enum Act {
        Focus(Option<(u64, u8)>),
        Method(bool),
        Came(u8),
        Gone(u8),
        Turn(u8, bool),
        Commit(u8),
    }

    fn act() -> impl Strategy<Value = Act> {
        let field = 0..6u8;
        prop_oneof![
            // Each app has two surfaces.
            proptest::option::of(0..4u64).prop_map(|s| Act::Focus(s.map(|s| (s, s as u8 / 2)))),
            any::<bool>().prop_map(Act::Method),
            field.clone().prop_map(Act::Came),
            field.clone().prop_map(Act::Gone),
            (field.clone(), any::<bool>()).prop_map(|(f, on)| Act::Turn(f, on)),
            field.prop_map(Act::Commit),
        ]
    }

    proptest! {
        /// Each enter has one leave, each on has one off, and only a field that knows that it has the
        /// keyboard is on.
        #[test]
        fn what_begins_ends_once(acts in proptest::collection::vec(act(), 0..60)) {
            let mut writing = Writing::<u8, u8, u8>::default();
            let mut there = Vec::new();
            let (mut method, mut entered, mut on) = (false, Vec::new(), false);
            for act in acts {
                let said = match act {
                    Act::Focus(to) => {
                        let to = to.map(|(surface, app)| (SurfaceId(surface), app));
                        words(|say| writing.focus(to, say))
                    }
                    Act::Method(now) if now == method => continue,
                    Act::Method(now) => {
                        method = now;
                        if now {
                            words(|say| writing.method_came(say))
                        } else {
                            on = false;
                            words(|say| writing.method_gone(say))
                        }
                    }
                    Act::Came(field) if there.contains(&field) => continue,
                    Act::Came(field) => {
                        there.push(field);
                        words(|say| writing.field_came(field, field / 3, say))
                    }
                    Act::Gone(field) => {
                        there.retain(|f| *f != field);
                        entered.retain(|(f, _)| *f != field);
                        words(|say| writing.field_gone(&field, say))
                    }
                    Act::Turn(field, to) => turn(&mut writing, field, to),
                    Act::Commit(field) => words(|say| writing.commit(&field, say)),
                };
                for word in said {
                    match word {
                        Word::Enter(field, surface) => {
                            prop_assert!(entered.iter().all(|(f, _)| *f != field));
                            entered.push((field, surface));
                        }
                        Word::Leave(field, surface) => {
                            let at = entered.iter().position(|e| *e == (field, surface));
                            entered.remove(at.expect("it was there"));
                        }
                        Word::On => on = true,
                        Word::Off => prop_assert!(std::mem::take(&mut on)),
                        Word::Text(_) | Word::Cursor(_) => prop_assert!(on),
                        Word::Done => prop_assert!(method),
                    }
                }
                prop_assert_eq!(writing.on().is_some(), on);
                if let Some((field, _)) = writing.on() {
                    prop_assert!(entered.iter().any(|(f, _)| f == field));
                }
                prop_assert!(method || entered.is_empty());
            }
        }
    }
}
