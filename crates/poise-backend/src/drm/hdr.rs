//! Linux DRM/KMS HDR10 connector metadata (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`).
//!
//! Matches `<drm/drm_mode.h>` CTA-861-G static metadata type 1 (`struct hdr_output_metadata`).
//! Gracefully no-ops on connectors that do not expose HDR properties (e.g. SDR panels or `vkms`).

use std::time::{Duration, Instant};

use poise_math::{Chromaticity, ColorDescription, ColorPrimaries, TransferFunction};
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, PropertyValueSet, connector, property,
};
use tracing::warn;

use crate::drm::edid::EdidHdr;
use crate::outputs::HDR_BY_DEFAULT;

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

    /// The metadata in a connector's `HDR_OUTPUT_METADATA` blob.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == std::mem::size_of::<Self>()).then(|| {
            // SAFETY: `#[repr(C)]` of plain integers, any bit pattern is valid, the length is
            // checked and the read does not need alignment.
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<Self>()) }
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
                            } else if ename == "BT2020_RGB" {
                                caps.colorspace_bt2020_rgb_val = Some(item.value());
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

/// What a screen's EDID makes of an HDR10 signal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayHdr {
    pub peak_nits: f32,
    pub frame_average_nits: Option<f32>,
    pub min_nits: f32,
    pub primaries: ColorPrimaries,
}

/// Peak for a screen that takes PQ but does not say how bright it gets (DisplayHDR 400).
const UNKNOWN_PEAK_NITS: f32 = 400.0;
/// SDR white where nothing better is known (ITU-R BT.2408).
pub const DEFAULT_SDR_WHITE_NITS: f32 = 203.0;

impl DisplayHdr {
    /// `None` for a screen that must stay SDR: no PQ, or fewer than 10 bits a channel.
    #[must_use]
    pub fn from_edid(edid: &EdidHdr) -> Option<Self> {
        if !edid.pq || edid.bits.is_some_and(|b| b < 10) {
            return None;
        }
        let [r, g, b, w] = edid.chromaticities.map(|(x, y)| Chromaticity { x, y });
        let area = ((g.x - r.x) * (b.y - r.y) - (b.x - r.x) * (g.y - r.y)).abs() / 2.0;
        // An EDID without real chromaticities has zeros or one point three times.
        let primaries = if area > 0.05 && w.y > 0.1 {
            ColorPrimaries {
                red: r,
                green: g,
                blue: b,
                white: w,
            }
        } else {
            ColorPrimaries::BT2020
        };
        Some(Self {
            peak_nits: edid.peak_nits.unwrap_or(UNKNOWN_PEAK_NITS),
            frame_average_nits: edid.frame_average_nits,
            min_nits: edid.min_nits.unwrap_or(0.005),
            primaries,
        })
    }

    #[must_use]
    pub fn description(&self, sdr_white_nits: f32) -> ColorDescription {
        ColorDescription::hdr10_for_display(
            self.peak_nits,
            self.frame_average_nits,
            self.min_nits,
            self.primaries,
            sdr_white_nits,
        )
    }
}

/// `POISE_TEST_HDR` on a seat of its own (vkms): act as if the connector took HDR10, and refuse it
/// at one step, so the way back to SDR runs as it does on a real screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PretendHdr {
    Accept,
    /// The kernel's test commit says no.
    RefuseTest,
    /// The test passes and the frame that turns HDR on is refused.
    RefuseFrame,
}

impl PretendHdr {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "accept" => Some(Self::Accept),
            "refuse-test" => Some(Self::RefuseTest),
            "refuse-frame" => Some(Self::RefuseFrame),
            _ => None,
        }
    }

    /// The screen that is pretended.
    #[must_use]
    pub const fn display() -> DisplayHdr {
        DisplayHdr {
            peak_nits: 993.0,
            frame_average_nits: Some(497.0),
            min_nits: 0.000_2,
            primaries: ColorPrimaries::DISPLAY_P3,
        }
    }
}

/// How long a VT switch may take to pause the session before HDR comes back.
const LEAVE_LIMIT: Duration = Duration::from_secs(2);
/// How long a screen shows an SDR picture after a sleep before HDR comes on. After a console switch,
/// which brings the picture back, it has shown one for 2 to 3 s; less than this was never tried.
const SDR_AFTER_SLEEP: Duration = Duration::from_secs(1);
/// Failed frames in a row that take an output that has shown HDR back to SDR. One can be a
/// passing link problem after a resume.
const MAX_FAILURES: u32 = 2;

/// The way back to HDR after a sleep: a laptop's built-in OLED (eDP 1.5, `xe`, kernel 7.3.9) stayed
/// black when its first picture after a sleep was HDR, though every commit and flip went well.
/// HDR came back with a console switch, which lights the screen in SDR first. So does this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdrFirst {
    /// No SDR picture has shown since the sleep.
    Waiting,
    /// One shows, and HDR may come on then.
    Until(Instant),
}

/// HDR on one connector: what is asked for, what the kernel has, and whether a frame has shown.
///
/// The connector is switched only while its CRTC is dark (`KmsOutputPresenter::sync_color`), so no
/// frame is ever shown with the other encoding: sRGB white read as PQ is 10000 cd/m².
#[derive(Debug, Default)]
pub struct ConnectorHdrState {
    pub caps: ConnectorHdrCaps,
    /// `None`: this screen stays SDR.
    display: Option<DisplayHdr>,
    pretend: Option<PretendHdr>,
    /// `hdr on|off`, `None` when not set: [`HDR_BY_DEFAULT`].
    setting: Option<bool>,
    sdr_white_nits: f32,
    /// What the connector carries, `Some(None)` for SDR. `None`: unknown, set it anew.
    applied: Option<Option<HdrOutputMetadata>>,
    blob: Option<u64>,
    /// A frame has been shown since HDR was turned on, or the output lit.
    shown: bool,
    ever_shown: bool,
    failures: u32,
    refused: Option<String>,
    left_at: Option<Instant>,
    sdr_first: Option<SdrFirst>,
    /// Something above changed since the presenter last looked.
    dirty: bool,
}

impl ConnectorHdrState {
    /// `ten_bit`: the primary plane and the renderer share a 10-bit format.
    pub fn probe<D: ControlDevice>(
        dev: &D,
        conn: connector::Handle,
        display: Option<DisplayHdr>,
        pretend: Option<PretendHdr>,
        ten_bit: bool,
    ) -> Self {
        let caps = ConnectorHdrCaps::probe(dev, conn);
        let supported = pretend.is_some() || (caps.supports_hdr10() && ten_bit);
        let mut hdr = Self {
            display: display.filter(|_| supported),
            pretend,
            sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            caps,
            dirty: true,
            ..Self::default()
        };
        hdr.applied = hdr.read_connector(dev, conn);
        hdr
    }

    #[must_use]
    pub const fn supported(&self) -> bool {
        self.display.is_some()
    }

    /// The metadata that the connector carries. `None`: SDR, or nobody knows.
    #[must_use]
    pub fn applied(&self) -> Option<HdrOutputMetadata> {
        self.applied.flatten().filter(|_| self.pretend.is_none())
    }

    /// Whether the connector carries HDR10 now.
    #[must_use]
    pub const fn on(&self) -> bool {
        matches!(self.applied, Some(Some(_)))
    }

    #[must_use]
    pub fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// The `hdr` setting. A refusal stands until the setting changes: trying again on every
    /// reload would blank the screen each time.
    pub fn set_setting(&mut self, setting: Option<bool>) {
        if self.setting != setting {
            self.setting = setting;
            self.refused = None;
            self.dirty = true;
        }
    }

    pub fn set_sdr_white(&mut self, nits: f32) {
        if (self.sdr_white_nits - nits).abs() > 0.01 {
            self.sdr_white_nits = nits;
            // In SDR the backlight alone does it, and nothing has to be drawn.
            self.dirty |= self.target().is_some();
        }
    }

    /// The output's colours as they should be now: HDR10, or `None` for SDR.
    #[must_use]
    pub fn target(&self) -> Option<ColorDescription> {
        let leaving = self.left_at.is_some_and(|t| t.elapsed() < LEAVE_LIMIT);
        let wanted = self.setting.unwrap_or(HDR_BY_DEFAULT);
        if !wanted || self.refused.is_some() || leaving || self.sdr_first.is_some() {
            return None;
        }
        self.display.map(|d| d.description(self.sdr_white_nits))
    }

    /// Whether the presenter must look at [`Self::target`] again.
    #[must_use]
    pub fn take_dirty(&mut self) -> bool {
        if self.left_at.is_some_and(|t| t.elapsed() >= LEAVE_LIMIT) {
            self.left_at = None;
            self.dirty = true;
        }
        std::mem::take(&mut self.dirty)
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub const fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether the connector must be switched to show `target`.
    #[must_use]
    pub fn must_switch(&self, target: Option<&ColorDescription>) -> bool {
        self.applied != Some(target.and_then(HdrOutputMetadata::from_color_description))
    }

    /// Ask the kernel whether it would take `target` on the lit output, without changing anything.
    pub fn test<D: ControlDevice>(
        &self,
        dev: &D,
        conn: connector::Handle,
        target: Option<&ColorDescription>,
    ) -> Result<(), String> {
        if self.pretend.is_some() {
            return if target.is_some() && self.pretend == Some(PretendHdr::RefuseTest) {
                Err("refused by POISE_TEST_HDR".to_string())
            } else {
                Ok(())
            };
        }
        self.request(
            dev,
            conn,
            target,
            AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET,
        )
        .map(|blob| {
            if let Some(blob) = blob {
                let _ = dev.destroy_property_blob(blob);
            }
        })
    }

    /// Set the connector for `target`: metadata, colour space and depth in one commit, so it never
    /// has one without the others.
    pub fn switch<D: ControlDevice>(
        &mut self,
        dev: &D,
        conn: connector::Handle,
        target: Option<&ColorDescription>,
    ) -> Result<(), String> {
        self.applied = None;
        self.shown = false;
        self.ever_shown = false;
        self.failures = 0;
        if self.pretend.is_none() {
            let blob = self.request(dev, conn, target, AtomicCommitFlags::ALLOW_MODESET)?;
            if let Some(old) = std::mem::replace(&mut self.blob, blob) {
                let _ = dev.destroy_property_blob(old);
            }
        }
        self.applied = Some(target.and_then(HdrOutputMetadata::from_color_description));
        Ok(())
    }

    /// Commit the three connector properties. Returns the metadata blob, which the caller owns.
    fn request<D: ControlDevice>(
        &self,
        dev: &D,
        conn: connector::Handle,
        target: Option<&ColorDescription>,
        flags: AtomicCommitFlags,
    ) -> Result<Option<u64>, String> {
        let meta = target.and_then(HdrOutputMetadata::from_color_description);
        let Some(meta_prop) = self.caps.hdr_metadata_prop else {
            return if meta.is_none() {
                Ok(None)
            } else {
                Err("the connector has no HDR_OUTPUT_METADATA".to_string())
            };
        };
        let blob = match &meta {
            Some(m) => match dev.create_property_blob(m) {
                Ok(property::Value::Blob(id)) => Some(id),
                Ok(_) => return Err("HDR metadata blob has no id".to_string()),
                Err(err) => return Err(format!("HDR metadata blob: {err}")),
            },
            None => None,
        };
        let conn_id = conn.into();
        let mut req = AtomicModeReq::new();
        req.add_raw_property(conn_id, meta_prop, blob.unwrap_or(0));
        let space = if meta.is_some() {
            self.caps.colorspace_bt2020_rgb_val
        } else {
            self.caps.colorspace_default_val
        };
        if let (Some(prop), Some(val)) = (self.caps.colorspace_prop, space) {
            req.add_raw_property(conn_id, prop, val);
        }
        // An upper limit, so it is only ever raised.
        if meta.is_some()
            && let (Some(prop), Some((_, hi))) = (self.caps.max_bpc_prop, self.caps.max_bpc_range)
            && raw_property(dev, conn, prop).is_some_and(|bpc| bpc < 10)
        {
            req.add_raw_property(conn_id, prop, hi.min(10));
        }
        dev.atomic_commit(flags, req).map_err(|err| {
            if let Some(blob) = blob {
                let _ = dev.destroy_property_blob(blob);
            }
            format!("HDR connector commit: {err}")
        })?;
        Ok(blob)
    }

    /// What the kernel has on the connector: another Poise, or another compositor, may have set it.
    fn read_connector<D: ControlDevice>(
        &self,
        dev: &D,
        conn: connector::Handle,
    ) -> Option<Option<HdrOutputMetadata>> {
        if self.pretend.is_some() {
            return Some(None);
        }
        let Some(meta_prop) = self.caps.hdr_metadata_prop else {
            return Some(None);
        };
        let blob = raw_property(dev, conn, meta_prop)?;
        let space = self
            .caps
            .colorspace_prop
            .and_then(|p| raw_property(dev, conn, p));
        if blob == 0 {
            return (space == self.caps.colorspace_default_val).then_some(None);
        }
        let bytes = dev.get_property_blob(blob).ok()?;
        let meta = HdrOutputMetadata::from_bytes(&bytes)?;
        let deep = self
            .caps
            .max_bpc_prop
            .and_then(|p| raw_property(dev, conn, p))
            .is_none_or(|bpc| bpc >= 10);
        (space == self.caps.colorspace_bt2020_rgb_val && deep).then_some(Some(meta))
    }

    /// The session is back (VT switch, resume): somebody else may have changed the connector.
    pub fn session_back<D: ControlDevice>(&mut self, dev: &D, conn: connector::Handle) {
        self.left_at = None;
        self.sdr_first = None;
        if self.pretend.is_none() {
            self.applied = self.read_connector(dev, conn);
        }
        self.shown = false;
        self.dirty = true;
    }

    /// The computer slept. A screen that is to show HDR, and every dark one, is set anew, whatever
    /// the kernel says that its connector has. A lit SDR screen goes dark only when its connector is
    /// not as it was. Returns whether HDR comes back later, after an SDR picture.
    pub fn after_sleep<D: ControlDevice>(
        &mut self,
        dev: &D,
        conn: connector::Handle,
        lit: bool,
    ) -> bool {
        if self.forget_after_sleep(lit) && self.pretend.is_none() {
            self.applied = self.read_connector(dev, conn);
        }
        self.sdr_first.is_some()
    }

    /// Returns whether the kernel is to be asked what the connector has.
    fn forget_after_sleep(&mut self, lit: bool) -> bool {
        self.sdr_first = None;
        if self.target().is_some() {
            self.sdr_first = Some(SdrFirst::Waiting);
        }
        let ask = lit && self.sdr_first.is_none();
        if !ask {
            self.applied = None;
        }
        self.shown = false;
        self.dirty = true;
        ask
    }

    /// Whether an SDR picture shows after a sleep, before HDR.
    #[must_use]
    pub const fn sdr_first_shows(&self) -> bool {
        matches!(self.sdr_first, Some(SdrFirst::Until(_)))
    }

    /// Whether the SDR picture after a sleep has shown for long enough: the next frame turns HDR on.
    #[must_use]
    pub fn sdr_first_is_over(&mut self, now: Instant) -> bool {
        let over = matches!(self.sdr_first, Some(SdrFirst::Until(at)) if now >= at);
        if over {
            self.sdr_first = None;
            self.dirty = true;
        }
        over
    }

    /// When the loop must wake up to ask [`Self::sdr_first_is_over`].
    #[must_use]
    pub fn sdr_first_ends_in(&self, now: Instant) -> Option<Duration> {
        match self.sdr_first {
            Some(SdrFirst::Until(at)) => Some(at.saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Hand the screen over as SDR before a VT switch: the console, a greeter or another
    /// compositor would draw sRGB onto a screen that reads PQ.
    pub fn leave<D: ControlDevice>(&mut self, dev: &D, conn: connector::Handle) {
        if self.sdr_first.take().is_some() {
            // SDR already, and it stays so until the console has the screen.
            self.left_at = Some(Instant::now());
            return;
        }
        if !self.on() {
            return;
        }
        if let Err(err) = self.switch(dev, conn, None) {
            warn!("could not turn HDR off before the VT switch: {err}");
        }
        self.left_at = Some(Instant::now());
        self.dirty = true;
    }

    /// The output went dark; the next frame must light it again.
    pub const fn went_dark(&mut self) {
        self.shown = false;
    }

    /// A frame is on the screen. Returns `true` for the first one after HDR was turned on.
    pub fn frame_shown(&mut self) -> bool {
        if self.sdr_first == Some(SdrFirst::Waiting) && self.applied == Some(None) {
            self.sdr_first = Some(SdrFirst::Until(Instant::now() + SDR_AFTER_SLEEP));
        }
        let first = self.on() && !self.ever_shown;
        self.shown = true;
        self.ever_shown = true;
        self.failures = 0;
        first
    }

    /// HDR is on and no frame has shown with it yet.
    #[must_use]
    pub const fn unproven(&self) -> bool {
        self.on() && !self.shown
    }

    /// A frame failed. Returns `true` when the output must go back to SDR now: HDR is on, no
    /// frame has shown since the screen lit, and it is not a passing failure.
    #[must_use]
    pub const fn frame_failed(&mut self) -> bool {
        if !self.unproven() {
            return false;
        }
        self.failures += 1;
        !self.ever_shown || self.failures >= MAX_FAILURES
    }

    pub fn refuse(&mut self, reason: String) {
        self.refused = Some(reason);
        self.dirty = true;
    }

    /// `POISE_TEST_HDR=refuse-frame`: whether to refuse this frame's commit.
    #[must_use]
    pub fn pretend_refusal(&self) -> bool {
        self.pretend == Some(PretendHdr::RefuseFrame) && self.on()
    }

    #[must_use]
    pub fn debug_json(&self) -> serde_json::Value {
        serde_json::json!({
            "supported": self.supported(),
            "on": self.on(),
            "setting": self.setting,
            "refused": self.refused,
            "sdr_first": self.sdr_first.is_some(),
            "sdr_white_nits": self.sdr_white_nits,
            "peak_nits": self.display.map(|d| d.peak_nits),
            "pretend": self.pretend.map(|p| format!("{p:?}")),
        })
    }
}

fn raw_property<D: ControlDevice>(
    dev: &D,
    conn: connector::Handle,
    prop: property::Handle,
) -> Option<u64> {
    let props = dev.get_properties(conn).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles
        .iter()
        .zip(values)
        .find_map(|(h, v)| (*h == prop).then_some(*v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oled() -> DisplayHdr {
        PretendHdr::display()
    }

    fn state(pretend: PretendHdr) -> ConnectorHdrState {
        ConnectorHdrState {
            display: Some(oled()),
            pretend: Some(pretend),
            sdr_white_nits: 496.0,
            applied: Some(None),
            setting: Some(true),
            ..ConnectorHdrState::default()
        }
    }

    /// The switch as the presenter does it, without a device.
    fn turn_on(hdr: &mut ConnectorHdrState) {
        let target = hdr.target().expect("HDR wanted");
        assert!(hdr.must_switch(Some(&target)));
        hdr.applied = Some(HdrOutputMetadata::from_color_description(&target));
    }

    #[test]
    fn hdr_waits_for_the_setting_and_needs_support() {
        let mut unset = state(PretendHdr::Accept);
        unset.set_setting(None);
        assert!(unset.target().is_none(), "SDR until `hdr on`");
        unset.set_setting(Some(true));
        assert!(unset.target().is_some());
        let mut on = ConnectorHdrState::default();
        on.set_setting(Some(true));
        assert!(on.target().is_none(), "asked for, but not supported");
    }

    #[test]
    fn off_and_on_at_runtime() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        hdr.set_setting(Some(false));
        assert!(hdr.take_dirty() && hdr.target().is_none() && hdr.must_switch(None));
        hdr.applied = Some(None);
        hdr.set_setting(Some(true));
        assert!(hdr.take_dirty() && hdr.target().is_some());
    }

    #[test]
    fn a_new_sdr_white_does_not_switch_the_connector() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        hdr.set_sdr_white(120.0);
        assert!(hdr.take_dirty());
        let target = hdr.target().unwrap();
        assert_eq!(target.luminances.reference_white_nits, 120.0);
        assert!(!hdr.must_switch(Some(&target)));
    }

    #[test]
    fn a_new_sdr_white_costs_an_sdr_screen_nothing() {
        let mut sdr = state(PretendHdr::Accept);
        sdr.set_setting(Some(false));
        let _ = sdr.take_dirty();
        sdr.set_sdr_white(120.0);
        assert!(!sdr.is_dirty() && sdr.target().is_none());
    }

    #[test]
    fn the_first_frame_refused_means_sdr_until_the_setting_changes() {
        let mut hdr = state(PretendHdr::RefuseFrame);
        turn_on(&mut hdr);
        assert!(hdr.pretend_refusal());
        assert!(hdr.frame_failed());
        hdr.refuse("no".into());
        assert!(hdr.target().is_none());
        hdr.set_setting(Some(true));
        assert!(hdr.target().is_none(), "a reload does not try again");
        hdr.set_setting(Some(false));
        hdr.set_setting(Some(true));
        assert!(hdr.target().is_some());
    }

    #[test]
    fn a_frame_that_fails_later_is_not_the_fault_of_hdr() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        assert!(hdr.frame_shown());
        assert!(!hdr.frame_shown());
        assert!(!hdr.frame_failed());
        // Lighting it again may fail once, not twice.
        hdr.went_dark();
        assert!(!hdr.frame_failed());
        assert!(hdr.frame_failed());
    }

    /// The bug: HDR was on before the sleep, the kernel still has it on the connector, and lighting
    /// the screen with nothing set anew left it black.
    #[test]
    fn after_a_sleep_the_screen_shows_sdr_before_hdr_comes_on_again() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        assert!(hdr.frame_shown());
        let _ = hdr.take_dirty();
        hdr.went_dark();

        assert!(!hdr.forget_after_sleep(false));
        assert!(hdr.take_dirty() && hdr.target().is_none());
        assert!(hdr.must_switch(None), "set anew");
        let now = Instant::now();
        assert!(
            !hdr.sdr_first_is_over(now + SDR_AFTER_SLEEP * 9),
            "still dark"
        );
        assert_eq!(
            hdr.sdr_first_ends_in(now),
            None,
            "a dark screen needs no timer"
        );

        hdr.applied = Some(None);
        assert!(!hdr.frame_shown());
        assert!(!hdr.sdr_first_is_over(now) && hdr.target().is_none());
        assert!(hdr.sdr_first_ends_in(now).is_some());
        assert!(!hdr.frame_shown(), "more frames do not make it longer");
        let end = Instant::now() + SDR_AFTER_SLEEP;
        assert!(hdr.sdr_first_is_over(end) && hdr.take_dirty());
        assert_eq!(hdr.sdr_first_ends_in(end), None);
        turn_on(&mut hdr);
        assert!(hdr.on());
    }

    #[test]
    fn a_frame_from_before_the_sleep_does_not_count_as_the_sdr_picture() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        assert!(!hdr.forget_after_sleep(true), "lit or not, HDR is set anew");
        let _ = hdr.frame_shown();
        assert_eq!(hdr.sdr_first_ends_in(Instant::now()), None);
    }

    #[test]
    fn a_second_sleep_or_hdr_off_during_the_sdr_picture() {
        let mut hdr = state(PretendHdr::Accept);
        let sdr_shows = |hdr: &mut ConnectorHdrState| {
            hdr.forget_after_sleep(false);
            hdr.applied = Some(None);
            let _ = hdr.frame_shown();
            assert!(hdr.sdr_first_ends_in(Instant::now()).is_some());
        };
        sdr_shows(&mut hdr);
        hdr.forget_after_sleep(true);
        assert_eq!(hdr.sdr_first, Some(SdrFirst::Waiting), "from the start");
        assert!(hdr.must_switch(None));

        sdr_shows(&mut hdr);
        hdr.set_setting(Some(false));
        assert!(!hdr.must_switch(hdr.target().as_ref()));
        assert!(hdr.sdr_first_is_over(Instant::now() + SDR_AFTER_SLEEP));
        assert!(hdr.target().is_none(), "HDR does not come back");
    }

    #[test]
    fn a_screen_in_sdr_is_set_anew_after_a_sleep_and_nothing_more() {
        for setting in [None, Some(false)] {
            let mut sdr = state(PretendHdr::Accept);
            sdr.set_setting(setting);
            let _ = sdr.take_dirty();
            assert!(sdr.forget_after_sleep(true));
            assert!(!sdr.must_switch(None), "a lit screen does not blink");
            assert!(!sdr.forget_after_sleep(false));
            assert!(sdr.take_dirty() && sdr.must_switch(None));
            sdr.applied = Some(None);
            let _ = sdr.frame_shown();
            assert_eq!(sdr.sdr_first_ends_in(Instant::now()), None);
        }
    }

    #[test]
    fn power_off_and_on_without_a_sleep_switches_nothing() {
        let mut hdr = state(PretendHdr::Accept);
        turn_on(&mut hdr);
        let _ = (hdr.frame_shown(), hdr.take_dirty());
        hdr.went_dark();
        assert!(!hdr.is_dirty());
        assert!(!hdr.must_switch(hdr.target().as_ref()));
    }

    #[test]
    fn screens_without_pq_or_ten_bits_stay_sdr() {
        let good = EdidHdr {
            pq: true,
            bits: Some(10),
            peak_nits: Some(993.0),
            frame_average_nits: Some(497.0),
            min_nits: Some(0.000_2),
            chromaticities: [(0.68, 0.32), (0.25, 0.71), (0.14, 0.04), (0.313, 0.329)],
            kernel_max_nits: Some(496),
        };
        let d = DisplayHdr::from_edid(&good).expect("HDR screen");
        assert_eq!(d.primaries.red, Chromaticity { x: 0.68, y: 0.32 });
        assert!(DisplayHdr::from_edid(&EdidHdr { pq: false, ..good }).is_none());
        assert!(
            DisplayHdr::from_edid(&EdidHdr {
                bits: Some(8),
                ..good
            })
            .is_none()
        );
        // HDMI screens often do not say their depth.
        assert!(DisplayHdr::from_edid(&EdidHdr { bits: None, ..good }).is_some());
        let blank = EdidHdr {
            chromaticities: [(0.0, 0.0); 4],
            ..good
        };
        assert_eq!(
            DisplayHdr::from_edid(&blank).unwrap().primaries,
            ColorPrimaries::BT2020
        );
    }

    #[test]
    fn metadata_reads_back_from_its_bytes() {
        let meta = HdrOutputMetadata::from_color_description(&oled().description(496.0)).unwrap();
        assert_eq!(HdrOutputMetadata::from_bytes(meta.as_bytes()), Some(meta));
        assert_eq!(HdrOutputMetadata::from_bytes(&[0; 4]), None);
        assert_eq!(
            meta.hdmi_metadata_type1.max_display_mastering_luminance,
            993
        );
        assert_eq!(meta.hdmi_metadata_type1.max_fall, 497);
        assert_eq!(meta.hdmi_metadata_type1.min_display_mastering_luminance, 2);
    }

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
