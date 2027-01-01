//! The four protocols say nearly the same: here they are one.

use std::os::fd::{AsFd as _, OwnedFd};

use wayland_server::backend::ObjectId;
use wayland_server::{Client, DisplayHandle, Resource};

use super::OfferOf;
use super::board::{Board, Reader};
use crate::dispatch::{Host, wire};

#[derive(Debug)]
pub(super) enum SourceObject {
    Core(wire::WlDataSource),
    Primary(wire::ZwpPrimarySelectionSourceV1),
    Ext(wire::ExtDataControlSourceV1),
    Wlr(wire::ZwlrDataControlSourceV1),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Device {
    Core(wire::WlDataDevice),
    Primary(wire::ZwpPrimarySelectionDeviceV1),
    Ext(wire::ExtDataControlDeviceV1),
    Wlr(wire::ZwlrDataControlDeviceV1),
}

#[derive(Debug)]
pub(super) enum Offer {
    Core(wire::WlDataOffer),
    Primary(wire::ZwpPrimarySelectionOfferV1),
    Ext(wire::ExtDataControlOfferV1),
    Wlr(wire::ZwlrDataControlOfferV1),
}

/// The same for each protocol.
macro_rules! each {
    ($kind:ident, $it:expr, $object:ident => $what:expr) => {
        match $it {
            $kind::Core($object) => $what,
            $kind::Primary($object) => $what,
            $kind::Ext($object) => $what,
            $kind::Wlr($object) => $what,
        }
    };
}

impl SourceObject {
    pub(super) fn send(&self, mime: String, to: &OwnedFd) {
        each!(Self, self, source => source.send(mime, to.as_fd()));
    }

    pub(super) fn cancelled(&self) {
        each!(Self, self, source => source.cancelled());
    }

    /// The one that can be dragged.
    pub(super) const fn core(&self) -> Option<&wire::WlDataSource> {
        match self {
            Self::Core(source) => Some(source),
            _ => None,
        }
    }
}

impl Device {
    pub(super) fn id(&self) -> ObjectId {
        each!(Self, self, device => device.id())
    }

    /// Whose it is. `None`: that one is gone.
    pub(super) fn app(&self) -> Option<Client> {
        each!(Self, self, device => device.client())
    }

    pub(super) fn reader(&self) -> Reader {
        match self {
            Self::Core(_) => Reader::Focused(Board::Clipboard),
            Self::Primary(_) => Reader::Focused(Board::Primary),
            Self::Ext(_) => Reader::Manager { primary: true },
            Self::Wlr(device) => Reader::Manager {
                primary: device.version()
                    >= wire::zwlr_data_control_device_v1::EVT_PRIMARY_SELECTION_SINCE,
            },
        }
    }

    pub(super) fn is_manager(&self) -> bool {
        matches!(self.reader(), Reader::Manager { .. })
    }

    /// A new offer, and the types that there are.
    pub(super) fn offer<H: Host>(
        &self,
        display: &DisplayHandle,
        data: OfferOf,
        types: &[String],
    ) -> Option<Offer> {
        /// Makes the object, says which it is, and names the types.
        macro_rules! offer {
            ($kind:ident, $device:ident, $interface:ty) => {{
                let client = $device.client()?;
                let version = $device.version();
                let offer = client.create_resource::<$interface, _, H>(display, version, data);
                let offer = offer.ok()?;
                $device.data_offer(&offer);
                for mime in types {
                    offer.offer(mime.clone());
                }
                Some(Offer::$kind(offer))
            }};
        }
        match self {
            Self::Core(device) => offer!(Core, device, wire::WlDataOffer),
            Self::Primary(device) => offer!(Primary, device, wire::ZwpPrimarySelectionOfferV1),
            Self::Ext(device) => offer!(Ext, device, wire::ExtDataControlOfferV1),
            Self::Wlr(device) => offer!(Wlr, device, wire::ZwlrDataControlOfferV1),
        }
    }

    /// `offer`, which is from [`Self::offer`], is what is on `board` now.
    pub(super) fn selection(&self, board: Board, offer: Option<&Offer>) {
        /// The offer, if it is of this protocol. It always is.
        macro_rules! of {
            ($kind:ident) => {
                offer.and_then(|offer| match offer {
                    Offer::$kind(offer) => Some(offer),
                    _ => None,
                })
            };
        }
        match (self, board) {
            (Self::Core(device), _) => device.selection(of!(Core)),
            (Self::Primary(device), _) => device.selection(of!(Primary)),
            (Self::Ext(device), Board::Clipboard) => device.selection(of!(Ext)),
            (Self::Ext(device), Board::Primary) => device.primary_selection(of!(Ext)),
            (Self::Wlr(device), Board::Clipboard) => device.selection(of!(Wlr)),
            (Self::Wlr(device), Board::Primary) => device.primary_selection(of!(Wlr)),
        }
    }
}
