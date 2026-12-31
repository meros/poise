//! `fussy session`: a program, such as a shell, with a session bus and a system bus of its own. On
//! that system bus there are no services until a case plays one.

use std::os::unix::process::ExitStatusExt as _;
use std::process::Command;

use zbus::blocking::Connection;
use zbus::blocking::connection::Builder;

use crate::bus::PRIVATE;
use crate::private_bus::PrivateBus;

/// The two buses, which end with this value.
pub struct PrivateSession {
    pub session: PrivateBus,
    pub system: PrivateBus,
    /// It has the name that says that the system bus is made up.
    _mark: Connection,
}

impl PrivateSession {
    /// # Errors
    /// There is no `dbus-daemon`, or it does not start.
    pub fn start() -> Result<Self, String> {
        let no = |e: std::io::Error| format!("There is no private bus: {e}. Is dbus-daemon here?");
        let session = PrivateBus::start().map_err(no)?;
        let system = PrivateBus::start().map_err(no)?;
        let mark = Builder::address(&*system.address)
            .and_then(|b| b.name(PRIVATE))
            .and_then(Builder::build)
            .map_err(|e| format!("The private bus takes no name: {e}"))?;
        Ok(Self {
            session,
            system,
            _mark: mark,
        })
    }
}

/// Run a command until it ends, and return its exit code.
///
/// # Errors
/// The buses or the command do not start.
pub fn run(command: &[&str]) -> Result<u8, String> {
    let Some((program, args)) = command.split_first() else {
        return Err("`fussy session` needs a command, for example: fussy session -- bash".into());
    };
    let buses = PrivateSession::start()?;
    let ended = Command::new(program)
        .args(args)
        .env("DBUS_SESSION_BUS_ADDRESS", &buses.session.address)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &buses.system.address)
        .status()
        .map_err(|e| format!("{program} does not start: {e}"))?;
    let by_signal = ended.signal().map_or(1, |s| 128 + s);
    Ok(u8::try_from(ended.code().unwrap_or(by_signal)).unwrap_or(1))
}
