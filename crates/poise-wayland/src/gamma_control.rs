//! `zwlr_gamma_control_manager_v1`: one app (`gammastep`, `wlsunset`) makes a screen warmer or darker.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use poise_types::OutputId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, Plain};
use crate::protocols::ForEachScreen;
use crate::{ClientEvent, Clients, ScreenEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_wlr::gamma_control::v1::server::{
        zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
        zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
    };
}

/// Who has the ramps of a screen. Any other control has failed, and does nothing.
#[derive(Debug, Default)]
pub(crate) struct Gammas(BTreeMap<OutputId, Gamma>);

#[derive(Debug)]
struct Gamma {
    object: wire::ZwlrGammaControlV1,
    size: u32,
}

impl Gammas {
    fn fail(&mut self, screen: OutputId) {
        if let Some(gamma) = self.0.remove(&screen) {
            gamma.object.failed();
        }
    }

    fn of(&self, object: &wire::ZwlrGammaControlV1, screen: OutputId) -> Option<&Gamma> {
        self.0.get(&screen).filter(|g| g.object == *object)
    }
}

impl ForEachScreen for Gammas {
    fn screen_gone(&mut self, screen: OutputId) {
        self.fail(screen);
    }
}

impl<H> Clients<H> {
    /// The ramps of `screen` could not be set: its app hears it, and another one may try.
    pub fn gamma_failed(&mut self, screen: OutputId) {
        self.gammas.fail(screen);
    }

    /// Whether an app has the ramps of `screen`.
    #[must_use]
    pub fn has_gamma_control(&self, screen: OutputId) -> bool {
        self.gammas.0.contains_key(&screen)
    }
}

/// The ramps for red, green and blue, one after the other, with `size` entries each.
fn read_table(file: &File, size: u32) -> io::Result<Vec<u16>> {
    let bytes = size as usize * 3 * 2;
    let has = file.metadata()?.len();
    if has != bytes as u64 {
        let wrong = format!("the table has {has} bytes, and not {bytes}");
        return Err(io::Error::new(io::ErrorKind::InvalidData, wrong));
    }
    let mut table = vec![0; bytes];
    file.read_exact_at(&mut table, 0)?;
    let entries = table.chunks_exact(2);
    Ok(entries.map(|e| u16::from_ne_bytes([e[0], e[1]])).collect())
}

impl Global for wire::ZwlrGammaControlManagerV1 {
    const VERSION: u32 = 1;
    /// The screens are the owner's, and not for an app in a sandbox to change.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwlrGammaControlManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_gamma_control_manager_v1::Request;
        let Request::GetGammaControl { id, output } = request else {
            return None;
        };
        let clients = call.clients;
        let screen = *output.own_data().expect("made here");
        let object = H::init(new, id, screen);
        let size = clients.screens.info(screen).map_or(0, |s| s.gamma_size);
        if size == 0 || clients.has_gamma_control(screen) {
            object.failed();
            return None;
        }
        object.gamma_size(size);
        clients.gammas.0.insert(screen, Gamma { object, size });
        None
    }
}

impl Interface for wire::ZwlrGammaControlV1 {
    type Data = OfScreen;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_gamma_control_v1::{Error, Request};
        let Request::SetGamma { fd } = request else {
            return None;
        };
        let screen = *call.data;
        let gamma = call.clients.gammas.of(call.object, screen)?;
        match read_table(&File::from(fd), gamma.size) {
            Ok(table) => {
                let table = Some(table);
                Some(ScreenEvent::Gamma { screen, table }.into())
            }
            Err(err) => {
                call.object.post_error(Error::InvalidGamma, err.to_string());
                None
            }
        }
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        screen: &OfScreen,
    ) -> Option<ClientEvent> {
        clients.gammas.of(object, *screen)?;
        clients.gammas.0.remove(screen);
        let (screen, table) = (*screen, None);
        Some(ScreenEvent::Gamma { screen, table }.into())
    }
}
