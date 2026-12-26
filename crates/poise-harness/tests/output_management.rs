//! Tier 3: `zwlr_output_manager_v1`, `zxdg_output_manager_v1`, `zwlr_gamma_control_v1`, Sway
//! `output` commands, virtual hotplug and lid-switch bindings against a real headless Poise.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use poise_harness::wait;
use poise_ipc::IpcOutput;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

#[derive(Debug, Clone, Default)]
struct Head {
    proxy: Option<ZwlrOutputHeadV1>,
    name: String,
    make: String,
    enabled: bool,
    modes: Vec<ObjectId>,
    current_mode: Option<ObjectId>,
    position: (i32, i32),
    scale: f64,
    transform: Option<wl_output::Transform>,
    finished: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Mode {
    size: (i32, i32),
    refresh: i32,
    preferred: bool,
}

/// `(name, enabled, position)` of a head when a `done` came.
type HeadAtDone = (String, bool, (i32, i32));

/// `(logical_position, logical_size)` from `zxdg_output_v1`.
type XdgGeometry = ((i32, i32), (i32, i32));

#[derive(Default)]
struct St {
    manager: Option<ZwlrOutputManagerV1>,
    xdg_mgr: Option<ZxdgOutputManagerV1>,
    gamma_mgr: Option<ZwlrGammaControlManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: HashMap<ObjectId, String>,
    /// Refresh of the current `wl_output.mode`, in mHz.
    output_refresh: HashMap<ObjectId, i32>,
    heads: HashMap<ObjectId, Head>,
    modes: HashMap<ObjectId, (Mode, ZwlrOutputModeV1)>,
    serial: Option<u32>,
    done_count: usize,
    /// Serial of every `done`, with the enabled heads and their positions at that moment.
    dones: Vec<(u32, Vec<HeadAtDone>)>,
    config_result: HashMap<ObjectId, &'static str>,
    /// The newest serial when the result came.
    serial_at_result: HashMap<ObjectId, Option<u32>>,
    xdg_logical: HashMap<ObjectId, XdgGeometry>,
    gamma_size: HashMap<ObjectId, u32>,
    gamma_failed: HashMap<ObjectId, bool>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for St {
    fn event(
        st: &mut Self,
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
                "zwlr_output_manager_v1" => {
                    st.manager = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    st.xdg_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwlr_gamma_control_manager_v1" => {
                    st.gamma_mgr = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => {
                    st.outputs.push(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for St {
    fn event(
        st: &mut Self,
        o: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Name { name } => {
                st.output_names.insert(o.id(), name);
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                refresh,
                ..
            } if flags.contains(wl_output::Mode::Current) => {
                st.output_refresh.insert(o.id(), refresh);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                st.heads.insert(
                    head.id(),
                    Head {
                        proxy: Some(head),
                        ..Head::default()
                    },
                );
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                st.serial = Some(serial);
                st.done_count += 1;
                let mut heads: Vec<HeadAtDone> = st
                    .heads
                    .values()
                    .filter(|h| !h.finished)
                    .map(|h| (h.name.clone(), h.enabled, h.position))
                    .collect();
                heads.sort();
                st.dones.push((serial, heads));
            }
            _ => {}
        }
    }

    event_created_child!(St, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for St {
    fn event(
        st: &mut Self,
        head: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let h = st.heads.entry(head.id()).or_default();
        match event {
            zwlr_output_head_v1::Event::Name { name } => h.name = name,
            zwlr_output_head_v1::Event::Make { make } => h.make = make,
            zwlr_output_head_v1::Event::Mode { mode } => {
                h.modes.push(mode.id());
                st.modes.insert(mode.id(), (Mode::default(), mode));
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => h.enabled = enabled != 0,
            zwlr_output_head_v1::Event::CurrentMode { mode } => h.current_mode = Some(mode.id()),
            zwlr_output_head_v1::Event::Position { x, y } => h.position = (x, y),
            zwlr_output_head_v1::Event::Scale { scale } => h.scale = scale,
            zwlr_output_head_v1::Event::Transform { transform } => {
                h.transform = transform.into_result().ok();
            }
            zwlr_output_head_v1::Event::Finished => h.finished = true,
            _ => {}
        }
    }

    event_created_child!(St, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for St {
    fn event(
        st: &mut Self,
        mode: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((m, _)) = st.modes.get_mut(&mode.id()) else {
            return;
        };
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => m.size = (width, height),
            zwlr_output_mode_v1::Event::Refresh { refresh } => m.refresh = refresh,
            zwlr_output_mode_v1::Event::Preferred => m.preferred = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for St {
    fn event(
        st: &mut Self,
        cfg: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let r = match event {
            zwlr_output_configuration_v1::Event::Succeeded => "succeeded",
            zwlr_output_configuration_v1::Event::Failed => "failed",
            zwlr_output_configuration_v1::Event::Cancelled => "cancelled",
            _ => return,
        };
        st.config_result.insert(cfg.id(), r);
        st.serial_at_result.insert(cfg.id(), st.serial);
    }
}

delegate_noop!(St: ignore ZwlrOutputConfigurationHeadV1);
delegate_noop!(St: ignore ZxdgOutputManagerV1);
delegate_noop!(St: ignore ZwlrGammaControlManagerV1);

impl Dispatch<ZxdgOutputV1, ObjectId> for St {
    fn event(
        st: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        wl_output_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let e = st.xdg_logical.entry(wl_output_id.clone()).or_default();
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => e.0 = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => e.1 = (width, height),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, ()> for St {
    fn event(
        st: &mut Self,
        ctl: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => {
                st.gamma_size.insert(ctl.id(), size);
            }
            zwlr_gamma_control_v1::Event::Failed => {
                st.gamma_failed.insert(ctl.id(), true);
            }
            _ => {}
        }
    }
}

struct Client {
    _conn: Connection,
    queue: EventQueue<St>,
    st: St,
}

impl Client {
    fn connect(comp: &HeadlessCompositor) -> Self {
        let stream = UnixStream::connect(&comp.wayland_socket).expect("connect wayland");
        let conn = Connection::from_socket(stream).expect("connection");
        let mut queue = conn.new_event_queue::<St>();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut st = St::default();
        queue.roundtrip(&mut st).expect("registry roundtrip");
        queue.roundtrip(&mut st).expect("heads roundtrip");
        Self {
            _conn: conn,
            queue,
            st,
        }
    }

    fn roundtrip(&mut self) {
        self.queue.roundtrip(&mut self.st).expect("roundtrip");
    }

    /// Pump until `cond` holds (the compositor answers apply/test on its next loop turn).
    fn pump_until(&mut self, what: &str, mut cond: impl FnMut(&St) -> bool) {
        let mut patience = wait::Patience::new();
        while !cond(&self.st) {
            assert!(!patience.exhausted(), "timed out waiting for {what}");
            self.roundtrip();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn head(&self, name: &str) -> Head {
        self.st
            .heads
            .values()
            .find(|h| h.name == name && !h.finished)
            .cloned()
            .unwrap_or_else(|| panic!("no head {name}"))
    }

    fn mode_of(&self, id: &ObjectId) -> Mode {
        self.st.modes[id].0
    }

    /// Build a configuration enabling `name` with `setup`, run apply/test, return the result.
    fn configure(
        &mut self,
        serial: u32,
        test_only: bool,
        build: impl FnOnce(&ZwlrOutputConfigurationV1, &QueueHandle<St>, &St),
    ) -> &'static str {
        let qh = self.queue.handle();
        let cfg = self
            .st
            .manager
            .as_ref()
            .expect("zwlr_output_manager_v1 advertised")
            .create_configuration(serial, &qh, ());
        build(&cfg, &qh, &self.st);
        if test_only {
            cfg.test();
        } else {
            cfg.apply();
        }
        let id = cfg.id();
        self.pump_until("configuration result", |st| {
            st.config_result.contains_key(&id)
        });
        let r = self.st.config_result[&id];
        cfg.destroy();
        r
    }
}

fn wait_outputs(
    comp: &HeadlessCompositor,
    what: &str,
    cond: impl Fn(&[IpcOutput]) -> bool,
) -> Vec<IpcOutput> {
    let mut patience = wait::Patience::new();
    loop {
        let outs = comp.get_outputs();
        if cond(&outs) {
            return outs;
        }
        assert!(
            !patience.exhausted(),
            "timed out waiting for {what}: {outs:#?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn output<'a>(outs: &'a [IpcOutput], name: &str) -> &'a IpcOutput {
    outs.iter()
        .find(|o| o.name == name)
        .unwrap_or_else(|| panic!("no output {name}"))
}

fn ws_output(comp: &HeadlessCompositor, ws: &str) -> String {
    comp.get_workspaces()
        .into_iter()
        .find(|w| w.name == ws)
        .map(|w| w.output)
        .unwrap_or_default()
}

fn wait_ws_output(comp: &HeadlessCompositor, ws: &str, expect: &str) {
    let mut patience = wait::Patience::new();
    while ws_output(comp, ws) != expect {
        assert!(
            !patience.exhausted(),
            "workspace {ws} not on {expect}: {:?}",
            comp.get_workspaces()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn wlr_output_management_reports_heads_and_applies_test_and_apply() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = Client::connect(&comp);

    let head = c.head("HEADLESS-1");
    assert!(head.enabled);
    assert_eq!(head.make, "Poise");
    assert_eq!(head.scale, 1.0);
    let cur = c.mode_of(head.current_mode.as_ref().expect("current mode"));
    assert_eq!(cur.size, (1280, 720));
    assert_eq!(cur.refresh, 60_000);

    // xdg-output reports the logical geometry.
    let qh = c.queue.handle();
    let wl_out = c.st.outputs[0].clone();
    let _xdg =
        c.st.xdg_mgr
            .as_ref()
            .expect("zxdg_output_manager_v1 advertised")
            .get_xdg_output(&wl_out, &qh, wl_out.id());
    c.roundtrip();
    assert_eq!(c.st.xdg_logical[&wl_out.id()].1, (1280, 720));

    // test: succeeds but changes nothing.
    let proxy = head.proxy.clone().unwrap();
    let serial = c.st.serial.unwrap();
    let r = c.configure(serial, true, |cfg, qh, _| {
        let h = cfg.enable_head(&proxy, qh, ());
        h.set_scale(2.0);
        h.set_position(100, 50);
    });
    assert_eq!(r, "succeeded");
    assert_eq!(output(&comp.get_outputs(), "HEADLESS-1").scale, 1.0);

    // apply: scale + position.
    let r = c.configure(serial, false, |cfg, qh, _| {
        let h = cfg.enable_head(&proxy, qh, ());
        h.set_scale(2.0);
        h.set_position(100, 50);
    });
    assert_eq!(r, "succeeded");
    c.pump_until("head scale update", |st| {
        st.heads
            .values()
            .any(|h| h.name == "HEADLESS-1" && h.scale == 2.0)
    });
    let head = c.head("HEADLESS-1");
    assert_eq!(head.position, (100, 50));
    assert!(
        c.st.serial.unwrap() != serial,
        "serial must change after apply"
    );
    let outs = comp.get_outputs();
    let o = output(&outs, "HEADLESS-1");
    assert_eq!(o.scale, 2.0);
    assert_eq!(
        (o.rect.x, o.rect.y, o.rect.width, o.rect.height),
        (100, 50, 640, 360)
    );
    assert_eq!((o.current_mode.width, o.current_mode.height), (1280, 720));
    c.pump_until("xdg-output size", |st| {
        st.xdg_logical[&wl_out.id()].1 == (640, 360)
    });

    // A configuration created against the old serial is cancelled.
    let r = c.configure(serial, false, |cfg, qh, _| {
        cfg.enable_head(&proxy, qh, ());
    });
    assert_eq!(r, "cancelled");

    // Transform 90 and a custom mode in one apply.
    let serial = c.st.serial.unwrap();
    let r = c.configure(serial, false, |cfg, qh, _| {
        let h = cfg.enable_head(&proxy, qh, ());
        h.set_transform(wl_output::Transform::_90);
        h.set_custom_mode(1920, 1080, 0);
    });
    assert_eq!(r, "succeeded");
    let outs = wait_outputs(&comp, "rotated output", |o| {
        // `get_outputs` counts with the clock, the protocol against it, as on sway.
        output(o, "HEADLESS-1").transform == "270"
    });
    let o = output(&outs, "HEADLESS-1");
    assert_eq!((o.rect.width, o.rect.height), (540, 960));
    assert_eq!((o.current_mode.width, o.current_mode.height), (1920, 1080));
    c.pump_until("custom mode as current", |st| {
        st.heads.values().any(|h| {
            h.name == "HEADLESS-1"
                && h.current_mode
                    .as_ref()
                    .is_some_and(|m| st.modes[m].0.size == (1920, 1080))
                && h.transform == Some(wl_output::Transform::_90)
        })
    });

    // Disabling the only output is refused.
    let serial = c.st.serial.unwrap();
    let r = c.configure(serial, false, |cfg, _, _| cfg.disable_head(&proxy));
    assert_eq!(r, "failed");
    assert!(output(&comp.get_outputs(), "HEADLESS-1").active);
}

/// A mode of the same size at another refresh rate: the layout does not change, the reports do.
#[test]
fn a_refresh_only_mode_change_reaches_every_report() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = Client::connect(&comp);
    let proxy = c.head("HEADLESS-1").proxy.expect("head proxy");
    let wl_out = c.st.outputs[0].id();

    let agree = |c: &mut Client, mhz: i32| {
        c.pump_until("the refresh rate in wl_output and the head", |st| {
            st.output_refresh.get(&wl_out) == Some(&mhz)
                && st.heads.values().any(|h| {
                    h.name == "HEADLESS-1"
                        && h.current_mode
                            .as_ref()
                            .is_some_and(|m| st.modes[m].0.refresh == mhz)
                })
        });
        let outs = comp.get_outputs();
        let mode = &output(&outs, "HEADLESS-1").current_mode;
        assert_eq!((mode.width, mode.height, mode.refresh), (1280, 720, mhz));
    };
    agree(&mut c, 60_000);

    // By a client, and back again by a sway command.
    let serial = c.st.serial.expect("serial");
    let r = c.configure(serial, false, |cfg, qh, _| {
        let h = cfg.enable_head(&proxy, qh, ());
        h.set_custom_mode(1280, 720, 120_000);
    });
    assert_eq!(r, "succeeded");
    agree(&mut c, 120_000);

    comp.run_command("output HEADLESS-1 mode 1280x720@60Hz");
    agree(&mut c, 60_000);
}

#[test]
fn hotplug_disable_and_lid_switch_migrate_workspaces_and_back() {
    let mut config = poise_config::sway::parse_sway_config(
        "bindswitch --reload --locked lid:on output HEADLESS-1 disable\n\
         bindswitch --reload --locked lid:off output HEADLESS-1 enable\n",
    );
    config.appearance.animate_layout = false;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut c = Client::connect(&comp);

    // Plug an external monitor: it is placed right of the panel and gets workspace 2.
    let reply = comp.run_command("poise_add_virtual_output DP-1 1920 1080");
    assert!(reply.contains("true"), "{reply}");
    let outs = wait_outputs(&comp, "DP-1 plugged", |o| {
        o.iter().any(|x| x.name == "DP-1")
    });
    let dp = output(&outs, "DP-1");
    assert_eq!((dp.rect.x, dp.rect.y), (1280, 0));
    assert_eq!(dp.current_workspace.as_deref(), Some("2"));
    c.pump_until("DP-1 head", |st| {
        st.heads.values().any(|h| h.name == "DP-1" && h.enabled)
    });

    // Lid closes: the panel is disabled, its workspace moves to DP-1, DP-1 moves to x=0.
    comp.run_command("poise_switch lid:on");
    let outs = wait_outputs(&comp, "panel disabled", |o| !output(o, "HEADLESS-1").active);
    let dp = output(&outs, "DP-1");
    assert_eq!((dp.rect.x, dp.rect.y), (0, 0));
    assert!(dp.focused);
    wait_ws_output(&comp, "1", "DP-1");
    c.pump_until("panel head disabled", |st| {
        st.heads
            .values()
            .any(|h| h.name == "HEADLESS-1" && !h.enabled)
    });

    // Sway reload keeps the lid state.
    comp.run_command("reload");
    std::thread::sleep(Duration::from_millis(100));
    assert!(!output(&comp.get_outputs(), "HEADLESS-1").active);

    // Lid opens: the panel comes back and workspace 1 returns to it.
    comp.run_command("poise_switch lid:off");
    wait_outputs(&comp, "panel enabled", |o| output(o, "HEADLESS-1").active);
    wait_ws_output(&comp, "1", "HEADLESS-1");
    assert_eq!(ws_output(&comp, "2"), "DP-1");

    // IPC: disabling the last enabled output is refused.
    comp.run_command("output HEADLESS-1 disable");
    wait_outputs(&comp, "panel disabled via IPC", |o| {
        !output(o, "HEADLESS-1").active
    });
    comp.run_command("output DP-1 disable");
    std::thread::sleep(Duration::from_millis(100));
    assert!(output(&comp.get_outputs(), "DP-1").active);
    comp.run_command("output HEADLESS-1 enable");
    wait_outputs(&comp, "panel back", |o| output(o, "HEADLESS-1").active);

    // IPC mode/scale/pos.
    comp.run_command("output DP-1 mode 1280x1024@60Hz scale 1.25 pos 2000 100");
    let outs = wait_outputs(&comp, "DP-1 reconfigured", |o| {
        output(o, "DP-1").scale == 1.25
    });
    let dp = output(&outs, "DP-1");
    assert_eq!((dp.rect.x, dp.rect.y), (2000, 100));
    assert_eq!(
        (dp.current_mode.width, dp.current_mode.height),
        (1280, 1024)
    );

    // Unplug DP-1: workspace 2 moves to the panel; replug: it goes back.
    comp.run_command("poise_remove_virtual_output DP-1");
    wait_ws_output(&comp, "2", "HEADLESS-1");
    c.pump_until("DP-1 head finished", |st| {
        st.heads.values().any(|h| h.name == "DP-1" && h.finished)
    });
    comp.run_command("poise_add_virtual_output DP-1 1920 1080");
    wait_ws_output(&comp, "2", "DP-1");
    let outs = comp.get_outputs();
    assert_eq!(
        output(&outs, "DP-1").current_workspace.as_deref(),
        Some("2")
    );
    assert_eq!(
        output(&outs, "HEADLESS-1").current_workspace.as_deref(),
        Some("1")
    );
}

fn ok(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(reply.contains("true"), "{command}: {reply}");
}

fn size(outs: &[IpcOutput], name: &str) -> (u32, u32) {
    let mode = &output(outs, name).current_mode;
    (mode.width as u32, mode.height as u32)
}

#[test]
fn workspaces_return_to_the_monitor_on_another_port() {
    let comp = HeadlessCompositor::start(1280, 720);
    ok(&comp, "poise_add_virtual_output DP-1 1920 1080 S1");
    ok(&comp, "poise_add_virtual_output DP-2 1920 1080 S2");
    wait_ws_output(&comp, "2", "DP-1");
    wait_ws_output(&comp, "3", "DP-2");
    ok(&comp, "poise_remove_virtual_output DP-1");
    ok(&comp, "poise_remove_virtual_output DP-2");
    wait_ws_output(&comp, "2", "HEADLESS-1");
    wait_ws_output(&comp, "3", "HEADLESS-1");
    // The dock gave the first one the port of the second, and that one a new port.
    ok(&comp, "poise_add_virtual_output DP-2 1920 1080 S1");
    ok(&comp, "poise_add_virtual_output DP-5 1920 1080 S2");
    wait_ws_output(&comp, "3", "DP-5");
    assert_eq!(ws_output(&comp, "2"), "DP-2");
    assert_eq!(ws_output(&comp, "1"), "HEADLESS-1");
}

#[test]
fn a_workspace_assigned_to_a_monitor_goes_there_when_it_comes() {
    let config = poise_config::sway::parse_sway_config(
        "workspace 7 output \"Poise Virtual S1\"\nworkspace 8 output DP-9\n",
    );
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    ok(&comp, "poise_add_virtual_output DP-1 1920 1080 S1");
    wait_ws_output(&comp, "7", "DP-1");
    ok(&comp, "poise_add_virtual_output DP-9 1920 1080 S9");
    wait_ws_output(&comp, "8", "DP-9");
}

#[test]
fn another_monitor_on_a_connected_port_is_read_again() {
    let comp = HeadlessCompositor::start(1280, 720);
    ok(&comp, "poise_add_virtual_output DP-1 3840 2160 S1");
    wait_ws_output(&comp, "2", "DP-1");
    let id = |outs: &[IpcOutput]| output(outs, "DP-1").serial.clone();
    assert_eq!(id(&comp.get_outputs()), "S1");

    // Never disconnected: another monitor, with other modes.
    ok(&comp, "poise_test_monitor DP-1 S2 1920x1080 1280x720");
    let outs = wait_outputs(&comp, "the new monitor", |o| {
        o.iter().any(|x| x.name == "DP-1" && x.serial == "S2")
    });
    assert_eq!(size(&outs, "DP-1"), (1920, 1080));
    assert_eq!(output(&outs, "DP-1").modes.len(), 2);

    // The same monitor through a faster link: it gets its best mode, and its workspace stays.
    let workspace = output(&outs, "DP-1").current_workspace.clone();
    ok(
        &comp,
        "poise_test_monitor DP-1 S2 2560x1440 1920x1080 1280x720",
    );
    let outs = wait_outputs(&comp, "the best mode", |o| size(o, "DP-1") == (2560, 1440));
    assert_eq!(output(&outs, "DP-1").current_workspace, workspace);

    // The first monitor on another port still has its workspace.
    ok(&comp, "poise_add_virtual_output DP-4 3840 2160 S1");
    wait_ws_output(&comp, "2", "DP-4");
}

#[test]
fn a_refused_mode_falls_back_and_the_other_screens_stay_lit() {
    let comp = HeadlessCompositor::start(1280, 720);
    ok(&comp, "poise_add_virtual_output DP-1 1024 768 S1");
    ok(&comp, "poise_test_refuse_modes DP-1 1920x1080");
    ok(
        &comp,
        "poise_test_monitor DP-1 S2 3840x2160@60 2560x1440@60 1920x1080@60 1280x720@60",
    );
    ok(&comp, "poise_add_virtual_output DP-2 1280 720 S3");
    let outs = wait_outputs(&comp, "a lower mode", |o| {
        o.iter().any(|x| x.name == "DP-2") && size(o, "DP-1") == (1920, 1080)
    });
    assert!(outs.iter().all(|o| o.active && o.power), "{outs:#?}");
    // The one beside it stands where the chosen mode ends, not the wanted one.
    let (left, right) = (output(&outs, "DP-1").rect, output(&outs, "DP-2").rect);
    assert_eq!(right.x, left.x + left.width);

    // Asked for by name, it is refused, and the screen keeps what works.
    comp.run_command("output DP-1 mode 3840x2160");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(size(&comp.get_outputs(), "DP-1"), (1920, 1080));
    // Another command for the output still works.
    comp.run_command("output DP-1 scale 1.5");
    let outs = wait_outputs(&comp, "scale", |o| output(o, "DP-1").scale == 1.5);
    assert_eq!(size(&outs, "DP-1"), (1920, 1080));

    // Nothing at all works: the others are not touched.
    ok(&comp, "poise_test_refuse_modes DP-1 1x1");
    ok(
        &comp,
        "poise_test_monitor DP-1 S4 3840x2160@60 2560x1440@60",
    );
    let outs = wait_outputs(&comp, "the new monitor", |o| {
        o.iter().any(|x| x.serial == "S4")
    });
    for name in ["HEADLESS-1", "DP-2"] {
        let other = output(&outs, name);
        assert!(other.active && other.power, "{other:#?}");
        assert_eq!(
            (other.current_mode.width, other.current_mode.height),
            (1280, 720)
        );
    }
}

/// The `done` events since the last call, once `cond` holds and nothing more is on its way.
fn dones_after(
    c: &mut Client,
    what: &str,
    cond: impl FnMut(&St) -> bool,
) -> Vec<(u32, Vec<HeadAtDone>)> {
    c.pump_until(what, cond);
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(20));
        c.roundtrip();
    }
    std::mem::take(&mut c.st.dones)
}

/// One logical change is one `done` with one serial, and it describes the finished layout: a
/// client that answers a half-way `done` is cancelled by the next one.
#[test]
fn one_output_change_is_one_done() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = Client::connect(&comp);
    // The config is applied on the first dispatch.
    dones_after(&mut c, "the first done", |st| st.serial.is_some());
    let at = |name: &str, x: i32, y: i32| (name.to_string(), true, (x, y));

    // Hotplug: the new head is announced lit and placed.
    comp.run_command("poise_add_virtual_output DP-1 1920 1080");
    let dones = dones_after(&mut c, "DP-1 lit", |st| {
        st.heads.values().any(|h| h.name == "DP-1" && h.enabled)
    });
    assert_eq!(dones.len(), 1, "hotplug: {dones:?}");
    assert_eq!(
        dones[0].1,
        [at("DP-1", 1280, 0), at("HEADLESS-1", 0, 0)],
        "hotplug"
    );

    // An apply on that serial moves both outputs.
    let dp = c.head("DP-1").proxy.expect("DP-1 proxy");
    let panel = c.head("HEADLESS-1").proxy.expect("panel proxy");
    let hotplug_serial = dones[0].0;
    let swap = |cfg: &ZwlrOutputConfigurationV1, qh: &QueueHandle<St>, _: &St| {
        cfg.enable_head(&dp, qh, ()).set_position(0, 0);
        cfg.enable_head(&panel, qh, ()).set_position(1920, 149);
    };
    assert_eq!(c.configure(hotplug_serial, true, swap), "succeeded");
    assert_eq!(c.configure(hotplug_serial, false, swap), "succeeded");
    let dones = dones_after(&mut c, "both moved", |st| {
        st.heads
            .values()
            .any(|h| h.name == "HEADLESS-1" && h.position == (1920, 149))
    });
    assert_eq!(dones.len(), 1, "apply: {dones:?}");
    assert_eq!(
        dones[0].1,
        [at("DP-1", 0, 0), at("HEADLESS-1", 1920, 149)],
        "apply"
    );

    // The serial from before the apply is stale; the one after it is good, also for an apply
    // that changes nothing, which sends no `done`.
    assert_eq!(c.configure(hotplug_serial, false, swap), "cancelled");
    assert_eq!(c.configure(dones[0].0, false, swap), "succeeded");
    assert_eq!(c.configure(dones[0].0, true, swap), "succeeded");
    let none = dones_after(&mut c, "nothing", |_| true);
    assert!(none.is_empty(), "no change: {none:?}");

    // Unplug: the head goes and the panel stays where it was put, in one `done`.
    comp.run_command("poise_remove_virtual_output DP-1");
    let dones = dones_after(&mut c, "DP-1 gone", |st| {
        st.heads.values().any(|h| h.name == "DP-1" && h.finished)
    });
    assert_eq!(dones.len(), 1, "unplug: {dones:?}");
    assert_eq!(dones[0].1, [at("HEADLESS-1", 1920, 149)], "unplug");
}

/// Two applies on one serial, sent together: the first moves the output, so the second is
/// built on a layout that is gone.
#[test]
fn a_second_apply_on_the_same_serial_is_cancelled() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = Client::connect(&comp);
    dones_after(&mut c, "the first done", |st| st.serial.is_some());
    let head = c.head("HEADLESS-1").proxy.expect("head proxy");
    let serial = c.st.serial.expect("serial");
    let qh = c.queue.handle();
    let manager = c.st.manager.clone().expect("manager");
    let ids = [100, 200].map(|x| {
        let cfg = manager.create_configuration(serial, &qh, ());
        cfg.enable_head(&head, &qh, ()).set_position(x, 0);
        cfg.apply();
        cfg.id()
    });
    let dones = dones_after(&mut c, "both answers", |st| {
        ids.iter().all(|id| st.config_result.contains_key(id))
    });
    assert_eq!(
        ids.each_ref().map(|id| c.st.config_result[id]),
        ["succeeded", "cancelled"]
    );
    assert_eq!(dones.len(), 1, "{dones:?}");
    assert_eq!(c.head("HEADLESS-1").position, (100, 0));
    // The new serial is there before the answers, so a cancelled client can try again at once.
    assert_eq!(
        ids.each_ref().map(|id| c.st.serial_at_result[id]),
        [Some(dones[0].0); 2]
    );
}

#[test]
fn sway_output_directives_apply_at_startup() {
    let mut config =
        poise_config::sway::parse_sway_config("output HEADLESS-1 scale 1.5 pos 10 20\n");
    config.appearance.animate_layout = false;
    let comp = HeadlessCompositor::start_with_config(1200, 900, config);
    let outs = wait_outputs(&comp, "config scale", |o| {
        output(o, "HEADLESS-1").scale == 1.5
    });
    let o = output(&outs, "HEADLESS-1");
    assert_eq!(
        (o.rect.x, o.rect.y, o.rect.width, o.rect.height),
        (10, 20, 800, 600)
    );
    assert_eq!(o.adaptive_sync_status, "disabled");
}

#[test]
fn gamma_control_accepts_ramps_and_rejects_second_client() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = Client::connect(&comp);
    let qh = c.queue.handle();
    let out = c.st.outputs[0].clone();
    let mgr =
        c.st.gamma_mgr
            .clone()
            .expect("zwlr_gamma_control_manager_v1 advertised");
    let ctl = mgr.get_gamma_control(&out, &qh, ());
    c.roundtrip();
    let size = c.st.gamma_size[&ctl.id()];
    assert_eq!(size, 256);

    let mut file = tempfile::tempfile().expect("tmp");
    for channel in 0..3u32 {
        for i in 0..size {
            let v = ((i * 0xffff) / (size - 1)) as u16 / (channel as u16 + 1);
            file.write_all(&v.to_ne_bytes()).unwrap();
        }
    }
    ctl.set_gamma(file.as_fd());
    c.roundtrip();

    let mut patience = wait::Patience::new();
    loop {
        let v: serde_json::Value = serde_json::from_str(&comp.inspect("v2")).expect("json");
        let head = &v["heads"][0];
        if head["gamma_ramp_len"].as_u64() == Some(768) {
            assert_eq!(head["gamma_control"].as_bool(), Some(true));
            assert_eq!(head["gamma_ramp_red_last"].as_u64(), Some(0xffff));
            break;
        }
        assert!(!patience.exhausted(), "gamma ramp never applied: {v}");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Only one client may own an output's gamma.
    let second = mgr.get_gamma_control(&out, &qh, ());
    c.roundtrip();
    assert_eq!(c.st.gamma_failed.get(&second.id()), Some(&true));

    // Destroying the control restores the default ramp.
    ctl.destroy();
    c.roundtrip();
    let mut patience = wait::Patience::new();
    loop {
        let v: serde_json::Value = serde_json::from_str(&comp.inspect("v2")).expect("json");
        if v["heads"][0]["gamma_ramp_len"].is_null() {
            break;
        }
        assert!(!patience.exhausted(), "gamma ramp not reset: {v}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn sandboxed_clients_cannot_see_display_control_globals() {
    const PRIVILEGED: [&str; 2] = ["zwlr_output_manager_v1", "zwlr_gamma_control_manager_v1"];
    let comp = HeadlessCompositor::start(1280, 720);
    let mut host = InputTestClient::connect(&comp.wayland_socket);
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("wayland-sandbox");
    let _guard = host.create_sandbox_listener(&socket);
    let sandboxed = InputTestClient::connect(&socket);
    let sees = |c: &InputTestClient, g: &str| c.state.advertised.iter().any(|a| a == g);
    assert!(sees(&sandboxed, "zxdg_output_manager_v1"));
    for g in PRIVILEGED {
        assert!(sees(&host, g), "host client should see {g}");
        assert!(!sees(&sandboxed, g), "sandboxed client must not see {g}");
    }
}

/// A reload of the same file undoes commands. The layout of a display program stays, so nothing
/// moves; it goes when the file has other output settings.
#[test]
fn a_reload_undoes_commands_and_keeps_the_layout_of_a_display_program() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("config");
    std::fs::write(&path, "").expect("write");
    let comp = HeadlessCompositor::start_with_config_file(1280, 720, path.clone());
    let set = |field: &str| {
        let reply = comp.inspect("v2");
        let dump: serde_json::Value = serde_json::from_str(&reply).expect("json");
        dump["overrides"]["HEADLESS-1"][field].clone()
    };
    ok(&comp, "output HEADLESS-1 hdr off");
    wait_outputs(&comp, "hdr", |_| set("hdr") == false);

    let mut c = Client::connect(&comp);
    let proxy = c.head("HEADLESS-1").proxy.expect("head");
    let serial = c.st.serial.expect("serial");
    let result = c.configure(serial, false, |cfg, qh, _| {
        let h = cfg.enable_head(&proxy, qh, ());
        h.set_scale(2.0);
        h.set_position(100, 50);
    });
    assert_eq!(result, "succeeded");
    assert_eq!(set("hdr"), false, "the client said nothing about HDR");
    c.roundtrip();
    let serial = c.st.serial;

    ok(&comp, "reload");
    wait_outputs(&comp, "the reload", |_| set("hdr").is_null());
    c.roundtrip();
    assert_eq!(c.st.serial, serial, "no output changed");
    assert_eq!(c.head("HEADLESS-1").position, (100, 50));

    ok(&comp, "output HEADLESS-1 scale 1.5");
    wait_outputs(&comp, "the command", |o| o[0].scale == 1.5);
    ok(&comp, "reload");
    wait_outputs(&comp, "the layout", |o| o[0].scale == 2.0);

    std::fs::write(&path, "output * scale 1.25\n").expect("write");
    ok(&comp, "reload");
    let outs = wait_outputs(&comp, "the new config", |o| o[0].scale == 1.25);
    assert_eq!(outs[0].rect.x, 0);
}

/// The file did not change, but a command has changed the screen meanwhile.
#[test]
fn a_reload_puts_the_output_back_as_the_config_says() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("config");
    std::fs::write(&path, "output * scale 1.5\n").expect("write");
    let comp = HeadlessCompositor::start_with_config_file(1280, 720, path);
    let becomes = |want: f32| {
        wait_outputs(&comp, "scale", |o| (o[0].scale - want).abs() < 0.01);
    };
    becomes(1.5);
    comp.run_command("output * scale 2");
    becomes(2.0);
    comp.run_command("reload");
    becomes(1.5);
}
