//! Holds a commit until an app's buffer is drawn, by the fences that the kernel keeps with a dmabuf.

use std::os::unix::io::{AsFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{EventSource, Interest, Mode, PostAction};
use poise_buffer::dmabuf::MAX_PLANES;
use poise_buffer::Dmabuf;

use crate::wayland::compositor::{Blocker, BlockerState};

/// One plane's descriptor, for the event loop.
#[derive(Debug)]
struct PlaneRef {
    dmabuf: Dmabuf,
    idx: usize,
}

impl AsFd for PlaneRef {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dmabuf.planes()[self.idx].fd.as_fd()
    }
}

/// [`Blocker`] implementation for an accompaning [`DmabufSource`]
#[derive(Debug)]
pub struct DmabufBlocker(Arc<AtomicBool>);

impl Blocker for DmabufBlocker {
    fn state(&self) -> BlockerState {
        if self.0.load(Ordering::SeqCst) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

#[derive(Debug)]
enum Subsource {
    Active(Generic<PlaneRef, std::io::Error>),
    Done(Generic<PlaneRef, std::io::Error>),
    Empty,
}

impl Subsource {
    fn done(&mut self) {
        let mut this = Subsource::Empty;
        std::mem::swap(self, &mut this);
        match this {
            Subsource::Done(source) | Subsource::Active(source) => {
                *self = Subsource::Done(source);
            }
            _ => {}
        }
    }
}

/// [`Dmabuf`]-based event source. Can be used to monitor implicit fences of a dmabuf.
#[derive(Debug)]
pub struct DmabufSource {
    dmabuf: Dmabuf,
    signal: Arc<AtomicBool>,
    sources: [Subsource; MAX_PLANES],
}

/// Waits until the implicit fences of `dmabuf` say that its picture is drawn: the blocker holds a
/// commit until then, and the source in the event loop releases it. `None` if that is so already.
#[profiling::function]
pub fn wait_until_written(dmabuf: &Dmabuf) -> Option<(DmabufBlocker, DmabufSource)> {
    let mut sources = [const { Subsource::Empty }; MAX_PLANES];
    for (idx, plane) in dmabuf.planes().iter().enumerate() {
        let mut polled = [rustix::event::PollFd::new(&plane.fd, rustix::event::PollFlags::IN)];
        let now = rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 };
        if matches!(rustix::event::poll(&mut polled, Some(&now)), Ok(1)) {
            continue;
        }
        let fd = PlaneRef {
            dmabuf: dmabuf.clone(),
            idx,
        };
        sources[idx] = Subsource::Active(Generic::new(fd, Interest::READ, Mode::OneShot));
    }
    if sources.iter().all(|x| matches!(x, Subsource::Empty)) {
        return None;
    }
    let signal = Arc::new(AtomicBool::new(false));
    let source = DmabufSource {
        dmabuf: dmabuf.clone(),
        sources,
        signal: signal.clone(),
    };
    Some((DmabufBlocker(signal), source))
}

impl EventSource for DmabufSource {
    type Event = ();
    type Metadata = Dmabuf;
    type Ret = Result<(), std::io::Error>;

    type Error = std::io::Error;

    #[profiling::function]
    fn process_events<F>(
        &mut self,
        readiness: calloop::Readiness,
        token: calloop::Token,
        mut callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        for i in 0..MAX_PLANES {
            if let Ok(PostAction::Remove) = if let Subsource::Active(ref mut source) = &mut self.sources[i] {
                // luckily Generic skips events for other tokens
                source.process_events(readiness, token, |_, _| Ok(PostAction::Remove))
            } else {
                Ok(PostAction::Continue)
            } {
                self.sources[i].done();
            }
        }

        if self
            .sources
            .iter()
            .all(|x| matches!(x, Subsource::Done(_) | Subsource::Empty))
        {
            self.signal.store(true, Ordering::SeqCst);
            callback((), &mut self.dmabuf)?;
            Ok(PostAction::Remove)
        } else {
            Ok(PostAction::Reregister)
        }
    }

    fn register(
        &mut self,
        poll: &mut calloop::Poll,
        token_factory: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        for source in self.sources.iter_mut().filter_map(|source| match source {
            Subsource::Active(ref mut source) => Some(source),
            _ => None,
        }) {
            source.register(poll, token_factory)?;
        }
        Ok(())
    }

    fn reregister(
        &mut self,
        poll: &mut calloop::Poll,
        token_factory: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        for source in self.sources.iter_mut() {
            match source {
                Subsource::Active(ref mut source) => source.reregister(poll, token_factory)?,
                Subsource::Done(ref mut source) => {
                    let _ = source.unregister(poll);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn unregister(&mut self, poll: &mut calloop::Poll) -> calloop::Result<()> {
        for source in self.sources.iter_mut() {
            match source {
                Subsource::Active(ref mut source) => source.unregister(poll)?,
                Subsource::Done(ref mut source) => {
                    let _ = source.unregister(poll);
                }
                _ => {}
            }
        }
        Ok(())
    }
}
