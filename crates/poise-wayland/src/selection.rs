//! What is copied and what is dragged: the clipboard, the primary selection, clipboard managers and drag
//! and drop.
//!
//! An app offers something with a source: a list of types. Who hears of a copy is in [`board`], and what
//! becomes of a drop in [`choice`]. Another app names a type and gives a file, which goes on to the source
//! as it is: Poise never reads what is copied.
//!
//! This is told which app has the keyboard, and where a drag is. It asks neither.

mod board;
mod choice;
mod data_device;
mod drag;
mod manager;
mod object;
mod primary;
mod toplevel_drag;

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;

use wayland_server::Resource;

use crate::dispatch::Host;
use crate::{ClientId, Clients, Serial};
use board::{Board, Boards};
use choice::Actions;
pub use drag::DragPlace;
use drag::{Drag, Visit, VisitId};
use object::{Device, SourceObject};
use toplevel_drag::Carry;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::data_control::v1::server::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
        ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
        ext_data_control_source_v1::{self, ExtDataControlSourceV1},
    };
    pub use wayland_protocols::wp::primary_selection::zv1::server::{
        zwp_primary_selection_device_manager_v1::{self, ZwpPrimarySelectionDeviceManagerV1},
        zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
        zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
        zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
    };
    pub use wayland_protocols::xdg::toplevel_drag::v1::server::{
        xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
        xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
    };
    pub use wayland_protocols_wlr::data_control::v1::server::{
        zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
        zwlr_data_control_manager_v1::{self, ZwlrDataControlManagerV1},
        zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
        zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
    };
    pub use wayland_server::protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{self, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
    };
}

/// What an app offers. No number comes twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceId(u64);

/// The data of an offer. What it is of may be gone before it.
#[derive(Debug, Clone, Copy)]
pub struct OfferOf {
    source: SourceId,
    /// It is of a drag.
    visit: Option<VisitId>,
}

#[derive(Debug)]
struct Source {
    object: SourceObject,
    types: Vec<String>,
    /// What can be done with it in a drag.
    actions: Actions,
    /// It is or was copied or dragged, or there for a drag with a window.
    used: bool,
    /// The window that goes with a drag of it.
    carry: Option<Carry>,
}

impl Source {
    fn has(&self, mime: &str) -> bool {
        self.types.iter().any(|t| t == mime)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Selections {
    sources: BTreeMap<SourceId, Source>,
    /// In the order in which the apps asked for them.
    devices: Vec<Device>,
    boards: Boards<ClientId, SourceId>,
    /// An app wants to drag, and the host has not answered.
    asked: Option<Drag>,
    drag: Option<Drag>,
    visits: BTreeMap<VisitId, Visit>,
    /// The number that a source or a visit got last.
    last: u64,
}

impl Selections {
    const fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    const fn next_source(&mut self) -> SourceId {
        SourceId(self.next())
    }

    fn add_source(&mut self, id: SourceId, object: SourceObject, actions: Actions) {
        let source = Source {
            object,
            types: Vec::new(),
            actions,
            used: false,
            carry: None,
        };
        self.sources.insert(id, source);
    }

    fn add_type(&mut self, source: SourceId, mime: String) {
        if let Some(source) = self.sources.get_mut(&source) {
            source.types.push(mime);
        }
    }

    /// Somebody wants what `offer` is of. A type that there is not is left alone, and so is what is gone:
    /// the file closes, and the app reads an end.
    fn send(&self, offer: OfferOf, mime: String, to: &OwnedFd) {
        let may = offer
            .visit
            .is_none_or(|v| self.visits.get(&v).is_some_and(Visit::may_read));
        if let Some(source) = self.sources.get(&offer.source)
            && may
            && source.has(&mime)
        {
            source.object.send(mime, to);
        }
    }
}

impl<H: Host> Clients<H> {
    /// Who has the keyboard may copy, and hears what is copied. That is `app` now, or nobody. `from` is the
    /// number that the app hears with it: what carries that one or a later one comes from an app with the
    /// keyboard.
    pub(crate) fn focus_copies(&mut self, app: Option<ClientId>, from: Serial, now_ms: u64) {
        if self.selections.boards.focus(app, from, now_ms) {
            for board in [Board::Clipboard, Board::Primary] {
                self.tell_of_copy(board, |device| !device.is_manager());
            }
        }
    }

    /// Each device that `whom` picks hears what is on `board`, if it is one that hears of it.
    fn tell_of_copy(&self, board: Board, whom: impl Fn(&Device) -> bool) {
        let reader = self.selections.boards.reader();
        for device in self.selections.devices.iter().filter(|d| whom(d)) {
            let Some(app) = device.app() else {
                continue;
            };
            if device.reader().hears_of(board, reader == Some(&app.id())) {
                self.show_copy(board, device);
            }
        }
    }

    fn show_copy(&self, board: Board, device: &Device) {
        let source = self.selections.boards.on(board);
        let source = source.and_then(|id| Some((id, self.selections.sources.get(&id)?)));
        let offer = source.and_then(|(source, kept)| {
            let data = OfferOf {
                source,
                visit: None,
            };
            device.offer::<H>(&self.display, data, &kept.types)
        });
        device.selection(board, offer.as_ref());
    }

    /// An app has a device now. It hears at once of what is there already.
    fn add_device(&mut self, device: Device) {
        let manages = device.is_manager();
        self.selections.devices.push(device.clone());
        for board in [Board::Clipboard, Board::Primary] {
            // A manager wants to know that there is nothing. Others hear that with the keyboard.
            if manages || self.selections.boards.on(board).is_some() {
                self.tell_of_copy(board, |d| *d == device);
            }
        }
    }

    fn forget_device(&mut self, gone: &impl Resource) {
        self.selections.devices.retain(|d| d.id() != gone.id());
    }

    /// An app copies `source`, or empties the board.
    fn copy(
        &mut self,
        board: Board,
        app: &ClientId,
        source: Option<SourceId>,
        serial: u32,
        now_ms: u64,
    ) {
        let boards = &mut self.selections.boards;
        // `poise-host` says for it what it had copied before.
        let may = if self.comeback.expects(app) {
            source.is_some()
        } else {
            (source.is_some() || boards.reader() == Some(app))
                && boards.may_copy(board, app, Serial::new(serial), now_ms)
        };
        if may {
            self.put(board, source);
        }
    }

    fn put(&mut self, board: Board, source: Option<SourceId>) {
        let Some(before) = self.selections.boards.put(board, source) else {
            return;
        };
        if let Some(before) = before.and_then(|id| self.selections.sources.get(&id)) {
            before.object.cancelled();
        }
        self.tell_of_copy(board, |_| true);
    }

    /// The source is gone, and what was copied with it. Returns whether the running drag was of it.
    fn forget_source(&mut self, source: SourceId) -> bool {
        self.selections.sources.remove(&source);
        for board in [Board::Clipboard, Board::Primary] {
            if self.selections.boards.take(board, source) {
                self.tell_of_copy(board, |_| true);
            }
        }
        let of_it = |drag: &Option<Drag>| drag.as_ref().is_some_and(|d| d.is_of(source));
        if of_it(&self.selections.asked) {
            self.selections.asked = None;
        }
        of_it(&self.selections.drag)
    }
}
