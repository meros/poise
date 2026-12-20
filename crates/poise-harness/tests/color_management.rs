//! Tier 3 Wayland E2E tests for `wp-color-management-v1` (version 2).
//!
//! Connects real `wayland-client` sessions to `HeadlessCompositor` and verifies:
//! - Capability advertisement (intents, features, named primaries, v2 transfer functions, `done`)
//! - Parametric HDR10 (BT.2020 + ST 2084 PQ + mastering display + MaxCLL/MaxFALL) & Windows-scRGB
//!   image description creation, `ready2` identity, surface attachment, and double-buffered commit
//!   into `poise-scene`'s `SurfaceStore`
//! - Output color description (`wp_color_management_output_v1`) + `get_information` roundtrip
//! - Surface preferred feedback (`wp_color_management_surface_feedback_v1`) + live
//!   `image_description_changed` / `preferred_changed2` notifications when an output switches HDR!

use std::io::{Seek, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use poise_harness::HeadlessCompositor;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::WpColorManagementSurfaceV1,
    wp_color_manager_v1::{
        self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
    },
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};

#[derive(Debug, Default, Clone)]
struct CapturedInfo {
    primaries: Option<[i32; 8]>,
    primaries_named: Option<Primaries>,
    tf_named: Option<TransferFunction>,
    tf_power: Option<u32>,
    luminances: Option<(u32, u32, u32)>,
    target_primaries: Option<[i32; 8]>,
    target_luminance: Option<(u32, u32)>,
    target_max_cll: Option<u32>,
    target_max_fall: Option<u32>,
    done: bool,
}

#[derive(Default)]
struct ColorClientState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    color_manager: Option<WpColorManagerV1>,

    supported_intents: Vec<RenderIntent>,
    supported_features: Vec<Feature>,
    supported_tfs: Vec<TransferFunction>,
    supported_primaries: Vec<Primaries>,
    manager_done: bool,

    ready_ids: Vec<u64>,
    failed_events: Vec<(u32, String)>,
    output_changed_count: u32,
    preferred_changed_ids: Vec<u64>,
    infos: Vec<CapturedInfo>,
    current_info: CapturedInfo,
}

struct ColorClient {
    queue: EventQueue<ColorClientState>,
    state: ColorClientState,
}

impl ColorClient {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect wayland socket");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = ColorClientState::default();
        queue.roundtrip(&mut state).expect("registry roundtrip");
        queue.roundtrip(&mut state).expect("manager bind roundtrip");
        Self { queue, state }
    }

    fn roundtrip(&mut self) {
        self.queue.roundtrip(&mut self.state).expect("roundtrip");
    }

    fn pump_until(
        &mut self,
        timeout: Duration,
        mut done: impl FnMut(&ColorClientState) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.roundtrip();
            if done(&self.state) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        false
    }

    fn create_committed_surface(&mut self) -> wl_surface::WlSurface {
        let qh = self.queue.handle();
        let (w, h) = (8i32, 8i32);
        let mut file = tempfile::tempfile().expect("shm tempfile");
        file.write_all(&vec![0xFFu8; (w * h * 4) as usize])
            .expect("write shm");
        file.rewind().expect("rewind");
        let pool =
            self.state
                .shm
                .as_ref()
                .expect("wl_shm")
                .create_pool(file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        let surface = self
            .state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        pool.destroy();
        self.roundtrip();
        surface
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_output" => {
                    if state.output.is_none() {
                        state.output = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                }
                "wp_color_manager_v1" => {
                    state.color_manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(ColorClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ColorClientState: ignore wl_shm::WlShm);
delegate_noop!(ColorClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ColorClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ColorClientState: ignore wl_surface::WlSurface);
delegate_noop!(ColorClientState: ignore wl_output::WlOutput);
delegate_noop!(ColorClientState: ignore WpColorManagementSurfaceV1);
delegate_noop!(ColorClientState: ignore WpImageDescriptionCreatorParamsV1);

impl Dispatch<WpColorManagerV1, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        _: &WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_manager_v1::Event::SupportedIntent { render_intent } => {
                if let Ok(i) = render_intent.into_result() {
                    state.supported_intents.push(i);
                }
            }
            wp_color_manager_v1::Event::SupportedFeature { feature } => {
                if let Ok(f) = feature.into_result() {
                    state.supported_features.push(f);
                }
            }
            wp_color_manager_v1::Event::SupportedTfNamed { tf } => {
                if let Ok(t) = tf.into_result() {
                    state.supported_tfs.push(t);
                }
            }
            wp_color_manager_v1::Event::SupportedPrimariesNamed { primaries } => {
                if let Ok(p) = primaries.into_result() {
                    state.supported_primaries.push(p);
                }
            }
            wp_color_manager_v1::Event::Done => state.manager_done = true,
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        _: &WpColorManagementOutputV1,
        event: wp_color_management_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_color_management_output_v1::Event::ImageDescriptionChanged = event {
            state.output_changed_count += 1;
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        _: &WpColorManagementSurfaceFeedbackV1,
        event: wp_color_management_surface_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_management_surface_feedback_v1::Event::PreferredChanged { identity } => {
                state.preferred_changed_ids.push(u64::from(identity));
            }
            wp_color_management_surface_feedback_v1::Event::PreferredChanged2 {
                identity_hi,
                identity_lo,
            } => {
                let id = (u64::from(identity_hi) << 32) | u64::from(identity_lo);
                state.preferred_changed_ids.push(id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_v1::Event::Ready { identity } => {
                state.ready_ids.push(u64::from(identity));
            }
            wp_image_description_v1::Event::Ready2 {
                identity_hi,
                identity_lo,
            } => {
                let id = (u64::from(identity_hi) << 32) | u64::from(identity_lo);
                state.ready_ids.push(id);
            }
            wp_image_description_v1::Event::Failed { cause, msg } => {
                state.failed_events.push((u32::from(cause), msg));
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for ColorClientState {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_info_v1::Event::Primaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => state.current_info.primaries = Some([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            wp_image_description_info_v1::Event::PrimariesNamed { primaries } => {
                state.current_info.primaries_named = primaries.into_result().ok();
            }
            wp_image_description_info_v1::Event::TfNamed { tf } => {
                state.current_info.tf_named = tf.into_result().ok();
            }
            wp_image_description_info_v1::Event::TfPower { eexp } => {
                state.current_info.tf_power = Some(eexp);
            }
            wp_image_description_info_v1::Event::Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => state.current_info.luminances = Some((min_lum, max_lum, reference_lum)),
            wp_image_description_info_v1::Event::TargetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                state.current_info.target_primaries = Some([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y])
            }
            wp_image_description_info_v1::Event::TargetLuminance { min_lum, max_lum } => {
                state.current_info.target_luminance = Some((min_lum, max_lum));
            }
            wp_image_description_info_v1::Event::TargetMaxCll { max_cll } => {
                state.current_info.target_max_cll = Some(max_cll);
            }
            wp_image_description_info_v1::Event::TargetMaxFall { max_fall } => {
                state.current_info.target_max_fall = Some(max_fall);
            }
            wp_image_description_info_v1::Event::Done => {
                state.current_info.done = true;
                let finished = std::mem::take(&mut state.current_info);
                state.infos.push(finished);
            }
            _ => {}
        }
    }
}

#[test]
fn wp_color_manager_v1_advertises_v2_capabilities_and_roundtrips_hdr10_surface() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = ColorClient::connect(&comp.wayland_socket);
    assert!(
        client.state.manager_done,
        "wp_color_manager_v1.done required"
    );

    // Verify advertised intents, features, primaries, and non-deprecated v2 TFs.
    assert!(
        client
            .state
            .supported_intents
            .contains(&RenderIntent::Perceptual)
    );
    assert!(
        client
            .state
            .supported_intents
            .contains(&RenderIntent::AbsoluteNoAdaptation)
    );
    for feat in [
        Feature::Parametric,
        Feature::SetPrimaries,
        Feature::SetTfPower,
        Feature::SetLuminances,
        Feature::SetMasteringDisplayPrimaries,
        Feature::ExtendedTargetVolume,
        Feature::WindowsScrgb,
    ] {
        assert!(
            client.state.supported_features.contains(&feat),
            "missing feature {feat:?}"
        );
    }
    assert!(
        client
            .state
            .supported_tfs
            .contains(&TransferFunction::St2084Pq)
    );
    assert!(client.state.supported_tfs.contains(&TransferFunction::Hlg));
    assert!(
        client
            .state
            .supported_tfs
            .contains(&TransferFunction::ExtLinear)
    );
    assert!(
        client
            .state
            .supported_tfs
            .contains(&TransferFunction::CompoundPower24)
    );
    // v2 spec forbids advertising deprecated sRGB/ext_sRGB TFs on version 2.
    assert!(!client.state.supported_tfs.contains(&TransferFunction::Srgb));
    assert!(
        !client
            .state
            .supported_tfs
            .contains(&TransferFunction::ExtSrgb)
    );
    assert!(client.state.supported_primaries.contains(&Primaries::Srgb));
    assert!(
        client
            .state
            .supported_primaries
            .contains(&Primaries::DisplayP3)
    );
    assert!(
        client
            .state
            .supported_primaries
            .contains(&Primaries::Bt2020)
    );

    let mgr = client.state.color_manager.clone().expect("color manager");
    let surface = client.create_committed_surface();
    let qh = client.queue.handle();

    // 1. Create parametric HDR10 BT.2020 + ST 2084 PQ image description.
    let creator = mgr.create_parametric_creator(&qh, ());
    creator.set_primaries_named(Primaries::Bt2020);
    creator.set_tf_named(TransferFunction::St2084Pq);
    creator.set_mastering_display_primaries(
        708_000, 292_000, 170_000, 797_000, 131_000, 46_000, 312_700, 329_000,
    );
    creator.set_mastering_luminance(50, 1000); // 0.005 .. 1000 cd/m²
    creator.set_max_cll(1000);
    creator.set_max_fall(400);
    let hdr_desc = creator.create(&qh, ());
    client.roundtrip();
    assert!(
        client.state.failed_events.is_empty(),
        "unexpected failed events: {:?}",
        client.state.failed_events
    );
    assert_eq!(client.state.ready_ids.len(), 1);
    assert!(client.state.ready_ids[0] > 0);

    // Attach to surface and commit -> verify compositor scene graph receives exact ColorDescription.
    let cm_surf = mgr.get_surface(&surface, &qh, ());
    cm_surf.set_image_description(&hdr_desc, RenderIntent::Perceptual);
    hdr_desc.destroy();
    surface.commit();
    client.roundtrip();

    let color_state: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_color")).expect("inspect color");
    let surfaces = color_state["surfaces"].as_array().expect("surfaces array");
    let hdr_entry = surfaces
        .iter()
        .find(|s| s["has_explicit_description"] == true)
        .expect("committed HDR surface in scene graph");
    assert_eq!(hdr_entry["color_description"]["transfer"], "st2084_pq");
    assert_eq!(
        hdr_entry["color_description"]["primaries"]["Named"],
        "bt2020"
    );
    assert_eq!(
        hdr_entry["color_description"]["content_light_level"]["max_cll_nits"],
        1000
    );
    assert_eq!(
        hdr_entry["color_description"]["content_light_level"]["max_fall_nits"],
        400
    );

    // 2. Switch surface to Windows-scRGB and verify.
    let scrgb_desc = mgr.create_windows_scrgb(&qh, ());
    client.roundtrip();
    assert_eq!(client.state.ready_ids.len(), 2);
    cm_surf.set_image_description(&scrgb_desc, RenderIntent::Relative);
    scrgb_desc.destroy();
    surface.commit();
    client.roundtrip();

    let color_state2: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_color")).expect("inspect color 2");
    let scrgb_entry = color_state2["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["has_explicit_description"] == true)
        .expect("committed scRGB surface");
    assert_eq!(scrgb_entry["color_description"]["windows_scrgb"], true);
    assert_eq!(
        scrgb_entry["color_description"]["transfer"],
        "extended_linear"
    );
    assert_eq!(scrgb_entry["rendering_intent"], "relative");

    // 3. Unset image description -> reverts to default SDR sRGB.
    cm_surf.unset_image_description();
    surface.commit();
    client.roundtrip();

    let color_state3: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_color")).expect("inspect color 3");
    assert!(
        color_state3["surfaces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["has_explicit_description"] == false)
    );
}

#[test]
fn wp_color_management_output_and_surface_feedback_track_hdr_toggle() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = ColorClient::connect(&comp.wayland_socket);
    let mgr = client.state.color_manager.clone().expect("color manager");
    let wl_out = client.state.output.clone().expect("wl_output");
    let surface = client.create_committed_surface();
    let qh = client.queue.handle();

    let cm_out = mgr.get_output(&wl_out, &qh, ());
    let cm_fb = mgr.get_surface_feedback(&surface, &qh, ());

    // Query initial SDR output image description + info.
    let out_desc = cm_out.get_image_description(&qh, ());
    let _out_info = out_desc.get_information(&qh, ());
    let pref_desc = cm_fb.get_preferred_parametric(&qh, ());
    let _pref_info = pref_desc.get_information(&qh, ());
    assert!(
        client.pump_until(Duration::from_secs(2), |s| s.infos.len() >= 2),
        "expected output + preferred info, got {}",
        client.state.infos.len()
    );
    let initial_out = &client.state.infos[0];
    assert!(initial_out.done);
    assert_eq!(initial_out.primaries_named, Some(Primaries::Srgb));
    assert_eq!(
        initial_out.tf_named,
        Some(TransferFunction::CompoundPower24)
    );
    assert!(initial_out.primaries.is_some());
    assert!(initial_out.luminances.is_some());
    assert!(initial_out.target_primaries.is_some());
    assert!(initial_out.target_luminance.is_some());

    // Toggle output into HDR10 1000 nits over IPC -> clients must receive change notifications!
    let reply = comp.run_command("poise_set_output_hdr * on 1000");
    assert!(reply.contains("\"success\":true"), "{reply}");

    assert!(
        client.pump_until(Duration::from_secs(2), |s| {
            s.output_changed_count >= 1 && !s.preferred_changed_ids.is_empty()
        }),
        "output & surface feedback must receive HDR change notifications"
    );

    // Re-query output image description and verify HDR10 BT.2020 + ST 2084 PQ info!
    let hdr_out_desc = cm_out.get_image_description(&qh, ());
    let _hdr_info = hdr_out_desc.get_information(&qh, ());
    assert!(
        client.pump_until(Duration::from_secs(2), |s| s.infos.len() >= 3),
        "expected HDR output info"
    );

    let hdr_info = client.state.infos.last().expect("HDR output info");
    assert!(hdr_info.done);
    assert_eq!(hdr_info.primaries_named, Some(Primaries::Bt2020));
    assert_eq!(hdr_info.tf_named, Some(TransferFunction::St2084Pq));
    assert_eq!(hdr_info.target_luminance, Some((50, 1000)));
    assert_eq!(hdr_info.target_max_cll, Some(1000));
}
