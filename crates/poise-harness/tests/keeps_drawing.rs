//! Whatever happens to a window, its app can draw again once it is in sight.
//!
//! The app here keeps the rules of Chrome, as those of most are laxer. It draws when its last frame
//! callback was answered, never while it is told that it is suspended, and it has three buffers for
//! each surface: a frame counts as done when *every* buffer of the one before it is back. One buffer
//! or one answer that Poise forgets stops such an app for good.

use std::collections::{BTreeMap, VecDeque};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Duration;

use poise_buffer::Fourcc;
use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::common::{lock, run, unlock};
use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::raw_client::{A, RawClient, Window};
use poise_harness::wait::Patience;

const SIDE: i32 = 64;
/// `xdg_toplevel.state.suspended`
const SUSPENDED: u32 = 9;

/// The same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.roll(of.len())]
    }
}

/// A buffer of the dmabuf protocol. Nothing draws it here, so a memory file will do.
fn stand_in_dmabuf(app: &mut RawClient) -> u32 {
    // SAFETY: the name is a C string, and the new descriptor belongs to nobody else.
    let fd = unsafe {
        let fd = libc::memfd_create(c"dmabuf".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0, "no memory file");
        assert_eq!(libc::ftruncate(fd, i64::from(SIDE * SIDE * 4)), 0);
        OwnedFd::from_raw_fd(fd)
    };
    let dmabuf = app.global("zwp_linux_dmabuf_v1");
    let params = app.call(dmabuf, "create_params", vec![]);
    let layout = [0, 0, SIDE as u32 * 4, 0, 0].map(A::U);
    let args = std::iter::once(A::Fd(fd)).chain(layout).collect();
    app.call(params, "add", args);
    let format = A::U(Fourcc::Argb8888 as u32);
    let args = vec![A::I(SIDE), A::I(SIDE), format, A::U(0)];
    let buffer = app.call(params, "create_immed", args);
    app.call(params, "destroy", vec![]);
    buffer
}

struct Frame {
    /// The buffers that are not back, by surface.
    out: BTreeMap<u32, u32>,
    callback: u32,
}

struct Page {
    app: RawClient,
    window: Window,
    /// A part of the page on a surface of its own (a video), and its role while it shows.
    part: u32,
    part_role: Option<u32>,
    buffers: BTreeMap<u32, Vec<u32>>,
    frames: VecDeque<Frame>,
    suspended: bool,
    drawn: u32,
}

impl Page {
    fn open(socket: &Path) -> Self {
        let mut app = RawClient::connect(socket);
        let window = app.window("page");
        let compositor = app.global("wl_compositor");
        let part = app.call(compositor, "create_surface", vec![]);
        let mut three = || (0..3).map(|_| stand_in_dmabuf(&mut app)).collect();
        let buffers = BTreeMap::from([(window.surface, three()), (part, three())]);
        app.roundtrip();
        Self {
            app,
            window,
            part,
            part_role: None,
            buffers,
            frames: VecDeque::new(),
            suspended: false,
            drawn: 0,
        }
    }

    fn hear(&mut self) {
        self.app.roundtrip();
        let told = self.app.events.iter().rev();
        let mut told = told.filter(|e| e.object == self.window.role && e.name == "configure");
        if let Some(last) = told.next() {
            self.suspended = last.list(2).contains(&SUSPENDED);
        }
        let app = &self.app;
        for frame in &mut self.frames {
            frame.out.retain(|_, b| app.count(*b, "release") == 0);
        }
        while self.frames.len() > 1 && self.frames[0].out.is_empty() {
            self.frames.pop_front();
        }
    }

    fn may_draw(&self) -> bool {
        let answered = (self.frames.back()).is_none_or(|f| self.app.count(f.callback, "done") > 0);
        answered && !self.suspended && self.frames.len() < 3
    }

    fn attach(&mut self, surface: u32) -> u32 {
        let used = |b: &u32| self.frames.iter().any(|f| f.out.get(&surface) == Some(b));
        let free = self.buffers[&surface].iter().copied().find(|b| !used(b));
        let buffer = free.expect("fewer than three frames have a buffer");
        self.app
            .events
            .retain(|e| !(e.object == buffer && e.name == "release"));
        let args = vec![A::O(buffer), A::I(0), A::I(0)];
        self.app.call(surface, "attach", args);
        let all = vec![A::I(0), A::I(0), A::I(SIDE), A::I(SIDE)];
        self.app.call(surface, "damage_buffer", all);
        buffer
    }

    /// The next picture, if it may. `part`: with its part on a surface of its own.
    fn turn(&mut self, part: bool) {
        self.hear();
        if self.may_draw() {
            self.draw(part);
            self.app.roundtrip();
        }
    }

    fn draw(&mut self, part: bool) {
        let mut out = BTreeMap::new();
        out.insert(self.window.surface, self.attach(self.window.surface));
        if part {
            if self.part_role.is_none() {
                let sub = self.app.global("wl_subcompositor");
                let args = vec![A::O(self.part), A::O(self.window.surface)];
                self.part_role = Some(self.app.call(sub, "get_subsurface", args));
            }
            out.insert(self.part, self.attach(self.part));
        } else if let Some(role) = self.part_role.take() {
            self.app.call(role, "destroy", vec![]);
            let args = vec![A::O(0), A::I(0), A::I(0)];
            self.app.call(self.part, "attach", args);
            self.app.call(self.part, "commit", vec![]);
            if let Some(last) = self.frames.back_mut() {
                // Chrome takes it back by itself here.
                last.out.remove(&self.part);
            }
        }
        let callback = self.app.call(self.window.surface, "frame", vec![]);
        if part {
            self.app.call(self.part, "commit", vec![]);
        }
        self.app.call(self.window.surface, "commit", vec![]);
        self.frames.push_back(Frame { out, callback });
        self.drawn += 1;
    }
}

const COMMANDS: &[&str] = &[
    "workspace 1",
    "workspace 2",
    "workspace 2",
    "[app_id=page] move container to workspace 2",
    "[app_id=page] move container to workspace 1",
    "[app_id=page] floating toggle",
    "[app_id=page] fullscreen toggle",
    "[app_id=page] resize set 300 200",
    "[app_id=page] resize set 500 400",
    "[app_id=page] move scratchpad",
    "[app_id=page] scratchpad show",
    "[app_id=page] focus",
    "[app_id=beside] fullscreen toggle",
    "[app_id=beside] focus",
    "layout tabbed",
    "layout splith",
    "output * power off",
    "output * power on",
    "output * scale 1",
    "output * scale 1.5",
    "output * scale 2",
    "output HEADLESS-1 resolution 1280x720",
    "output HEADLESS-1 resolution 1440x900",
];

fn can_always_draw_again(seed: u64) {
    let config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
    let mut other = RawClient::connect(&comp.wayland_socket);
    other.window("beside");
    let mut page = Page::open(&comp.wayland_socket);
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut locker = None;
    let mut done: Vec<String> = Vec::new();
    for _ in 0..40 {
        for _ in 0..1 + dice.roll(4) {
            if dice.roll(12) == 0 {
                match locker.take() {
                    None => {
                        locker = Some(lock(&comp));
                        done.push("lock".into());
                    }
                    Some(mut it) => {
                        unlock(&mut it);
                        done.push("unlock".into());
                    }
                }
            } else {
                let command = dice.pick(COMMANDS);
                comp.run_command(command);
                done.push(command.into());
            }
            for _ in 0..dice.roll(4) {
                let ms = dice.pick(&[1.0, 8.0, 16.0, 16.0, 60.0, 400.0, 3_100.0]);
                comp.tick_ms(ms);
                done.push(format!("{ms} ms"));
                if dice.roll(3) > 0 {
                    let part = dice.roll(3) == 0;
                    page.turn(part);
                    other.roundtrip();
                    done.push(format!("turn {part} ({})", page.drawn));
                }
            }
        }
        // In sight again.
        if let Some(mut it) = locker.take() {
            unlock(&mut it);
        }
        for command in ["output * power on", "[app_id=page] focus"] {
            run(&comp, command);
        }
        // A floating one may be beside the screen. As a tile it refuses this.
        comp.run_command("[app_id=page] move position center");
        done.push("back".into());
        let before = page.drawn;
        for _ in 0..60 {
            comp.tick_ms(40.0);
            page.turn(false);
            other.roundtrip();
        }
        assert!(
            page.drawn > before + 20,
            "seed {seed}: it drew {} pictures. Suspended: {}, buffers out: {:?}, last callback answered: {}\n{}\n{}",
            page.drawn - before,
            page.suspended,
            page.frames.iter().map(|f| &f.out).collect::<Vec<_>>(),
            page.frames
                .back()
                .is_some_and(|f| page.app.count(f.callback, "done") > 0),
            done.join("\n"),
            serde_json::from_str::<serde_json::Value>(&comp.inspect("dump")).unwrap()["frame_waits"],
        );
        done.push(format!("drew ({})", page.drawn));
    }
}

#[test]
fn a_window_that_comes_back_into_sight_draws() {
    let seeds = std::env::var("SEEDS").ok().and_then(|n| n.parse().ok());
    std::thread::scope(|s| {
        for worker in 0..4 {
            s.spawn(move || {
                (0..seeds.unwrap_or(4))
                    .filter(|seed| seed % 4 == worker)
                    .for_each(can_always_draw_again);
            });
        }
    });
}

/// Buffers and a frame callback are under way each time, some of them read by nobody yet.
#[test]
fn a_page_draws_on_after_a_live_switch_and_a_crash() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &[]);
    let mut page = Page::open(&desk.wayland_socket);
    for round in 0..6 {
        let (part, crash, unread) = (round % 2 == 0, round % 3 == 0, round >= 3);
        let what = format!("part {part}, crash {crash}, unread {unread}");
        let before = page.drawn;
        let mut patience = Patience::new();
        while page.drawn < before + 5 {
            page.turn(part);
            page.app.idle(Duration::from_millis(5));
            assert!(!patience.exhausted(), "{what}: it stands still");
        }
        if unread {
            while !page.may_draw() {
                page.app.idle(Duration::from_millis(5));
                page.hear();
                assert!(!patience.exhausted(), "{what}: it may not draw");
            }
            let poise = desk.poise_pid();
            signal(poise, libc::SIGSTOP);
            page.draw(part);
            page.app.flush();
            // The host has read it.
            std::thread::sleep(Duration::from_millis(50));
            if !crash {
                signal(poise, libc::SIGCONT);
            }
        }
        if crash {
            desk.kill_and_wait();
        } else {
            let (done, reply) = desk.ctl(&["switch"]);
            assert!(done, "{what}: {reply}");
        }
        assert!(page.app.error.is_none(), "{what}: {:?}", page.app.error);
    }
    let before = page.drawn;
    let mut patience = Patience::new();
    while page.drawn < before + 10 {
        page.turn(false);
        page.app.idle(Duration::from_millis(5));
        assert!(
            !patience.exhausted(),
            "after the last switch it stands still"
        );
    }
}
