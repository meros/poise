//! `ext_idle_notify_v1`: an app hears when the user has done nothing for a while, and when that is
//! over. Screen lockers and what dims the screen live on it.

mod waits;

use wayland_server::DataInit;

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients};

use waits::Waits;

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::idle_notify::v1::server::{
        ext_idle_notification_v1::ExtIdleNotificationV1,
        ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
    };
}

/// There is one seat, so nobody is asked which one is meant.
#[derive(Debug, Default)]
pub(crate) struct IdleNotify {
    waits: Waits<wire::ExtIdleNotificationV1>,
}

/// The times are of [`ClientHost::now_ms`](crate::ClientHost::now_ms).
impl<H> Clients<H> {
    /// The user did something.
    pub fn user_acted(&mut self, now_ms: u64) {
        for over in self.idle_notify.waits.act(now_ms) {
            over.resumed();
        }
    }

    /// Whether something that the user can see keeps the screen awake.
    pub fn keep_awake(&mut self, awake: bool, now_ms: u64) {
        for over in self.idle_notify.waits.keep_awake(awake, now_ms) {
            over.resumed();
        }
    }

    /// When [`Self::tell_idle`] has something to do, unless something happens before.
    #[must_use]
    pub fn next_idle(&self) -> Option<u64> {
        self.idle_notify.waits.next()
    }

    /// Tell those who have waited long enough.
    pub fn tell_idle(&mut self, now_ms: u64) {
        for idle in self.idle_notify.waits.take_idle(now_ms) {
            idle.idled();
        }
    }
}

impl Global for wire::ExtIdleNotifierV1 {
    const VERSION: u32 = 2;
}

impl Interface for wire::ExtIdleNotifierV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_idle_notifier_v1::Request;
        let (id, timeout, hands_only) = match request {
            Request::GetIdleNotification { id, timeout, .. } => (id, timeout, false),
            Request::GetInputIdleNotification { id, timeout, .. } => (id, timeout, true),
            _ => return None,
        };
        let who = H::init(new, id, ());
        let waits = &mut call.clients.idle_notify.waits;
        waits.add(who, timeout.into(), hands_only, call.now_ms);
        None
    }
}

impl Interface for wire::ExtIdleNotificationV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.idle_notify.waits.remove(object);
        None
    }
}
