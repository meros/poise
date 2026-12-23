//! Brings the GPU memory of Poise back into RAM off the main loop, after the session was away.
//!
//! While Poise is in the background the kernel may push its buffers out of RAM, down to the swap
//! disk. `xe` brings every buffer of the process back inside the first GPU submission, and that
//! call blocks: 13 s on 2026-12-20, with the main loop stuck in it. So a helper thread makes that
//! first submission. Poise draws when it is done, and answers IPC, VT switches and the emergency
//! exit meanwhile.
//!
//! When Poise goes to the background the main loop frees what it can make again
//! (`GlesRenderBackend::release_rebuildable`), and the helper then makes Mesa give it back.
//!
//! The helper has its own, unshared GL context. Buffers belong to the GPU address space that Mesa
//! keeps per display, so any context on the same display brings them all back, and sharing would
//! make Smithay add GPU waits to every texture upload.

use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use calloop::channel as loop_channel;
use poise_render::GpuWaker;
use poise_render::gles::trim_freed_buffers;
use smithay::backend::egl::{EGLContext, get_proc_address};
use smithay::backend::renderer::gles::ffi;
use tracing::{debug, warn};

/// Draw on the main thread after this long, finished or not.
pub const RESTORE_LIMIT: Duration = Duration::from_secs(60);

/// Test hook: the helper sleeps this many milliseconds before its work.
const DELAY_ENV: &str = "POISE_TEST_GPU_RESTORE_DELAY_MS";

/// Mesa keeps freed buffers for a second or two, so the trim waits longer than that.
const TRIM_DELAY: Duration = Duration::from_millis(2500);

/// The blocking work, done on the helper thread.
pub trait Job {
    /// The session is back: bring the GPU memory back.
    fn restore(&mut self) -> Result<(), String>;
    /// The session is away: give freed GPU memory back to the kernel.
    fn trim(&mut self);
}

enum Request {
    Restore(u64),
    Trim,
}

fn serve(
    requests: &mpsc::Receiver<Request>,
    job: &mut Result<Box<dyn Job>, String>,
    done: &loop_channel::Sender<Finished>,
) {
    let mut next = requests.recv().ok();
    while let Some(request) = next.take() {
        next = match request {
            Request::Restore(run) => {
                let result = match job {
                    Ok(job) => job.restore(),
                    Err(err) => Err(err.clone()),
                };
                if done.send(Finished { run, result }).is_err() {
                    return;
                }
                requests.recv().ok()
            }
            // A return before the trim is due goes first, and needs no trim any more.
            Request::Trim => match requests.recv_timeout(TRIM_DELAY) {
                Ok(request) => Some(request),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Ok(job) = job {
                        job.trim();
                    }
                    requests.recv().ok()
                }
            },
        };
    }
}

/// A finished run of the job, sent to the main loop.
#[derive(Debug)]
pub struct Finished {
    run: u64,
    result: Result<(), String>,
}

/// How a wait ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Restored(Duration),
    /// The helper could not do it. Drawing works as without a helper, and may block.
    Failed(String),
}

/// The helper thread and the wait for it. Dropping this lets the thread end; a thread that is
/// blocked in the kernel is not waited for.
#[derive(Debug)]
pub struct GpuRestore {
    requests: mpsc::Sender<Request>,
    run: u64,
    /// The last run the helper answered.
    answered: u64,
    waiting_since: Option<Instant>,
}

impl GpuRestore {
    /// Start the helper. `make_job` runs on it once, so a GL context can be made current there.
    /// When it fails, every `begin` ends in [`Outcome::Failed`].
    pub fn spawn<F>(make_job: F, done: loop_channel::Sender<Finished>) -> std::io::Result<Self>
    where
        F: FnOnce() -> Result<Box<dyn Job>, String> + Send + 'static,
    {
        let (requests, incoming) = mpsc::channel();
        std::thread::Builder::new()
            .name("poise-gpu-restore".into())
            .spawn(move || {
                let mut job = make_job();
                serve(&incoming, &mut job, &done);
            })?;
        Ok(Self {
            requests,
            run: 0,
            answered: 0,
            waiting_since: None,
        })
    }

    /// Ask for a restore. `false` when the helper is gone, then nothing is waited for.
    /// A run that is still going for an earlier return is followed by a new one: buffers may have
    /// been pushed out again in between.
    pub fn begin(&mut self, now: Instant) -> bool {
        self.run += 1;
        let sent = self.requests.send(Request::Restore(self.run)).is_ok();
        self.waiting_since = sent.then_some(now);
        if !sent {
            self.answered = self.run;
        }
        sent
    }

    /// The session went away: stop waiting (a run that is going finishes on its own), and trim
    /// in a moment.
    pub fn leave(&mut self) {
        self.waiting_since = None;
        let _ = self.requests.send(Request::Trim);
    }

    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.waiting_since.is_some()
    }

    /// Whether the helper may still be inside a restore, waited for or not. GL work on the main
    /// thread then blocks behind it.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.answered < self.run
    }

    /// Take in a finished run. `None` when nobody waits for that run any more.
    pub fn finish(&mut self, finished: Finished, now: Instant) -> Option<Outcome> {
        self.answered = self.answered.max(finished.run);
        if finished.run != self.run {
            return None;
        }
        let since = self.waiting_since.take()?;
        Some(match finished.result {
            Ok(()) => Outcome::Restored(now.saturating_duration_since(since)),
            Err(err) => Outcome::Failed(err),
        })
    }

    /// `true` once, when the wait passed [`RESTORE_LIMIT`]. It ends the wait.
    pub fn give_up(&mut self, now: Instant) -> bool {
        let over = self
            .waiting_since
            .is_some_and(|t| now.saturating_duration_since(t) >= RESTORE_LIMIT);
        if over {
            self.waiting_since = None;
        }
        over
    }

    /// Time until [`Self::give_up`] must be asked.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.waiting_since
            .map(|t| RESTORE_LIMIT.saturating_sub(now.saturating_duration_since(t)))
    }
}

/// The Vulkan device that draws the screens, when there is one. Its memory is another address
/// space than GL's, so it is brought back on its own.
#[derive(Clone, Default)]
pub struct VulkanWaker(Arc<Mutex<Option<GpuWaker>>>);

impl VulkanWaker {
    pub fn set(&self, waker: Option<GpuWaker>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = waker;
    }

    fn wake(&self) -> Result<(), String> {
        let waker = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        waker.map_or(Ok(()), |w| w.wake().map_err(|e| format!("Vulkan: {e}")))
    }
}

/// The real job.
struct GlJob {
    gl: ffi::Gles2,
    vulkan: VulkanWaker,
    delay: Option<Duration>,
    /// Current on the helper thread until the thread ends.
    _context: EGLContext,
}

impl Job for GlJob {
    /// Clear a tiny target and wait for the GPU.
    fn restore(&mut self) -> Result<(), String> {
        if let Some(delay) = self.delay {
            warn!(?delay, "{DELAY_ENV} is set: slowing the GPU restore down");
            std::thread::sleep(delay);
        }
        // SAFETY: plain GL calls on the context that is current on this thread.
        let err = unsafe {
            self.gl.ClearColor(0.0, 0.0, 0.0, 1.0);
            self.gl.Clear(ffi::COLOR_BUFFER_BIT);
            self.gl.Finish();
            self.gl.GetError()
        };
        let vulkan = self.vulkan.wake();
        if err == ffi::NO_ERROR {
            vulkan
        } else {
            Err(format!("GL error {err:#x}"))
        }
    }

    fn trim(&mut self) {
        // SAFETY: the context is current on this thread.
        unsafe { trim_freed_buffers(&self.gl) };
    }
}

/// Make `context` current on this thread, with a tiny target to draw to. A restore also wakes the
/// device in `vulkan`.
pub fn gl_job(context: EGLContext, vulkan: VulkanWaker) -> Result<Box<dyn Job>, String> {
    // SAFETY: the context is owned by this thread alone.
    unsafe { context.make_current() }.map_err(|e| format!("helper context: {e}"))?;
    // SAFETY: the context is current, so EGL can resolve the GL functions.
    let gl = ffi::Gles2::load_with(|name| unsafe { get_proc_address(name) });
    let (mut tex, mut fbo) = (0, 0);
    // SAFETY: plain GL calls on the context that is current on this thread.
    let status = unsafe {
        gl.GenTextures(1, &mut tex);
        gl.BindTexture(ffi::TEXTURE_2D, tex);
        gl.TexImage2D(
            ffi::TEXTURE_2D,
            0,
            ffi::RGBA8 as i32,
            16,
            16,
            0,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            std::ptr::null(),
        );
        gl.GenFramebuffers(1, &mut fbo);
        gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
        gl.FramebufferTexture2D(
            ffi::FRAMEBUFFER,
            ffi::COLOR_ATTACHMENT0,
            ffi::TEXTURE_2D,
            tex,
            0,
        );
        gl.CheckFramebufferStatus(ffi::FRAMEBUFFER)
    };
    if status != ffi::FRAMEBUFFER_COMPLETE {
        return Err(format!("helper framebuffer incomplete: {status:#x}"));
    }
    let delay = std::env::var(DELAY_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis);
    Ok(Box::new(GlJob {
        gl,
        vulkan,
        delay,
        _context: context,
    }))
}

/// The value of `key` in an fdinfo text.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        (k == key).then(|| v.trim())
    })
}

/// GPU memory of a DRM client as the kernel counts it, in KiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuMemory {
    pub total_kib: u64,
    pub resident_kib: u64,
    /// Buffers Mesa freed and keeps in its cache, marked purgeable: the kernel drops them under
    /// memory pressure instead of swapping them. Counted in `total_kib`.
    pub purgeable_kib: u64,
}

impl GpuMemory {
    /// The memory of every DRM client this process has open on the GPU that the DRM file `fd` is
    /// on: Mesa and Vulkan make their buffers through clients of their own (the render node, or a
    /// file of their own), so the KMS file alone holds almost nothing. `None` when the driver
    /// reports nothing.
    #[must_use]
    pub fn of_process(fd: i32) -> Option<Self> {
        let own = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))
            .map_err(|err| debug!("no fdinfo for the DRM device: {err}"))
            .ok()?;
        let pdev = field(&own, "drm-pdev").map(str::to_owned);
        let mut texts = Vec::new();
        if let Ok(dir) = std::fs::read_dir("/proc/self/fdinfo") {
            for entry in dir.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    texts.push(text);
                }
            }
        }
        Self::sum_clients(pdev.as_deref(), texts.iter().map(String::as_str))
            .or_else(|| Self::parse(&own))
    }

    /// The sum over distinct `drm-client-id`s of the fdinfo `texts` on `pdev` (any when `None`).
    fn sum_clients<'a>(pdev: Option<&str>, texts: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut seen = std::collections::HashSet::new();
        let mut total: Option<Self> = None;
        for text in texts {
            let Some(client) = field(text, "drm-client-id") else {
                continue;
            };
            if pdev.is_some_and(|p| field(text, "drm-pdev") != Some(p)) {
                continue;
            }
            if !seen.insert(client.to_owned()) {
                continue;
            }
            if let Some(m) = Self::parse(text) {
                let t = total.get_or_insert_default();
                t.total_kib += m.total_kib;
                t.resident_kib += m.resident_kib;
                t.purgeable_kib += m.purgeable_kib;
            }
        }
        total
    }

    /// Sum the memory regions. `xe` counts a buffer that was pushed out as `system` memory that is
    /// not resident.
    fn parse(text: &str) -> Option<Self> {
        let mut memory = Self::default();
        let mut found = false;
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let sum = if key.starts_with("drm-resident-") {
                &mut memory.resident_kib
            } else if key.starts_with("drm-purgeable-") {
                &mut memory.purgeable_kib
            } else if key.starts_with("drm-total-") && !key.starts_with("drm-total-cycles") {
                &mut memory.total_kib
            } else {
                continue;
            };
            let mut words = value.split_whitespace();
            let Some(n) = words.next().and_then(|n| n.parse::<u64>().ok()) else {
                continue;
            };
            *sum += match words.next() {
                Some("KiB") => n,
                Some("MiB") => n * 1024,
                Some("GiB") => n * 1024 * 1024,
                _ => n / 1024,
            };
            found = true;
        }
        found.then_some(memory)
    }

    /// Memory that the next drawing has to bring back first.
    #[must_use]
    pub fn evicted_kib(self) -> u64 {
        self.total_kib.saturating_sub(self.resident_kib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};

    /// A helper whose job blocks until the test lets it go.
    struct Rig {
        events: EventLoop<'static, Vec<Finished>>,
        restore: GpuRestore,
        let_go: Sender<Result<(), String>>,
        got: Vec<Finished>,
    }

    struct Gated {
        gate: Receiver<Result<(), String>>,
        trims: Arc<AtomicUsize>,
    }

    impl Job for Gated {
        fn restore(&mut self) -> Result<(), String> {
            self.gate.recv().unwrap()
        }

        fn trim(&mut self) {
            self.trims.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn rig() -> Rig {
        rig_counting(&Arc::default())
    }

    fn rig_counting(trims: &Arc<AtomicUsize>) -> Rig {
        let (let_go, gate) = channel();
        let trims = Arc::clone(trims);
        rig_with(move || Ok(Box::new(Gated { gate, trims }) as _), let_go)
    }

    fn rig_with<F>(make_job: F, let_go: Sender<Result<(), String>>) -> Rig
    where
        F: FnOnce() -> Result<Box<dyn Job>, String> + Send + 'static,
    {
        let events: EventLoop<'static, Vec<Finished>> = EventLoop::try_new().unwrap();
        let (done, source) = loop_channel::channel();
        events
            .handle()
            .insert_source(source, |event, _, got| {
                if let loop_channel::Event::Msg(finished) = event {
                    got.push(finished);
                }
            })
            .unwrap();
        Rig {
            events,
            restore: GpuRestore::spawn(make_job, done).unwrap(),
            let_go,
            got: Vec::new(),
        }
    }

    impl Rig {
        fn next_finished(&mut self) -> Finished {
            let limit = Instant::now() + Duration::from_secs(10);
            while self.got.is_empty() {
                assert!(Instant::now() < limit, "the helper never answered");
                self.events
                    .dispatch(Some(Duration::from_millis(50)), &mut self.got)
                    .unwrap();
            }
            self.got.remove(0)
        }
    }

    #[test]
    fn the_main_loop_runs_while_the_helper_is_blocked() {
        let mut rig = rig();
        let t0 = Instant::now();
        assert!(rig.restore.begin(t0));
        for _ in 0..3 {
            rig.events
                .dispatch(Some(Duration::ZERO), &mut rig.got)
                .unwrap();
        }
        assert!(rig.got.is_empty());
        assert!(rig.restore.is_waiting());

        rig.let_go.send(Ok(())).unwrap();
        let finished = rig.next_finished();
        let outcome = rig.restore.finish(finished, t0 + Duration::from_secs(13));
        assert_eq!(outcome, Some(Outcome::Restored(Duration::from_secs(13))));
        assert!(!rig.restore.is_waiting());
    }

    #[test]
    fn leaving_again_drops_the_late_answer() {
        let mut rig = rig();
        rig.restore.begin(Instant::now());
        rig.restore.leave();
        assert!(!rig.restore.is_waiting());
        assert!(rig.restore.is_busy(), "the helper is still inside the run");
        rig.let_go.send(Ok(())).unwrap();
        let finished = rig.next_finished();
        assert_eq!(rig.restore.finish(finished, Instant::now()), None);
        assert!(!rig.restore.is_busy());
    }

    #[test]
    fn a_second_return_waits_for_its_own_run() {
        let mut rig = rig();
        rig.restore.begin(Instant::now());
        rig.restore.leave();
        rig.restore.begin(Instant::now());
        rig.let_go.send(Ok(())).unwrap();
        let first = rig.next_finished();
        assert_eq!(rig.restore.finish(first, Instant::now()), None);
        assert!(rig.restore.is_waiting());
        assert!(rig.restore.is_busy(), "the second run is still going");
        rig.let_go.send(Ok(())).unwrap();
        let second = rig.next_finished();
        assert!(matches!(
            rig.restore.finish(second, Instant::now()),
            Some(Outcome::Restored(_))
        ));
    }

    #[test]
    fn trims_only_when_the_session_stays_away() {
        let trims = Arc::default();
        let mut rig = rig_counting(&trims);
        rig.restore.leave();
        rig.restore.begin(Instant::now());
        rig.let_go.send(Ok(())).unwrap();
        rig.next_finished();
        assert_eq!(trims.load(Ordering::SeqCst), 0, "a quick return goes first");
        rig.restore.leave();
        std::thread::sleep(TRIM_DELAY + Duration::from_millis(500));
        assert_eq!(trims.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failure_ends_the_wait() {
        let mut rig = rig();
        rig.restore.begin(Instant::now());
        rig.let_go.send(Err("lost".into())).unwrap();
        let finished = rig.next_finished();
        assert_eq!(
            rig.restore.finish(finished, Instant::now()),
            Some(Outcome::Failed("lost".into()))
        );
        assert!(!rig.restore.is_waiting());
    }

    #[test]
    fn no_context_fails_every_run() {
        let mut rig = rig_with(|| Err("no context".into()), channel().0);
        for _ in 0..2 {
            rig.restore.begin(Instant::now());
            let finished = rig.next_finished();
            assert_eq!(
                rig.restore.finish(finished, Instant::now()),
                Some(Outcome::Failed("no context".into()))
            );
        }
    }

    #[test]
    fn the_wait_has_a_limit() {
        let mut rig = rig();
        let t0 = Instant::now();
        assert_eq!(rig.restore.next_wakeup(t0), None);
        rig.restore.begin(t0);
        assert_eq!(rig.restore.next_wakeup(t0), Some(RESTORE_LIMIT));
        assert!(!rig.restore.give_up(t0 + RESTORE_LIMIT / 2));
        assert!(rig.restore.give_up(t0 + RESTORE_LIMIT));
        assert!(!rig.restore.is_waiting());
        assert!(!rig.restore.give_up(t0 + RESTORE_LIMIT * 2), "only once");
        rig.let_go.send(Ok(())).unwrap();
        let finished = rig.next_finished();
        assert_eq!(rig.restore.finish(finished, Instant::now()), None);
    }

    #[test]
    fn a_dead_helper_is_not_waited_for() {
        let mut rig = rig();
        rig.restore.begin(Instant::now());
        // The job panics when its gate is gone, which ends the thread.
        drop(std::mem::replace(&mut rig.let_go, channel().0));
        let limit = Instant::now() + Duration::from_secs(10);
        while rig.restore.begin(Instant::now()) {
            assert!(Instant::now() < limit, "the thread never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!rig.restore.is_waiting());
        assert!(!rig.restore.is_busy(), "a dead helper holds nothing");
    }

    #[test]
    fn reads_pushed_out_memory_of_xe() {
        // The paused Poise of 2026-12-20.
        let text = "drm-driver:\txe\ndrm-total-system:\t776488 KiB\n\
                    drm-shared-system:\t516352 KiB\ndrm-total-gtt:\t164 KiB\n\
                    drm-resident-gtt:\t164 KiB\ndrm-total-cycles-rcs:\t2367558032047\n";
        let memory = GpuMemory::parse(text).unwrap();
        assert_eq!(memory.total_kib, 776_652);
        assert_eq!(memory.evicted_kib(), 776_488);
        assert_eq!(GpuMemory::parse("pos:\t0\nflags:\t02\n"), None);
    }

    #[test]
    fn reads_purgeable_memory_of_xe() {
        // release_frees_gpu_memory after the release, Mesa 26 on Lunar Lake.
        let text = "drm-driver:\txe\ndrm-total-gtt:\t234228 KiB\n\
                    drm-resident-gtt:\t234228 KiB\ndrm-purgeable-gtt:\t133248 KiB\n";
        let memory = GpuMemory::parse(text).unwrap();
        assert_eq!(memory.total_kib, 234_228);
        assert_eq!(memory.purgeable_kib, 133_248);
        assert_eq!(memory.evicted_kib(), 0);
    }

    #[test]
    fn sums_each_client_of_the_gpu_once() {
        let kms = "drm-driver:\txe\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t7\n\
                   drm-total-system:\t0\ndrm-resident-system:\t0\n";
        let mesa = "drm-driver:\txe\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t9\n\
                    drm-total-system:\t400000 KiB\ndrm-resident-system:\t300000 KiB\n\
                    drm-purgeable-system:\t1000 KiB\n";
        // A dup of Mesa's file is the same client; another GPU's client does not count.
        let other = "drm-driver:\ti915\ndrm-pdev:\t0000:01:00.0\ndrm-client-id:\t3\n\
                     drm-total-system:\t5000 KiB\n";
        let not_drm = "pos:\t0\nflags:\t02\n";
        let memory = GpuMemory::sum_clients(
            Some("0000:00:02.0"),
            [kms, mesa, mesa, other, not_drm].into_iter(),
        )
        .expect("memory");
        assert_eq!(
            memory,
            GpuMemory {
                total_kib: 400_000,
                resident_kib: 300_000,
                purgeable_kib: 1000,
            }
        );
    }
}
