//! Frames over the control socket, and what a snapshot holds.

use std::os::fd::AsRawFd;
use std::path::Path;

use poise_host::control::MAX_FRAME;
use poise_host::wire::{Conn, FdCount, HeldFd};

use super::*;

fn pair() -> (Channel, Conn) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let channel = Channel::new(Conn::new(ours, FdCount::default()).unwrap());
    (channel, Conn::new(theirs, FdCount::default()).unwrap())
}

fn host_says(host: &mut Conn, message: &FromHost, file: Option<&str>) {
    let fds = file
        .map(|f| {
            vec![HeldFd::new(
                std::fs::File::open(f).unwrap().into(),
                &FdCount::default(),
            )]
        })
        .unwrap_or_default();
    host.send_frame(&serde_json::to_vec(message).unwrap(), fds);
    while host.queued() > 0 {
        assert_eq!(host.flush(), Link::Open);
    }
}

fn target(fd: &OwnedFd) -> String {
    std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn app(id: u64) -> ClientInfo {
    ClientInfo {
        id,
        pid: 1,
        uid: 0,
        gid: 0,
        sandbox: None,
        xwayland: false,
        replay: false,
        lock: false,
    }
}

#[test]
fn a_device_arrives_after_other_messages_and_their_descriptors() {
    let (mut channel, mut host) = pair();
    host_says(&mut host, &FromHost::Client(app(7)), Some("/dev/null"));
    host_says(&mut host, &FromHost::Pause, None);
    let opened = FromHost::DeviceOpened {
        id: 1,
        path: "/dev/dri/card9".into(),
        error: None,
    };
    host_says(&mut host, &opened, Some("/dev/zero"));
    let fd = channel.open_device(Path::new("/dev/dri/card9")).unwrap();
    assert_eq!(target(&fd), "/dev/zero");
    // The host got the request.
    host.read();
    let frame = host.next_frame(MAX_FRAME).unwrap().unwrap();
    let request: FromPoise = serde_json::from_slice(&frame).unwrap();
    assert!(
        matches!(request, FromPoise::OpenDevice { id: 1, ref path } if path == "/dev/dri/card9")
    );
    // What came before waits, in order, with its own descriptor.
    let (message, fds) = channel.next().unwrap().unwrap();
    assert!(matches!(message, FromHost::Client(ref i) if i.id == 7));
    assert_eq!(target(&fds[0]), "/dev/null");
    assert!(matches!(
        channel.next().unwrap().unwrap().0,
        FromHost::Pause
    ));
    assert!(channel.next().unwrap().is_none());
}

#[test]
fn a_refused_device_is_an_error() {
    let (mut channel, mut host) = pair();
    let refused = FromHost::DeviceOpened {
        id: 1,
        path: "/dev/dri/card0".into(),
        error: Some("not an allowed card".into()),
    };
    host_says(&mut host, &refused, None);
    let err = channel
        .open_device(Path::new("/dev/dri/card0"))
        .unwrap_err();
    assert!(err.to_string().contains("not an allowed card"), "{err}");
}

#[test]
fn a_host_that_is_gone_is_an_error() {
    let (mut channel, host) = pair();
    drop(host);
    assert!(channel.open_device(Path::new("/dev/dri/card0")).is_err());
}

#[test]
fn a_snapshot_of_a_build_before_the_settings_reads() {
    let old = serde_json::json!({
        "windows": [], "wm": {}, "layer_effects": [], "xkb_layout": 1,
        "pointer": [3.0, 4.0], "outputs_off": ["DP-1"],
    });
    let read: Snapshot = serde_json::from_value(old).unwrap();
    assert_eq!(read.settings, EngineSettings::default());
    assert_eq!(read.outputs_off, ["DP-1"]);
    assert!(read.shell.contains_key("wm"));
}
