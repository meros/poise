//! `--scene window_row`: what each frame costs while the row of Alt+Tab opens, with eleven windows
//! that fill the screen, each on a workspace of its own. By hand only: it fails when a frame takes longer
//! than a refresh of a fast screen, which says nothing on a busy computer.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use poise_backend::counters::{FRAMES, LONGEST_FRAME_US};
use poise_bench::Metrics;

use crate::client::App;
use crate::gpu::Gpu;
use crate::probe::Usage;
use crate::{Compositor, FRAME, KEY_ESC, Options, Renderer, quantile, settle};

pub const NAME: &str = "window_row";
const WINDOWS: usize = 11;
const KEY_TAB: u32 = 15;
const KEY_ALT: u32 = 56;
/// The row opens 170 ms after the key, in 120 ms, and the first copies take less.
const WATCHED: Duration = Duration::from_millis(400);

/// What a frame has on a screen of 120 Hz.
const LIMIT_MS: f64 = 8.3;

/// What the limit does not hold for.
const UNLIMITED: [&str; 3] = ["_tap/", "_at_once/", "_ready/"];

/// The scenes in `results`, by the name of their metric, with a frame that took longer than the limit.
/// A tap has none: it draws no row, but two workspaces that change places. Nor has a row that opens at
/// once: the app that loses the focus draws again in the same frame. Nor what is done before it shows.
pub fn too_long(results: impl Iterator<Item = (String, f64)>) -> Vec<String> {
    results
        .filter(|(name, ms)| {
            let scene = name.strip_suffix("/frame_ms_most");
            let limited = scene.is_some_and(|s| !UNLIMITED.iter().any(|u| s.contains(u)));
            limited && *ms > LIMIT_MS
        })
        .map(|(name, ms)| format!("{name}: {ms:.1} ms, of {LIMIT_MS}"))
        .collect()
}

/// How long after the key the row shows. What is done before it is not seen, and nothing moves.
const SHOWS_AFTER: Duration =
    Duration::from_millis(poise_shell_i3::window_switcher::SHOWS_AFTER_MS);

/// The frames of an opening by a held key: those that make the row ready, and those that show it.
struct Held {
    ready: Vec<Seen>,
    shown: Vec<Seen>,
}

#[derive(Clone)]
struct Seen {
    at: Instant,
    usage: Usage,
    gpu: Option<Gpu>,
    waited: Duration,
    /// The longest frame since the last look, from its start until the GPU has drawn it.
    longest_us: u64,
}

struct Row<'a> {
    comp: &'a Compositor,
    app: App,
}

impl Row<'_> {
    fn now(&self) -> Seen {
        Seen {
            at: Instant::now(),
            usage: self.comp.probe.read(),
            gpu: Gpu::read(),
            waited: self.comp.probe.waited(),
            longest_us: LONGEST_FRAME_US.swap(0, Ordering::Relaxed),
        }
    }

    /// Do `what`, and look after each frame for a while.
    fn watch(&mut self, what: &str) -> Vec<Seen> {
        settle(&mut self.app);
        let mut frames = FRAMES.load(Ordering::Relaxed);
        let mut seen = vec![self.now()];
        let start = seen[0].at;
        self.comp.command(what);
        while start.elapsed() < WATCHED {
            let now = FRAMES.load(Ordering::Relaxed);
            if now != frames {
                frames = now;
                seen.push(self.now());
            }
            self.app
                .pump_to(Instant::now() + Duration::from_micros(100));
        }
        // What the GPU still does for the last one.
        seen.push(self.now());
        seen
    }

    /// Every window has a new picture.
    fn draw_all(&mut self, round: usize) {
        for i in 0..WINDOWS {
            self.app.commit_own(i, round);
        }
    }

    /// As a person opens the row: `Alt` stays down.
    fn hold(&mut self) -> Held {
        settle(&mut self.app);
        self.key(KEY_ALT, true);
        let seen = self.watch(&format!("poise_key {KEY_TAB} 1"));
        self.key(KEY_TAB, false);
        let shows_at = seen[0].at + SHOWS_AFTER;
        // By when the frame began.
        let before = |s: &Seen| s.at - Duration::from_micros(s.longest_us) < shows_at;
        let ready = seen.partition_point(before);
        let shown = seen[ready - 1..].to_vec();
        Held {
            ready: seen[..ready].to_vec(),
            shown,
        }
    }

    fn key(&self, key: u32, down: bool) {
        let down = u8::from(down);
        self.comp.command(&format!("poise_key {key} {down}"));
    }

    fn close(&mut self) {
        self.key(KEY_ESC, true);
        self.key(KEY_ESC, false);
        settle(&mut self.app);
    }
}

fn put(metrics: &mut Metrics, renderer: Renderer, what: &str, samples: &[Vec<Seen>]) {
    let mut add = |metric: &str, value: f64| {
        let name = format!("{}{what}/{WINDOWS}/{metric}", renderer.prefix());
        metrics.insert(name, value);
    };
    let ms = |t: Duration| t.as_secs_f64() * 1e3;
    let mut first: Vec<_> = samples.iter().map(|s| ms(s[1].at - s[0].at)).collect();
    let (mut first_cpu, mut cpu, mut gpu, mut frames, mut late) = (vec![], vec![], vec![], 0, 0);
    for seen in samples {
        for (i, pair) in seen.windows(2).enumerate() {
            let used = pair[1].usage.since(pair[0].usage).cpu_ns as f64 / 1e6;
            if i == 0 {
                first_cpu.push(used);
            }
            cpu.push(used);
            // The work for a frame is seen when the next one is done.
            if let (Some(a), Some(b)) = (&pair[0].gpu, &pair[1].gpu) {
                gpu.push(b.busy_us_since(a) / 1e3);
            }
        }
        let shown = &seen[1..seen.len() - 1];
        frames += shown.len();
        for (i, pair) in shown.windows(2).enumerate() {
            let gap = pair[1].at - pair[0].at;
            if gap <= FRAME * 3 / 2 {
                continue;
            }
            late += 1;
            let used = pair[1].usage.since(pair[0].usage).cpu_ns as f64 / 1e6;
            let waited = ms(pair[1].waited - pair[0].waited);
            let drawn = match (&pair[0].gpu, &pair[1].gpu) {
                (Some(a), Some(b)) => b.busy_us_since(a) / 1e3,
                _ => 0.0,
            };
            eprintln!(
                "late: {what}, frame {} of {}: {:.1} ms after the last one, cpu {used:.1}, gpu \
                 {drawn:.1}, no core for {waited:.1}",
                i + 2,
                shown.len(),
                ms(gap)
            );
        }
    }
    add("first_frame_ms", quantile(&mut first, 0.5));
    add("first_frame_ms_most", quantile(&mut first, 1.0));
    add("cpu_ms_of_first", quantile(&mut first_cpu, 0.5));
    add("cpu_ms_most", quantile(&mut cpu, 1.0));
    if !gpu.is_empty() {
        add("gpu_ms_median", quantile(&mut gpu, 0.5));
        add("gpu_ms_most", quantile(&mut gpu, 1.0));
    }
    // A frame that is done sooner than this could have come at each refresh of a faster screen.
    let mut whole: Vec<_> = (samples.iter())
        .flat_map(|seen| seen[1..].iter().map(|s| s.longest_us as f64 / 1e3))
        .filter(|ms| *ms > 0.0)
        .collect();
    add("frame_ms_median", quantile(&mut whole, 0.5));
    add("frame_ms_most", quantile(&mut whole, 1.0));
    add("frames", frames as f64 / samples.len() as f64);
    add("late_frames", late as f64);
}

pub fn measure(options: Options, renderer: Renderer, metrics: &mut Metrics) {
    let comp = Compositor::start(options, renderer);
    let mut app = App::connect(&comp.socket());
    for i in 1..=WINDOWS {
        comp.command(&format!("workspace number {i}"));
        app.open();
        // Long enough for it to count as used.
        settle(&mut app);
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut row = Row { comp: &comp, app };
    row.draw_all(0);
    let open = "poise_window_switcher next stay";

    // For the very first one every texture is new.
    let ever = row.hold();
    let step = row.watch("poise_window_switcher next");
    let mut steps = vec![step];
    row.close();
    row.key(KEY_ALT, false);
    put(metrics, renderer, "window_row_ever", &[ever.shown]);
    put(metrics, renderer, "window_row_ever_ready", &[ever.ready]);

    // A tap: the way there and back, without a picture of the row.
    let taps = (0..4).map(|_| {
        let seen = row.watch("poise_window_switcher next");
        settle(&mut row.app);
        seen
    });
    let taps: Vec<_> = taps.collect();
    put(metrics, renderer, "window_row_tap", &taps);

    let (mut holds, mut readies) = (Vec::new(), Vec::new());
    let mut opens = Vec::new();
    for round in 1..=6 {
        // The copies are made again.
        row.draw_all(round);
        opens.push(row.watch(open));
        steps.push(row.watch("poise_window_switcher next"));
        row.close();
        row.draw_all(round + 1);
        let held = row.hold();
        holds.push(held.shown);
        readies.push(held.ready);
        row.close();
        row.key(KEY_ALT, false);
        settle(&mut row.app);
    }
    put(metrics, renderer, NAME, &holds);
    put(metrics, renderer, "window_row_ready", &readies);
    put(metrics, renderer, "window_row_at_once", &opens);
    put(metrics, renderer, "window_row_step", &steps);
    drop(row);
    comp.stop();
}
