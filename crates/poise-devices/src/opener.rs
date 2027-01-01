//! Opens input devices for whoever reads them, and notices those that the session lost.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use tracing::debug;

use crate::session::{SharedSession, is_alive};

/// Where the kernel keeps a device: its name can be given to another one, and this cannot.
pub type Place = Box<dyn Fn(&Path) -> Option<PathBuf>>;

/// The place of `/dev/input/eventN` in `/sys`.
#[must_use]
pub fn place_in_sys(node: &Path) -> Option<PathBuf> {
    fs::canonicalize(Path::new("/sys/class/input").join(node.file_name()?)).ok()
}

/// How a device was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loss {
    /// It was open and is dead: unplugged, or revoked because another session had the seat.
    Dead,
    /// The seat did not open it.
    Refused,
}

/// Every open and close of an input device goes through this.
///
/// At a console switch logind revokes the devices at once. So a device that is dead when it is closed,
/// while the session seems to be here and the kernel still has it, means that the session was away. It
/// does not matter whether the device was ever said to be there: one can be revoked while it is opened.
pub struct Opener {
    session: SharedSession,
    place: Place,
    open: HashMap<RawFd, PathBuf>,
    lost: HashMap<PathBuf, (PathBuf, Loss)>,
    /// Devices are only lost while the session is here.
    here: bool,
}

impl Opener {
    pub fn new(session: SharedSession, place: Place) -> Self {
        Self {
            session,
            place,
            open: HashMap::new(),
            lost: HashMap::new(),
            here: true,
        }
    }

    pub fn open(&mut self, node: &Path) -> io::Result<OwnedFd> {
        let opened = self.session.borrow_mut().open(node);
        match &opened {
            Ok(fd) => {
                self.lost.remove(node);
                self.open.insert(fd.as_raw_fd(), node.to_owned());
            }
            Err(err) => {
                debug!(device = %node.display(), "does not open: {err}");
                self.note(node, Loss::Refused);
            }
        }
        opened
    }

    pub fn close(&mut self, fd: OwnedFd) {
        if let Some(node) = self.open.remove(&fd.as_raw_fd())
            && !is_alive(fd.as_fd())
        {
            self.note(&node, Loss::Dead);
        }
        self.session.borrow_mut().close(fd);
    }

    fn note(&mut self, node: &Path, loss: Loss) {
        if self.here
            && let Some(place) = (self.place)(node)
        {
            self.lost.insert(node.to_owned(), (place, loss));
        }
    }

    /// From now on devices are closed because the session is away, or opened because it is here.
    pub(crate) fn set_here(&mut self, here: bool) {
        self.here = here;
        self.lost.clear();
    }

    /// A lost device that the kernel still has: a dead one first.
    pub(crate) fn lost(&mut self) -> Option<(PathBuf, Loss)> {
        let place = &self.place;
        self.lost
            .retain(|node, (was, _)| place(node).as_ref() == Some(was));
        let first = self.lost.iter().max_by_key(|(_, (_, l))| *l == Loss::Dead);
        first.map(|(node, (_, loss))| (node.clone(), *loss))
    }

    pub(crate) fn has_lost(&self) -> bool {
        !self.lost.is_empty()
    }

    pub(crate) fn forget_lost(&mut self, node: &Path) {
        self.lost.remove(node);
    }

    /// Whether the seat gives this device out, and alive.
    pub(crate) fn gives(&mut self, node: &Path) -> bool {
        let mut session = self.session.borrow_mut();
        match session.open(node) {
            Ok(fd) => {
                let alive = is_alive(fd.as_fd());
                session.close(fd);
                alive
            }
            Err(_) => false,
        }
    }
}
