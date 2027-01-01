//! A card: what its screens show, what is on the way to them, and its framebuffers.

use std::io;
use std::os::fd::OwnedFd;
use std::time::Duration;

use drm::control::{AtomicCommitFlags as Flags, connector, crtc, plane};
use poise_buffer::{Dmabuf, WeakDmabuf, format};
use poise_math::YuvCoding;
use rustix::io::Errno;
use rustix::time::{ClockId, clock_gettime};

use crate::kernel::{Flip, Kernel};
use crate::plan::{CardState, Known, Refusal, Update, Wanted, Way, left_on, plan};
use crate::ports::{About, Port};
use crate::properties::{Objects, Plane, Properties};
use crate::request::Request;
use crate::state::{Framebuffer, OutputState, Signal, SignalColors};

/// A commit that the kernel took. Each has its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommitId(u64);

/// How a commit ended for one of its screens. There is exactly one for each that is lit by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub commit: CommitId,
    pub screen: crtc::Handle,
    pub end: End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Shown {
        /// On `CLOCK_MONOTONIC`. `None`: the driver did not say.
        at: Option<Duration>,
        /// Counts the refreshes. `None`: the screen does not, and `at` is the computer's own time.
        sequence: Option<u32>,
    },
    /// Nobody will ever know: the card is gone, or [`Card::give_up`] was called.
    Lost,
}

/// What another Poise had left on an open file, and [`Card::taking_over`] took away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Left {
    /// Framebuffers that stay on their screen until something else is shown there.
    pub closed: usize,
    /// Framebuffers that left their screen at once, as Linux before 6.8 knows no other way.
    pub removed: usize,
    /// Flips that nobody had heard of.
    pub flips: usize,
}

struct Kept {
    of: WeakDmabuf,
    opaque: bool,
    shown: Framebuffer,
}

/// `None`: something that Poise does not know.
type Carried = Vec<(connector::Handle, Option<Signal>)>;

/// The screens of one graphics card.
///
/// When it goes, it leaves the screens and the framebuffers as they are: under `poise-host` the next
/// Poise takes them over. Without it, closing the card's file clears them.
pub struct Card {
    kernel: Box<dyn Kernel>,
    has: Properties,
    now: CardState,
    /// What each cable carries. It stays over a time in the dark.
    carried: Carried,
    /// The screens that have not shown a commit yet, the oldest first.
    pending: Vec<(CommitId, crtc::Handle)>,
    ended: Vec<Outcome>,
    framebuffers: Vec<Kept>,
    last: u64,
    // Memory that each commit uses again.
    request: Request,
    blobs: Vec<u64>,
    flips: Vec<Flip>,
}

impl Card {
    /// Changes nothing. What the screens show is unknown until the first commit for each.
    ///
    /// # Errors
    ///
    /// The kernel does not say what the card has, or the card has no atomic commits.
    pub fn new(kernel: Box<dyn Kernel>) -> io::Result<Self> {
        let objects = kernel.objects()?;
        let has = Properties::of(&objects)?;
        Ok(Self {
            carried: carried(&*kernel, &objects, &has),
            has,
            now: left_on(&objects),
            kernel,
            pending: Vec::new(),
            ended: Vec::new(),
            framebuffers: Vec::new(),
            last: first_number(),
            request: Request::default(),
            blobs: Vec::new(),
            flips: Vec::new(),
        })
    }

    /// For an open file that another Poise had before: what is left of it there is not ours, and its
    /// framebuffers hold its memory. They go, and the screens keep their picture.
    ///
    /// # Errors
    ///
    /// Those of [`Self::new`].
    pub fn taking_over(kernel: Box<dyn Kernel>) -> io::Result<(Self, Left)> {
        let (mut left, mut flips) = (Left::default(), Vec::new());
        // What cannot be read is no flip of this one either: each commit has its own number.
        let _ = kernel.flips(&mut flips);
        left.flips = flips.len();
        for id in kernel.framebuffers()? {
            if kernel.close_framebuffer(id).is_ok() {
                left.closed += 1;
            } else if kernel.remove_framebuffer(id).is_ok() {
                left.removed += 1;
            }
        }
        // After that, as a screen may have lost its picture.
        Ok((Self::new(kernel)?, left))
    }

    pub fn screens(&self) -> impl Iterator<Item = crtc::Handle> {
        self.has.crtcs.iter().map(|c| c.0)
    }

    pub fn connectors(&self) -> impl Iterator<Item = connector::Handle> {
        self.has.connectors.iter().map(|c| c.0)
    }

    #[must_use]
    pub fn about(&self) -> About {
        self.kernel.about()
    }

    /// What is plugged in there. `look`: the driver asks the cable, which takes a while.
    ///
    /// # Errors
    ///
    /// The port is gone, or the card is.
    pub fn port(&self, id: connector::Handle, look: bool) -> io::Result<Port> {
        self.kernel.port(id, look)
    }

    /// How many steps an app's ramp for `screen` has. An app is told once and keeps to it, also when
    /// another Poise takes over: so it is what the kernel says for its old call, and not how many the
    /// card has. 0: the screen has no ramp.
    #[must_use]
    pub fn told_gamma_steps(&self, screen: crtc::Handle) -> u32 {
        if self.gamma_steps(screen) == 0 {
            return 0;
        }
        match self.kernel.old_gamma_steps(screen) {
            0 => 256,
            told => told,
        }
    }

    /// Whether `plane` can turn its picture.
    #[must_use]
    pub fn turns(&self, plane: plane::Handle) -> bool {
        let has = self.has.plane(plane);
        has.is_some_and(|has| has.rotation.is_some())
    }

    /// A picture in memory that the pointer's layer reads, from rows of 32 bits a pixel without gaps.
    ///
    /// # Errors
    ///
    /// The card has no memory for it.
    pub fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf> {
        self.kernel.pointer_picture(size, argb)
    }

    /// Everything that the card has, as the kernel says now. For a dump: it is slow.
    ///
    /// # Errors
    ///
    /// The card is gone.
    pub fn objects(&self) -> io::Result<Objects> {
        self.kernel.objects()
    }

    /// What is in a blob of [`Self::objects`].
    ///
    /// # Errors
    ///
    /// It is gone.
    pub fn blob(&self, id: u64) -> io::Result<Vec<u8>> {
        self.kernel.blob(id)
    }

    pub fn planes(&self) -> impl Iterator<Item = &Plane> {
        self.has.planes.iter().map(|p| &p.0)
    }

    /// What `screen` shows, or will once the commit on its way is done. `None`: nobody knows, or
    /// there is no such screen.
    #[must_use]
    pub fn state(&self, screen: crtc::Handle) -> Option<&OutputState> {
        match &self.now.iter().find(|s| s.0 == screen)?.1 {
            Known::As(state) => Some(state),
            Known::Left { .. } => None,
        }
    }

    /// Whether something is on `screen`, or will be once the commit on its way is done. Another
    /// program may have put it there.
    #[must_use]
    pub fn is_lit(&self, screen: crtc::Handle) -> bool {
        let known = self.now.iter().find(|s| s.0 == screen);
        known.is_some_and(|(_, known)| match known {
            Known::As(state) => state.lit().is_some(),
            Known::Left { dark, .. } => !dark,
        })
    }

    /// What goes over the cable of `connector`, and will when it is lit again. Another program may have
    /// set it. `None`: nobody knows.
    #[must_use]
    pub fn carries(&self, connector: connector::Handle) -> Option<Signal> {
        self.carried.iter().find(|c| c.0 == connector)?.1
    }

    /// Whether the card can send HDR10 over the cable of `connector`. What the screen makes of it is
    /// another matter.
    #[must_use]
    pub fn sends_hdr10(&self, connector: connector::Handle) -> bool {
        let has = self.has.connector(connector);
        has.is_some_and(|has| has.hdr.is_some() && has.colors(SignalColors::Bt2020Rgb).is_some())
    }

    /// [`Signal::max_bpc`] for 10 bits a colour. `None`: as it is will do, or the card does not say.
    #[must_use]
    pub fn bits_for_hdr10(&self, connector: connector::Handle) -> Option<u8> {
        let now = self.carries(connector)?.max_bpc?;
        let most = self.has.connector(connector)?.most_bpc;
        (now < 10 && now < most).then(|| most.min(10))
    }

    /// Whether `plane` can be told to read YUV like this.
    #[must_use]
    pub fn reads(&self, plane: plane::Handle, coding: YuvCoding) -> bool {
        let has = self.has.plane(plane);
        has.is_some_and(|p| p.matrix(coding.matrix).is_some() && p.range(coding.range).is_some())
    }

    /// Whether `plane` is in front of `other`, as the card was last looked at. `None`: it does not say.
    #[must_use]
    pub fn is_above(&self, plane: plane::Handle, other: plane::Handle) -> Option<bool> {
        // The kernel takes the number of the plane where two have the same height.
        let height = |id| Some((self.has.plane(id)?.height?, u32::from(id)));
        Some(height(plane)? > height(other)?)
    }

    /// How many steps a [`crate::Gamma::Ramp`] for `screen` has. 0: the card has no ramps.
    #[must_use]
    pub fn gamma_steps(&self, screen: crtc::Handle) -> u32 {
        let has = self.has.crtc(screen).filter(|has| has.gamma.is_some());
        has.map_or(0, |has| has.gamma_steps)
    }

    /// `buffer` for a [`crate::Layer`]: the same one each time, for as long as the buffer is there.
    ///
    /// # Errors
    ///
    /// The card cannot show such a buffer.
    pub fn framebuffer(&mut self, buffer: &Dmabuf, opaque: bool) -> io::Result<Framebuffer> {
        self.sweep();
        let of = buffer.weak();
        let known = |kept: &&Kept| kept.opaque == opaque && !kept.of.is_gone() && kept.of == of;
        if let Some(kept) = self.framebuffers.iter().find(known) {
            return Ok(kept.shown.clone());
        }
        let id = self.kernel.add_framebuffer(buffer, opaque)?;
        let mut read_as = buffer.format();
        if opaque {
            read_as.code = format::without_alpha(read_as.code).unwrap_or(read_as.code);
        }
        let shown = Framebuffer::new(id, read_as);
        self.framebuffers.push(Kept {
            of,
            opaque,
            shown: shown.clone(),
        });
        Ok(shown)
    }

    /// Lets go of the framebuffers whose buffer is gone, and that no state names any more: the kernel
    /// keeps the memory until then. Each frame does it too.
    pub fn sweep(&mut self) {
        // What a screen shows is in its state, as removing that one would make it go black.
        let kernel = &self.kernel;
        self.framebuffers.retain(|kept| {
            let used = !kept.of.is_gone() || !kept.shown.is_only_one();
            if !used {
                // It fails only with the card gone, and the framebuffer with it.
                let _ = kernel.remove_framebuffer(kept.shown.id());
            }
            used
        });
    }

    /// Whether [`Self::commit`] would be taken. Nothing changes.
    ///
    /// A gamma ramp is not asked about, as some drivers apply it at once.
    ///
    /// # Errors
    ///
    /// Why not.
    pub fn test(
        &mut self,
        screens: &[Wanted<'_>],
        updates: &[Update<'_>],
        way: Way,
    ) -> Result<(), Refusal> {
        self.plan(screens, updates, way, true)?;
        self.send(Flags::TEST_ONLY | way.flag(), 0)
    }

    /// Has `screens` show these states, all of them or none. Other screens stay as they are.
    ///
    /// Each screen that is lit afterwards gets one [`Outcome`], and has no other commit until then.
    /// One that is dark is done when this returns.
    ///
    /// # Errors
    ///
    /// Everything is as before, and no outcome follows.
    pub fn commit(
        &mut self,
        screens: &[Wanted<'_>],
        updates: &[Update<'_>],
        way: Way,
    ) -> Result<CommitId, Refusal> {
        let lit = || screens.iter().filter(|s| s.1.lit().is_some());
        if lit().any(|s| self.is_pending(s.0)) {
            return Err(Refusal::Busy);
        }
        self.plan(screens, updates, way, false)?;
        if lit().next().is_some() && self.clear_dark(screens)? {
            self.plan(screens, updates, way, false)?;
        }
        for (screen, state) in screens {
            self.ensure_named(*screen, state);
        }
        let mut flags = way.flag();
        if lit().next().is_some() {
            flags |= Flags::PAGE_FLIP_EVENT;
        }
        // With amdgpu a mode set that does not wait can fail in interesting ways:
        // https://gitlab.freedesktop.org/drm/amd/-/issues?search=drm_atomic_helper_wait_for_flip_done
        if way != Way::Modeset {
            flags |= Flags::NONBLOCK;
        }
        let id = CommitId(self.last + 1);
        self.send(flags, id.0)?;
        self.last = id.0;
        self.pending.extend(lit().map(|s| (id, s.0)));
        for (screen, new) in screens {
            if let Some(lit) = new.lit() {
                self.now_carries(lit.connector, lit.signal);
            }
            let known = self.now.iter_mut().find(|s| s.0 == *screen);
            match (known.map(|s| &mut s.1), new) {
                (Some(Known::As(OutputState::On(old))), OutputState::On(new)) => {
                    old.clone_from(new);
                }
                (Some(known), _) => *known = Known::As((*new).clone()),
                (None, _) => {}
            }
        }
        self.sweep();
        Ok(id)
    }

    /// Turns `screen` off and has its cable carry SDR: whoever draws there next may not know HDR. The
    /// call waits, also for a flip on its way.
    ///
    /// # Errors
    ///
    /// Everything is as before.
    pub fn hand_over(
        &mut self,
        screen: crtc::Handle,
        connector: connector::Handle,
    ) -> Result<(), Refusal> {
        let off = OutputState::Off;
        self.plan(&[(screen, &off)], &[], Way::Modeset, false)?;
        let has = self.has.connector(connector);
        let has = has.ok_or(Refusal::NoSuch("connector"))?;
        if let Some(hdr) = has.hdr {
            self.request.set(connector, hdr, 0);
        }
        if let Some((colors, default)) = has.colors(SignalColors::Default) {
            self.request.set(connector, colors, default);
        }
        if !self.request.is_empty() {
            self.send(Way::Modeset.flag(), 0)?;
        }
        if let Some(known) = self.now.iter_mut().find(|s| s.0 == screen) {
            known.1 = Known::As(off);
        }
        self.now_carries(connector, Signal::default());
        self.sweep();
        Ok(())
    }

    fn now_carries(&mut self, connector: connector::Handle, signal: Signal) {
        if let Some((_, carried)) = self.carried.iter_mut().find(|c| c.0 == connector) {
            let bits = carried.and_then(|old| old.max_bpc);
            *carried = Some(Signal {
                max_bpc: signal.max_bpc.or(bits),
                ..signal
            });
        }
    }

    /// Turns off every screen of which nothing is known, but for those in `keep`. The call waits.
    ///
    /// # Errors
    ///
    /// Everything is as before.
    pub fn clear_unknown(&mut self, keep: &[crtc::Handle]) -> Result<(), Refusal> {
        let unknown = self.now.iter().filter(|(screen, known)| {
            matches!(known, Known::Left { .. }) && !keep.contains(screen)
        });
        let off: Vec<_> = unknown.map(|s| (s.0, &OutputState::Off)).collect();
        if off.is_empty() {
            return Ok(());
        }
        self.commit(&off, &[], Way::Modeset).map(|_| ())
    }

    /// The kernel refuses to tell of a commit in which a dark screen stays dark. One that another
    /// program left like that is turned off for good before; nobody sees it. Says whether one was.
    fn clear_dark(&mut self, screens: &[Wanted<'_>]) -> Result<bool, Refusal> {
        let mut any = false;
        for (screen, _) in screens.iter().filter(|s| s.1.lit().is_none()) {
            let known = self.now.iter().find(|s| s.0 == *screen);
            if let Some((_, Known::Left { dark: true, .. })) = known {
                self.commit(&[(*screen, &OutputState::Off)], &[], Way::Modeset)?;
                any = true;
            }
        }
        Ok(any)
    }

    fn plan(
        &mut self,
        screens: &[Wanted<'_>],
        updates: &[Update<'_>],
        way: Way,
        test: bool,
    ) -> Result<(), Refusal> {
        let Self {
            now, has, request, ..
        } = self;
        plan(now, screens, updates, way, test, has, request)
    }

    /// The kernel tells of a screen only when the commit touches it, and a state may be the same.
    fn ensure_named(&mut self, screen: crtc::Handle, state: &OutputState) {
        let Some(lit) = state.lit() else {
            return;
        };
        let mut planes = lit.layers.iter();
        let named = self.request.names(screen) || planes.any(|l| self.request.names(l.plane));
        if let Some(has) = self.has.crtc(screen).filter(|_| !named) {
            self.request.set(screen, has.active, 1);
        }
    }

    fn send(&mut self, flags: Flags, number: u64) -> Result<(), Refusal> {
        let Self {
            kernel,
            request,
            blobs,
            ..
        } = self;
        let filled = request.fill_blobs(blobs, |data| kernel.create_blob(data));
        let sent = filled.and_then(|()| kernel.commit(request, flags, number));
        // What is shown keeps its blobs.
        for blob in blobs.drain(..) {
            let _ = kernel.destroy_blob(blob);
        }
        sent.map_err(|err| self.refusal(&err))
    }

    fn refusal(&mut self, err: &io::Error) -> Refusal {
        match Errno::from_io_error(err) {
            Some(Errno::BUSY) => Refusal::Busy,
            Some(Errno::ACCESS) => Refusal::Away,
            Some(Errno::NODEV) => {
                self.lose(|_| true);
                Refusal::Gone
            }
            errno => Refusal::Kernel(errno.unwrap_or(Errno::IO).raw_os_error()),
        }
    }

    /// Whether `screen` waits for the outcome of a commit.
    #[must_use]
    pub fn is_pending(&self, screen: crtc::Handle) -> bool {
        self.pending.iter().any(|p| p.1 == screen)
    }

    /// Can be read while there are [`Self::results`] to ask for.
    ///
    /// # Errors
    ///
    /// The process has too many open files.
    pub fn news(&self) -> io::Result<OwnedFd> {
        self.kernel.news()
    }

    /// Adds how commits ended since the last call. For when [`Self::news`] can be read; it does not
    /// wait.
    ///
    /// # Errors
    ///
    /// The kernel does not say. That a card is gone is told by the next commit, not here.
    pub fn results(&mut self, out: &mut Vec<Outcome>) -> io::Result<()> {
        let read = self.kernel.flips(&mut self.flips);
        for flip in self.flips.drain(..) {
            let of = (CommitId(flip.number), flip.crtc);
            // Not one of these: twice, or of a commit that was given up.
            let Some(at) = self.pending.iter().position(|p| *p == of) else {
                continue;
            };
            self.pending.remove(at);
            self.ended.push(Outcome {
                commit: of.0,
                screen: of.1,
                end: End::Shown {
                    at: Some(flip.at).filter(|at| !at.is_zero()),
                    sequence: Some(flip.sequence).filter(|s| *s != 0),
                },
            });
        }
        out.append(&mut self.ended);
        self.sweep();
        read
    }

    /// The flip of `screen` never came. What waits for it is lost, and the next commit is asked of
    /// the kernel again. An event that still comes is not mistaken for that of a later commit.
    pub fn give_up(&mut self, screen: crtc::Handle) {
        self.lose(|s| s == screen);
    }

    fn lose(&mut self, lost: impl Fn(crtc::Handle) -> bool) {
        let ended = &mut self.ended;
        self.pending.retain(|&(commit, screen)| {
            let lost = lost(screen);
            if lost {
                let end = End::Lost;
                ended.push(Outcome {
                    commit,
                    screen,
                    end,
                });
            }
            !lost
        });
    }

    /// Looks again at what the card has: a dock brings connectors, and they reach other screens. What
    /// the screens show is still known.
    ///
    /// # Errors
    ///
    /// The kernel does not say. All stays as it was.
    pub fn rescan(&mut self) -> io::Result<()> {
        let objects = self.kernel.objects()?;
        self.has = Properties::of(&objects)?;
        let mut carried = carried(&*self.kernel, &objects, &self.has);
        for (connector, signal) in &mut carried {
            if let Some(known) = self.carried.iter().find(|c| c.0 == *connector) {
                *signal = known.1;
            }
        }
        self.carried = carried;
        Ok(())
    }

    /// Another program had the card, or the computer slept: nothing is known, and the next commit of
    /// a screen sends everything.
    ///
    /// # Errors
    ///
    /// The kernel does not say what the card has. All stays as it was.
    pub fn forget(&mut self) -> io::Result<()> {
        let objects = self.kernel.objects()?;
        self.has = Properties::of(&objects)?;
        self.carried = carried(&*self.kernel, &objects, &self.has);
        self.now = left_on(&objects);
        Ok(())
    }
}

fn carried(kernel: &dyn Kernel, objects: &Objects, has: &Properties) -> Carried {
    let all = has.connectors.iter().zip(&objects.connectors);
    all.map(|((id, has), (_, all))| (*id, has.signal(all, |blob| kernel.blob(blob))))
        .collect()
}

/// More than any that a card before this one gave. Another Poise may have had this open file, and
/// its events may still come.
fn first_number() -> u64 {
    let now = clock_gettime(ClockId::Monotonic);
    let seconds = Duration::from_secs(now.tv_sec.unsigned_abs());
    (seconds.as_nanos() as u64).saturating_add(now.tv_nsec.unsigned_abs())
}

impl Way {
    const fn flag(self) -> Flags {
        match self {
            Self::Flip => Flags::empty(),
            Self::Tear => Flags::PAGE_FLIP_ASYNC,
            Self::Modeset => Flags::ALLOW_MODESET,
        }
    }
}

#[cfg(test)]
mod tests;
