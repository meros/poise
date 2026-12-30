//! Holds a commit until a point on an app's timeline is reached.

use std::io;
use std::os::unix::io::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory};
use poise_buffer::TimelinePoint;

use crate::wayland::compositor::{Blocker, BlockerState};

/// Waits until `point` is reached: the blocker holds a commit until then, and the source in the
/// event loop releases it.
pub fn wait_until_reached(point: &TimelinePoint) -> io::Result<(TimelineBlocker, TimelineSource)> {
    let signal = Arc::new(AtomicBool::new(false));
    let source = TimelineSource {
        source: Generic::new(point.event()?, Interest::READ, Mode::Level),
        signal: signal.clone(),
    };
    Ok((TimelineBlocker(signal), source))
}

/// Event source of [`wait_until_reached`], with one event: the point is reached
#[derive(Debug)]
pub struct TimelineSource {
    source: Generic<OwnedFd>,
    signal: Arc<AtomicBool>,
}

impl EventSource for TimelineSource {
    type Event = ();
    type Metadata = ();
    type Ret = Result<(), std::io::Error>;
    type Error = io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, Self::Error>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.signal.store(true, Ordering::SeqCst);
        self.source
            .process_events(readiness, token, |_, _| Ok(PostAction::Remove))?;
        callback((), &mut ())?;
        Ok(PostAction::Remove)
    }

    fn register(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.register(poll, token_factory)?;
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)?;
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)?;
        Ok(())
    }
}

/// Holds a commit until its [`TimelineSource`] has had its event
#[derive(Debug)]
pub struct TimelineBlocker(Arc<AtomicBool>);

impl Blocker for TimelineBlocker {
    fn state(&self) -> BlockerState {
        if self.0.load(Ordering::SeqCst) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}
