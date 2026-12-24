//! `wl_seat` requests, with two changes to smithay's handling: a `wl_pointer` that a client makes
//! while it already has pointer focus gets `wl_pointer.enter`
//! ([`PoiseState::create_pointer_for`]). `wl_touch` is Poise's own (`state/touch.rs`). Everything
//! else goes to smithay's `SeatState`.

use smithay::input::SeatState;
use smithay::reexports::wayland_server::protocol::wl_seat::{self, WlSeat};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle};
use smithay::wayland::seat::SeatUserData;

use crate::state::PoiseState;

/// Takes `wl_seat` requests in place of `SeatState` (see `delegate_seat!` in `state/seat.rs`).
pub struct SeatRequests;

type Smithay = SeatState<PoiseState>;

impl Dispatch<WlSeat, SeatUserData<PoiseState>, PoiseState> for SeatRequests {
    fn request(
        state: &mut PoiseState,
        client: &Client,
        resource: &WlSeat,
        request: wl_seat::Request,
        data: &SeatUserData<PoiseState>,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, PoiseState>,
    ) {
        if let wl_seat::Request::GetTouch { id } = request {
            state.create_touch(id, data_init);
            return;
        }
        if matches!(request, wl_seat::Request::GetPointer { .. }) {
            state.create_pointer_for(client, |state| {
                <Smithay as Dispatch<WlSeat, SeatUserData<PoiseState>, PoiseState>>::request(
                    state, client, resource, request, data, dhandle, data_init,
                );
            });
            return;
        }
        <Smithay as Dispatch<WlSeat, SeatUserData<PoiseState>, PoiseState>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
    }

    fn destroyed(
        state: &mut PoiseState,
        client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &WlSeat,
        data: &SeatUserData<PoiseState>,
    ) {
        <Smithay as Dispatch<WlSeat, SeatUserData<PoiseState>, PoiseState>>::destroyed(
            state, client, resource, data,
        );
    }
}
