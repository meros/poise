//! What the compositor thread has used so far, read from another thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use poise_backend::counters::{FRAMES, GRAPH_PATCHES, PAINT_PATCHES, SCENE_SYNCS};

/// The system allocator. It counts allocations on threads that called [`count_allocations`], and
/// the bytes live on the heap of the whole process (compositor and clients; the clients' share is
/// small and the same for every commit).
pub struct CountingAllocator;

static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes as i64, Ordering::Relaxed) + bytes as i64;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

fn shrink(bytes: usize) {
    LIVE.fetch_sub(bytes as i64, Ordering::Relaxed);
}

/// Bytes live on the Rust heap of this process now.
pub fn heap_live() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

/// The most bytes live since [`reset_heap_peak`].
pub fn heap_peak() -> i64 {
    PEAK.load(Ordering::Relaxed)
}

pub fn reset_heap_peak() {
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
}

thread_local! {
    static COUNTER: Cell<*const AtomicU64> = const { Cell::new(null_mut()) };
}

fn count() {
    let _ = COUNTER.try_with(|c| {
        // SAFETY: null, or a leaked `AtomicU64` from `count_allocations`.
        if let Some(counter) = unsafe { c.get().as_ref() } {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    });
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: same contract as the caller's.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: same contract as the caller's.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrink(layout.size());
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: same contract as the caller's.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            shrink(layout.size());
            grow(new_size);
        }
        new
    }
}

/// Count the allocations of the current thread from here on.
pub fn count_allocations() -> &'static AtomicU64 {
    let counter: &'static AtomicU64 = Box::leak(Box::default());
    COUNTER.with(|c| c.set(counter));
    counter
}

pub fn gettid() -> i32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::gettid() }
}

/// Pin the current thread to `cpu`, and return whether that worked.
pub fn pin_to(cpu: usize) -> bool {
    // SAFETY: an all-zero `cpu_set_t` is the empty set, and the pointer is valid for its size.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &raw const set) == 0
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub cpu_ns: u64,
    /// User-space instructions; 0 when the kernel refuses the counter.
    pub instructions: u64,
    pub allocations: u64,
    pub frames: u64,
    pub scene_syncs: u64,
    /// Frames whose paint order, and whose render graph, were patched rather than made anew.
    pub paint_patches: u64,
    pub graph_patches: u64,
}

impl Usage {
    pub fn plus(self, other: Self) -> Self {
        Self {
            cpu_ns: self.cpu_ns + other.cpu_ns,
            instructions: self.instructions + other.instructions,
            allocations: self.allocations + other.allocations,
            frames: self.frames + other.frames,
            scene_syncs: self.scene_syncs + other.scene_syncs,
            paint_patches: self.paint_patches + other.paint_patches,
            graph_patches: self.graph_patches + other.graph_patches,
        }
    }

    pub fn since(self, earlier: Self) -> Self {
        Self {
            cpu_ns: self.cpu_ns - earlier.cpu_ns,
            instructions: self.instructions - earlier.instructions,
            allocations: self.allocations - earlier.allocations,
            frames: self.frames - earlier.frames,
            scene_syncs: self.scene_syncs - earlier.scene_syncs,
            paint_patches: self.paint_patches.wrapping_sub(earlier.paint_patches),
            graph_patches: self.graph_patches.wrapping_sub(earlier.graph_patches),
        }
    }
}

pub struct Probe {
    tid: i32,
    allocations: &'static AtomicU64,
    /// One counter for each kind of core: a thread counts on the one it runs on.
    instructions: Vec<i32>,
}

impl Probe {
    pub fn new(tid: i32, allocations: &'static AtomicU64) -> Self {
        let pmu = |name: &str| -> Option<u64> {
            let path = format!("/sys/bus/event_source/devices/{name}/type");
            std::fs::read_to_string(path).ok()?.trim().parse().ok()
        };
        let mut types: Vec<u64> = ["cpu_core", "cpu_atom"]
            .into_iter()
            .filter_map(pmu)
            .collect();
        if types.is_empty() {
            types.push(0);
        }
        let instructions = types
            .into_iter()
            .filter_map(|ty| open_instruction_counter(tid, ty))
            .collect();
        Self {
            tid,
            allocations,
            instructions,
        }
    }

    pub fn counts_instructions(&self) -> bool {
        !self.instructions.is_empty()
    }

    pub fn read(&self) -> Usage {
        let instructions = self.instructions.iter().map(|&fd| {
            let mut value = 0u64;
            // SAFETY: a counter without `read_format` returns exactly one u64.
            let n = unsafe { libc::read(fd, (&raw mut value).cast(), 8) };
            assert_eq!(n, 8, "read perf counter");
            value
        });
        Usage {
            cpu_ns: thread_cpu_ns(self.tid),
            instructions: instructions.sum(),
            allocations: self.allocations.load(Ordering::Relaxed),
            frames: FRAMES.load(Ordering::Relaxed),
            scene_syncs: SCENE_SYNCS.load(Ordering::Relaxed),
            paint_patches: PAINT_PATCHES.load(Ordering::Relaxed),
            graph_patches: GRAPH_PATCHES.load(Ordering::Relaxed),
        }
    }

    /// How long the thread was ready to run and got no core.
    pub fn waited(&self) -> Duration {
        let path = format!("/proc/self/task/{}/schedstat", self.tid);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let ns = text.split_whitespace().nth(1).and_then(|n| n.parse().ok());
        Duration::from_nanos(ns.unwrap_or(0))
    }

    /// How often the thread has gone to sleep. Each time it sleeps, something wakes it.
    pub fn sleeps(&self) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/self/task/{}/status", self.tid))
            .expect("thread status");
        status
            .lines()
            .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
            .and_then(|v| v.trim().parse().ok())
            .expect("voluntary_ctxt_switches")
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        for &fd in &self.instructions {
            // SAFETY: the fd is ours and is not used after this.
            unsafe { libc::close(fd) };
        }
    }
}

fn thread_cpu_ns(tid: i32) -> u64 {
    // The kernel's encoding of a thread's CPU clock: MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED).
    let clock = (!tid << 3) | 4 | 2;
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer.
    let result = unsafe { libc::clock_gettime(clock, &raw mut ts) };
    assert_eq!(result, 0, "read thread CPU clock");
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// `struct perf_event_attr`, first published version (PERF_ATTR_SIZE_VER0).
#[repr(C)]
#[derive(Default)]
struct PerfEventAttr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    bp_addr: u64,
}

fn open_instruction_counter(tid: i32, pmu_type: u64) -> Option<i32> {
    const COUNT_HW_INSTRUCTIONS: u64 = 1;
    const EXCLUDE_KERNEL_AND_HV: u64 = (1 << 5) | (1 << 6);
    let attr = PerfEventAttr {
        size: size_of::<PerfEventAttr>() as u32,
        // On CPUs with two kinds of cores, the upper half says which kind.
        config: (pmu_type << 32) | COUNT_HW_INSTRUCTIONS,
        flags: EXCLUDE_KERNEL_AND_HV,
        ..PerfEventAttr::default()
    };
    // SAFETY: `attr` is valid and says its own size; the other arguments are plain numbers.
    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &raw const attr, tid, -1, -1, 8) };
    i32::try_from(fd).ok().filter(|fd| *fd >= 0)
}
