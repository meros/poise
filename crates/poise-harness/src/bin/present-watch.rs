//! `present-watch [--for-s <n>] [--skip-s <n>] [--size <w>x<h>] [--log <csv>] [--app-id <id>]`: missed frames as a client sees them.
//!
//! Maps one window on the running compositor (`$WAYLAND_DISPLAY`), draws a new frame at every
//! frame callback, and asks `wp_presentation` when each one reached the screen. The kernel's
//! vblank sequence numbers say how many refreshes passed between two presented frames: a gap
//! of more than one is a refresh where the new frame was not shown. Prints one JSON summary.
//! Works against any build of Poise, so it measures the installed session from outside.
//!
//! Who was late: the client commits the moment a frame callback arrives, so for a refresh without
//! a new frame, the time from the last shown frame's flip to the next commit says whether the
//! callback went out late (`late_callback`) or the commit came in time and the compositor did not
//! put it on the next refresh (`late_compositor`). `--log` writes one CSV line per frame.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use poise_harness::raw_client::{A, RawClient};

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

/// `CLOCK_MONOTONIC`, the clock of `wp_presentation` on Poise.
fn mono_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec to write into.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn main() {
    let secs: u64 = arg("--for-s").and_then(|s| s.parse().ok()).unwrap_or(30);
    let (w, h) = arg("--size")
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .unwrap_or((400, 300));
    let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-1".to_owned());
    let mut c = RawClient::connect(&PathBuf::from(dir).join(display));
    c.strict = false;
    let presentation = c.global("wp_presentation");
    let app_id = arg("--app-id").unwrap_or_else(|| "present-watch".to_owned());
    let window = c.window(&app_id);
    let buffers = [c.buffer(w, h, 0xff20_4060), c.buffer(w, h, 0xff60_4020)];

    // One frame per frame callback, each with its own feedback object.
    // Feedback objects by the index of the first event that can belong to them: ids are reused,
    // so only events after the request count.
    let mut feedbacks: Vec<(u32, usize)> = Vec::new();
    // Per frame: when it was committed, and the frame callback's own timestamp (ms).
    let mut commits: Vec<(u64, u32)> = Vec::new();
    let mut frame = 0usize;
    // The first seconds are not counted: the window may still be placed or moved.
    let skip = Duration::from_secs(arg("--skip-s").and_then(|s| s.parse().ok()).unwrap_or(2));
    let mut start = Instant::now();
    let until = start + skip + Duration::from_secs(secs);
    let mut counting = skip.is_zero();
    while Instant::now() < until && !c.closed {
        if !counting && start.elapsed() >= skip {
            counting = true;
            feedbacks.clear();
            commits.clear();
            frame = 0;
            start = Instant::now();
        }
        let from = c.events.len();
        let feedback = c.call(presentation, "feedback", vec![A::O(window.surface)]);
        feedbacks.push((feedback, from));
        let callback = c.call(window.surface, "frame", vec![]);
        let buffer = buffers[frame % 2];
        c.call(
            window.surface,
            "attach",
            vec![A::O(buffer), A::I(0), A::I(0)],
        );
        c.call(
            window.surface,
            "damage_buffer",
            vec![A::I(0), A::I(0), A::I(w), A::I(h)],
        );
        c.call(window.surface, "commit", vec![]);
        c.flush();
        commits.push((mono_ns(), 0));
        frame += 1;
        let came = c.wait(|c| {
            c.events[from..]
                .iter()
                .any(|e| e.object == callback && e.name == "done")
        });
        if let Some(e) = c.events[from..]
            .iter()
            .find(|e| e.object == callback && e.name == "done")
            && let Some(last) = commits.last_mut()
        {
            last.1 = e.word(0);
        }
        if !came {
            eprintln!("no frame callback within 20 s");
            break;
        }
    }
    let elapsed = start.elapsed();
    c.idle(Duration::from_millis(200));

    let mut presented: Vec<(u64, u64, u32, u32)> = Vec::new(); // (ns, seq, refresh_ns, flags)
    let mut per_frame: Vec<Option<(u64, u64)>> = Vec::new(); // (ns, seq) by frame
    let mut discarded = 0usize;
    for (i, &(f, from)) in feedbacks.iter().enumerate() {
        // Up to the next feedback request of the same id.
        let to = feedbacks[i + 1..]
            .iter()
            .find(|(g, _)| *g == f)
            .map_or(c.events.len(), |(_, t)| *t);
        let mine = &c.events[from..to];
        let mine = || mine.iter().filter(|e| e.object == f);
        if let Some(e) = mine().find(|e| e.name == "presented") {
            let sec = (u64::from(e.word(0)) << 32) | u64::from(e.word(1));
            let ns = sec * 1_000_000_000 + u64::from(e.word(2));
            let seq = (u64::from(e.word(4)) << 32) | u64::from(e.word(5));
            presented.push((ns, seq, e.word(3), e.word(6)));
            per_frame.push(Some((ns, seq)));
            continue;
        } else if mine().any(|e| e.name == "discarded") {
            discarded += 1;
        }
        per_frame.push(None);
    }
    // Each refresh that showed one of our frames, once, in order: two frames on one refresh
    // (the second replaced the first) count once, and the gaps between refreshes say how many
    // refreshes went by without a new frame.
    let mut shown: Vec<(u64, u64)> = presented.iter().map(|p| (p.1, p.0)).collect();
    shown.sort_unstable();
    shown.dedup_by_key(|s| s.0);
    let mut gaps: BTreeMap<u64, usize> = BTreeMap::new();
    let mut skipped = 0u64;
    let mut worst_ms = 0f64;
    for pair in shown.windows(2) {
        let gap = pair[1].0 - pair[0].0;
        *gaps.entry(gap).or_default() += 1;
        skipped += gap - 1;
        worst_ms = worst_ms.max(pair[1].1.saturating_sub(pair[0].1) as f64 / 1e6);
    }
    let refresh_ns = presented.first().map_or(0, |p| p.2);
    // Who was late, per refresh without a new frame: walk the shown frames in frame order.
    let period = u64::from(refresh_ns.max(1));
    let (mut late_callback, mut late_compositor) = (0u64, 0u64);
    let mut callback_delay_ms: Vec<f64> = Vec::new();
    let mut last: Option<(usize, u64, u64)> = None; // (frame, ns, seq)
    for (i, p) in per_frame.iter().enumerate() {
        let Some((ns, seq)) = *p else { continue };
        if let Some((j, t, s)) = last
            && seq > s
        {
            // The frame after the one shown at `t` was committed when its callback came.
            if let Some(&(commit, _)) = commits.get(j + 1) {
                let delay = commit.saturating_sub(t);
                callback_delay_ms.push(delay as f64 / 1e6);
                let missed = seq - s - 1;
                if delay > period / 2 {
                    late_callback += missed;
                } else {
                    late_compositor += missed;
                }
            }
        }
        last = Some((i, ns, seq));
    }
    callback_delay_ms.sort_by(f64::total_cmp);
    let pct = |q: usize| {
        callback_delay_ms
            .get(callback_delay_ms.len().saturating_sub(1) * q / 100)
            .copied()
            .unwrap_or(0.0)
    };
    if let Some(path) = arg("--log") {
        let mut csv = String::from("frame,commit_ns,callback_ms,presented_ns,seq\n");
        for (i, (commit, cb)) in commits.iter().enumerate() {
            let (ns, seq) = per_frame
                .get(i)
                .copied()
                .flatten()
                .map_or((String::new(), String::new()), |(n, s)| {
                    (n.to_string(), s.to_string())
                });
            csv.push_str(&format!("{i},{commit},{cb},{ns},{seq}\n"));
        }
        if let Err(err) = std::fs::write(&path, csv) {
            eprintln!("present-watch: could not write {path}: {err}");
        }
    }
    let flags = presented.first().map_or(0, |p| p.3);
    let span = shown
        .last()
        .zip(shown.first())
        .map_or(0, |(l, f)| l.0 - f.0);
    let gaps_json: Vec<String> = gaps.iter().map(|(g, n)| format!("\"{g}\":{n}")).collect();
    println!(
        "{{\"seconds\":{:.1},\"frames\":{frame},\"presented\":{},\"discarded\":{discarded},\
         \"refreshes\":{span},\"refreshes_with_a_new_frame\":{},\"skipped_refreshes\":{skipped},\"seq_gaps\":{{{}}},\
         \"worst_interval_ms\":{worst_ms:.2},\"late_callback\":{late_callback},\
         \"late_compositor\":{late_compositor},\"callback_ms_p50\":{:.2},\"callback_ms_p99\":{:.2},\"refresh_ns\":{refresh_ns},\"flags\":{flags}}}",
        elapsed.as_secs_f64(),
        presented.len(),
        shown.len(),
        gaps_json.join(","),
        pct(50),
        pct(99)
    );
    c.close_window(window);
    c.roundtrip();
}
