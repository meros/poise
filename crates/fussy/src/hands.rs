//! A pointer of its own, for a session that nobody uses: it finds a window as a hand would, by moving
//! until the window says where the pointer is.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

use crate::case::{Outcome, Stop};
use crate::client::{A, RawClient, Window};
use crate::stage::{App, Stage};

/// The whole desktop is so many steps wide and high for this pointer.
const STEPS: u32 = 100_000;
/// `BTN_LEFT` in linux/input-event-codes.h.
const LEFT: u32 = 0x110;

pub struct Hands {
    client: RawClient,
    pointer: u32,
    start: Instant,
    /// How wide and high the desktop is in points, once known.
    desktop: Option<(f64, f64)>,
    /// Where on the desktop the corner of a surface was last found, as [`Hands::go`] counts.
    corners: HashMap<(App, u32), (f64, f64)>,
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
        client.try_roundtrip().then(|| Self {
            client,
            pointer,
            start: Instant::now(),
            desktop: None,
            corners: HashMap::new(),
        })
    }

    /// Answer the compositor.
    pub(crate) fn keep_alive(&mut self) {
        self.client.pump(std::time::Duration::ZERO);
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
        for place in places {
            let Some(at) = self.try_place(app, window, place)? else {
                continue;
            };
            let Some((w, h)) = self.desktop_size(app, window, place, at)? else {
                continue;
            };
            let goal = (place.0 + (x - at.0) / w, place.1 + (y - at.1) / h);
            if let Some(hands) = &mut self.hands {
                let corner = (place.0 - at.0 / w, place.1 - at.1 / h);
                hands.corners.insert((app, window.surface), corner);
            }
            if self.try_place(app, window, goal)?.is_some() {
                return Ok(());
            }
        }
        Err(Stop::Failed(
            "The pointer finds the window nowhere on the screen.".into(),
        ))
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

    /// Move the pointer by so much, as a mouse does.
    pub fn push_pointer(&mut self, dx: f64, dy: f64) {
        if let Some(hands) = &mut self.hands {
            hands.send("motion", vec![A::F(dx), A::F(dy)]);
        }
    }

    /// Press the left button and let it go.
    pub fn click(&mut self) {
        self.button(true);
        self.button(false);
    }

    /// Press or let go the left button.
    pub fn button(&mut self, down: bool) {
        if let Some(hands) = &mut self.hands {
            hands.send("button", vec![A::U(LEFT), A::U(u32::from(down))]);
        }
    }
}
