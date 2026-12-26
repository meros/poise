//! The Wayland socket that apps connect to.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::sys;

pub(super) fn lock_path(socket: &Path) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    path.into()
}

pub(super) fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = fs::remove_file(path);
    let sock = UnixListener::bind(path)?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

type Bound = (UnixListener, String, PathBuf, Option<File>);

/// Bind the Wayland socket, with a lock file as libwayland does.
pub(super) fn bind_wayland(name: Option<&str>, runtime: Option<PathBuf>) -> io::Result<Bound> {
    let no_runtime = || io::Error::other("XDG_RUNTIME_DIR is not set");
    let try_bind = |path: PathBuf, label: String| -> io::Result<Bound> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o660)
            .open(lock_path(&path))?;
        if !sys::lock_file(&lock) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{} is in use", path.display()),
            ));
        }
        Ok((bind(&path)?, label, path, Some(lock)))
    };
    if let Some(name) = name {
        let path = if name.starts_with('/') {
            PathBuf::from(name)
        } else {
            runtime.ok_or_else(no_runtime)?.join(name)
        };
        return try_bind(path, name.to_owned());
    }
    let runtime = runtime.ok_or_else(no_runtime)?;
    let mut last = io::Error::other("no free Wayland socket name");
    for n in 1..33 {
        let name = format!("wayland-{n}");
        match try_bind(runtime.join(&name), name) {
            Ok(bound) => return Ok(bound),
            Err(e) => last = e,
        }
    }
    Err(last)
}
