//! `zwlr_output_power_manager_v1`: programs (`wlopm`, an idle daemon, a panel) turn screens off and on.

use std::collections::BTreeMap;

use poise_types::OutputId;
use wayland_server::{DataInit, Resource, WEnum};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfScreen, Plain};
use crate::protocols::ForEachScreen;
use crate::{ClientEvent, Clients, ScreenEvent, ScreenInfo};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_wlr::output_power_management::v1::server::{
        zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
        zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
    };
}

/// Who hears whether a screen is lit. Any number of apps may turn the same one off and on.
///
/// A control of a screen that is gone has failed: it is not here, and does nothing.
#[derive(Debug, Default)]
pub(crate) struct Powers(BTreeMap<OutputId, Vec<wire::ZwlrOutputPowerV1>>);

const fn mode(screen: &ScreenInfo) -> wire::Mode {
    if screen.lit {
        wire::Mode::On
    } else {
        wire::Mode::Off
    }
}

impl ForEachScreen for Powers {
    fn screen_changed(&mut self, now: &ScreenInfo, old: &ScreenInfo) {
        if now.lit != old.lit {
            for control in self.0.get(&now.id).into_iter().flatten() {
                control.mode(mode(now));
            }
        }
    }

    fn screen_gone(&mut self, screen: OutputId) {
        for control in self.0.remove(&screen).into_iter().flatten() {
            control.failed();
        }
    }
}

impl Global for wire::ZwlrOutputPowerManagerV1 {
    const VERSION: u32 = 1;
    /// The screens are the owner's, and not for an app in a sandbox to turn off.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwlrOutputPowerManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_output_power_manager_v1::Request;
        let Request::GetOutputPower { id, output } = request else {
            return None;
        };
        let screen = *output.own_data().expect("made here");
        let control = H::init(new, id, screen);
        let Some(info) = call.clients.screens.info(screen) else {
            control.failed();
            return None;
        };
        control.mode(mode(info));
        let powers = &mut call.clients.output_powers.0;
        powers.entry(screen).or_default().push(control);
        None
    }
}

impl Interface for wire::ZwlrOutputPowerV1 {
    type Data = OfScreen;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_output_power_v1::{Error, Request};
        let Request::SetMode { mode } = request else {
            return None;
        };
        let on = match mode {
            WEnum::Value(mode) => mode == wire::Mode::On,
            WEnum::Unknown(mode) => {
                let wrong = format!("{mode} is no mode of a screen");
                call.object.post_error(Error::InvalidMode, wrong);
                return None;
            }
        };
        let screen = *call.data;
        let works = call.clients.output_powers.0.get(&screen)?;
        works
            .contains(call.object)
            .then(|| ScreenEvent::PowerAsked { screen, on }.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        screen: &OfScreen,
    ) -> Option<ClientEvent> {
        let powers = &mut clients.output_powers.0;
        let controls = powers.get_mut(screen)?;
        controls.retain(|c| c != object);
        if controls.is_empty() {
            powers.remove(screen);
        }
        None
    }
}
