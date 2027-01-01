//! The graphics cards of a seat, and what udev says when one comes, changes or goes.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{Dev, stat};
use tracing::{debug, info, warn};
use udev::{Enumerator, EventType, MonitorBuilder, MonitorSocket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardNews {
    Added {
        id: Dev,
        node: PathBuf,
    },
    /// A screen was plugged in or out, or the card has another word for us.
    Changed {
        id: Dev,
    },
    Removed {
        id: Dev,
    },
}

/// Readable ([`AsFd`]) when there is news.
pub struct Cards {
    known: HashMap<Dev, PathBuf>,
    monitor: MonitorSocket,
}

impl AsFd for Cards {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.monitor.as_fd()
    }
}

impl Cards {
    pub fn new(seat: &str) -> io::Result<Self> {
        // It listens first: a card that comes in between is known twice, which does no harm.
        let monitor = MonitorBuilder::new()?.match_subsystem("drm")?.listen()?;
        let mut known = HashMap::new();
        for card in cards_of(seat)? {
            let Some(node) = card.devnode() else { continue };
            match stat(node) {
                Ok(stat) => {
                    known.insert(stat.st_rdev, node.to_owned());
                }
                Err(err) => warn!(card = %node.display(), "left out: {err}"),
            }
        }
        Ok(Self { known, monitor })
    }

    /// The cards that are there, by their nodes' names.
    #[must_use]
    pub fn all(&self) -> Vec<(Dev, PathBuf)> {
        let mut all: Vec<_> = self.known.iter().map(|(id, n)| (*id, n.clone())).collect();
        all.sort_by(|a, b| a.1.cmp(&b.1));
        all
    }

    /// What came since the last call. It does not wait.
    pub fn news(&mut self) -> Vec<CardNews> {
        let known = &mut self.known;
        let news = self.monitor.iter().filter_map(|event| {
            let (kind, id) = (event.event_type(), event.devnum()?);
            debug!(?kind, id, node = ?event.devnode(), "udev speaks of a card");
            match kind {
                EventType::Add => {
                    let node = event.devnode()?.to_owned();
                    info!(card = %node.display(), "a card came");
                    let new = known.insert(id, node.clone()).is_none();
                    new.then_some(CardNews::Added { id, node })
                }
                EventType::Remove => {
                    let node = known.remove(&id)?;
                    info!(card = %node.display(), "a card went");
                    Some(CardNews::Removed { id })
                }
                EventType::Change => known.contains_key(&id).then_some(CardNews::Changed { id }),
                _ => None,
            }
        });
        news.collect()
    }
}

/// The card that the computer started with, or else the first one.
pub fn primary_card(seat: &str) -> io::Result<Option<PathBuf>> {
    let cards = cards_of(seat)?;
    let first = cards.iter().find(|card| {
        let pci = card.parent_with_subsystem(Path::new("pci"));
        pci.is_ok_and(|pci| {
            pci.is_some_and(|p| p.attribute_value("boot_vga").is_some_and(|v| v == "1"))
        })
    });
    Ok(first
        .or(cards.first())
        .and_then(|c| c.devnode().map(Path::to_owned)))
}

fn cards_of(seat: &str) -> io::Result<Vec<udev::Device>> {
    let mut all = Enumerator::new()?;
    all.match_subsystem("drm")?;
    all.match_sysname("card[0-9]*")?;
    let mut cards: Vec<_> = all
        .scan_devices()?
        // Connectors are called card0-DP-1, and have no node.
        .filter(|c| c.devnode().is_some())
        .filter(|c| {
            c.property_value("ID_SEAT")
                .map_or(seat == "seat0", |s| s == seat)
        })
        .collect();
    cards.sort_by(|a, b| a.devnode().cmp(&b.devnode()));
    Ok(cards)
}
