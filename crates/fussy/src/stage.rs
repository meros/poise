//! Where a case acts: the apps it plays, their windows, the pointer of a person or its own, and the
//! questions whether something happened.

use std::ops::{Index, IndexMut};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::bus::Bus;
use crate::case::{Outcome, Stop};
use crate::client::{A, RawClient, Window};
use crate::hands::Hands;
use crate::paint::{Canvas, Rect, Style, painter};
use crate::record::{Mark, Record};

/// Who moves the pointer and presses the keys, and how long to wait.
#[derive(Debug, Clone)]
pub struct Options {
    /// The compositor's socket. None: there is no compositor, or none is wanted.
    pub display: Option<PathBuf>,
    /// The session bus. None: that of the environment.
    pub bus: Option<String>,
    /// A system bus that `fussy session` made. The real one is never used.
    pub system: Option<String>,
    /// Nobody uses this session: move the pointer and type.
    pub test_session: bool,
    /// How long to wait for a person. Zero: do not.
    pub person: Duration,
    /// How long the compositor or a service may take to answer.
    pub answer: Duration,
}

impl Options {
    /// For the session of the environment, with a person who has a minute.
    #[must_use]
    pub fn here() -> Self {
        Self {
            display: crate::offers::display(),
            bus: None,
            system: crate::offers::system(),
            test_session: false,
            person: Duration::from_secs(60),
            answer: Duration::from_secs(5),
        }
    }
}

/// One of the apps that a case plays. Each has a connection of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct App(usize);

/// Where a popup goes, and whether it may give way.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// The corner on the parent from which it opens, down and to the right.
    pub at: (i32, i32),
    pub size: (i32, i32),
    /// `xdg_positioner.constraint_adjustment`: 1 and 2 slide, 4 and 8 turn over, 16 and 32 shrink.
    pub adjust: u32,
}

/// What a panel asks for.
#[derive(Debug, Clone, Copy)]
pub struct Panel {
    /// `zwlr_layer_shell_v1.layer`: the wallpaper, below windows, above them, above everything.
    pub layer: u32,
    /// Width and height. 0 where it is anchored to both sides: from one to the other.
    pub size: (u32, u32),
    /// The edges it is at: 1 top, 2 bottom, 4 left, 8 right.
    pub anchor: u32,
    /// How much room windows leave for it. -1: it leaves none for others either.
    pub room: i32,
    /// 0 no keys, 1 all keys, 2 after a click.
    pub keyboard: u32,
}

/// A window whose content the stage draws, in the size that the compositor wants.
struct Drawn {
    app: App,
    window: Window,
    size: (i32, i32),
    /// The app draws it in this size, whatever the compositor wants.
    own: Option<(i32, i32)>,
    colour: u32,
    title: String,
    text: String,
    marks: Vec<Tile>,
}

/// A coloured box in a window, with a word in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub rect: Rect,
    pub colour: u32,
    pub text: String,
}

impl Tile {
    #[must_use]
    pub fn new(rect: Rect, colour: u32, text: &str) -> Self {
        Self {
            rect,
            colour,
            text: text.to_owned(),
        }
    }
}

/// Colours for tiles.
pub const BLUE: u32 = 0xff3f_74c0;
pub const GREEN: u32 = 0xff2e_7d4f;
pub const RED: u32 = 0xffa8_4238;
pub const GREY: u32 = 0xff4a_5564;

/// The size of a window when the compositor leaves it to the app.
const SIZE: (i32, i32) = (480, 300);
/// Of the windows of the cases, one for each app.
const COLOURS: [u32; 3] = [0xff24_3b53, 0xff5a_3a22, 0xff2f_4a35];

pub struct Stage {
    pub options: Options,
    pub record: Record,
    cancel: Arc<AtomicBool>,
    apps: Vec<RawClient>,
    /// The pointer of each app, once asked for.
    pointers: Vec<Option<u32>>,
    keyboards: Vec<Option<u32>>,
    drawn: Vec<Drawn>,
    /// Popups and what they belong to.
    parents: Vec<(App, Window, Window)>,
    pub(crate) hands: Option<Hands>,
}

impl Index<App> for Stage {
    type Output = RawClient;
    fn index(&self, app: App) -> &RawClient {
        &self.apps[app.0]
    }
}

impl IndexMut<App> for Stage {
    fn index_mut(&mut self, app: App) -> &mut RawClient {
        &mut self.apps[app.0]
    }
}

impl Stage {
    #[must_use]
    pub fn new(options: Options, record: Record, cancel: Arc<AtomicBool>) -> Self {
        let hands = options.display.as_deref().filter(|_| options.test_session);
        let hands = hands.and_then(Hands::connect);
        Self {
            options,
            record,
            cancel,
            apps: Vec::new(),
            pointers: Vec::new(),
            keyboards: Vec::new(),
            drawn: Vec::new(),
            parents: Vec::new(),
            hands,
        }
    }

    // ---- The apps -----------------------------------------------------------------------------

    /// A new app. `who` names it in the list of messages.
    ///
    /// # Errors
    /// There is no compositor.
    pub fn app(&mut self, who: &'static str) -> Outcome<App> {
        let missing = |why: String| Stop::NotOffered(format!("There is no compositor ({why})."));
        let display = self.options.display.as_deref();
        let display = display.ok_or_else(|| missing("WAYLAND_DISPLAY is not set".into()))?;
        let socket = UnixStream::connect(display)
            .map_err(|e| missing(format!("{}: {e}", display.display())))?;
        self.app_on(who, socket)
    }

    /// The same on a connection that is there already.
    ///
    /// # Errors
    /// The compositor does not take it.
    pub fn app_on(&mut self, who: &'static str, socket: UnixStream) -> Outcome<App> {
        let record = self.record.clone();
        let listener = move |way, what: &str, args: &str| record.line(way, who, what, args);
        let mut client = RawClient::heard_by(socket, Some(Box::new(listener)));
        client.ordered = false;
        if !client.try_roundtrip() {
            return Err(ended(&client));
        }
        self.apps.push(client);
        self.pointers.push(None);
        self.keyboards.push(None);
        Ok(App(self.apps.len() - 1))
    }

    /// The global of an app, if the compositor offers it.
    ///
    /// # Errors
    /// It does not.
    pub fn global(&mut self, app: App, interface: &str) -> Outcome<u32> {
        if !self[app].globals.contains_key(interface) {
            return Err(Stop::NotOffered(format!(
                "This compositor does not offer {interface}."
            )));
        }
        Ok(self[app].global(interface))
    }

    /// The `wl_pointer` of an app.
    ///
    /// # Errors
    /// No mouse or touchpad is connected.
    pub fn pointer(&mut self, app: App) -> Outcome<u32> {
        if let Some(pointer) = self.pointers[app.0] {
            return Ok(pointer);
        }
        let seat = self.global(app, "wl_seat")?;
        let has = |s: &Self| {
            let last = s[app].of(seat, "capabilities").last();
            last.is_some_and(|e| e.word(0) & 1 != 0)
        };
        // A new object is told what there is at once, and later of what is connected then.
        self.settle(app)?;
        if !self.pump_until(self.options.answer.min(Duration::from_secs(2)), has)? {
            return Err(Stop::NeedsPerson(
                "Connect a mouse or a touchpad: the seat has no pointer.".into(),
            ));
        }
        let pointer = self[app].call(seat, "get_pointer", vec![]);
        self.pointers[app.0] = Some(pointer);
        Ok(pointer)
    }

    /// The `wl_keyboard` of an app.
    ///
    /// # Errors
    /// No keyboard is connected.
    pub fn keyboard(&mut self, app: App) -> Outcome<u32> {
        if let Some(keyboard) = self.keyboards[app.0] {
            return Ok(keyboard);
        }
        let seat = self.global(app, "wl_seat")?;
        let has = |s: &Self| {
            let last = s[app].of(seat, "capabilities").last();
            last.is_some_and(|e| e.word(0) & 2 != 0)
        };
        // A new object is told what there is at once, and later of what is connected then.
        self.settle(app)?;
        if !self.pump_until(self.options.answer.min(Duration::from_secs(2)), has)? {
            return Err(Stop::NeedsPerson(
                "Connect a keyboard: the seat has none.".into(),
            ));
        }
        let keyboard = self[app].call(seat, "get_keyboard", vec![]);
        self.keyboards[app.0] = Some(keyboard);
        self.settle(app)?;
        Ok(keyboard)
    }

    /// Whether what is typed goes to this window.
    #[must_use]
    pub fn has_focus(&self, app: App, window: Window) -> bool {
        let Some(keyboard) = self.keyboards[app.0] else {
            return false;
        };
        let mut events = self[app].events.iter().rev();
        let last = events.find(|e| e.object == keyboard && matches!(&*e.name, "enter" | "leave"));
        last.is_some_and(|e| e.name == "enter" && e.word(1) == window.surface)
    }

    /// Give a window the keyboard: most get it as they open, and otherwise somebody clicks.
    ///
    /// # Errors
    /// It does not get it.
    pub fn focus(&mut self, app: App, window: Window) -> Outcome {
        self.keyboard(app)?;
        if self.pump_until(Duration::from_millis(500), |s| s.has_focus(app, window))? {
            return Ok(());
        }
        self.person(
            "Click in the window.",
            |s| {
                s.point_at(app, window, (30.0, 30.0))?;
                s.click();
                Ok(())
            },
            "The window gets the keyboard",
            |s| s.has_focus(app, window),
        )
    }

    // ---- Windows ------------------------------------------------------------------------------

    /// A window on the screen, in the size that the compositor gives it, with `text` in it.
    ///
    /// # Errors
    /// The compositor does not show it.
    pub fn window(&mut self, app: App, title: &str, text: &str) -> Outcome<Window> {
        let window = self.window_before(app, title, |_, _| {});
        self.show(app, window, title, text)?;
        Ok(window)
    }

    /// The objects of a window. `before` sends what has to come before its first commit.
    pub fn window_before(
        &mut self,
        app: App,
        title: &str,
        before: impl FnOnce(&mut RawClient, Window),
    ) -> Window {
        let client = &mut self[app];
        let shell = client.global("xdg_wm_base");
        let surface = client.surface();
        let xdg = client.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = client.call(xdg, "get_toplevel", vec![]);
        client.call(role, "set_title", vec![A::S(title)]);
        client.call(role, "set_app_id", vec![A::S("fussy")]);
        let window = Window { surface, xdg, role };
        before(client, window);
        window
    }

    /// The objects of a popup. `before` sends what has to come before its first commit, such as a
    /// grab. [`Self::show`] brings it to the screen.
    pub fn popup_before(
        &mut self,
        app: App,
        parent: Window,
        place: Place,
        before: impl FnOnce(&mut RawClient, Window),
    ) -> Window {
        let client = &mut self[app];
        let positioner = positioner(client, place);
        let shell = client.global("xdg_wm_base");
        let surface = client.surface();
        let xdg = client.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let of = vec![A::O(parent.xdg), A::O(positioner)];
        let role = client.call(xdg, "get_popup", of);
        client.call(positioner, "destroy", vec![]);
        let popup = Window { surface, xdg, role };
        before(client, popup);
        self.parents.push((app, popup, parent));
        popup
    }

    pub(crate) fn parent_of(&self, app: App, popup: Window) -> Option<Window> {
        let mut all = self.parents.iter();
        all.find(|(a, p, _)| *a == app && p.surface == popup.surface)
            .map(|(_, _, parent)| *parent)
    }

    /// The objects of a `zwlr_layer_surface_v1`, as panels, wallpapers and launchers have.
    /// [`Self::show`] brings it to the screen.
    ///
    /// # Errors
    /// The compositor has no such surfaces.
    pub fn panel(&mut self, app: App, panel: &Panel) -> Outcome<Window> {
        let shell = self.global(app, "zwlr_layer_shell_v1")?;
        let client = &mut self[app];
        let surface = client.surface();
        let of = vec![A::O(surface), A::O(0), A::U(panel.layer), A::S("fussy")];
        let role = client.call(shell, "get_layer_surface", of);
        let size = vec![A::U(panel.size.0), A::U(panel.size.1)];
        client.call(role, "set_size", size);
        client.call(role, "set_anchor", vec![A::U(panel.anchor)]);
        client.call(role, "set_exclusive_zone", vec![A::I(panel.room)]);
        let keys = vec![A::U(panel.keyboard)];
        client.call(role, "set_keyboard_interactivity", keys);
        Ok(Window {
            surface,
            xdg: role,
            role,
        })
    }

    /// A picture that the app draws itself, `0xAARRGGBB` and premultiplied. The window keeps the
    /// size that it has now.
    pub fn draw_own(&mut self, app: App, window: Window, (w, h): (i32, i32), pixels: &[u32]) {
        let size = self.size_of(app, window);
        self.keep_size(app, window, Some(size));
        self[app].draw_pixels(window.surface, w, h, pixels);
    }

    /// Bring a window or a popup to the screen, and draw it from now on.
    ///
    /// # Errors
    /// The compositor does not answer.
    pub fn show(&mut self, app: App, window: Window, title: &str, text: &str) -> Outcome {
        let before = self[app].count(window.xdg, "configure");
        self[app].call(window.surface, "commit", vec![]);
        self.expect_quietly("The window gets its first size", |s| {
            s[app].count(window.xdg, "configure") > before
        })?;
        self.drawn.push(Drawn {
            app,
            window,
            size: (0, 0),
            own: None,
            colour: COLOURS[app.0 % COLOURS.len()],
            title: title.to_owned(),
            text: text.to_owned(),
            marks: Vec::new(),
        });
        self.follow();
        self.settle(app)
    }

    /// Take the content of a window away, and keep its objects. [`Self::show`] brings it back.
    ///
    /// # Errors
    /// See [`Self::pump`].
    pub fn hide(&mut self, app: App, window: Window) -> Outcome {
        self.drawn
            .retain(|d| d.app != app || d.window.xdg != window.xdg);
        let nothing = vec![A::O(0), A::I(0), A::I(0)];
        self[app].call(window.surface, "attach", nothing);
        self[app].call(window.surface, "commit", vec![]);
        self.settle(app)
    }

    /// Draw a window in a size of its own, whatever the compositor wants. None: as it wants.
    pub fn keep_size(&mut self, app: App, window: Window, own: Option<(i32, i32)>) {
        if let Some(d) = self.drawn.iter_mut().find(|d| d.is(app, window)) {
            d.own = own;
        }
        self.follow();
    }

    /// The size that the compositor asked for last. 0 leaves it to the app.
    #[must_use]
    pub fn asked_size(&self, app: App, window: Window) -> (i32, i32) {
        let last = self[app].of(window.role, "configure").last();
        last.map_or((0, 0), |e| (e.int(0), e.int(1)))
    }

    /// The size that the compositor asked for before the window had a picture.
    #[must_use]
    pub fn first_size(&self, app: App, window: Window) -> (i32, i32) {
        let first = self[app].of(window.role, "configure").next();
        first.map_or((0, 0), |e| (e.int(0), e.int(1)))
    }

    /// Whether a window is in a state, as the compositor last said: `xdg_toplevel.state`.
    #[must_use]
    pub fn is_in(&self, app: App, window: Window, state: u32) -> bool {
        let last = self[app].of(window.role, "configure").last();
        last.is_some_and(|e| e.list(2).contains(&state))
    }

    /// The compositor has to show the next frame of a window.
    ///
    /// # Errors
    /// It does not.
    pub fn next_frame(&mut self, app: App, window: Window, what: &str) -> Outcome {
        let frame = self[app].call(window.surface, "frame", vec![]);
        // Some show nothing new when nothing changed.
        let (w, h) = self.size_of(app, window);
        let all = vec![A::I(0), A::I(0), A::I(w), A::I(h)];
        self[app].call(window.surface, "damage", all);
        self[app].call(window.surface, "commit", vec![]);
        self.expect(what, |s| s[app].count(frame, "done") > 0)
    }

    /// Another text in a window.
    pub fn write(&mut self, app: App, window: Window, text: &str) {
        if let Some(d) = self.drawn.iter_mut().find(|d| d.is(app, window)) {
            text.clone_into(&mut d.text);
            d.size = (0, 0);
        }
        self.follow();
    }

    /// Coloured boxes in a window, in place of those it has.
    pub fn tiles(&mut self, app: App, window: Window, marks: Vec<Tile>) {
        if let Some(d) = self.drawn.iter_mut().find(|d| d.is(app, window))
            && d.marks != marks
        {
            d.marks = marks;
            d.size = (0, 0);
        }
        self.follow();
    }

    /// The tile that was clicked last, since `from` presses.
    #[must_use]
    pub fn clicked(&self, app: App, window: Window, from: usize) -> Option<usize> {
        let presses = self.presses(app);
        let (x, y) = *presses.get(from..)?.last()?;
        let d = self.drawn.iter().find(|d| d.is(app, window))?;
        d.marks.iter().position(|t| t.rect.contains(x, y))
    }

    /// Where the left button went down, each time.
    #[must_use]
    pub fn presses(&self, app: App) -> Vec<(f32, f32)> {
        let Some(pointer) = self.pointers[app.0] else {
            return Vec::new();
        };
        let (mut at, mut all) = ((0.0, 0.0), Vec::new());
        for e in self[app].events.iter().filter(|e| e.object == pointer) {
            match &*e.name {
                "enter" => at = (e.fixed(2) as f32, e.fixed(3) as f32),
                "motion" => at = (e.fixed(1) as f32, e.fixed(2) as f32),
                "button" if e.word(3) == 1 => all.push(at),
                _ => {}
            }
        }
        all
    }

    /// Ask a person whether it looks right: they click one of two boxes in the window. In a test
    /// session nobody looks, and that is a note.
    ///
    /// # Errors
    /// It does not look right, or nobody said.
    pub fn judge(&mut self, app: App, window: Window, question: &str) -> Outcome {
        self.judge_with(app, window, question, |_| Ok(()))
    }

    /// [`Self::judge_with`] for a window that the app draws itself, so it has no room for buttons:
    /// they are in a window of their own.
    ///
    /// # Errors
    /// It does not look right, or nobody said.
    pub fn judge_beside(
        &mut self,
        question: &str,
        mut meanwhile: impl FnMut(&mut Self) -> Outcome,
    ) -> Outcome {
        if self.hands.is_some() {
            meanwhile(self)?;
            self.note(format!("Nobody looked: {question}"));
            return Ok(());
        }
        if self.options.person.is_zero() {
            return Err(Stop::NeedsPerson(question.to_owned()));
        }
        let app = self.app("question")?;
        let window = self.window(app, "Is it right?", question)?;
        let answer = self.judge_with(app, window, question, meanwhile);
        self.close(app, window);
        answer
    }

    /// Ask whether the desktop looks right, for a case without a window. `meanwhile` goes on as long
    /// as nobody has answered.
    ///
    /// # Errors
    /// It does not look right, or nobody said.
    pub fn judge_desktop(
        &mut self,
        question: &str,
        meanwhile: impl FnMut(&mut Self) -> Outcome,
    ) -> Outcome {
        if self.options.display.is_none() {
            return Err(Stop::NeedsPerson(question.to_owned()));
        }
        self.judge_beside(question, meanwhile)
    }

    /// [`Self::judge`], and `meanwhile` goes on as long as nobody has answered.
    ///
    /// # Errors
    /// It does not look right, or nobody said.
    pub fn judge_with(
        &mut self,
        app: App,
        window: Window,
        question: &str,
        mut meanwhile: impl FnMut(&mut Self) -> Outcome,
    ) -> Outcome {
        if self.hands.is_some() {
            meanwhile(self)?;
            self.note(format!("Nobody looked: {question}"));
            return Ok(());
        }
        if self.options.person.is_zero() {
            return Err(Stop::NeedsPerson(question.to_owned()));
        }
        self.pointer(app)?;
        let from = self.presses(app).len();
        let ask = format!("{question} Click \"Yes\" or \"No\" in the window.");
        self.record.ask(Some(&ask));
        let before = self.drawn.iter().find(|d| d.is(app, window));
        let before = before.map(|d| d.marks.clone()).unwrap_or_default();
        let until = Instant::now() + self.options.person;
        let mut answer = None;
        while answer.is_none() && Instant::now() < until {
            let bottom = self.size_of(app, window).1 as f32 - 60.0;
            let mut tiles = vec![
                Tile::new(Rect::new(20.0, bottom, 120.0, 40.0), GREEN, "Yes"),
                Tile::new(Rect::new(156.0, bottom, 120.0, 40.0), RED, "No"),
            ];
            tiles.extend(before.iter().cloned());
            self.tiles(app, window, tiles);
            meanwhile(self)?;
            self.pump()?;
            answer = self.clicked(app, window, from).filter(|i| *i < 2);
        }
        self.record.ask(None);
        self.tiles(app, window, before);
        match answer {
            Some(0) => {
                self.record
                    .step(Mark::Passed, format!("Somebody said yes: {question}"));
                Ok(())
            }
            Some(_) => {
                self.record
                    .step(Mark::Failed, format!("Somebody said no: {question}"));
                Err(Stop::Failed(format!("Somebody said no: {question}")))
            }
            None => Err(Stop::NeedsPerson(question.to_owned())),
        }
    }

    /// Take a window or a popup away.
    pub fn close(&mut self, app: App, window: Window) {
        self.drawn
            .retain(|d| d.app != app || d.window.xdg != window.xdg);
        self.parents
            .retain(|(a, p, _)| *a != app || p.surface != window.surface);
        if window.xdg == window.role {
            // A panel has one object for both.
            self[app].call(window.role, "destroy", vec![]);
            self[app].call(window.surface, "destroy", vec![]);
        } else {
            self[app].close_window(window);
        }
    }

    /// The size a window has now.
    #[must_use]
    pub fn size_of(&self, app: App, window: Window) -> (i32, i32) {
        let d = self.drawn.iter().find(|d| d.is(app, window));
        d.map_or(SIZE, |d| d.size)
    }

    /// Draw each window again whose size is not what the compositor last asked for.
    fn follow(&mut self) {
        for i in 0..self.drawn.len() {
            let d = &self.drawn[i];
            let client = &self.apps[d.app.0];
            let last = client.of(d.window.role, "configure").last();
            // What comes before the width: a popup is told where it is, and a panel or a lock a
            // serial.
            let at = last.map_or(0, |e| match &*e.interface {
                "xdg_popup" => 2,
                "xdg_toplevel" => 0,
                _ => 1,
            });
            let wanted = last.map_or((0, 0), |e| (e.word(at) as i32, e.word(at + 1) as i32));
            let or = |v: i32, own: i32| if v > 0 { v } else { own };
            let wanted = (or(wanted.0, SIZE.0), or(wanted.1, SIZE.1));
            let wanted = d.own.unwrap_or(wanted);
            if wanted == d.size {
                continue;
            }
            let picture = picture(wanted, d);
            let (app, surface) = (d.app, d.window.surface);
            self.drawn[i].size = wanted;
            self[app].draw_pixels(surface, wanted.0, wanted.1, &picture);
        }
    }

    // ---- Did it happen? -----------------------------------------------------------------------

    /// Handle what comes, for a moment.
    ///
    /// # Errors
    /// Somebody stopped the case, or the compositor ended a connection.
    pub fn pump(&mut self) -> Outcome {
        self.listen()?;
        self.follow();
        Ok(())
    }

    /// Take what comes, and draw nothing yet.
    fn listen(&mut self) -> Outcome {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        if let Some(hands) = &mut self.hands {
            hands.keep_alive();
        }
        // The first one waits; the others only look.
        let mut limit = Duration::from_millis(10);
        for client in &mut self.apps {
            client.pump(limit);
            limit = Duration::ZERO;
            if client.closed {
                return Err(ended(client));
            }
        }
        if self.apps.is_empty() {
            std::thread::sleep(limit);
        }
        Ok(())
    }

    /// Whether `done` became true within `limit`.
    ///
    /// # Errors
    /// See [`Self::pump`].
    pub fn pump_until(
        &mut self,
        limit: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) -> Outcome<bool> {
        let until = Instant::now() + limit;
        loop {
            if done(self) {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            self.listen()?;
            // Before a window is drawn: that may use the number of an object again that has just
            // answered, and its answer goes with it.
            let came = done(self);
            self.follow();
            if came {
                return Ok(true);
            }
        }
    }

    /// Wait until the compositor has handled all that `app` sent.
    ///
    /// # Errors
    /// See [`Self::pump`].
    pub fn settle(&mut self, app: App) -> Outcome {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        if !self[app].try_roundtrip() {
            return Err(ended(&self[app]));
        }
        self.follow();
        Ok(())
    }

    /// The compositor or the shell has to do this by itself, soon. `what` says it as a fact.
    ///
    /// # Errors
    /// It did not.
    pub fn expect(&mut self, what: &str, done: impl FnMut(&Self) -> bool) -> Outcome {
        let came = self.pump_until(self.options.answer, done)?;
        self.check(what, came)
    }

    /// Something has to come forward before the case can start. Without it the case is not offered.
    ///
    /// # Errors
    /// `missing` says what is not here.
    pub fn need(&mut self, missing: &str, done: impl FnMut(&Self) -> bool) -> Outcome {
        if self.pump_until(self.options.answer, done)? {
            return Ok(());
        }
        Err(Stop::NotOffered(format!(
            "{missing} The program that does it may have to be started while this case waits: \
             --limit says how long."
        )))
    }

    /// This must not happen, as far as a wait of `limit` can tell. `what` says what is so instead.
    ///
    /// # Errors
    /// It happened.
    pub fn never(
        &mut self,
        what: &str,
        limit: Duration,
        happened: impl FnMut(&Self) -> bool,
    ) -> Outcome {
        let came = self.pump_until(limit, happened)?;
        self.check(what, !came)
    }

    fn expect_quietly(&mut self, what: &str, done: impl FnMut(&Self) -> bool) -> Outcome {
        if self.pump_until(self.options.answer, done)? {
            return Ok(());
        }
        self.check(what, false)
    }

    /// Write down that something is so, or stop because it is not.
    ///
    /// # Errors
    /// It is not so.
    pub fn check(&mut self, what: &str, right: bool) -> Outcome {
        let mark = if right { Mark::Passed } else { Mark::Failed };
        self.record.step(mark, what);
        if right {
            Ok(())
        } else {
            Err(Stop::Failed(format!("Did not happen: {what}.")))
        }
    }

    /// Something worth knowing that is neither right nor wrong.
    pub fn note(&mut self, what: impl Into<String>) {
        self.record.step(Mark::Note, what);
    }

    /// Something that a person does: `ask` says what. In a test session `own` does it instead. Then
    /// `what` has to be so.
    ///
    /// # Errors
    /// Nobody did it, or `what` did not follow.
    pub fn person(
        &mut self,
        ask: &str,
        own: impl FnOnce(&mut Self) -> Outcome,
        what: &str,
        done: impl FnMut(&Self) -> bool,
    ) -> Outcome {
        if self.hands.is_some() {
            own(self)?;
            return self.expect(what, done);
        }
        self.by_person(ask, what, done)
    }

    /// Something that only a person can do, also in a test session: the pointer of a test does not
    /// know where the shell has put its buttons.
    ///
    /// # Errors
    /// Nobody did it.
    pub fn by_person(&mut self, ask: &str, what: &str, done: impl FnMut(&Self) -> bool) -> Outcome {
        self.by_person_with(ask, what, done, |_| Ok(()))
    }

    /// [`Self::by_person`], and `meanwhile` goes on until it is done.
    ///
    /// # Errors
    /// Nobody did it.
    pub fn by_person_with(
        &mut self,
        ask: &str,
        what: &str,
        mut done: impl FnMut(&Self) -> bool,
        mut meanwhile: impl FnMut(&mut Self) -> Outcome,
    ) -> Outcome {
        if self.options.person.is_zero() {
            return Err(Stop::NeedsPerson(ask.to_owned()));
        }
        self.record.ask(Some(ask));
        let until = Instant::now() + self.options.person;
        let came = loop {
            match self.pump_until(Duration::from_millis(100), &mut done) {
                Ok(false) if Instant::now() < until => {}
                other => break other,
            }
            if let Err(stop) = meanwhile(self) {
                break Err(stop);
            }
        };
        self.record.ask(None);
        if came? {
            self.check(what, true)
        } else {
            Err(Stop::NeedsPerson(ask.to_owned()))
        }
    }

    /// A connection to the session bus.
    ///
    /// # Errors
    /// There is none.
    pub fn bus(&self) -> Outcome<Bus> {
        Bus::session(
            self.options.bus.as_deref(),
            self.record.clone(),
            self.options.answer,
        )
    }

    /// The system bus of `fussy session`. An answer may wait for a person.
    ///
    /// # Errors
    /// There is none.
    pub fn system_bus(&self) -> Outcome<Bus> {
        Bus::system(
            self.options.system.as_deref(),
            self.record.clone(),
            self.options.answer + self.options.person,
        )
    }

    /// Where the pointer is on a surface of `app`: the surface, and the place on it.
    #[must_use]
    pub fn pointer_at(&self, app: App) -> Option<(u32, f64, f64)> {
        let pointer = self.pointers[app.0]?;
        let mut place = None;
        for e in self[app].events.iter().rev() {
            if e.object != pointer {
                continue;
            }
            match &*e.name {
                "motion" if place.is_none() => place = Some((e.fixed(1), e.fixed(2))),
                "enter" => {
                    let (x, y) = place.unwrap_or((e.fixed(2), e.fixed(3)));
                    return Some((e.word(1), x, y));
                }
                "leave" => return None,
                _ => {}
            }
        }
        None
    }
}

/// An `xdg_positioner` for a popup.
pub fn positioner(client: &mut RawClient, place: Place) -> u32 {
    /// Of the anchor and of the gravity.
    const BOTTOM_RIGHT: u32 = 8;
    let shell = client.global("xdg_wm_base");
    let made = client.call(shell, "create_positioner", vec![]);
    let size = vec![A::I(place.size.0), A::I(place.size.1)];
    client.call(made, "set_size", size);
    // The far corner of a box of one point is the point after it.
    let (x, y) = (place.at.0 - 1, place.at.1 - 1);
    let from = vec![A::I(x), A::I(y), A::I(1), A::I(1)];
    client.call(made, "set_anchor_rect", from);
    client.call(made, "set_anchor", vec![A::U(BOTTOM_RIGHT)]);
    client.call(made, "set_gravity", vec![A::U(BOTTOM_RIGHT)]);
    let adjust = vec![A::U(place.adjust)];
    client.call(made, "set_constraint_adjustment", adjust);
    made
}

fn ended(client: &RawClient) -> Stop {
    let why = client.error.as_deref().unwrap_or("it did not say why");
    Stop::Failed(format!("The compositor ended the connection: {why}."))
}

impl Drawn {
    /// Another app may use the same numbers.
    fn is(&self, app: App, window: Window) -> bool {
        self.app == app && self.window.xdg == window.xdg
    }
}

/// A picture with a title and a text, for a surface that the stage does not draw.
#[must_use]
pub fn face(size: (i32, i32), title: &str, text: &str) -> Vec<u32> {
    let nothing = Window {
        surface: 0,
        xdg: 0,
        role: 0,
    };
    let drawn = Drawn {
        app: App(0),
        window: nothing,
        size,
        own: None,
        colour: COLOURS[0],
        title: title.to_owned(),
        text: text.to_owned(),
        marks: Vec::new(),
    };
    picture(size, &drawn)
}

/// A plain window: its title, and what to do in it.
fn picture((w, h): (i32, i32), d: &Drawn) -> Vec<u32> {
    let mut canvas = Canvas::new(w as usize, h as usize, 1.0, d.colour);
    let mut painter = painter();
    let edge = 0x40ff_ffff;
    let (fw, fh) = (w as f32, h as f32);
    for rect in [
        Rect::new(0.0, 0.0, fw, 2.0),
        Rect::new(0.0, fh - 2.0, fw, 2.0),
        Rect::new(0.0, 0.0, 2.0, fh),
        Rect::new(fw - 2.0, 0.0, 2.0, fh),
    ] {
        canvas.fill(rect, 0.0, edge);
    }
    let mut style = Style {
        size: if h < 80 { 13.0 } else { 18.0 },
        bold: true,
        colour: 0xffff_ffff,
    };
    let margin = if h < 80 { 10.0 } else { 20.0 };
    let room = Some((fw - 2.0 * margin).max(10.0));
    let below = canvas.text(&mut painter, (margin, margin), &d.title, style, room);
    style.size = 14.0;
    style.bold = false;
    style.colour = 0xffd8_e2ec;
    let place = (margin, margin + below + 8.0);
    canvas.text(&mut painter, place, &d.text, style, room);
    for tile in &d.marks {
        canvas.fill(tile.rect, 5.0, tile.colour);
        let (tw, th) = painter.measure(&tile.text, style, None, 1.0);
        let at = (
            tile.rect.x + (tile.rect.w - tw) / 2.0,
            tile.rect.y + (tile.rect.h - th) / 2.0,
        );
        canvas.text(&mut painter, at, &tile.text, style, None);
    }
    canvas.pixels
}
