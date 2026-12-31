//! What the kernel has for a CRTC and a connector, for `poisectl debug dump`: why a screen is black
//! although Poise draws on it. Read when asked for, and never changed here.

use serde_json::{Value, json};
use smithay::reexports::drm::control::{Device as ControlDevice, ResourceHandle, crtc, property};

use super::hdr::HdrOutputMetadata;

/// The value of a property, as its name where the kernel gives it one.
enum Prop {
    Blob(Vec<u8>),
    Other(Value),
}

/// The properties of `object` that are in `names`, in that order. `None`: there is no such property.
fn read<D: ControlDevice, const N: usize>(
    dev: &D,
    object: impl ResourceHandle,
    names: [&str; N],
) -> [Option<Prop>; N] {
    let mut found = [const { None }; N];
    let Ok(props) = dev.get_properties(object) else {
        return found;
    };
    let (handles, values) = props.as_props_and_values();
    for (&handle, &raw) in handles.iter().zip(values) {
        let Ok(info) = dev.get_property(handle) else {
            continue;
        };
        let Some(at) = names.iter().position(|n| info.name().to_str() == Ok(*n)) else {
            continue;
        };
        found[at] = Some(match info.value_type() {
            property::ValueType::Blob if raw == 0 => Prop::Other(Value::Null),
            property::ValueType::Blob => match dev.get_property_blob(raw) {
                Ok(bytes) => Prop::Blob(bytes),
                Err(err) => Prop::Other(json!({ "error": err.to_string() })),
            },
            property::ValueType::Enum(values) => {
                let name = values.values().1.iter().find(|v| v.value() == raw);
                Prop::Other(name.map_or(json!(raw), |v| json!(v.name().to_string_lossy())))
            }
            _ => Prop::Other(json!(raw)),
        });
    }
    found
}

fn as_json(prop: Option<Prop>, blob: impl Fn(&[u8]) -> Value) -> Value {
    match prop {
        Some(Prop::Blob(bytes)) => blob(&bytes),
        Some(Prop::Other(value)) => value,
        None => json!("none"),
    }
}

/// The ends of a table of `struct drm_color_lut` say whether it makes the picture black.
fn table(bytes: &[u8]) -> Value {
    let entries = bytes.chunks_exact(8);
    let rgb = |e: &[u8]| [0, 2, 4].map(|i| u16::from_ne_bytes([e[i], e[i + 1]]));
    json!({
        "entries": entries.len(),
        "first": entries.clone().next().map(rgb),
        "last": entries.clone().last().map(rgb),
        "highest": entries.clone().flat_map(rgb).max(),
    })
}

/// `struct drm_color_ctm`: nine numbers of a sign bit and 31.32 bits.
fn matrix(bytes: &[u8]) -> Value {
    let numbers = bytes
        .chunks_exact(8)
        .filter_map(|n| n.try_into().ok())
        .map(|n| {
            let raw = u64::from_ne_bytes(n);
            let size = (raw & !(1 << 63)) as f64 / f64::from(2_u32.pow(16)).powi(2);
            if raw >> 63 == 1 { -size } else { size }
        });
    json!(numbers.collect::<Vec<f64>>())
}

fn metadata(bytes: &[u8]) -> Value {
    HdrOutputMetadata::from_bytes(bytes).map_or(json!("unknown"), |m| {
        let m = m.hdmi_metadata_type1;
        json!({ "eotf": m.eotf, "max_nits": m.max_display_mastering_luminance, "max_cll": m.max_cll })
    })
}

/// In every field `null` is "not set" and `"none"` is "the driver has no such property".
pub(super) fn crtc_json<D: ControlDevice>(dev: &D, crtc: crtc::Handle) -> Value {
    let [active, degamma, ctm, gamma] =
        read(dev, crtc, ["ACTIVE", "DEGAMMA_LUT", "CTM", "GAMMA_LUT"]);
    let active = match active {
        Some(Prop::Other(value)) => value.as_u64().map(|v| v == 1),
        _ => None,
    };
    json!({
        "crtc": u32::from(crtc),
        "active": active,
        "degamma": as_json(degamma, table),
        "ctm": as_json(ctm, matrix),
        "gamma": as_json(gamma, table),
    })
}

pub(super) fn connector_json<D: ControlDevice>(
    dev: &D,
    connector: smithay::reexports::drm::control::connector::Handle,
) -> Value {
    let names = [
        "link-status",
        "DPMS",
        "Colorspace",
        "max bpc",
        "HDR_OUTPUT_METADATA",
    ];
    let [link, dpms, space, bpc, hdr] = read(dev, connector, names);
    let blob = |_: &[u8]| Value::Null;
    json!({
        "link_status": as_json(link, blob),
        "dpms": as_json(dpms, blob),
        "colorspace": as_json(space, blob),
        "max_bpc": as_json(bpc, blob),
        "hdr_metadata": as_json(hdr, metadata),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lut(rows: &[[u16; 3]]) -> Vec<u8> {
        let rows = rows.iter().flat_map(|&[r, g, b]| [r, g, b, 0]);
        rows.flat_map(u16::to_ne_bytes).collect()
    }

    #[test]
    fn a_table_that_makes_all_black_is_told_from_a_plain_one() {
        let plain = table(&lut(&[[0, 0, 0], [9, 9, 9], [65535, 65534, 65533]]));
        assert_eq!(plain["entries"], 3);
        assert_eq!(plain["last"], json!([65535, 65534, 65533]));
        assert_eq!(plain["highest"], 65535);
        assert_eq!(table(&lut(&[[0; 3]; 256]))["highest"], 0);
        assert_eq!(table(&[])["highest"], Value::Null);
    }

    #[test]
    fn a_matrix_has_its_signs_and_fractions() {
        let raw = [1_u64 << 32, 1 << 31, (1 << 63) | (1 << 32), 0];
        let bytes: Vec<u8> = raw.into_iter().flat_map(u64::to_ne_bytes).collect();
        assert_eq!(matrix(&bytes), json!([1.0, 0.5, -1.0, 0.0]));
    }

    #[test]
    fn metadata_of_another_size_is_not_read() {
        assert_eq!(metadata(&[0; 4]), json!("unknown"));
    }
}
