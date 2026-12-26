//! Poise's drawing thread goes before ordinary programs for the processor.
//!
//! A frame takes a millisecond or two, but it must start right after a refresh. As an ordinary
//! thread among more busy ones than there are cores, Poise waited for its turn, and the frame came
//! a refresh late or not at all.

use tracing::info;

/// Ask for the lowest real-time priority, for the calling thread only: programs that Poise starts,
/// and threads made after this, are ordinary again. The kernel allows it where the user's limit
/// for `rtprio` is at least 1. Elsewhere nothing changes.
///
/// A loop that never ends cannot take the computer with it: the kernel keeps a share of every
/// processor for ordinary programs.
pub fn go_first() {
    // SAFETY: both calls take plain values; `param` is valid for the duration of the call, and 0
    // names the calling thread.
    let result = unsafe {
        let param = libc::sched_param {
            sched_priority: libc::sched_get_priority_min(libc::SCHED_RR),
        };
        libc::sched_setscheduler(
            0,
            libc::SCHED_RR | libc::SCHED_RESET_ON_FORK,
            &raw const param,
        )
    };
    if result == 0 {
        info!("drawing with real-time priority");
    } else {
        info!(
            error = %std::io::Error::last_os_error(),
            "drawing with ordinary priority: frames may be late while the computer is busy"
        );
    }
}
