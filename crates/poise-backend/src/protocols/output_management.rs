//! Server implementation of `zwlr_output_manager_v1` (wlr-output-management, version 4).
//!
//! Lets kanshi, wlr-randr, way-displays and display settings tools read and change modes,
//! positions, scales, transforms, adaptive sync and enable state. `apply`/`test` requests are
//! queued as [`OutputRequest`]s and answered once the backend has validated/applied them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use poise_shell::config::OutputConfig;
use poise_shell::config::OutputModeConfig;
use poise_types::{OutputModeInfo, OutputTransform};
use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self as cfg_head, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self as cfg, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self as head_proto, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self as manager_proto, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self as mode_proto, ZwlrOutputModeV1},
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::outputs::{HeadInfo, OutputRequest, RequestOrigin};
use crate::state::PoiseState;

const MANAGER_VERSION: u32 = 4;

/// Head state last sent to one manager, to send only what changed.
#[derive(Debug, Clone, PartialEq)]
struct SentHeadState {
    enabled: bool,
    mode: Option<OutputModeInfo>,
    position: (i32, i32),
    transform: OutputTransform,
    scale: f64,
    adaptive_sync: bool,
}

impl SentHeadState {
    fn of(h: &HeadInfo) -> Self {
        Self {
            enabled: h.enabled,
            mode: h.current_mode,
            position: h.position,
            transform: h.transform,
            scale: h.scale,
            // Whether it is allowed, not whether it runs now: a client that turns off what it
            // sees as on must also turn off the fullscreen-only default.
            adaptive_sync: h.adaptive_sync.allowed(),
        }
    }
}

struct HeadResources {
    head: ZwlrOutputHeadV1,
    modes: Vec<(OutputModeInfo, ZwlrOutputModeV1)>,
    sent: Option<SentHeadState>,
}

/// One bound `zwlr_output_manager_v1`.
pub struct ManagerInstance {
    manager: ZwlrOutputManagerV1,
    heads: HashMap<String, HeadResources>,
    stopped: bool,
}

pub struct HeadData {
    name: String,
}

pub struct ModeData {
    head: String,
    mode: OutputModeInfo,
}

#[derive(Default)]
struct HeadConfigState {
    mode: Option<OutputModeConfig>,
    position: Option<(i32, i32)>,
    transform: Option<OutputTransform>,
    scale: Option<f64>,
    adaptive_sync: Option<bool>,
}

pub struct ConfigHeadData {
    head: String,
    state: Arc<Mutex<HeadConfigState>>,
}

struct ConfigEntry {
    head: String,
    /// `None` = `disable_head`.
    enable: Option<Arc<Mutex<HeadConfigState>>>,
}

pub struct ConfigData {
    serial: u32,
    inner: Mutex<(Vec<ConfigEntry>, bool)>,
}

/// Create the `zwlr_output_manager_v1` and `zwlr_gamma_control_manager_v1` globals.
pub fn init_globals(state: &mut PoiseState) {
    let dh = state.display_handle.clone();
    state.output_mgmt.manager_global =
        Some(dh.create_global::<PoiseState, ZwlrOutputManagerV1, _>(MANAGER_VERSION, ()));
    crate::protocols::gamma_control::init_global(state);
}

/// Answer a finished `apply`/`test`.
pub fn send_configuration_result(config: &ZwlrOutputConfigurationV1, outcome: &Result<(), String>) {
    if !config.is_alive() {
        return;
    }
    match outcome {
        Ok(()) => config.succeeded(),
        Err(e) if e == "cancelled" => config.cancelled(),
        Err(_) => config.failed(),
    }
}

fn send_mode(
    dh: &DisplayHandle,
    client: &Client,
    head: &ZwlrOutputHeadV1,
    name: &str,
    m: OutputModeInfo,
) -> Option<ZwlrOutputModeV1> {
    let mode = client
        .create_resource::<ZwlrOutputModeV1, _, PoiseState>(
            dh,
            head.version(),
            ModeData {
                head: name.to_string(),
                mode: m,
            },
        )
        .ok()?;
    head.mode(&mode);
    mode.size(m.width as i32, m.height as i32);
    if m.refresh_mhz > 0 {
        mode.refresh(m.refresh_mhz as i32);
    }
    if m.preferred {
        mode.preferred();
    }
    Some(mode)
}

fn send_new_head(
    dh: &DisplayHandle,
    manager: &ZwlrOutputManagerV1,
    info: &HeadInfo,
) -> Option<HeadResources> {
    let client = manager.client()?;
    let head = client
        .create_resource::<ZwlrOutputHeadV1, _, PoiseState>(
            dh,
            manager.version(),
            HeadData {
                name: info.name.clone(),
            },
        )
        .ok()?;
    manager.head(&head);
    head.name(info.name.clone());
    head.description(info.description());
    if info.physical_mm.0 > 0 && info.physical_mm.1 > 0 {
        head.physical_size(info.physical_mm.0, info.physical_mm.1);
    }
    let modes = info
        .modes
        .iter()
        .filter_map(|&m| send_mode(dh, &client, &head, &info.name, m).map(|r| (m, r)))
        .collect();
    if head.version() >= 2 {
        head.make(info.make.clone());
        head.model(info.model.clone());
        head.serial_number(info.serial.clone());
    }
    Some(HeadResources {
        head,
        modes,
        sent: None,
    })
}

/// Send the mutable part of a head's state; returns whether anything was sent.
fn send_head_state(dh: &DisplayHandle, res: &mut HeadResources, info: &HeadInfo) -> bool {
    // Mode list changed (rare: EDID re-read) -> retire old modes, introduce new ones.
    let old: Vec<OutputModeInfo> = res.modes.iter().map(|(m, _)| *m).collect();
    let mut changed = false;
    if old != info.modes
        && let Some(client) = res.head.client()
    {
        for (_, m) in res.modes.drain(..) {
            m.finished();
        }
        res.modes = info
            .modes
            .iter()
            .filter_map(|&m| send_mode(dh, &client, &res.head, &info.name, m).map(|r| (m, r)))
            .collect();
        res.sent = None;
        changed = true;
    }

    let now = SentHeadState::of(info);
    let prev = res.sent.clone();
    if prev.as_ref() == Some(&now) {
        return changed;
    }
    let head = &res.head;
    if prev.as_ref().is_none_or(|p| p.enabled != now.enabled) {
        head.enabled(i32::from(now.enabled));
    }
    if now.enabled {
        let force = prev.as_ref().is_none_or(|p| !p.enabled);
        if (force || prev.as_ref().is_some_and(|p| p.mode != now.mode))
            && let Some(cur) = now.mode
        {
            let found = res.modes.iter().find(|(m, _)| *m == cur).or_else(|| {
                res.modes.iter().find(|(m, _)| {
                    m.width == cur.width
                        && m.height == cur.height
                        && m.refresh_mhz == cur.refresh_mhz
                })
            });
            match found {
                Some((_, r)) => head.current_mode(r),
                None => {
                    // Custom mode: introduce it so current_mode can reference it.
                    if let Some(client) = head.client()
                        && let Some(r) = send_mode(dh, &client, head, &info.name, cur)
                    {
                        head.current_mode(&r);
                        res.modes.push((cur, r));
                    }
                }
            }
        }
        if force || prev.as_ref().is_some_and(|p| p.position != now.position) {
            head.position(now.position.0, now.position.1);
        }
        if force || prev.as_ref().is_some_and(|p| p.transform != now.transform) {
            head.transform(to_wl_transform(now.transform));
        }
        if force
            || prev
                .as_ref()
                .is_some_and(|p| (p.scale - now.scale).abs() > 1e-9)
        {
            head.scale(now.scale);
        }
    }
    if head.version() >= 4
        && prev
            .as_ref()
            .is_none_or(|p| p.adaptive_sync != now.adaptive_sync)
    {
        head.adaptive_sync(if now.adaptive_sync {
            head_proto::AdaptiveSyncState::Enabled
        } else {
            head_proto::AdaptiveSyncState::Disabled
        });
    }
    res.sent = Some(now);
    true
}

fn to_wl_transform(t: OutputTransform) -> wayland_server::protocol::wl_output::Transform {
    use wayland_server::protocol::wl_output::Transform as T;
    match t {
        OutputTransform::Normal => T::Normal,
        OutputTransform::Rotate90 => T::_90,
        OutputTransform::Rotate180 => T::_180,
        OutputTransform::Rotate270 => T::_270,
        OutputTransform::Flipped => T::Flipped,
        OutputTransform::Flipped90 => T::Flipped90,
        OutputTransform::Flipped180 => T::Flipped180,
        OutputTransform::Flipped270 => T::Flipped270,
    }
}

/// Sync every bound manager with the current heads; bumps the serial when anything changed.
pub fn broadcast_heads(state: &mut PoiseState) {
    let dh = state.display_handle.clone();
    let om = &mut state.output_mgmt;
    om.managers.retain(|m| m.manager.is_alive() && !m.stopped);

    // Did anything change for anyone? Compute per-manager, then bump the serial once.
    let mut any_changed = false;
    let heads = &om.heads;
    for inst in &mut om.managers {
        let gone: Vec<String> = inst
            .heads
            .keys()
            .filter(|n| !heads.contains_key(*n))
            .cloned()
            .collect();
        for name in gone {
            if let Some(res) = inst.heads.remove(&name) {
                for (_, m) in res.modes {
                    m.finished();
                }
                res.head.finished();
                any_changed = true;
            }
        }
        for info in heads.values() {
            if !inst.heads.contains_key(&info.name) {
                if let Some(res) = send_new_head(&dh, &inst.manager, info) {
                    inst.heads.insert(info.name.clone(), res);
                }
                any_changed = true;
            }
            if let Some(res) = inst.heads.get_mut(&info.name) {
                any_changed |= send_head_state(&dh, res, info);
            }
        }
    }
    if any_changed || om.managers.is_empty() {
        om.serial = om.serial.wrapping_add(1);
        for inst in &om.managers {
            inst.manager.done(om.serial);
        }
    }
}

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for PoiseState {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let mut inst = ManagerInstance {
            manager,
            heads: HashMap::new(),
            stopped: false,
        };
        let mut heads: Vec<&HeadInfo> = state.output_mgmt.heads.values().collect();
        heads.sort_by_key(|h| h.order);
        for info in heads {
            if let Some(mut res) = send_new_head(dh, &inst.manager, info) {
                send_head_state(dh, &mut res, info);
                inst.heads.insert(info.name.clone(), res);
            }
        }
        inst.manager.done(state.output_mgmt.serial);
        state.output_mgmt.managers.push(inst);
    }

    /// Hidden from sandboxed (Flatpak) clients: they must not control the owner's displays.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::desktop_compat::is_unsandboxed(&client)
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: manager_proto::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager_proto::Request::CreateConfiguration { id, serial } => {
                data_init.init(
                    id,
                    ConfigData {
                        serial,
                        inner: Mutex::new((Vec::new(), false)),
                    },
                );
            }
            manager_proto::Request::Stop => {
                if let Some(inst) = state
                    .output_mgmt
                    .managers
                    .iter_mut()
                    .find(|m| m.manager == *resource)
                {
                    inst.stopped = true;
                }
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: wayland_server::backend::ClientId,
        resource: &ZwlrOutputManagerV1,
        _data: &(),
    ) {
        state
            .output_mgmt
            .managers
            .retain(|m| m.manager != *resource);
    }
}

impl Dispatch<ZwlrOutputHeadV1, HeadData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputHeadV1,
        _request: head_proto::Request,
        _data: &HeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Only `release` (destructor) exists.
    }
}

impl Dispatch<ZwlrOutputModeV1, ModeData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputModeV1,
        _request: mode_proto::Request,
        _data: &ModeData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ConfigData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: cfg::Request,
        data: &ConfigData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut guard = data.inner.lock().expect("output configuration lock");
        let (entries, used) = &mut *guard;
        match request {
            cfg::Request::EnableHead { id, head } => {
                let Some(name) = head.data::<HeadData>().map(|d| d.name.clone()) else {
                    return;
                };
                if *used {
                    resource.post_error(cfg::Error::AlreadyUsed, "configuration already used");
                    return;
                }
                if entries.iter().any(|e| e.head == name) {
                    resource.post_error(
                        cfg::Error::AlreadyConfiguredHead,
                        format!("head {name} configured twice"),
                    );
                    return;
                }
                let st = Arc::new(Mutex::new(HeadConfigState::default()));
                data_init.init(
                    id,
                    ConfigHeadData {
                        head: name.clone(),
                        state: st.clone(),
                    },
                );
                entries.push(ConfigEntry {
                    head: name,
                    enable: Some(st),
                });
            }
            cfg::Request::DisableHead { head } => {
                let Some(name) = head.data::<HeadData>().map(|d| d.name.clone()) else {
                    return;
                };
                if *used {
                    resource.post_error(cfg::Error::AlreadyUsed, "configuration already used");
                    return;
                }
                if entries.iter().any(|e| e.head == name) {
                    resource.post_error(
                        cfg::Error::AlreadyConfiguredHead,
                        format!("head {name} configured twice"),
                    );
                    return;
                }
                entries.push(ConfigEntry {
                    head: name,
                    enable: None,
                });
            }
            cfg::Request::Apply | cfg::Request::Test => {
                let test_only = matches!(request, cfg::Request::Test);
                if *used {
                    resource.post_error(cfg::Error::AlreadyUsed, "configuration already used");
                    return;
                }
                *used = true;
                let mut candidate = state.output_mgmt.overrides.clone();
                for entry in entries.iter() {
                    let Some(head) = state.output_mgmt.heads.get(&entry.head) else {
                        continue;
                    };
                    let mut c = OutputConfig::named(&entry.head);
                    // The protocol does not know these, so what a command set stays.
                    if let Some(set) = candidate.get(&entry.head) {
                        c.hdr = set.hdr;
                        c.sdr_brightness = set.sdr_brightness;
                        c.overlays = set.overlays;
                    }
                    match &entry.enable {
                        None => c.enabled = Some(false),
                        Some(st) => {
                            let st = st.lock().expect("head config lock");
                            c.enabled = Some(true);
                            c.mode = st.mode.or_else(|| {
                                head.current_mode.filter(|_| head.enabled).map(|m| {
                                    OutputModeConfig {
                                        width: m.width,
                                        height: m.height,
                                        refresh_mhz: Some(m.refresh_mhz),
                                    }
                                })
                            });
                            c.position = st
                                .position
                                .or_else(|| head.enabled.then_some(head.position));
                            c.scale = st
                                .scale
                                .or_else(|| head.enabled.then_some(head.scale))
                                .map(|s| s as f32);
                            c.transform = st
                                .transform
                                .or_else(|| head.enabled.then_some(head.transform));
                            c.adaptive_sync = st
                                .adaptive_sync
                                .map(|on| head.adaptive_sync_asked(on))
                                .or_else(|| head.enabled.then_some(head.adaptive_sync));
                        }
                    }
                    candidate.insert(entry.head.clone(), c);
                }
                state.output_mgmt.pending.push(OutputRequest {
                    candidate,
                    test_only,
                    origin: RequestOrigin::Protocol {
                        names: entries.iter().map(|e| e.head.clone()).collect(),
                        config: resource.clone(),
                        serial: data.serial,
                    },
                });
            }
            cfg::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ConfigHeadData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: cfg_head::Request,
        data: &ConfigHeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut st = data.state.lock().expect("head config lock");
        let already = |res: &ZwlrOutputConfigurationHeadV1, what: &str| {
            res.post_error(cfg_head::Error::AlreadySet, format!("{what} already set"));
        };
        match request {
            cfg_head::Request::SetMode { mode } => {
                let Some(md) = mode.data::<ModeData>() else {
                    return;
                };
                if md.head != data.head {
                    resource
                        .post_error(cfg_head::Error::InvalidMode, "mode belongs to another head");
                    return;
                }
                if st.mode.is_some() {
                    return already(resource, "mode");
                }
                st.mode = Some(OutputModeConfig {
                    width: md.mode.width,
                    height: md.mode.height,
                    refresh_mhz: Some(md.mode.refresh_mhz),
                });
            }
            cfg_head::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if width <= 0 || height <= 0 || refresh < 0 {
                    resource.post_error(cfg_head::Error::InvalidCustomMode, "invalid custom mode");
                    return;
                }
                if st.mode.is_some() {
                    return already(resource, "mode");
                }
                st.mode = Some(OutputModeConfig {
                    width: width as u32,
                    height: height as u32,
                    refresh_mhz: (refresh > 0).then_some(refresh as u32),
                });
            }
            cfg_head::Request::SetPosition { x, y } => {
                if st.position.is_some() {
                    return already(resource, "position");
                }
                st.position = Some((x, y));
            }
            cfg_head::Request::SetTransform { transform } => {
                let Some(t) = transform
                    .into_result()
                    .ok()
                    .and_then(|t| OutputTransform::from_wl_value(u32::from(t)))
                else {
                    resource.post_error(cfg_head::Error::InvalidTransform, "invalid transform");
                    return;
                };
                if st.transform.is_some() {
                    return already(resource, "transform");
                }
                st.transform = Some(t);
            }
            cfg_head::Request::SetScale { scale } => {
                if scale.is_nan() || scale <= 0.0 || !scale.is_finite() {
                    resource.post_error(cfg_head::Error::InvalidScale, "invalid scale");
                    return;
                }
                if st.scale.is_some() {
                    return already(resource, "scale");
                }
                st.scale = Some(scale);
            }
            cfg_head::Request::SetAdaptiveSync { state } => {
                let on = match state.into_result() {
                    Ok(head_proto::AdaptiveSyncState::Enabled) => true,
                    Ok(head_proto::AdaptiveSyncState::Disabled) => false,
                    _ => {
                        resource.post_error(
                            cfg_head::Error::InvalidAdaptiveSyncState,
                            "invalid adaptive sync state",
                        );
                        return;
                    }
                };
                if st.adaptive_sync.is_some() {
                    return already(resource, "adaptive sync");
                }
                st.adaptive_sync = Some(on);
            }
            _ => {}
        }
    }
}
