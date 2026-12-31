//! What this process has used of the GPU, as the kernel counts it for every DRM client
//! (`/proc/self/fdinfo`, <https://docs.kernel.org/gpu/drm-usage-stats.html>). The same count for
//! GLES and Vulkan, whatever their drivers tell.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// An open device and an engine of it, such as `rcs`.
type Engine = (String, String);

/// How long one engine has worked for one client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Work {
    /// `drm-engine-*`: nanoseconds, from most drivers.
    ns: u64,
    /// `drm-cycles-*` and the engine's clock, `drm-total-cycles-*`, from `xe`.
    cycles: u64,
    clock: u64,
}

#[derive(Clone)]
pub struct Gpu {
    at: Instant,
    engines: BTreeMap<Engine, Work>,
    /// Buffers that are allocated and that Mesa does not merely keep for later.
    pub bytes: u64,
}

/// The most memory this process holds while it runs, read every 20 ms on its own thread.
pub struct Peak {
    done: Arc<AtomicBool>,
    thread: JoinHandle<u64>,
}

impl Peak {
    pub fn watch() -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let seen = done.clone();
        let thread = std::thread::spawn(move || {
            let mut most = 0;
            while !seen.load(Ordering::Relaxed) {
                most = most.max(Gpu::read().map_or(0, |g| g.bytes));
                std::thread::sleep(Duration::from_millis(20));
            }
            most
        });
        Self { done, thread }
    }

    pub fn stop(self) -> u64 {
        self.done.store(true, Ordering::Relaxed);
        self.thread
            .join()
            .expect("the thread that reads the memory")
    }
}

impl Gpu {
    /// `None` when no open device tells what it has done: no GPU is in use.
    pub fn read() -> Option<Self> {
        let mut gpu = Self {
            at: Instant::now(),
            engines: BTreeMap::new(),
            bytes: 0,
        };
        let mut seen = Vec::new();
        for file in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
            // Files come and go while this looks.
            let Ok(text) = std::fs::read_to_string(file.path()) else {
                continue;
            };
            gpu.add(&text, &mut seen);
        }
        (!gpu.engines.is_empty()).then_some(gpu)
    }

    /// Add one file. A client's descriptors may be duplicates, so each counts once.
    fn add(&mut self, text: &str, seen: &mut Vec<String>) {
        let fields = || {
            text.lines()
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k, v.trim()))
        };
        let field = |name: &str| fields().find(|(k, _)| *k == name).map(|(_, v)| v);
        let Some(id) = field("drm-client-id") else {
            return;
        };
        let client = format!("{} {id}", field("drm-pdev").unwrap_or_default());
        if seen.contains(&client) {
            return;
        }
        seen.push(client.clone());
        let (mut total, mut purgeable) = (0, 0);
        for (key, value) in fields() {
            let mut words = value.split_whitespace();
            let Some(n) = words.next().and_then(|n| n.parse::<u64>().ok()) else {
                continue;
            };
            let bytes = match words.next() {
                Some("KiB") => n << 10,
                Some("MiB") => n << 20,
                _ => n,
            };
            if let Some(engine) = key.strip_prefix("drm-total-cycles-") {
                self.work(&client, engine).clock = n;
            } else if let Some(engine) = key.strip_prefix("drm-cycles-") {
                self.work(&client, engine).cycles = n;
            } else if let Some(engine) = key.strip_prefix("drm-engine-")
                && !engine.starts_with("capacity-")
            {
                self.work(&client, engine).ns = n;
            } else if key.starts_with("drm-total-") {
                total += bytes;
            } else if key.starts_with("drm-purgeable-") {
                purgeable += bytes;
            }
        }
        self.bytes += total.saturating_sub(purgeable);
    }

    fn work(&mut self, client: &str, engine: &str) -> &mut Work {
        let key = (client.to_string(), engine.to_string());
        self.engines.entry(key).or_default()
    }

    /// Microseconds the engines worked for this process since `earlier`. `xe` counts in cycles of a
    /// clock it does not name, so the share of that clock is taken of the time that has passed.
    pub fn busy_us_since(&self, earlier: &Self) -> f64 {
        let passed_us = (self.at - earlier.at).as_nanos() as f64 / 1e3;
        self.engines
            .iter()
            .filter_map(|(key, now)| {
                let before = earlier.engines.get(key)?;
                // The kernel allows a count to fall back for a while.
                let ns = now.ns.saturating_sub(before.ns) as f64;
                let cycles = now.cycles.saturating_sub(before.cycles) as f64;
                let clock = now.clock.saturating_sub(before.clock) as f64;
                let share = if clock > 0.0 { cycles / clock } else { 0.0 };
                Some(ns / 1e3 + share * passed_us)
            })
            .sum()
    }
}
