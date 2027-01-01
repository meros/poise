//! `wp_security_context_v1`: Flatpak hands over a socket, and says that who connects there is in a
//! sandbox. What such an app may see is the host's to say: `ClientHost::trusts`.

use std::collections::HashMap;
use std::os::fd::OwnedFd;

use rustix::net::sockopt::socket_acceptconn;
use wayland_server::backend::ObjectId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::event::Handed;
use crate::{ClientEvent, Clients, SandboxEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::security_context::v1::server::{
        wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
        wp_security_context_v1::{self, WpSecurityContextV1},
    };
}

/// What is known about the apps in a sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sandbox {
    pub engine: Option<String>,
    pub app_id: Option<String>,
    pub instance_id: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Sandboxes {
    /// Those that are not committed yet. A context without an entry was used.
    drafts: HashMap<ObjectId, Draft>,
}

#[derive(Debug)]
struct Draft {
    listener: OwnedFd,
    end: OwnedFd,
    sandbox: Sandbox,
}

impl Global for wire::WpSecurityContextManagerV1 {
    const VERSION: u32 = 1;
    /// An app in a sandbox makes none of its own.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::WpSecurityContextManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_security_context_manager_v1::{Error, Request};
        let Request::CreateListener {
            id,
            listen_fd: listener,
            close_fd: end,
        } = request
        else {
            return None;
        };
        if !socket_acceptconn(&listener).unwrap_or(false) {
            let wrong = "listen_fd is no socket that listens";
            call.object.post_error(Error::InvalidListenFd, wrong);
            return None;
        }
        let context = H::init(new, id, ());
        let draft = Draft {
            listener,
            end,
            sandbox: Sandbox::default(),
        };
        let drafts = &mut call.clients.sandboxes.drafts;
        drafts.insert(context.id(), draft);
        None
    }
}

impl Interface for wire::WpSecurityContextV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_security_context_v1::{Error, Request};
        if matches!(request, Request::Destroy) {
            return None;
        }
        let drafts = &mut call.clients.sandboxes.drafts;
        let Some(draft) = drafts.get_mut(&call.object.id()) else {
            call.object
                .post_error(Error::AlreadyUsed, "the context was committed");
            return None;
        };
        let (known, said) = match request {
            Request::SetSandboxEngine { name } => (&mut draft.sandbox.engine, name),
            Request::SetAppId { app_id } => (&mut draft.sandbox.app_id, app_id),
            Request::SetInstanceId { instance_id } => (&mut draft.sandbox.instance_id, instance_id),
            Request::Commit => {
                let draft = drafts.remove(&call.object.id())?;
                return Some(
                    SandboxEvent::Opened {
                        listener: Handed(draft.listener),
                        end: Handed(draft.end),
                        sandbox: draft.sandbox,
                    }
                    .into(),
                );
            }
            _ => return None,
        };
        if known.is_some() {
            call.object
                .post_error(Error::AlreadySet, "that was said before");
            return None;
        }
        *known = Some(said);
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.sandboxes.drafts.remove(&object.id());
        None
    }
}
