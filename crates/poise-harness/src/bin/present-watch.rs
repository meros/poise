//! `present-watch [--for-s <n>] [--skip-s <n>] [--size <w>x<h>]`: missed frames as a client sees them.
//!
//! Maps one window on the running compositor (`$WAYLAND_DISPLAY`), draws a new frame at every
//! frame callback, and asks `wp_presentation` when each one reached the screen. The kernel's
//! vblank sequence numbers say how many refreshes passed between two presented frames: a gap
//! of more than one is a refresh where the new frame was not shown. Prints one JSON summary.
//! Works against any build of Poise, so it measures the installed session from outside.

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
    let window = c.window("present-watch");
    let buffers = [c.buffer(w, h, 0xff20_4060), c.buffer(w, h, 0xff60_4020)];

    // One frame per frame callback, each with its own feedback object.
    // Feedback objects by the index of the first event that can belong to them: ids are reused,
    // so only events after the request count.
    let mut feedbacks: Vec<(u32, usize)> = Vec::new();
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
        frame += 1;
        let came = c.wait(|c| {
            c.events[from..]
                .iter()
                .any(|e| e.object == callback && e.name == "done")
        });
        if !came {
            eprintln!("no frame callback within 20 s");
            break;
        }
    }
    let elapsed = start.elapsed();
    c.idle(Duration::from_millis(200));

    let mut presented: Vec<(u64, u64, u32, u32)> = Vec::new(); // (ns, seq, refresh_ns, flags)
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
        } else if mine().any(|e| e.name == "discarded") {
            discarded += 1;
        }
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
    let flags = presented.first().map_or(0, |p| p.3);
    let span = shown
        .last()
        .zip(shown.first())
        .map_or(0, |(l, f)| l.0 - f.0);
    let gaps_json: Vec<String> = gaps.iter().map(|(g, n)| format!("\"{g}\":{n}")).collect();
    println!(
        "{{\"seconds\":{:.1},\"frames\":{frame},\"presented\":{},\"discarded\":{discarded},\
         \"refreshes\":{span},\"refreshes_with_a_new_frame\":{},\"skipped_refreshes\":{skipped},\"seq_gaps\":{{{}}},\
         \"worst_interval_ms\":{worst_ms:.2},\"refresh_ns\":{refresh_ns},\"flags\":{flags}}}",
        elapsed.as_secs_f64(),
        presented.len(),
        shown.len(),
        gaps_json.join(",")
    );
    c.close_window(window);
    c.roundtrip();
}
