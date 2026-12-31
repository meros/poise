//! What a client is told about the graphics card, on a card that can show its buffers directly.
//!
//! NVIDIA's EGL library before egl-wayland2 1.0.3 crashes the client when the default feedback has
//! a tranche for another device number than the main one (docs/internals/QUIRKS.md).

use std::os::unix::net::UnixStream;

use poise_harness::HeadlessCompositor;
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::{
    Event, TrancheFlags, ZwpLinuxDmabufFeedbackV1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;

#[derive(Default)]
struct Client {
    dmabuf: Option<ZwpLinuxDmabufV1>,
    main_device: Option<Vec<u8>>,
    /// The tranche whose events come now.
    target: Vec<u8>,
    flags: Option<TrancheFlags>,
    /// The device and the flags of each tranche.
    tranches: Vec<(Vec<u8>, TrancheFlags)>,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "zwp_linux_dmabuf_v1"
        {
            state.dmabuf = Some(registry.bind(name, 4, qh, ()));
        }
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for Client {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Event::MainDevice { device } => state.main_device = Some(device),
            Event::TrancheTargetDevice { device } => state.target = device,
            Event::TrancheFlags {
                flags: WEnum::Value(flags),
            } => state.flags = Some(flags),
            Event::TrancheDone => {
                let flags = state.flags.take().expect("flags before the tranche's end");
                state
                    .tranches
                    .push((std::mem::take(&mut state.target), flags));
            }
            Event::Done => state.done = true,
            _ => {}
        }
    }
}

delegate_noop!(Client: ignore ZwpLinuxDmabufV1);

#[test]
fn the_default_feedback_names_one_device() {
    // As a render node has it: 226:128.
    let device = libc::makedev(226, 128);
    let comp = HeadlessCompositor::start_with_scanout_device(device);
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();
    let dmabuf = client.dmabuf.as_ref().expect("zwp_linux_dmabuf_v1");
    let _feedback = dmabuf.get_default_feedback(&qh, ());
    queue.roundtrip(&mut client).unwrap();

    assert!(client.done, "the feedback is whole");
    let device = device.to_ne_bytes().to_vec();
    assert_eq!(client.main_device.as_ref(), Some(&device));
    // What can be shown directly comes first, so that clients take it.
    assert_eq!(
        client.tranches,
        [
            (device.clone(), TrancheFlags::Scanout),
            (device, TrancheFlags::empty())
        ]
    );
}
