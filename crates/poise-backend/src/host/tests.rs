//! Frames over the control socket, and what a snapshot holds.

use std::os::fd::AsRawFd;
use std::path::Path;

use poise_host::control::{MAX_FRAME, PROTOCOL};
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

/// Nothing wakes the loop for what is already read, so it must be where the loop looks.
#[test]
fn a_question_right_after_a_device_is_not_left_lying() {
    for error in [None, Some("no such device".to_owned())] {
        let (mut channel, mut host) = pair();
        let opened = FromHost::DeviceOpened {
            id: 1,
            path: "/dev/input/event3".into(),
            error: error.clone(),
        };
        let file = std::fs::File::open("/dev/zero").unwrap().into();
        let fds = (error.is_none()).then(|| HeldFd::new(file, &FdCount::default()));
        // In one write, as a busy host does it.
        host.send_frame(
            &serde_json::to_vec(&opened).unwrap(),
            fds.into_iter().collect(),
        );
        host_says(&mut host, &FromHost::Ping { id: 5 }, None);
        let got = channel.open_device(Path::new("/dev/input/event3"));
        assert_eq!(got.is_ok(), error.is_none());
        assert!(matches!(
            channel.waiting.pop_front(),
            Some((FromHost::Ping { id: 5 }, _))
        ));
        assert!(channel.waiting.is_empty());
    }
}

/// The host may still get the device from logind: it must not keep it open for nobody.
#[test]
fn a_device_that_does_not_come_is_given_back() {
    let (mut channel, mut host) = pair();
    let path = Path::new("/dev/input/event3");
    let err = channel.open_device_within(path, Duration::from_millis(20));
    assert!(err.is_err());
    // It comes after all: nobody waits for it.
    let late = FromHost::DeviceOpened {
        id: 1,
        path: "/dev/input/event3".into(),
        error: None,
    };
    host_says(&mut host, &late, Some("/dev/zero"));
    assert_eq!(channel.flush(), Link::Open);
    host.read();
    let mut said = Vec::new();
    while let Some(frame) = host.next_frame(MAX_FRAME).unwrap() {
        said.push(serde_json::from_slice::<FromPoise>(&frame).unwrap());
    }
    assert!(matches!(
        &said[..],
        [FromPoise::OpenDevice { id: 1, .. }, FromPoise::CloseDevice { path, gone: false }]
            if path == "/dev/input/event3"
    ));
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

/// A resume on a loaded computer must not cost HDR; HDR that makes Poise hang must go off.
#[test]
fn a_first_hang_after_hdr_worked_does_not_turn_it_off() {
    let welcome = |generation, ended: Ended, bad_ends, proven| {
        serde_json::from_value::<Welcome>(serde_json::json!({
            "protocol": PROTOCOL, "generation": generation, "ended": ended,
            "after_switch": ended == Ended::Asked, "bad_ends": bad_ends,
            "wayland_display": "w", "serial": 1, "uptime_ms": 1,
            "snapshot": {"hdr_proven": proven},
        }))
        .unwrap()
    };
    let suspect = |g, ended, bad, proven| hdr_is_suspect(&welcome(g, ended, bad, proven));
    assert!(!suspect(2, Ended::Hung, 1, true));
    assert!(suspect(2, Ended::Hung, 1, false), "HDR had just come on");
    assert!(suspect(3, Ended::Hung, 2, true), "again");
    assert!(suspect(2, Ended::Crashed, 1, true));
    assert!(suspect(2, Ended::Unknown, 0, true), "an older host");
    assert!(!suspect(2, Ended::Asked, 0, false));
    assert!(!suspect(1, Ended::Unknown, 0, false));
}
