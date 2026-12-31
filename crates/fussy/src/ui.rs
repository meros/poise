//! The window of `fussy`: the list of cases with a search, and what the chosen one does and hears.
//!
//! It is a plain Wayland window from the same client that the cases use, drawn in memory. A case has
//! connections of its own, so nothing here is between it and the compositor.

mod keys;
mod view;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::case::Case;
use crate::cases;
use crate::client::{A, Event, RawClient, Window};
use crate::offers::Offers;
use crate::paint::Rect;
use crate::record::Record;
use crate::run::{Report, run};
use crate::stage::Options;
use keys::Keys;

/// What a click on a place in the window does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Choose(&'static str),
    Start,
    Stop,
    All,
    Close,
    /// The title bar.
    Move,
}

struct Running {
    case: &'static Case,
    record: Record,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<Report>,
}

struct Ui {
    client: RawClient,
    window: Window,
    seat: u32,
    pointer: Option<u32>,
    keyboard: Option<u32>,
    viewport: Option<u32>,
    fractional: Option<u32>,
    /// `wl_output` to its scale, for compositors that say it no other way.
    outputs: HashMap<u32, f32>,
    keys: Keys,
    size: (f32, f32),
    scale: f32,
    /// The compositor draws no title bar: the window has a close button of its own.
    own_bar: bool,
    at: (f32, f32),
    press: u32,
    offers: Offers,
    search: String,
    chosen: &'static str,
    reports: HashMap<&'static str, Report>,
    running: Option<Running>,
    /// What runs next, after "Run all".
    queue: VecDeque<&'static Case>,
    scroll_list: f32,
    scroll_case: f32,
    /// Bring the chosen case into sight at the next draw.
    show_chosen: bool,
    places: Vec<(Rect, Action)>,
    dirty: bool,
    done: bool,
}

/// Open the window, and return when it closes.
///
/// # Errors
/// There is no compositor.
pub fn open() -> Result<(), String> {
    let display = crate::offers::display().ok_or("There is no compositor: WAYLAND_DISPLAY is not set. The commands still work, see fussy --help.")?;
    let socket = std::os::unix::net::UnixStream::connect(&display)
        .map_err(|e| format!("{}: {e}", display.display()))?;
    let mut ui = Ui::new(
        RawClient::on(socket),
        Offers::look(Some(&display), None).and_system(crate::offers::system().as_deref()),
    )?;
    while !ui.done {
        ui.turn();
    }
    ui.stop();
    if let Some(why) = &ui.client.error {
        return Err(format!("The compositor closed the window: {why}"));
    }
    Ok(())
}

impl Ui {
    fn new(mut client: RawClient, offers: Offers) -> Result<Self, String> {
        // This window has to work also where a compositor sends something odd.
        client.strict = false;
        if !client.try_roundtrip() {
            return Err("The compositor does not answer.".into());
        }
        for needed in ["wl_compositor", "wl_shm", "xdg_wm_base", "wl_seat"] {
            if !client.globals.contains_key(needed) {
                return Err(format!("The compositor does not offer {needed}."));
            }
        }
        let has = |c: &RawClient, name: &str| c.globals.contains_key(name);
        let seat = client.global("wl_seat");
        let shell = client.global("xdg_wm_base");
        let surface = client.surface();
        let mut extra = |manager: &str, request: &str| {
            has(&client, manager).then(|| {
                let manager = client.global(manager);
                client.call(manager, request, vec![A::O(surface)])
            })
        };
        let viewport = extra("wp_viewporter", "get_viewport");
        let fractional = extra("wp_fractional_scale_manager_v1", "get_fractional_scale")
            .filter(|_| viewport.is_some());
        let xdg = client.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = client.call(xdg, "get_toplevel", vec![]);
        client.call(role, "set_title", vec![A::S("fussy")]);
        client.call(role, "set_app_id", vec![A::S("fussy")]);
        client.call(role, "set_min_size", vec![A::I(480), A::I(320)]);
        let decoration = has(&client, "zxdg_decoration_manager_v1").then(|| {
            let manager = client.global("zxdg_decoration_manager_v1");
            let d = client.call(manager, "get_toplevel_decoration", vec![A::O(role)]);
            client.call(d, "set_mode", vec![A::U(2)]);
            d
        });
        let mut outputs = HashMap::new();
        for (name, version) in client.globals.get("wl_output").cloned().unwrap_or_default() {
            outputs.insert(client.bind("wl_output", name, version.min(4)), 1.0);
        }
        client.call(surface, "commit", vec![]);
        Ok(Self {
            window: Window { surface, xdg, role },
            client,
            seat,
            pointer: None,
            keyboard: None,
            viewport,
            fractional,
            outputs,
            keys: Keys::default(),
            size: (1000.0, 680.0),
            scale: 1.0,
            own_bar: decoration.is_none(),
            at: (-1.0, -1.0),
            press: 0,
            offers,
            search: String::new(),
            chosen: cases::ALL[0].name,
            reports: HashMap::new(),
            running: None,
            queue: VecDeque::new(),
            scroll_list: 0.0,
            scroll_case: 0.0,
            show_chosen: false,
            places: Vec::new(),
            dirty: false,
            done: false,
        })
    }

    /// Wait for something, handle it, and draw if it changed what is seen.
    fn turn(&mut self) {
        let before = self.revision();
        let wait = if self.running.is_some() || self.keys.held() {
            Duration::from_millis(25)
        } else {
            Duration::from_secs(1)
        };
        self.client.pump(wait);
        self.done |= self.client.closed;
        for event in std::mem::take(&mut self.client.events) {
            self.event(&event);
        }
        if let Some(key) = self.keys.repeat() {
            self.key(key);
        }
        self.next_case();
        self.dirty |= self.revision() != before;
        if self.dirty && !self.done {
            self.dirty = false;
            self.draw();
        }
    }

    fn revision(&self) -> u64 {
        let running = self.running.as_ref();
        running.map_or(0, |r| r.record.read().revision)
    }

    // ---- What the compositor says -------------------------------------------------------------

    fn event(&mut self, e: &Event) {
        let fixed = |i: usize| e.word(i) as i32 as f32 / 256.0;
        match (&*e.interface, &*e.name) {
            ("xdg_toplevel", "configure") => {
                let (w, h) = (e.word(0) as i32, e.word(1) as i32);
                if w > 0 && h > 0 {
                    self.size = (w as f32, h as f32);
                }
            }
            ("xdg_surface", "configure") => self.dirty = true,
            ("xdg_toplevel", "close") => self.done = true,
            ("zxdg_toplevel_decoration_v1", "configure") => {
                self.own_bar = e.word(0) == 1;
                self.dirty = true;
            }
            ("wp_fractional_scale_v1", "preferred_scale") => {
                self.set_scale(e.word(0) as f32 / 120.0);
            }
            ("wl_surface", "preferred_buffer_scale") if self.fractional.is_none() => {
                self.set_scale(e.word(0) as f32);
            }
            ("wl_output", "scale") => {
                self.outputs.insert(e.object, e.word(0) as f32);
            }
            ("wl_surface", "enter") if self.fractional.is_none() => {
                if let Some(scale) = self.outputs.get(&e.word(0)).copied() {
                    self.set_scale(scale);
                }
            }
            ("wl_buffer", "release") => {
                self.client.call(e.object, "destroy", vec![]);
            }
            ("wl_seat", "capabilities") => self.devices(e.word(0)),
            ("wl_pointer", "enter") => {
                self.show_pointer(e.word(0));
                self.hover(fixed(2), fixed(3));
            }
            ("wl_pointer", "motion") => self.hover(fixed(1), fixed(2)),
            ("wl_pointer", "leave") => self.hover(-1.0, -1.0),
            ("wl_pointer", "button") if e.word(3) == 1 => {
                self.press = e.word(0);
                self.click();
            }
            ("wl_pointer", "axis") if e.word(1) == 0 => self.scroll(fixed(2) * 3.0),
            ("wl_keyboard", _) => {
                if let Some(key) = self.keys.event(e) {
                    self.key(key);
                }
            }
            _ => {}
        }
    }

    fn set_scale(&mut self, scale: f32) {
        if scale > 0.0 && (scale - self.scale).abs() > f32::EPSILON {
            self.scale = scale;
            self.dirty = true;
        }
    }

    fn devices(&mut self, has: u32) {
        let seat = self.seat;
        if has & 1 != 0 && self.pointer.is_none() {
            self.pointer = Some(self.client.call(seat, "get_pointer", vec![]));
        }
        if has & 2 != 0 && self.keyboard.is_none() {
            self.keyboard = Some(self.client.call(seat, "get_keyboard", vec![]));
        }
    }

    /// An ordinary arrow, from the theme if the compositor has it.
    fn show_pointer(&mut self, serial: u32) {
        let Some(pointer) = self.pointer else { return };
        let shapes = "wp_cursor_shape_manager_v1";
        if self.client.globals.contains_key(shapes) {
            let manager = self.client.global(shapes);
            let device = self
                .client
                .call(manager, "get_pointer", vec![A::O(pointer)]);
            self.client
                .call(device, "set_shape", vec![A::U(serial), A::U(1)]);
            self.client.call(device, "destroy", vec![]);
            return;
        }
        let surface = self.client.surface();
        self.client
            .draw_pixels(surface, view::ARROW.0, view::ARROW.1, &view::arrow());
        let args = vec![A::U(serial), A::O(surface), A::I(0), A::I(0)];
        self.client.call(pointer, "set_cursor", args);
    }

    // ---- What a person does -------------------------------------------------------------------

    fn hover(&mut self, x: f32, y: f32) {
        let before = self.action_at(self.at);
        self.at = (x, y);
        self.dirty |= before != self.action_at(self.at);
    }

    fn action_at(&self, (x, y): (f32, f32)) -> Option<Action> {
        let mut places = self.places.iter().rev();
        places.find(|(r, _)| r.contains(x, y)).map(|(_, a)| *a)
    }

    fn click(&mut self) {
        match self.action_at(self.at) {
            Some(Action::Choose(name)) => self.choose(name),
            Some(Action::Start) => self.start(),
            Some(Action::Stop) => self.stop(),
            Some(Action::All) => self.start_all(),
            Some(Action::Close) => self.done = true,
            Some(Action::Move) => {
                let args = vec![A::O(self.seat), A::U(self.press)];
                self.client.call(self.window.role, "move", args);
            }
            None => {}
        }
    }

    fn scroll(&mut self, by: f32) {
        if self.at.0 < view::list_width(self.size.0) {
            self.scroll_list += by;
        } else {
            self.scroll_case += by;
        }
        self.dirty = true;
    }

    fn key(&mut self, key: keys::Key) {
        use keys::Key;
        self.dirty = true;
        match key {
            Key::Down | Key::Up => {
                let shown = self.shown();
                let at = shown.iter().position(|c| c.name == self.chosen);
                let next = match (at, key) {
                    (None, _) => 0,
                    (Some(i), Key::Down) => (i + 1).min(shown.len().saturating_sub(1)),
                    (Some(i), _) => i.saturating_sub(1),
                };
                if let Some(case) = shown.get(next) {
                    self.choose(case.name);
                }
            }
            Key::PageDown => self.scroll_case += self.size.1 / 2.0,
            Key::PageUp => self.scroll_case -= self.size.1 / 2.0,
            Key::Enter => self.start(),
            Key::Escape if self.running.is_some() => self.stop(),
            Key::Escape => self.search.clear(),
            Key::Backspace => {
                self.search.pop();
                self.after_search();
            }
            Key::Quit => self.done = true,
            Key::Text(text) => {
                self.search.push_str(&text);
                self.after_search();
            }
        }
    }

    fn after_search(&mut self) {
        self.scroll_list = 0.0;
        let shown = self.shown();
        if shown.iter().all(|c| c.name != self.chosen)
            && let Some(first) = shown.first()
        {
            self.choose(first.name);
        }
    }

    fn choose(&mut self, name: &'static str) {
        self.chosen = name;
        self.scroll_case = 0.0;
        self.show_chosen = true;
        self.dirty = true;
    }

    /// The cases that the search finds: in names, titles, sentences and protocols.
    fn shown(&self) -> Vec<&'static Case> {
        let words: Vec<_> = self.search.split_whitespace().collect();
        let words: Vec<_> = words.iter().map(|w| w.to_lowercase()).collect();
        let fits = |c: &&&Case| {
            let mut all = [c.name, c.title, c.to_do, c.expect, c.group.title()].join(" ");
            for need in c.needs {
                all.push(' ');
                all.push_str(need.name());
            }
            let all = all.to_lowercase();
            words.iter().all(|w| all.contains(w))
        };
        cases::ALL.iter().filter(fits).copied().collect()
    }

    // ---- Running ------------------------------------------------------------------------------

    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.queue.clear();
        let case = cases::ALL.iter().find(|c| c.name == self.chosen);
        if let Some(case) = case {
            self.queue.push_back(case);
        }
        self.dirty = true;
    }

    /// Every case that the search shows, but for those that change something.
    fn start_all(&mut self) {
        if self.running.is_some() {
            return;
        }
        let harmless = self.shown().into_iter().filter(|c| c.changes.is_none());
        self.queue = harmless.collect();
        self.dirty = true;
    }

    fn stop(&mut self) {
        self.queue.clear();
        if let Some(running) = &self.running {
            running.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Take the report of a case that has ended, and start the next one.
    fn next_case(&mut self) {
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.thread.is_finished())
            && let Some(running) = self.running.take()
        {
            if let Ok(report) = running.thread.join() {
                self.reports.insert(running.case.name, report);
            }
            self.dirty = true;
        }
        if self.running.is_some() {
            return;
        }
        let Some(case) = self.queue.pop_front() else {
            return;
        };
        // A panel may have started since.
        self.offers = Offers::look(crate::offers::display().as_deref(), None)
            .and_system(crate::offers::system().as_deref());
        self.choose(case.name);
        self.reports.remove(case.name);
        let (record, cancel) = (Record::default(), Arc::new(AtomicBool::new(false)));
        let (offers, options) = (self.offers.clone(), Options::here());
        let (r, c) = (record.clone(), cancel.clone());
        let thread = std::thread::Builder::new().name("case".into());
        let work = move || run(case, &offers, &options, r, c);
        if let Ok(thread) = thread.spawn(work) {
            self.running = Some(Running {
                case,
                record,
                cancel,
                thread,
            });
        }
        self.dirty = true;
    }
}
