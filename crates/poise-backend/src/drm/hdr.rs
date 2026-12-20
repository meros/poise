//! Linux DRM/KMS HDR10 connector metadata (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`).
//!
//! Matches `<drm/drm_mode.h>` CTA-861-G static metadata type 1 (`struct hdr_output_metadata`).
//! Gracefully no-ops on connectors that do not expose HDR properties (e.g. SDR panels or `vkms`).

use poise_math::{ColorDescription, TransferFunction};
use smithay::reexports::drm::control::{
    Device as ControlDevice, PropertyValueSet, connector, property,
};
use tracing::{debug, info, warn};

/// Linux DRM `DRM_STATIC_METADATA_TYPE1`.
pub const DRM_STATIC_METADATA_TYPE1: u32 = 0;
/// CTA-861-G EOTF values (`enum hdmi_eotf`).
pub const HDMI_EOTF_TRADITIONAL_GAMMA_SDR: u8 = 0;
pub const HDMI_EOTF_SMPTE_ST2084: u8 = 2;
pub const HDMI_EOTF_BT_2100_HLG: u8 = 3;

/// Exact C-ABI match to Linux kernel `struct hdr_metadata_infoframe` (`<drm/drm_mode.h>`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrMetadataInfoframe {
    pub eotf: u8,
    pub metadata_type: u8,
    /// `[R, G, B]` chromaticity pairs in units of `0.00002` (`0..=50000`).
    pub display_primaries: [[u16; 2]; 3],
    /// White point chromaticity in units of `0.00002`.
    pub white_point: [u16; 2],
    /// Max display mastering luminance in `cd/m²` (1-nit units).
    pub max_display_mastering_luminance: u16,
    /// Min display mastering luminance in `0.0001 cd/m²` units.
    pub min_display_mastering_luminance: u16,
    /// Max content light level in `cd/m²`.
    pub max_cll: u16,
    /// Max frame-average light level in `cd/m²`.
    pub max_fall: u16,
}

/// Exact C-ABI match to Linux kernel `struct hdr_output_metadata` (`<drm/drm_mode.h>`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrOutputMetadata {
    pub metadata_type: u32,
    pub hdmi_metadata_type1: HdrMetadataInfoframe,
}

// Verified against `libdrm-2.4.134/include/libdrm/drm_mode.h`.
const _: () = {
    assert!(std::mem::size_of::<HdrMetadataInfoframe>() == 26);
    assert!(std::mem::size_of::<HdrOutputMetadata>() == 32);
};

impl HdrOutputMetadata {
    /// Encode a Poise `ColorDescription` into a CTA-861-G `HDR_OUTPUT_METADATA` kernel blob.
    ///
    /// Returns `None` for standard SDR descriptions (where HDR metadata should be cleared).
    #[must_use]
    pub fn from_color_description(desc: &ColorDescription) -> Option<Self> {
        if !desc.is_hdr() {
            return None;
        }
        let eotf = match desc.transfer {
            TransferFunction::St2084Pq | TransferFunction::ExtendedLinear => HDMI_EOTF_SMPTE_ST2084,
            TransferFunction::Hlg => HDMI_EOTF_BT_2100_HLG,
            _ => HDMI_EOTF_TRADITIONAL_GAMMA_SDR,
        };
        let tp = desc.target_primaries();
        let (rx, ry) = tp.red.to_cea861_u16();
        let (gx, gy) = tp.green.to_cea861_u16();
        let (bx, by) = tp.blue.to_cea861_u16();
        let (wx, wy) = tp.white.to_cea861_u16();
        let (min_nits, max_nits) = desc.target_luminance_range();

        let max_lum = max_nits.round().clamp(1.0, f32::from(u16::MAX)) as u16;
        let min_lum = (min_nits * 10_000.0)
            .round()
            .clamp(0.0, f32::from(u16::MAX)) as u16;
        let max_cll = desc
            .content_light_level
            .max_cll_nits
            .map_or(max_lum, |v| v.min(u32::from(u16::MAX)) as u16);
        let max_fall = desc.content_light_level.max_fall_nits.map_or(
            (u32::from(max_cll) / 2).min(u32::from(u16::MAX)) as u16,
            |v| v.min(u32::from(u16::MAX)) as u16,
        );

        Some(Self {
            metadata_type: DRM_STATIC_METADATA_TYPE1,
            hdmi_metadata_type1: HdrMetadataInfoframe {
                eotf,
                metadata_type: 0,
                display_primaries: [[rx, ry], [gx, gy], [bx, by]],
                white_point: [wx, wy],
                max_display_mastering_luminance: max_lum,
                min_display_mastering_luminance: min_lum,
                max_cll,
                max_fall,
            },
        })
    }

    /// Raw little-endian bytes for `drmModeCreatePropertyBlob`.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `HdrOutputMetadata` is `#[repr(C)]` POD with well-defined layout.
        unsafe {
            std::slice::from_raw_parts(
                (self as *const Self).cast::<u8>(),
                std::mem::size_of::<Self>(),
            )
        }
    }
}

/// Discovered HDR/wide-gamut DRM properties on one physical connector.
#[derive(Debug, Clone, Default)]
pub struct ConnectorHdrCaps {
    pub hdr_metadata_prop: Option<property::Handle>,
    pub colorspace_prop: Option<property::Handle>,
    pub colorspace_default_val: Option<u64>,
    pub colorspace_bt2020_rgb_val: Option<u64>,
    pub max_bpc_prop: Option<property::Handle>,
    pub max_bpc_range: Option<(u64, u64)>,
}

impl ConnectorHdrCaps {
    /// True when the connector exposes `HDR_OUTPUT_METADATA` and a BT.2020 RGB colorspace enum.
    #[must_use]
    pub fn supports_hdr10(&self) -> bool {
        self.hdr_metadata_prop.is_some() && self.colorspace_bt2020_rgb_val.is_some()
    }

    /// Probe DRM connector properties for HDR10 and wide-gamut support.
    pub fn probe<D: ControlDevice>(dev: &D, conn: connector::Handle) -> Self {
        let Ok(props) = dev.get_properties(conn) else {
            return Self::default();
        };
        Self::from_property_set(dev, &props)
    }

    fn from_property_set<D: ControlDevice>(dev: &D, props: &PropertyValueSet) -> Self {
        let mut caps = Self::default();
        for &handle in props.as_props_and_values().0 {
            let Ok(info) = dev.get_property(handle) else {
                continue;
            };
            let name = info.name().to_string_lossy();
            match name.as_ref() {
                "HDR_OUTPUT_METADATA" => {
                    caps.hdr_metadata_prop = Some(handle);
                }
                "Colorspace" => {
                    caps.colorspace_prop = Some(handle);
                    if let property::ValueType::Enum(enums) = info.value_type() {
                        for item in enums.values().1 {
                            let ename = item.name().to_string_lossy();
                            if ename == "Default" {
                                caps.colorspace_default_val = Some(item.value());
                            } else if ename == "BT2020_RGB"
                                || ename == "RGB_Wide_Fixed"
                                || ename == "BT2020_CYCC"
                            {
                                // Prefer exact `BT2020_RGB` over fallbacks.
                                if ename == "BT2020_RGB" || caps.colorspace_bt2020_rgb_val.is_none()
                                {
                                    caps.colorspace_bt2020_rgb_val = Some(item.value());
                                }
                            }
                        }
                    }
                }
                "max bpc" => {
                    caps.max_bpc_prop = Some(handle);
                    if let property::ValueType::UnsignedRange(lo, hi) = info.value_type() {
                        caps.max_bpc_range = Some((lo, hi));
                    }
                }
                _ => {}
            }
        }
        caps
    }
}

/// Active DRM HDR state attached to a lit `KmsOutputPresenter`.
#[derive(Debug, Default)]
pub struct ConnectorHdrState {
    pub caps: ConnectorHdrCaps,
    pub active_blob: Option<property::Value<'static>>,
    pub hdr_enabled: bool,
}

impl ConnectorHdrState {
    pub fn probe<D: ControlDevice>(dev: &D, conn: connector::Handle) -> Self {
        Self {
            caps: ConnectorHdrCaps::probe(dev, conn),
            active_blob: None,
            hdr_enabled: false,
        }
    }

    /// Apply HDR10 (`Some(desc)` with `desc.is_hdr()`) or revert to SDR (`None` / SDR desc)
    /// on the DRM connector. Returns `true` when HDR10 is active on the connector.
    pub fn apply<D: ControlDevice>(
        &mut self,
        dev: &D,
        conn: connector::Handle,
        output_name: &str,
        color: &ColorDescription,
    ) -> bool {
        if let Some(meta) = HdrOutputMetadata::from_color_description(color) {
            if !self.caps.supports_hdr10() {
                debug!(
                    output = %output_name,
                    "DRM connector does not expose HDR_OUTPUT_METADATA + BT2020_RGB; staying SDR"
                );
                self.hdr_enabled = false;
                return false;
            }
            if let Some(prop) = self.caps.hdr_metadata_prop {
                match dev.create_property_blob(&meta) {
                    Ok(blob) => {
                        if let Err(err) = dev.set_property(conn, prop, u64::from(blob)) {
                            warn!(output = %output_name, "set HDR_OUTPUT_METADATA failed: {err}");
                            let _ = dev.destroy_property_blob(u64::from(blob));
                            return false;
                        }
                        if let Some(property::Value::Blob(old)) = self.active_blob.take() {
                            let _ = dev.destroy_property_blob(old);
                        }
                        self.active_blob = Some(blob);
                    }
                    Err(err) => {
                        warn!(output = %output_name, "create HDR metadata blob failed: {err}");
                        return false;
                    }
                }
            }
            if let (Some(prop), Some(val)) = (
                self.caps.colorspace_prop,
                self.caps.colorspace_bt2020_rgb_val,
            ) && let Err(err) = dev.set_property(conn, prop, val)
            {
                warn!(output = %output_name, "set Colorspace=BT2020_RGB failed: {err}");
            }
            if let (Some(prop), Some((lo, hi))) = (self.caps.max_bpc_prop, self.caps.max_bpc_range)
            {
                let target_bpc = 10u64.clamp(lo, hi);
                let _ = dev.set_property(conn, prop, target_bpc);
            }
            info!(
                output = %output_name,
                peak_nits = color.effective_peak_nits(),
                "enabled DRM/KMS HDR10 connector metadata (BT2020_RGB + ST2084)"
            );
            self.hdr_enabled = true;
            true
        } else {
            if let Some(prop) = self.caps.hdr_metadata_prop {
                let _ = dev.set_property(conn, prop, 0);
            }
            if let Some(property::Value::Blob(old)) = self.active_blob.take() {
                let _ = dev.destroy_property_blob(old);
            }
            if let (Some(prop), Some(val)) =
                (self.caps.colorspace_prop, self.caps.colorspace_default_val)
            {
                let _ = dev.set_property(conn, prop, val);
            }
            self.hdr_enabled = false;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr10_metadata_encodes_bt2020_pq_cta861_fields() {
        let sdr = ColorDescription::srgb();
        assert!(HdrOutputMetadata::from_color_description(&sdr).is_none());

        let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
        let meta = HdrOutputMetadata::from_color_description(&hdr10).expect("HDR10 metadata");
        assert_eq!(meta.metadata_type, DRM_STATIC_METADATA_TYPE1);
        assert_eq!(meta.hdmi_metadata_type1.eotf, HDMI_EOTF_SMPTE_ST2084);
        // BT.2020 Red (0.708, 0.292) * 50000 = (35400, 14600)
        assert_eq!(
            meta.hdmi_metadata_type1.display_primaries[0],
            [35_400, 14_600]
        );
        // D65 White (0.3127, 0.3290) * 50000 = (15635, 16450)
        assert_eq!(meta.hdmi_metadata_type1.white_point, [15_635, 16_450]);
        assert_eq!(
            meta.hdmi_metadata_type1.max_display_mastering_luminance,
            1000
        );
        // 0.005 nits * 10000 = 50
        assert_eq!(meta.hdmi_metadata_type1.min_display_mastering_luminance, 50);
        assert_eq!(meta.hdmi_metadata_type1.max_cll, 1000);
        assert_eq!(meta.as_bytes().len(), 32);
    }

    #[test]
    fn hlg_metadata_uses_hlg_eotf() {
        let hlg = ColorDescription::hdr_hlg(1000.0);
        let meta = HdrOutputMetadata::from_color_description(&hlg).expect("HLG metadata");
        assert_eq!(meta.hdmi_metadata_type1.eotf, HDMI_EOTF_BT_2100_HLG);
    }
}
