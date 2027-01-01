//! The monitors that can be plugged into a [`super::FakeCard`].

use drm::control::Mode;

/// A monitor, as it describes itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub model: String,
    pub serial: String,
    /// Width, height and refreshes a second. The first is the one it likes best.
    pub modes: Vec<(u16, u16, u32)>,
    pub millimetres: (u32, u32),
    /// It takes HDR10.
    pub hdr: bool,
    /// It can wait for a frame.
    pub varies: bool,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            model: "Pretend".to_owned(),
            serial: "1".to_owned(),
            modes: vec![(1024, 768, 60), (800, 600, 60), (640, 480, 60)],
            millimetres: (300, 200),
            hdr: false,
            varies: false,
        }
    }
}

impl Monitor {
    /// One with these modes: width, height and refreshes a second.
    #[must_use]
    pub fn with_modes(modes: &[(u16, u16, u32)]) -> Self {
        Self {
            modes: modes.to_vec(),
            ..Self::default()
        }
    }

    pub(super) fn timings(&self) -> Vec<Mode> {
        let all = self.modes.iter().enumerate();
        all.map(|(i, &(width, height, hertz))| timing(width, height, hertz, i == 0))
            .collect()
    }

    /// The base block, and a second one that says which light it takes.
    pub(super) fn edid(&self) -> Vec<u8> {
        let mut edid = vec![0; 256];
        edid[1..7].fill(0xff);
        // "PSE", five bits a letter.
        edid[8..10].copy_from_slice(&(16_u16 << 10 | 19 << 5 | 5).to_be_bytes());
        // Digital, 10 bits a colour.
        edid[20] = 0xb0;
        // Red, green, blue and white of BT.2020, in 1/1024.
        edid[25..35].copy_from_slice(&[0, 0, 0xb5, 0x4b, 0x2b, 0xcc, 0x21, 0x0c, 0x50, 0x54]);
        for (at, tag, text) in [(54, 0xfc, &self.model), (72, 0xff, &self.serial)] {
            edid[at + 3] = tag;
            edid[at + 5..at + 18].fill(b' ');
            let text = text.bytes().chain(*b"\n").take(13);
            for (to, from) in edid[at + 5..].iter_mut().zip(text) {
                *to = from;
            }
        }
        edid[126] = 1;
        let more = &mut edid[128..];
        // CTA-861: one block of data, of static metadata where it takes HDR10.
        more[..4].copy_from_slice(&[2, 3, 11, 0]);
        if self.hdr {
            // PQ, type 1; a peak of 1000 cd/m², 600 on average and next to none at the least.
            more[4..11].copy_from_slice(&[0xe6, 6, 0b100, 1, 138, 115, 1]);
        } else {
            more[2] = 4;
        }
        for block in edid.chunks_exact_mut(128) {
            let sum = block.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
            block[127] = sum.wrapping_neg();
        }
        edid
    }
}

/// With a blank of 160 pixels and 30 lines, as screens on a cable have it.
fn timing(width: u16, height: u16, hertz: u32, liked: bool) -> Mode {
    let (across, down) = (width + 160, height + 30);
    Mode::from(drm_ffi::drm_mode_modeinfo {
        clock: u32::from(across) * u32::from(down) * hertz / 1000,
        hdisplay: width,
        hsync_start: width + 48,
        hsync_end: width + 80,
        htotal: across,
        vdisplay: height,
        vsync_start: height + 3,
        vsync_end: height + 8,
        vtotal: down,
        vrefresh: hertz,
        type_: drm_ffi::DRM_MODE_TYPE_DRIVER
            | if liked {
                drm_ffi::DRM_MODE_TYPE_PREFERRED
            } else {
                0
            },
        ..Default::default()
    })
}
