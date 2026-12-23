//! Server implementation of `zwlr_gamma_control_manager_v1` (wlr-gamma-control, version 1).
//!
//! gammastep / wlsunset hand us a fd with `3 * gamma_size` little `u16` entries (red, green,
//! blue ramps). The ramp is queued as a [`GammaChange`]; the DRM backend writes it to the CRTC
//! (KMS `GAMMA_LUT` through the gamma ioctl), virtual backends keep it for inspection.

use std::fs::File;
use std::os::unix::fs::FileExt;

use poise_types::OutputId;
use wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self as manager_proto, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self as control_proto, ZwlrGammaControlV1},
};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::outputs::GammaChange;
use crate::state::PoiseState;

pub struct GammaControlData {
    /// `None` when the control was created in the failed state.
    output: Option<OutputId>,
    gamma_size: u32,
}

pub fn init_global(state: &mut PoiseState) {
    let dh = state.display_handle.clone();
    state.output_mgmt.gamma_global =
        Some(dh.create_global::<PoiseState, ZwlrGammaControlManagerV1, _>(1, ()));
}

/// Decode a gamma table file: `3 * size` native-endian `u16`s starting at offset 0.
pub fn read_gamma_table(file: &File, size: u32) -> Result<Vec<u16>, String> {
    let entries = size as usize * 3;
    let expected = entries * 2;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len != expected as u64 {
        return Err(format!("gamma table is {len} bytes, expected {expected}"));
    }
    let mut bytes = vec![0u8; expected];
    file.read_exact_at(&mut bytes, 0)
        .map_err(|e| format!("reading gamma table: {e}"))?;
    Ok(bytes
        .chunks_exact(2)
        .map(|c| u16::from_ne_bytes([c[0], c[1]]))
        .collect())
}

impl GlobalDispatch<ZwlrGammaControlManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    /// Hidden from sandboxed (Flatpak) clients: they must not control the owner's displays.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::desktop_compat::is_unsandboxed(&client)
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrGammaControlManagerV1,
        request: manager_proto::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager_proto::Request::GetGammaControl { id, output } = request else {
            return;
        };
        let target = state.output_id_for_wl_output(&output).and_then(|oid| {
            let size = state
                .output_mgmt
                .heads
                .values()
                .find(|h| h.output_id == Some(oid))
                .map_or(0, |h| h.caps.gamma_size);
            (size > 0 && !state.output_mgmt.gamma_controls.contains_key(&oid))
                .then_some((oid, size))
        });
        match target {
            Some((oid, size)) => {
                let control = data_init.init(
                    id,
                    GammaControlData {
                        output: Some(oid),
                        gamma_size: size,
                    },
                );
                control.gamma_size(size);
                state.output_mgmt.gamma_controls.insert(oid, control);
            }
            None => {
                let control = data_init.init(
                    id,
                    GammaControlData {
                        output: None,
                        gamma_size: 0,
                    },
                );
                control.failed();
            }
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, GammaControlData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrGammaControlV1,
        request: control_proto::Request,
        data: &GammaControlData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let control_proto::Request::SetGamma { fd } = request else {
            return;
        };
        let Some(oid) = data.output else {
            return;
        };
        // Ignore requests on a control that already failed (output disabled/removed).
        if state.output_mgmt.gamma_controls.get(&oid) != Some(resource) {
            return;
        }
        match read_gamma_table(&File::from(fd), data.gamma_size) {
            Ok(table) => state.output_mgmt.pending_gamma.push(GammaChange {
                output: oid,
                table: Some(table),
            }),
            Err(err) => resource.post_error(control_proto::Error::InvalidGamma, err),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrGammaControlV1,
        data: &GammaControlData,
    ) {
        let Some(oid) = data.output else {
            return;
        };
        if state.output_mgmt.gamma_controls.get(&oid) == Some(resource) {
            state.output_mgmt.gamma_controls.remove(&oid);
            // Restore the default ramp when the client goes away.
            state.output_mgmt.pending_gamma.push(GammaChange {
                output: oid,
                table: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn reads_exactly_sized_tables_and_rejects_others() {
        let mut f = tempfile::tempfile().unwrap();
        let table: Vec<u16> = (0..12).map(|i| i * 1000).collect();
        for v in &table {
            f.write_all(&v.to_ne_bytes()).unwrap();
        }
        assert_eq!(read_gamma_table(&f, 4).unwrap(), table);
        assert!(read_gamma_table(&f, 5).is_err());
    }
}
