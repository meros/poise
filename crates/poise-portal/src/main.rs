//! Poise's part of xdg-desktop-portal: global shortcuts for apps, such as push-to-talk
//! (`org.freedesktop.impl.portal.GlobalShortcuts`). D-Bus starts it when an app first asks.
//!
//! It only translates. An app talks to xdg-desktop-portal, that to this program over D-Bus
//! ([`dbus`]), and this to Poise in `poise_global_shortcuts_v1` ([`wayland`]). Poise has the keys,
//! asks the user and remembers the answer.
//!
//! To Poise it is an ordinary client, so `poise-host` carries its shortcuts over a live switch and a
//! crash. It ends with the session, when its Wayland connection closes.

mod dbus;
mod wayland;

use std::process::ExitCode;

use tracing::error;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("POISE_LOG").unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Wayland first: without a Poise that knows the protocol, the name on D-Bus promises too much.
    let (poise, mut queue) = wayland::connect()?;
    let bus = dbus::serve(poise)?;
    queue.run(bus)
}
