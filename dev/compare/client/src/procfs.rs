//! What the compositor costs, read from the outside: `/proc/<pid>` and the battery. The same
//! code reads every compositor.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Serialize;

/// One reading of a process (all its threads).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProcSample {
    /// utime + stime from `/proc/<pid>/stat`, in clock ticks (whole process).
    pub stat_ticks: u64,
    /// Sum over threads of `/proc/<pid>/task/*/schedstat` field 1: ns on a CPU (finer than ticks).
    pub sched_ns: u64,
    /// Sum over threads of `voluntary_ctxt_switches`: how often a thread went to sleep, a count
    /// of wakeups.
    pub voluntary_ctxt: u64,
    pub nonvoluntary_ctxt: u64,
    /// `VmRSS` of the process, in KiB.
    pub rss_kb: u64,
    /// GPU counters per DRM client the process holds.
    pub gpu: BTreeMap<String, BTreeMap<String, Engine>>,
    pub memory: Memory,
}

/// What the process holds in memory, in KiB: its own share of RAM, what it has in swap, its peak,
/// and the GPU memory of its DRM clients (on an integrated GPU that is RAM too).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Memory {
    /// `Pss` from `smaps_rollup`: resident pages, shared ones divided among their users.
    pub pss_kb: u64,
    /// `Swap` from `smaps_rollup`.
    pub swap_kb: u64,
    /// `VmHWM` from `status`: the most RSS the process ever had.
    pub hwm_kb: u64,
    /// `drm-total-<region>` summed over regions and DRM clients: every buffer the process holds.
    pub gpu_total_kb: u64,
    /// `drm-shared-<region>`: the part shared with other processes (client buffers it imported,
    /// buffers it exported). What is left is its own.
    pub gpu_shared_kb: u64,
    /// `drm-resident-<region>`.
    pub gpu_resident_kb: u64,
}

/// A size in KiB from a `/proc` value such as `123 kB`, `1742 MiB` or `4096` (bytes).
fn kib(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    Some(match parts.next() {
        None => n / 1024,
        Some("kB" | "KiB") => n,
        Some("MiB") => n * 1024,
        Some("GiB") => n * 1024 * 1024,
        Some(_) => return None,
    })
}

/// `Pss` and `Swap` from `smaps_rollup`, in KiB.
#[must_use]
pub fn parse_smaps_rollup(text: &str) -> (u64, u64) {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| kib(v.trim()))
            .unwrap_or(0)
    };
    (get("Pss:"), get("Swap:"))
}

/// `drm-total-*`, `drm-shared-*` and `drm-resident-*` summed over memory regions, in KiB.
#[must_use]
pub fn parse_fdinfo_memory(text: &str) -> (u64, u64, u64) {
    let (mut total, mut shared, mut resident) = (0, 0, 0);
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let Some(size) = kib(v.trim()) else {
            continue;
        };
        // drm-total-cycles-<engine> is time, not memory.
        if k.starts_with("drm-total-") && !k.starts_with("drm-total-cycles-") {
            total += size;
        } else if k.starts_with("drm-shared-") {
            shared += size;
        } else if k.starts_with("drm-resident-") {
            resident += size;
        }
    }
    (total, shared, resident)
}

/// A GPU engine counter from `/proc/<pid>/fdinfo` (drm-usage-stats.rst).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Engine {
    /// `drm-engine-<name>: <ns> ns` (i915, amdgpu, msm, panfrost, ...).
    Ns(u64),
    /// `drm-cycles-<name>` and `drm-total-cycles-<name>` (xe): busy cycles and the GPU
    /// timestamp they are counted against.
    Cycles { busy: u64, total: u64 },
}

/// Parse `/proc/<pid>/stat`: utime + stime (fields 14 and 15, counted after the `comm` field,
/// which can contain spaces and parentheses).
#[must_use]
pub fn parse_stat_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // rest starts at field 3 (state); utime is field 14 -> index 11.
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

/// `(voluntary, nonvoluntary)` from a `status` file.
#[must_use]
pub fn parse_ctxt(status: &str) -> (u64, u64) {
    let get = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    };
    (
        get("voluntary_ctxt_switches:"),
        get("nonvoluntary_ctxt_switches:"),
    )
}

/// `VmRSS` in KiB from a `status` file.
#[must_use]
pub fn parse_rss_kb(status: &str) -> u64 {
    status_kb(status, "VmRSS:")
}

/// A `status` field in KiB, 0 when missing.
#[must_use]
pub fn status_kb(status: &str, key: &str) -> u64 {
    status
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// The DRM client id and its engine counters from one fdinfo file, or `None` when the fd is
/// not a DRM client.
#[must_use]
pub fn parse_fdinfo(text: &str) -> Option<(String, BTreeMap<String, Engine>)> {
    let mut id = None;
    let mut ns = BTreeMap::new();
    let mut busy = BTreeMap::new();
    let mut total = BTreeMap::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        let num = || {
            v.split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        };
        if k == "drm-client-id" {
            id = Some(v.to_string());
        } else if let Some(e) = k.strip_prefix("drm-engine-") {
            // drm-engine-capacity-<name> is a count of engines, not time.
            if !e.starts_with("capacity-")
                && let Some(n) = num()
            {
                ns.insert(e.to_string(), n);
            }
        } else if let Some(e) = k.strip_prefix("drm-total-cycles-") {
            if let Some(n) = num() {
                total.insert(e.to_string(), n);
            }
        } else if let Some(e) = k.strip_prefix("drm-cycles-")
            && let Some(n) = num()
        {
            busy.insert(e.to_string(), n);
        }
    }
    let id = id?;
    let mut engines: BTreeMap<String, Engine> =
        ns.into_iter().map(|(k, v)| (k, Engine::Ns(v))).collect();
    for (k, b) in busy {
        if let Some(&t) = total.get(&k) {
            engines.insert(k, Engine::Cycles { busy: b, total: t });
        }
    }
    Some((id, engines))
}

/// Read a process and all its threads. Errors (the process exited) give `None`.
#[must_use]
pub fn sample(pid: u32) -> Option<ProcSample> {
    let base = format!("/proc/{pid}");
    let stat_ticks = parse_stat_ticks(&fs::read_to_string(format!("{base}/stat")).ok()?)?;
    let status = fs::read_to_string(format!("{base}/status")).unwrap_or_default();
    let (pss_kb, swap_kb) =
        parse_smaps_rollup(&fs::read_to_string(format!("{base}/smaps_rollup")).unwrap_or_default());
    let mut s = ProcSample {
        stat_ticks,
        rss_kb: parse_rss_kb(&status),
        memory: Memory {
            pss_kb,
            swap_kb,
            hwm_kb: status_kb(&status, "VmHWM:"),
            ..Memory::default()
        },
        ..ProcSample::default()
    };
    if let Ok(tasks) = fs::read_dir(format!("{base}/task")) {
        for t in tasks.flatten() {
            let p = t.path();
            if let Ok(ss) = fs::read_to_string(p.join("schedstat")) {
                s.sched_ns += ss
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(0);
            }
            if let Ok(st) = fs::read_to_string(p.join("status")) {
                let (v, n) = parse_ctxt(&st);
                s.voluntary_ctxt += v;
                s.nonvoluntary_ctxt += n;
            }
        }
    }
    if let Ok(fds) = fs::read_dir(format!("{base}/fdinfo")) {
        for fd in fds.flatten() {
            if let Ok(text) = fs::read_to_string(fd.path())
                && let Some((id, engines)) = parse_fdinfo(&text)
            {
                // Several fds can share one client (dup, or the same open file): count one.
                if !s.gpu.contains_key(&id) {
                    let (total, shared, resident) = parse_fdinfo_memory(&text);
                    s.memory.gpu_total_kb += total;
                    s.memory.gpu_shared_kb += shared;
                    s.memory.gpu_resident_kb += resident;
                }
                s.gpu.entry(id).or_insert(engines);
            }
        }
    }
    Some(s)
}

/// The change between two samples, over `wall_ns`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProcDelta {
    pub cpu_ns: u64,
    pub cpu_stat_ns: u64,
    pub voluntary_ctxt: u64,
    pub nonvoluntary_ctxt: u64,
    /// RSS at the start and the end, in KiB.
    pub rss_kb_start: u64,
    pub rss_kb_end: u64,
    /// Memory at the start and the end.
    pub memory_start: Memory,
    pub memory_end: Memory,
    /// GPU busy time over all engines and clients, in ns. For cycle counters it is the busy
    /// fraction times the wall time.
    pub gpu_ns: f64,
    pub gpu_engines_ns: BTreeMap<String, f64>,
    /// Whether the process held any DRM client with engine counters.
    pub gpu_available: bool,
}

#[must_use]
pub fn delta(a: &ProcSample, b: &ProcSample, wall_ns: u64, tick_hz: u64) -> ProcDelta {
    let mut d = ProcDelta {
        cpu_ns: b.sched_ns.saturating_sub(a.sched_ns),
        cpu_stat_ns: b.stat_ticks.saturating_sub(a.stat_ticks) * (1_000_000_000 / tick_hz.max(1)),
        voluntary_ctxt: b.voluntary_ctxt.saturating_sub(a.voluntary_ctxt),
        nonvoluntary_ctxt: b.nonvoluntary_ctxt.saturating_sub(a.nonvoluntary_ctxt),
        rss_kb_start: a.rss_kb,
        rss_kb_end: b.rss_kb,
        memory_start: a.memory,
        memory_end: b.memory,
        ..ProcDelta::default()
    };
    for (client, engines) in &b.gpu {
        let Some(before) = a.gpu.get(client) else {
            continue;
        };
        for (name, e) in engines {
            let ns = match (before.get(name), e) {
                (Some(Engine::Ns(x)), Engine::Ns(y)) => y.saturating_sub(*x) as f64,
                (
                    Some(Engine::Cycles {
                        busy: b0,
                        total: t0,
                    }),
                    Engine::Cycles {
                        busy: b1,
                        total: t1,
                    },
                ) => {
                    let dt = t1.saturating_sub(*t0);
                    if dt == 0 {
                        0.0
                    } else {
                        b1.saturating_sub(*b0) as f64 / dt as f64 * wall_ns as f64
                    }
                }
                _ => continue,
            };
            d.gpu_available = true;
            d.gpu_ns += ns;
            *d.gpu_engines_ns.entry(name.clone()).or_default() += ns;
        }
    }
    d
}

/// One battery reading.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Battery {
    /// Watts drawn: `power_now`, or `current_now * voltage_now`. `None` when not readable.
    pub watts: Option<f64>,
    pub status: String,
    pub capacity: Option<u32>,
}

#[must_use]
pub fn battery(dir: &Path) -> Battery {
    let read = |f: &str| {
        fs::read_to_string(dir.join(f))
            .ok()
            .map(|s| s.trim().to_string())
    };
    let num = |f: &str| read(f).and_then(|s| s.parse::<f64>().ok());
    let watts = num("power_now")
        .map(|uw| uw / 1e6)
        .or_else(|| Some(num("current_now")? * num("voltage_now")? / 1e12));
    Battery {
        watts,
        status: read("status").unwrap_or_default(),
        capacity: read("capacity").and_then(|s| s.parse().ok()),
    }
}

#[must_use]
pub fn clock_ticks() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 { t as u64 } else { 100 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_spaces_in_comm() {
        let stat = "1234 (my (odd) comp) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 3 0";
        assert_eq!(parse_stat_ticks(stat), Some(300));
    }

    #[test]
    fn ctxt_from_status() {
        let s = "Name:\tsway\nVmRSS:\t  123456 kB\nvoluntary_ctxt_switches:\t42\nnonvoluntary_ctxt_switches:\t7\n";
        assert_eq!(parse_ctxt(s), (42, 7));
        assert_eq!(parse_rss_kb(s), 123_456);
    }

    #[test]
    fn memory_from_smaps_rollup_and_fdinfo() {
        let rollup = "55a0-7ffd ---p 00000000 00:00 0 [rollup]\nRss:\t87600 kB\nPss:\t49400 kB\n\
                      Pss_Anon:\t27000 kB\nSwap:\t122000 kB\nSwapPss:\t120000 kB\n";
        assert_eq!(parse_smaps_rollup(rollup), (49_400, 122_000));
        let fdinfo = "drm-driver:\txe\ndrm-client-id:\t28\ndrm-total-gtt:\t1742 MiB\n\
                      drm-shared-gtt:\t856 MiB\ndrm-resident-gtt:\t1742 MiB\n\
                      drm-total-vram0:\t0\ndrm-total-cycles-rcs:\t1000\ndrm-cycles-rcs:\t5\n";
        assert_eq!(
            parse_fdinfo_memory(fdinfo),
            (1742 * 1024, 856 * 1024, 1742 * 1024)
        );
        assert_eq!(status_kb("VmHWM:\t  220000 kB\n", "VmHWM:"), 220_000);
    }

    #[test]
    fn fdinfo_xe_cycles() {
        let t = "pos:\t0\ndrm-driver:\txe\ndrm-client-id:\t28\ndrm-cycles-rcs:\t500\n\
                 drm-total-cycles-rcs:\t1000\ndrm-cycles-bcs:\t0\ndrm-total-cycles-bcs:\t1000\n";
        let (id, e) = parse_fdinfo(t).unwrap();
        assert_eq!(id, "28");
        assert_eq!(
            e["rcs"],
            Engine::Cycles {
                busy: 500,
                total: 1000
            }
        );
    }

    #[test]
    fn fdinfo_engine_ns_and_not_drm() {
        let t = "drm-client-id:\t3\ndrm-engine-render:\t12345 ns\ndrm-engine-capacity-video:\t2\n";
        let (_, e) = parse_fdinfo(t).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e["render"], Engine::Ns(12345));
        assert!(parse_fdinfo("pos:\t0\nflags:\t02\n").is_none());
    }

    #[test]
    fn delta_turns_cycles_into_time() {
        let mk = |busy, total, ns| {
            let mut s = ProcSample {
                sched_ns: ns,
                ..ProcSample::default()
            };
            s.gpu.insert(
                "1".into(),
                BTreeMap::from([("rcs".to_string(), Engine::Cycles { busy, total })]),
            );
            s
        };
        let d = delta(&mk(0, 0, 10), &mk(250, 1000, 110), 2_000_000_000, 100);
        assert_eq!(d.cpu_ns, 100);
        assert!(d.gpu_available);
        assert!((d.gpu_ns - 500_000_000.0).abs() < 1.0);
    }

    #[test]
    fn battery_from_current_and_voltage() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("current_now"), "1000000\n").unwrap();
        fs::write(dir.path().join("voltage_now"), "12000000\n").unwrap();
        fs::write(dir.path().join("status"), "Discharging\n").unwrap();
        fs::write(dir.path().join("capacity"), "55\n").unwrap();
        let b = battery(dir.path());
        assert_eq!(b.watts, Some(12.0));
        assert_eq!(b.status, "Discharging");
        assert_eq!(b.capacity, Some(55));
    }
}
