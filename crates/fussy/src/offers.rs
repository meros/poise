//! What is here: the compositor, the protocols it offers with their versions, and the services on the
//! session bus. Looking changes and starts nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::case::{Case, Need};
use crate::client::RawClient;

/// The socket of the compositor that this program was started under.
#[must_use]
pub fn display() -> Option<PathBuf> {
    let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY").filter(|n| !n.is_empty())?);
    if name.is_absolute() {
        return Some(name);
    }
    Some(Path::new(&std::env::var_os("XDG_RUNTIME_DIR")?).join(name))
}

/// The system bus that the environment names. `fussy session` sets it.
#[must_use]
pub fn system() -> Option<String> {
    std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
        .ok()
        .filter(|a| !a.is_empty())
}

#[derive(Debug, Clone, Default)]
pub struct Offers {
    /// The program on the other end of the socket.
    pub compositor: Option<String>,
    /// Interface to version.
    pub globals: BTreeMap<String, u32>,
    pub services: BTreeSet<String>,
    /// The system bus is that of `fussy session`.
    pub made_up_system: bool,
}

/// What a case needs, and what of it is here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub need: Need,
    /// The version that is offered. A service has none, and is 1.
    pub version: Option<u32>,
}

impl Found {
    #[must_use]
    pub fn enough(&self) -> bool {
        match self.need {
            Need::Global(_, oldest) => self.version.is_some_and(|v| v >= oldest),
            Need::Service(_) | Need::MadeUpSystem => self.version.is_some(),
        }
    }

    /// The need in words, for a list.
    #[must_use]
    pub fn text(&self) -> String {
        let name = self.need.name();
        match (self.need, self.version) {
            (Need::Global(..), Some(v)) if self.enough() => format!("{name}, version {v}"),
            (Need::Global(_, oldest), Some(v)) => {
                format!("{name}: version {oldest} is needed, version {v} is offered")
            }
            (_, Some(_)) => name.to_owned(),
            (_, None) => format!("{name}: not offered"),
        }
    }
}

impl Offers {
    #[must_use]
    pub fn look(display: Option<&Path>, bus: Option<&str>) -> Self {
        let mut offers = Self {
            services: crate::bus::names(bus).into_iter().collect(),
            ..Self::default()
        };
        let Some(socket) = display.and_then(|d| UnixStream::connect(d).ok()) else {
            return offers;
        };
        offers.compositor = peer(&socket);
        let mut client = RawClient::on(socket);
        if client.try_roundtrip() {
            let newest = |v: &Vec<(u32, u32)>| v.iter().map(|(_, version)| *version).max();
            let globals = client.globals.iter();
            offers.globals = globals
                .filter_map(|(name, all)| Some((name.clone(), newest(all)?)))
                .collect();
        }
        offers
    }

    /// The same, and whether the system bus at `address` is that of `fussy session`.
    #[must_use]
    pub fn and_system(mut self, address: Option<&str>) -> Self {
        let names = address.map(|a| crate::bus::names(Some(a)));
        self.made_up_system = names.is_some_and(|n| n.iter().any(|n| n == crate::bus::PRIVATE));
        self
    }

    #[must_use]
    pub fn of(&self, case: &Case) -> Vec<Found> {
        let found = |need: &Need| Found {
            need: *need,
            version: match need {
                Need::Global(name, _) => self.globals.get(*name).copied(),
                Need::Service(name) => self.services.contains(*name).then_some(1),
                Need::MadeUpSystem => self.made_up_system.then_some(1),
            },
        };
        case.needs.iter().map(found).collect()
    }

    /// Why a case cannot run here, if it cannot.
    #[must_use]
    pub fn missing(&self, case: &Case) -> Option<String> {
        let found = self.of(case);
        let missing: Vec<_> = found.iter().filter(|f| !f.enough()).collect();
        let first = missing.first()?;
        let who = match first.need {
            Need::Global(..) if self.compositor.is_none() => {
                return Some("There is no compositor here.".into());
            }
            Need::Global(..) => "This compositor does not offer it",
            Need::Service(_) => "Nothing on the session bus offers it",
            Need::MadeUpSystem => {
                return Some(
                    "This case only runs in a session that `fussy session` started.".into(),
                );
            }
        };
        let names: Vec<_> = missing.iter().map(|f| f.need.name()).collect();
        Some(format!("{who}: {}.", names.join(", ")))
    }
}

/// The name of the process that listens on the other end.
fn peer(socket: &UnixStream) -> Option<String> {
    let mut who = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `who` and `len` are valid for a ucred.
    let done = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut who).cast(),
            &raw mut len,
        )
    };
    if done != 0 {
        return None;
    }
    // The command and not `comm`: a wrapped program on NixOS is called `.poise-wrapped`.
    let name = std::fs::read_to_string(format!("/proc/{}/comm", who.pid)).ok()?;
    let name = name.trim().trim_start_matches('.');
    Some(name.split("-wrap").next().unwrap_or(name).to_owned())
}
