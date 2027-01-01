//! A commit as the kernel takes it: properties of objects, and their values.

use std::sync::Arc;

use drm::control::{Mode, RawResourceHandle};
use drm_ffi::{drm_color_lut, drm_mode_modeinfo};

use crate::properties::Id;
use crate::state::{GammaStep, HdrMetadata};

/// What a commit changes. Its memory is used again for the next one.
#[derive(Debug, Default)]
pub struct Request {
    pub(crate) objects: Vec<u32>,
    /// How many of `properties` and `values` belong to each of `objects`.
    pub(crate) counts: Vec<u32>,
    pub(crate) properties: Vec<Id>,
    pub(crate) values: Vec<u64>,
    /// Values that the kernel takes as a blob, by their place in `values`, which is 0 until the
    /// blob is made.
    blobs: Vec<(usize, Blob)>,
    damage: Vec<[i32; 4]>,
}

#[derive(Debug)]
enum Blob {
    Mode(Mode),
    Gamma(Arc<[GammaStep]>),
    Hdr(HdrMetadata),
    /// From here on, so many of `damage`.
    Damage(usize, usize),
}

impl Request {
    pub(crate) fn clear(&mut self) {
        self.objects.clear();
        self.counts.clear();
        self.properties.clear();
        self.values.clear();
        self.blobs.clear();
        self.damage.clear();
    }

    /// Whether it changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }

    pub(crate) fn names(&self, object: impl Into<RawResourceHandle>) -> bool {
        self.objects.contains(&u32::from(object.into()))
    }

    /// Properties of one object follow each other.
    pub(crate) fn set(&mut self, object: impl Into<RawResourceHandle>, property: Id, value: u64) {
        self.set_raw(u32::from(object.into()), property, value);
    }

    pub(crate) fn set_raw(&mut self, object: u32, property: Id, value: u64) {
        if self.objects.last() != Some(&object) {
            self.objects.push(object);
            self.counts.push(0);
        }
        if let Some(count) = self.counts.last_mut() {
            *count += 1;
        }
        self.properties.push(property);
        self.values.push(value);
    }

    fn set_blob(&mut self, object: impl Into<RawResourceHandle>, property: Id, blob: Blob) {
        self.set(object, property, 0);
        self.blobs.push((self.values.len() - 1, blob));
    }

    pub(crate) fn set_mode(
        &mut self,
        object: impl Into<RawResourceHandle>,
        property: Id,
        mode: Mode,
    ) {
        self.set_blob(object, property, Blob::Mode(mode));
    }

    pub(crate) fn set_gamma(
        &mut self,
        object: impl Into<RawResourceHandle>,
        property: Id,
        gamma: &Arc<[GammaStep]>,
    ) {
        self.set_blob(object, property, Blob::Gamma(Arc::clone(gamma)));
    }

    pub(crate) fn set_hdr(
        &mut self,
        object: impl Into<RawResourceHandle>,
        property: Id,
        hdr: HdrMetadata,
    ) {
        self.set_blob(object, property, Blob::Hdr(hdr));
    }

    pub(crate) fn set_damage(
        &mut self,
        object: impl Into<RawResourceHandle>,
        property: Id,
        damage: &[[i32; 4]],
    ) {
        let from = self.damage.len();
        self.damage.extend_from_slice(damage);
        self.set_blob(object, property, Blob::Damage(from, damage.len()));
    }

    /// Makes a blob for each value that is one. `made` gets their numbers, also when one fails.
    pub(crate) fn fill_blobs<E>(
        &mut self,
        made: &mut Vec<u64>,
        mut make: impl FnMut(&[u8]) -> Result<u64, E>,
    ) -> Result<(), E> {
        for (place, blob) in &self.blobs {
            let id = match blob {
                Blob::Mode(mode) => make(&mode_bytes(*mode)),
                Blob::Gamma(steps) => make(&gamma_bytes(steps)),
                Blob::Hdr(hdr) => make(&hdr_bytes(hdr)),
                Blob::Damage(from, count) => {
                    let rects = &self.damage[*from..from + count];
                    make(&bytes(rects.iter().flatten().map(|v| v.to_ne_bytes())))
                }
            }?;
            made.push(id);
            self.values[*place] = id;
        }
        Ok(())
    }
}

fn bytes<const N: usize>(parts: impl Iterator<Item = [u8; N]>) -> Vec<u8> {
    parts.flatten().collect()
}

/// `struct drm_mode_modeinfo`
pub(crate) fn mode_bytes(mode: Mode) -> Vec<u8> {
    let mode = drm_mode_modeinfo::from(mode);
    let mut out = Vec::with_capacity(size_of::<drm_mode_modeinfo>());
    out.extend(mode.clock.to_ne_bytes());
    let short = [
        mode.hdisplay,
        mode.hsync_start,
        mode.hsync_end,
        mode.htotal,
        mode.hskew,
        mode.vdisplay,
        mode.vsync_start,
        mode.vsync_end,
        mode.vtotal,
        mode.vscan,
    ];
    out.extend(short.iter().flat_map(|v| v.to_ne_bytes()));
    out.extend(
        [mode.vrefresh, mode.flags, mode.type_]
            .map(u32::to_ne_bytes)
            .as_flattened(),
    );
    out.extend(mode.name.iter().map(|c| *c as u8));
    out
}

/// `struct drm_color_lut`, one for each step.
fn gamma_bytes(steps: &[GammaStep]) -> Vec<u8> {
    let mut out = Vec::with_capacity(steps.len() * size_of::<drm_color_lut>());
    for step in steps {
        out.extend(
            [step.red, step.green, step.blue, 0]
                .map(u16::to_ne_bytes)
                .as_flattened(),
        );
    }
    out
}

/// `struct hdr_output_metadata`, with the padding that the C compiler puts at its end.
pub(crate) fn hdr_bytes(hdr: &HdrMetadata) -> [u8; 32] {
    let mut out = [0; 32];
    // The first four bytes, and the second of the frame, are the type of the metadata: 0.
    out[4] = hdr.eotf;
    let [[rx, ry], [gx, gy], [bx, by]] = hdr.primaries;
    let [wx, wy] = hdr.white;
    let numbers = [
        rx,
        ry,
        gx,
        gy,
        bx,
        by,
        wx,
        wy,
        hdr.max_luminance,
        hdr.min_luminance,
        hdr.max_cll,
        hdr.max_fall,
    ];
    for (at, number) in out[6..].chunks_exact_mut(2).zip(numbers) {
        at.copy_from_slice(&number.to_ne_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_have_the_kernels_layout() {
        assert_eq!(size_of::<drm_mode_modeinfo>(), 68);
        let mut info = drm_mode_modeinfo {
            clock: 0x0403_0201,
            hdisplay: 0x0605,
            vscan: 0x0807,
            vrefresh: 0x0c0b_0a09,
            type_: 0x100f_0e0d,
            ..Default::default()
        };
        info.name[31] = 0x11;
        let bytes = mode_bytes(info.into());
        assert_eq!(bytes.len(), 68);
        let at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().expect("four"));
        assert_eq!(
            (at(0), at(24), at(32)),
            (0x0403_0201, 0x0c0b_0a09, 0x100f_0e0d)
        );
        assert_eq!((bytes[4], bytes[5], bytes[22], bytes[23]), (5, 6, 7, 8));
        assert_eq!(bytes[67], 0x11);

        let step = GammaStep {
            red: 0x0201,
            green: 0x0403,
            blue: 0x0605,
        };
        assert_eq!(size_of::<drm_color_lut>(), 8);
        assert_eq!(gamma_bytes(&[step]), [1, 2, 3, 4, 5, 6, 0, 0]);

        let hdr = HdrMetadata {
            eotf: 2,
            primaries: [[1, 2], [3, 4], [5, 6]],
            white: [7, 8],
            max_luminance: 9,
            min_luminance: 10,
            max_cll: 11,
            max_fall: 12,
        };
        let bytes = hdr_bytes(&hdr);
        assert_eq!(bytes[..6], [0, 0, 0, 0, 2, 0]);
        let numbers: Vec<u8> = bytes[6..].iter().copied().step_by(2).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0]);
        assert_eq!(HdrMetadata::from_bytes(&bytes), Some(hdr));
        assert_eq!(HdrMetadata::from_bytes(&bytes[..30]), None, "cut off");
        let other = [&[1], &bytes[1..]].concat();
        assert_eq!(HdrMetadata::from_bytes(&other), None, "of another type");
    }
}
