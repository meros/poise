//! What the devices did, in a file: a fault that one touchpad shows becomes a test.
//!
//! A line is one event, in JSON. The file holds every key that was typed, passwords too, so only its
//! owner can read it.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use poise_types::input::InputEvent;

/// Writes events to a file, each at once: nothing is lost when Poise is killed.
#[derive(Debug)]
pub struct Recorder(File);

impl Recorder {
    /// Add to the file at `path`, so that a Poise that takes over goes on with it.
    ///
    /// # Errors
    /// The file cannot be made, or others could read it.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.is_file()
            && std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0
        {
            return Err(io::Error::other(
                "others can read this file, and it would hold all that is typed",
            ));
        }
        Ok(Self(file))
    }

    /// # Errors
    /// The file cannot be written, as on a full disk.
    pub fn write(&mut self, event: &InputEvent) -> io::Result<()> {
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        self.0.write_all(&line)
    }
}

/// The events of a file, in their order. A last line that is not complete is left out.
///
/// # Errors
/// The file cannot be read, or a line is no event.
pub fn read(path: &Path) -> io::Result<Vec<InputEvent>> {
    let mut events = Vec::new();
    let mut lines = io::BufReader::new(File::open(path)?);
    let mut line = String::new();
    while lines.read_line(&mut line)? > 0 && line.ends_with('\n') {
        let number = events.len() + 1;
        let event = serde_json::from_str(&line)
            .map_err(|err| io::Error::other(format!("line {number}: {err}")))?;
        events.push(event);
        line.clear();
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use poise_types::input::{
        Device, DeviceId, DeviceType, Input, Scroll, ScrollBy, ScrollSource, Switch,
    };

    use super::*;

    fn events() -> Vec<InputEvent> {
        let device = DeviceId::unique();
        let scroll = Scroll {
            source: ScrollSource::Wheel,
            horizontal: None,
            vertical: Some(ScrollBy {
                distance: -7.5,
                v120: Some(-60.0),
            }),
        };
        let added = Device {
            name: "Mouse".into(),
            vendor: 1,
            product: 2,
            types: vec![DeviceType::Pointer],
            builtin: false,
            size_mm: None,
            configurable: true,
        };
        [
            Input::Added(Box::new(added)),
            Input::Scroll(scroll),
            Input::Switch {
                switch: Switch::Lid,
                on: true,
            },
            Input::Removed,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, input)| InputEvent {
            device,
            time: Duration::from_micros(i as u64 * 1001),
            input,
        })
        .collect()
    }

    #[test]
    fn what_is_written_is_read_again() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("input");
        let all = events();
        // The second one goes on where the first ended.
        for half in all.chunks(2) {
            let mut recorder = Recorder::open(&path).expect("file");
            for event in half {
                recorder.write(event).expect("written");
            }
        }
        assert_eq!(read(&path).expect("events"), all);
        // Killed in the middle of a line.
        let text = std::fs::read(&path).expect("text");
        std::fs::write(&path, &text[..text.len() - 3]).expect("written");
        assert_eq!(read(&path).expect("events"), all[..3]);
    }

    #[test]
    fn nobody_else_reads_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("input");
        drop(Recorder::open(&path).expect("file"));
        let mode = std::fs::metadata(&path).expect("file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).expect("mode");
        assert!(Recorder::open(&path).is_err());
    }
}
