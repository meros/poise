//! A pointer and a keyboard of its own, for a session that nobody uses. The pointer finds a window as
//! a hand would, by moving until the window says where it is.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::case::{Outcome, Stop};
use crate::client::{A, RawClient, Window};
use crate::keymap;
use crate::stage::{App, Stage};

/// The whole desktop is so many steps wide and high for this pointer.
const STEPS: u32 = 100_000;
/// `BTN_LEFT` in linux/input-event-codes.h.
const LEFT: u32 = 0x110;
/// A window that is at the same place after this long has come to rest.
const STILL: Duration = Duration::from_millis(50);
/// Bits of the modifiers in every keymap that xkb makes from a layout.
const SHIFT: u32 = 1;
const LOGO: u32 = 1 << 6;

pub struct Hands {
    client: RawClient,
    pointer: u32,
    /// None when the compositor lets no app type.
    keyboard: Option<u32>,
    start: Instant,
    /// How wide and high the desktop is in points, once known.
    desktop: Option<(f64, f64)>,
    /// The left button is down.
    held: bool,
    /// Where on the desktop the corner of a surface was last found, as [`Hands::go`] counts.
    corners: HashMap<(App, u32), (f64, f64)>,
}

/// A button that nobody lets go of keeps some compositors in the middle of a drag, also when the
/// mouse is gone.
impl Drop for Hands {
    fn drop(&mut self) {
        if self.held {
            self.send("button", vec![A::U(LEFT), A::U(0)]);
        }
    }
}

impl Hands {
    /// None when the compositor lets no app move the pointer.
    pub(crate) fn connect(display: &Path) -> Option<Self> {
        let mut client = RawClient::on(UnixStream::connect(display).ok()?);
        if !client.try_roundtrip() {
            return None;
        }
        let known = |c: &RawClient, name: &str| c.globals.contains_key(name);
        if !known(&client, "zwlr_virtual_pointer_manager_v1") || !known(&client, "wl_seat") {
            return None;
        }
        let manager = client.global("zwlr_virtual_pointer_manager_v1");
        let seat = client.global("wl_seat");
        let pointer = client.call(manager, "create_virtual_pointer", vec![A::O(seat)]);
        let keyboard = known(&client, "zwp_virtual_keyboard_manager_v1")
            .then(|| keyboard(&mut client, seat, &keymap::layout("us")))
            .flatten();
        client.try_roundtrip().then(|| Self {
            client,
            pointer,
            keyboard,
            start: Instant::now(),
            desktop: None,
            held: false,
            corners: HashMap::new(),
        })
    }

    /// Answer the compositor.
    pub(crate) fn keep_alive(&mut self) {
        self.client.pump(Duration::ZERO);
        self.client.events.clear();
    }

    fn now(&self) -> A<'static> {
        A::U(self.start.elapsed().as_millis() as u32)
    }

    fn send(&mut self, request: &str, mut args: Vec<A<'_>>) {
        args.insert(0, self.now());
        self.client.call(self.pointer, request, args);
        self.client.call(self.pointer, "frame", vec![]);
        self.client.try_roundtrip();
    }

    fn go(&mut self, (x, y): (f64, f64)) {
        let step = |v: f64| A::U((v.clamp(0.0, 1.0) * f64::from(STEPS)) as u32);
        let args = vec![step(x), step(y), A::U(STEPS), A::U(STEPS)];
        self.send("motion_absolute", args);
    }
}

/// A `zwp_virtual_keyboard_v1` with a keymap.
pub fn keyboard(client: &mut RawClient, seat: u32, keymap: &str) -> Option<u32> {
    let mut file = tempfile::tempfile().ok()?;
    file.write_all(keymap.as_bytes()).ok()?;
    file.write_all(&[0]).ok()?;
    let manager = client.global("zwp_virtual_keyboard_manager_v1");
    let keyboard = client.call(manager, "create_virtual_keyboard", vec![A::O(seat)]);
    let size = u32::try_from(keymap.len() + 1).ok()?;
    let args = vec![A::U(1), A::Fd(file.into()), A::U(size)];
    client.call(keyboard, "keymap", args);
    Some(keyboard)
}

impl Stage {
    /// Whether this case has a pointer of its own, and does not wait for a person.
    #[must_use]
    pub const fn has_hands(&self) -> bool {
        self.hands.is_some()
    }

    /// Move the pointer to `(x, y)` on a window or a popup.
    ///
    /// # Errors
    /// The surface is nowhere on the screen.
    pub fn point_at(&mut self, app: App, window: Window, (x, y): (f64, f64)) -> Outcome {
        self.pointer(app)?;
        // Straight there if it is known where. On the way somewhere else the pointer can close a
        // menu, where the focus follows it.
        if let Some(corner) = self.corner(app, window)
            && let Some((w, h)) = self.hands.as_ref().and_then(|h| h.desktop)
        {
            let place = (corner.0 + x / w, corner.1 + y / h);
            let at = self.try_place(app, window, place)?;
            if at.is_some_and(|at| (at.0 - x).abs() < 2.0 && (at.1 - y).abs() < 2.0) {
                return Ok(());
            }
        }
        // From the middle outwards: there most windows are.
        let mut places: Vec<(f64, f64)> = (0..24 * 16)
            .map(|i| {
                let (column, row) = (i % 24, i / 24);
                (
                    (f64::from(column) + 0.5) / 24.0,
                    (f64::from(row) + 0.5) / 16.0,
                )
            })
            .collect();
        places.sort_by(|a, b| {
            let far = |p: &(f64, f64)| (p.0 - 0.5).hypot(p.1 - 0.5);
            far(a).total_cmp(&far(b))
        });
        // A window can take a while to open.
        let until = Instant::now() + self.options.answer;
        while Instant::now() < until {
            for place in &places {
                if self.find_from(app, window, *place, (x, y))? {
                    return Ok(());
                }
            }
        }
        Err(Stop::Failed(
            "The pointer finds the window nowhere on the screen.".into(),
        ))
    }

    /// Go to `(x, y)` on a window by way of a place on the desktop. Returns whether that worked.
    fn find_from(
        &mut self,
        app: App,
        window: Window,
        place: (f64, f64),
        (x, y): (f64, f64),
    ) -> Outcome<bool> {
        let Some(mut at) = self.try_place(app, window, place)? else {
            return Ok(false);
        };
        // One that opens may still move. One that never rests is looked for again.
        for _ in 0..40 {
            self.pump_until(STILL, |_| false)?;
            match self.try_place(app, window, place)? {
                Some(now) if now == at => break,
                Some(now) => at = now,
                None => return Ok(false),
            }
        }
        let Some((w, h)) = self.desktop_size(app, window, place, at)? else {
            return Ok(false);
        };
        let goal = (place.0 + (x - at.0) / w, place.1 + (y - at.1) / h);
        if let Some(hands) = &mut self.hands {
            let corner = (place.0 - at.0 / w, place.1 - at.1 / h);
            hands.corners.insert((app, window.surface), corner);
        }
        let there = self.try_place(app, window, goal)?;
        if there.is_some_and(|at| (at.0 - x).abs() < 2.0 && (at.1 - y).abs() < 2.0) {
            return Ok(true);
        }
        // It moved while the desktop was measured, or something is on top of the place.
        if let Some(hands) = &mut self.hands {
            hands.desktop = None;
            hands.corners.remove(&(app, window.surface));
        }
        Ok(false)
    }

    /// Where a place on a window is on the desktop, as a part of its width and height. The pointer
    /// has to have been on the window.
    pub(crate) fn on_desktop(
        &self,
        app: App,
        window: Window,
        (x, y): (f64, f64),
    ) -> Option<(f64, f64)> {
        let corner = self.corner(app, window)?;
        let (w, h) = self.hands.as_ref()?.desktop?;
        Some((corner.0 + x / w, corner.1 + y / h))
    }

    /// Where the corner of a window was found, or of a popup from its window.
    fn corner(&self, app: App, window: Window) -> Option<(f64, f64)> {
        let hands = self.hands.as_ref()?;
        let Some(parent) = self.parent_of(app, window) else {
            return hands.corners.get(&(app, window.surface)).copied();
        };
        let (from, (w, h)) = (self.corner(app, parent)?, hands.desktop?);
        let place = self[app].of(window.role, "configure").last()?;
        let (x, y) = (place.word(0) as i32, place.word(1) as i32);
        Some((from.0 + f64::from(x) / w, from.1 + f64::from(y) / h))
    }

    /// Go to a place on the desktop. Returns where that is on the window, if it is there.
    fn try_place(
        &mut self,
        app: App,
        window: Window,
        place: (f64, f64),
    ) -> Outcome<Option<(f64, f64)>> {
        let Some(hands) = &mut self.hands else {
            return Ok(None);
        };
        hands.go(place);
        self.settle(app)?;
        let at = self.pointer_at(app);
        Ok(at.and_then(|(surface, x, y)| (surface == window.surface).then_some((x, y))))
    }

    /// The size of the desktop, from two places on one window.
    fn desktop_size(
        &mut self,
        app: App,
        window: Window,
        place: (f64, f64),
        at: (f64, f64),
    ) -> Outcome<Option<(f64, f64)>> {
        if let Some(size) = self.hands.as_ref().and_then(|h| h.desktop) {
            return Ok(Some(size));
        }
        let small = 0.01;
        for (dx, dy) in [(small, small), (-small, -small), (small, -small)] {
            let other = self.try_place(app, window, (place.0 + dx, place.1 + dy))?;
            if let Some((x, y)) = other {
                let size = ((x - at.0) / dx, (y - at.1) / dy);
                if size.0 > 1.0 && size.1 > 1.0 {
                    if let Some(hands) = &mut self.hands {
                        hands.desktop = Some(size);
                    }
                    return Ok(Some(size));
                }
            }
        }
        Ok(None)
    }

    /// Move the pointer to a place on a window while something is dragged: then no app hears where
    /// the pointer is, so [`Self::point_at`] has to have found the window before.
    ///
    /// # Errors
    /// Nobody has looked for the window.
    pub fn carry_to(&mut self, app: App, window: Window, (x, y): (f64, f64)) -> Outcome {
        let corner = self.corner(app, window);
        let desktop = self.hands.as_ref().and_then(|h| h.desktop);
        let (Some(corner), Some((w, h))) = (corner, desktop) else {
            return Err(Stop::Failed("It is not known where the window is.".into()));
        };
        let place = (corner.0 + x / w, corner.1 + y / h);
        if let Some(hands) = &mut self.hands {
            // In two steps, as a drag only begins with a movement.
            hands.go((place.0 + 0.01, place.1 + 0.01));
            hands.go(place);
        }
        self.settle(app)
    }

    /// Move the pointer by so much, as a mouse does.
    pub fn push_pointer(&mut self, dx: f64, dy: f64) {
        if let Some(hands) = &mut self.hands {
            hands.send("motion", vec![A::F(dx), A::F(dy)]);
        }
    }

    /// Press a key (its number in linux/input-event-codes.h) and let it go, with Shift or the logo
    /// key held.
    pub fn type_key(&mut self, code: u32, shift: bool, logo: bool) {
        let Some(hands) = &mut self.hands else { return };
        let Some(keyboard) = hands.keyboard else {
            return;
        };
        let held = (u32::from(shift) * SHIFT) | (u32::from(logo) * LOGO);
        let mods = |held| vec![A::U(held), A::U(0), A::U(0), A::U(0)];
        // The key as well as its meaning: some shortcuts look at one, some at the other.
        let holder = if logo { 125 } else { 42 };
        let now = hands.start.elapsed().as_millis() as u32;
        let key = |code: u32, down: bool| vec![A::U(now), A::U(code), A::U(u32::from(down))];
        if held != 0 {
            hands.client.call(keyboard, "key", key(holder, true));
            hands.client.call(keyboard, "modifiers", mods(held));
        }
        hands.client.call(keyboard, "key", key(code, true));
        hands.client.call(keyboard, "key", key(code, false));
        if held != 0 {
            hands.client.call(keyboard, "key", key(holder, false));
            hands.client.call(keyboard, "modifiers", mods(0));
        }
        hands.client.try_roundtrip();
    }

    /// Turn a wheel by so many notches, down if above zero.
    pub fn turn_wheel(&mut self, notches: i32) {
        let Some(hands) = &mut self.hands else { return };
        let (pointer, now) = (hands.pointer, hands.start.elapsed().as_millis() as u32);
        let far = A::F(15.0 * f64::from(notches));
        let turn = vec![A::U(now), A::U(0), far, A::I(notches)];
        hands.client.call(pointer, "axis_source", vec![A::U(0)]);
        hands.client.call(pointer, "axis_discrete", turn);
        hands.client.call(pointer, "frame", vec![]);
        hands.client.try_roundtrip();
    }

    /// Have a pointer for a moment, also in a session that somebody uses: for the cases that say so.
    ///
    /// # Errors
    /// The compositor lets no app move the pointer.
    pub fn take_pointer(&mut self) -> Outcome {
        if self.hands.is_none() {
            self.hands = self.options.display.as_deref().and_then(Hands::connect);
        }
        if self.hands.is_none() {
            return Err(Stop::NotOffered(
                "This compositor lets no app move the pointer.".into(),
            ));
        }
        Ok(())
    }

    /// Press the left button and let it go.
    pub fn click(&mut self) {
        self.button(true);
        self.button(false);
    }

    /// Press or let go the left button.
    pub fn button(&mut self, down: bool) {
        if let Some(hands) = &mut self.hands {
            hands.held = down;
            hands.send("button", vec![A::U(LEFT), A::U(u32::from(down))]);
        }
    }
}
