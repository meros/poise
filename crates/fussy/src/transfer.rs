//! Handing over what was copied or dragged: one app writes into a pipe that the compositor passes on
//! from the other.

use std::io::{ErrorKind, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use poise_wire::wire::Arg;

use crate::case::{Outcome, Stop};
use crate::client::A;
use crate::stage::{App, Stage};

/// The types that an offer has, in their order.
#[must_use]
pub fn types(s: &Stage, app: App, offer: u32) -> Vec<String> {
    s[app].of(offer, "offer").map(|e| e.text(0)).collect()
}

/// Ask for the content of an offer. It can be read from what this gives.
///
/// # Errors
/// The system has no pipe left.
pub fn ask(s: &mut Stage, app: App, offer: u32, mime: &str) -> Outcome<UnixStream> {
    let pair = UnixStream::pair().and_then(|(here, there)| {
        here.set_nonblocking(true)?;
        Ok((here, there))
    });
    let (here, there) = pair.map_err(|e| Stop::Failed(format!("No pipe: {e}.")))?;
    let args = vec![A::S(mime), A::Fd(there.into())];
    s[app].call(offer, "receive", args);
    s.settle(app)?;
    Ok(here)
}

/// What another app wants of a source: the type, and where to write it.
pub fn asked(s: &mut Stage, app: App, source: u32) -> Option<(String, UnixStream)> {
    let events = &mut s[app].events;
    let at = events
        .iter()
        .position(|e| e.object == source && e.name == "send")?;
    // Out of the list: the reader sees the end only when nobody has the pipe any more.
    let event = events.remove(at);
    let Some(Arg::Fd(fd)) = event.args.get(1) else {
        return None;
    };
    // SAFETY: `event` holds it open until the end of this function.
    let own: OwnedFd = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) }
        .try_clone_to_owned()
        .ok()?;
    let to = UnixStream::from(own);
    to.set_nonblocking(true).ok()?;
    Some((event.text(0), to))
}

/// Read what is there. True at the end.
pub fn read(from: &mut UnixStream, got: &mut Vec<u8>) -> bool {
    let mut part = vec![0; 1 << 16];
    loop {
        match from.read(&mut part) {
            Ok(0) => return true,
            Ok(n) => got.extend_from_slice(&part[..n]),
            Err(e) => return e.kind() != ErrorKind::WouldBlock,
        }
    }
}

/// One app reads `mime` from its `offer`, and the app with the `source` writes `data`. Returns what
/// was read, and the type that was asked for.
///
/// # Errors
/// The writer is not asked, or the content stops on its way.
pub fn hand_over(
    s: &mut Stage,
    (reader, offer): (App, u32),
    (writer, source): (App, u32),
    mime: &str,
    data: &[u8],
) -> Outcome<Vec<u8>> {
    let mut from = ask(s, reader, offer, mime)?;
    s.expect("The app that copied is asked for it", |s| {
        s[writer].count(source, "send") > 0
    })?;
    let (wanted, to) = asked(s, writer, source)
        .ok_or_else(|| Stop::Failed("The app that copied got no pipe.".into()))?;
    s.check("It is asked for the right type", wanted == mime)?;
    let (mut to, mut left, mut got) = (Some(to), data, Vec::new());
    let mut last = Instant::now();
    while last.elapsed() < s.options.answer {
        let before = (left.len(), got.len());
        if let Some(pipe) = &mut to {
            match pipe.write(left) {
                Ok(n) => left = &left[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(Stop::Failed(format!("The pipe broke: {e}."))),
            }
            if left.is_empty() {
                to = None;
            }
        }
        if read(&mut from, &mut got) {
            return Ok(got);
        }
        if before == (left.len(), got.len()) {
            s.pump()?;
        } else {
            last = Instant::now();
        }
    }
    Err(Stop::Failed(format!(
        "It stopped after {} of {} bytes.",
        got.len(),
        data.len()
    )))
}

/// Give a source its types.
pub fn offers(s: &mut Stage, app: App, source: u32, mimes: &[&str]) {
    for mime in mimes {
        s[app].call(source, "offer", vec![A::S(mime)]);
    }
}

/// Write a little and wait, over and over.
///
/// # Errors
/// The pipe broke, or somebody stopped the case.
pub fn drop_by_drop(s: &mut Stage, mut to: UnixStream, text: &str, wait: Duration) -> Outcome {
    for byte in text.as_bytes() {
        to.write_all(&[*byte])
            .map_err(|e| Stop::Failed(format!("The pipe broke: {e}.")))?;
        s.pump_until(wait, |_| false)?;
    }
    Ok(())
}
