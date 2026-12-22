//! Who held the keyboard when a serial was given out.
//!
//! Smithay takes a selection (`wl_data_device.set_selection`, primary selection) only from the
//! client that has the keyboard at that moment. A screenshot selector breaks that: it hides its
//! exclusive layer surface, which gives the keyboard back to the window underneath, and only then
//! copies the shot with the serial of the key or click that ended the selection. Sway takes that
//! copy (wlroots checks only that the serial is not older than the current selection's). Poise
//! takes it when the serial was given out while that client held the keyboard, a short while ago,
//! so a client that never had the keyboard still cannot take the clipboard.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::backend::ClientId;
use smithay::utils::Serial;
use smithay::wayland::selection::SelectionTarget;

/// Focus periods kept: enough for a selector, a popup and the window under them.
const KEPT: usize = 8;

/// How long after losing the keyboard a client may still copy with a serial from before.
pub const GRACE: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct Period {
    client: ClientId,
    /// Serials from this one on were given out while `client` held the keyboard.
    from: Serial,
    /// The first serial after it lost the keyboard, and when.
    until: Option<(Serial, Instant)>,
}

#[derive(Debug, Default)]
pub struct FocusLog {
    periods: VecDeque<Period>,
    /// The serial of the newest selection taken, per target.
    clipboard: Option<Serial>,
    primary: Option<Serial>,
}

fn before(a: Serial, b: Serial) -> bool {
    matches!(a.partial_cmp(&b), Some(std::cmp::Ordering::Less))
}

impl FocusLog {
    /// The keyboard went to `client` (or nowhere). `boundary` gives out a fresh serial, taken
    /// only when the client changes: every serial before it belongs to the client that had the
    /// keyboard, every one after to the new one.
    pub fn focus(
        &mut self,
        client: Option<ClientId>,
        boundary: impl FnOnce() -> Serial,
        now: Instant,
    ) {
        let open = self.periods.back().filter(|p| p.until.is_none());
        if open.map(|p| &p.client) == client.as_ref() {
            return;
        }
        let serial = boundary();
        if let Some(p) = self.periods.back_mut().filter(|p| p.until.is_none()) {
            p.until = Some((serial, now));
        }
        if let Some(client) = client {
            self.periods.push_back(Period {
                client,
                from: serial,
                until: None,
            });
        }
        while self.periods.len() > KEPT {
            self.periods.pop_front();
        }
    }

    /// Whether `serial` was given out while `client` held the keyboard, and it still holds it or
    /// lost it less than [`GRACE`] ago.
    #[must_use]
    pub fn held(&self, client: &ClientId, serial: Serial, now: Instant) -> bool {
        self.periods.iter().any(|p| {
            p.client == *client
                && !before(serial, p.from)
                && p.until.is_none_or(|(end, at)| {
                    before(serial, end) && now.saturating_duration_since(at) <= GRACE
                })
        })
    }

    fn last(&mut self, ty: SelectionTarget) -> &mut Option<Serial> {
        match ty {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        }
    }

    /// Whether a selection with `serial` is not older than the newest one taken.
    #[must_use]
    pub fn in_order(&mut self, ty: SelectionTarget, serial: Serial) -> bool {
        self.last(ty).is_none_or(|last| !before(serial, last))
    }

    /// A selection with `serial` was taken.
    pub fn taken(&mut self, ty: SelectionTarget, serial: Serial) {
        let last = self.last(ty);
        if last.is_none_or(|l| before(l, serial)) {
            *last = Some(serial);
        }
    }
}
