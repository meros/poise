//! A panel's backlight setting in cd/m², so SDR white on an HDR output is as bright as the same
//! setting makes it in SDR.
//!
//! The kernel gives an eDP panel with HDR metadata a backlight in cd/m²: its top is the EDID's
//! frame-average luminance (`drm_calculate_luminance_range`, i915/xe `intel_dp_aux_backlight.c`).
//! Read only: the setting stays with whoever sets it (`brightnessctl`, the panel's keys).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use smithay::reexports::drm::control::connector;

/// Who dims SDR white when the backlight setting goes down while the output is HDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HdrDimming {
    /// The panel scales the whole picture, as in SDR: Poise sends white at the backlight's top.
    Panel,
    /// The panel shows PQ as sent: Poise sends white at the backlight's setting. So does the one
    /// panel this was tried on (docs/HARDWARE.md).
    #[default]
    Poise,
}

/// A connector's backlight, when it is set in cd/m².
#[derive(Debug, Clone)]
pub struct NitsBacklight {
    dir: PathBuf,
    max: u32,
}

fn read_u32(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

impl NitsBacklight {
    /// The backlight below the connector's sysfs directory, if its top is `kernel_max_nits`
    /// (`EdidHdr::kernel_max_nits`): any other scale is not in cd/m².
    #[must_use]
    pub fn find(connector_dir: &Path, kernel_max_nits: u32) -> Option<Self> {
        fs::read_dir(connector_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find_map(|dir| {
                let max = read_u32(&dir.join("max_brightness"))?;
                (max == kernel_max_nits).then_some(Self { dir, max })
            })
    }

    /// The file that signals `POLLPRI` when the setting changes (`sysfs_notify`).
    #[must_use]
    pub fn watch_file(&self) -> PathBuf {
        self.dir.join("actual_brightness")
    }

    /// What SDR white must be sent as for the setting now, in cd/m².
    #[must_use]
    pub fn sdr_white_nits(&self, dimming: HdrDimming) -> f32 {
        let nits = match dimming {
            HdrDimming::Panel => self.max,
            HdrDimming::Poise => read_u32(&self.dir.join("brightness")).unwrap_or(self.max),
        };
        nits.clamp(2, self.max.max(2)) as f32
    }
}

/// `/sys/class/drm/<card>-<name>` of the connector with this KMS id.
#[must_use]
pub fn connector_dir(conn: connector::Handle, name: &str) -> Option<PathBuf> {
    let id = u32::from(conn);
    fs::read_dir("/sys/class/drm")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| f.split_once('-').is_some_and(|(_, n)| n == name))
        })
        .find(|p| read_u32(&p.join("connector_id")) == Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(max: u32, now: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let bl = dir.path().join("intel_backlight");
        fs::create_dir(&bl).unwrap();
        fs::write(bl.join("max_brightness"), format!("{max}\n")).unwrap();
        fs::write(bl.join("brightness"), format!("{now}\n")).unwrap();
        fs::write(dir.path().join("status"), "connected\n").unwrap();
        dir
    }

    #[test]
    fn white_follows_the_setting_when_poise_dims() {
        let dir = panel(496, 124);
        let bl = NitsBacklight::find(dir.path(), 496).expect("a backlight in cd/m²");
        assert_eq!(bl.sdr_white_nits(HdrDimming::Panel), 496.0);
        assert_eq!(bl.sdr_white_nits(HdrDimming::Poise), 124.0);
    }

    #[test]
    fn full_brightness_is_the_same_white_whoever_dims() {
        let dir = panel(496, 496);
        let bl = NitsBacklight::find(dir.path(), 496).unwrap();
        assert_eq!(
            bl.sdr_white_nits(HdrDimming::Panel),
            bl.sdr_white_nits(HdrDimming::Poise)
        );
    }

    #[test]
    fn a_backlight_on_another_scale_is_not_taken_for_nits() {
        let dir = panel(96_000, 48_000);
        assert!(NitsBacklight::find(dir.path(), 496).is_none());
    }
}
