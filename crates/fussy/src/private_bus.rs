//! A D-Bus of its own, for services that are made up. It starts no services and ends with this value.

use std::io::{self, BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use tempfile::TempDir;

pub struct PrivateBus {
    daemon: Child,
    pub address: String,
    _folder: TempDir,
}

impl PrivateBus {
    /// # Errors
    /// There is no `dbus-daemon` on `PATH`, or it does not start.
    pub fn start() -> io::Result<Self> {
        let folder = tempfile::Builder::new().prefix("fussy-bus-").tempdir()?;
        let config = folder.path().join("bus.conf");
        let text = format!(
            "<busconfig><type>session</type><listen>unix:dir={}</listen>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            folder.path().display()
        );
        std::fs::write(&config, text)?;
        let mut daemon = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&config)
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut address = String::new();
        if let Some(out) = daemon.stdout.take() {
            BufReader::new(out).read_line(&mut address)?;
        }
        let bus = Self {
            daemon,
            address: address.trim().to_owned(),
            _folder: folder,
        };
        if bus.address.is_empty() {
            return Err(io::Error::other("dbus-daemon did not start"));
        }
        Ok(bus)
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}
