//! Minimal EDID parsing for output identification (make / model / serial), so Sway-style
//! identifiers (`output "Dell Inc. DELL U2720Q 1234ABC" ...`) and kanshi profiles match.

/// Identification strings decoded from an EDID base block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EdidInfo {
    pub make: String,
    pub model: String,
    pub serial: String,
}

/// What a screen says about its HDR: the CTA-861 HDR static metadata block and the base block's
/// chromaticities and bit depth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdidHdr {
    /// Takes SMPTE ST 2084 (PQ).
    pub pq: bool,
    /// Bits per colour channel, when the EDID says.
    pub bits: Option<u8>,
    pub peak_nits: Option<f32>,
    pub frame_average_nits: Option<f32>,
    pub min_nits: Option<f32>,
    /// `[red, green, blue, white]` as CIE 1931 `(x, y)`.
    pub chromaticities: [(f32, f32); 4],
    /// The kernel's reading of the frame-average code in whole cd/m²: the top of a backlight
    /// that is set in cd/m² (`drm_calculate_luminance_range`).
    pub kernel_max_nits: Option<u32>,
}

const EDID_BLOCK: usize = 128;
const CTA_EXTENSION: u8 = 0x02;
const DISPLAYID_EXTENSION: u8 = 0x70;
const DISPLAYID_CTA_BLOCK: u8 = 0x81;

/// CTA-861-H luminance code (`Desired Content Max/Max Frame-average Luminance`) in cd/m².
fn cta_max_nits(code: u8) -> Option<f32> {
    (code != 0).then(|| 50.0 * (f32::from(code) / 32.0).exp2())
}

/// `50 * 2^(code / 32)` as the kernel rounds it: `round(50 * 2^(r / 32)) << q`.
fn kernel_max_nits(code: u8) -> Option<u32> {
    (code != 0).then(|| {
        let base = (50.0 * (f64::from(code % 32) / 32.0).exp2()).round() as u32;
        base << (code / 32)
    })
}

/// The HDR static metadata block's bytes after its extended tag, in one CTA data block collection.
fn find_hdr_static(mut blocks: &[u8]) -> Option<&[u8]> {
    while let Some((&head, rest)) = blocks.split_first() {
        let len = usize::from(head & 0x1f);
        let data = rest.get(..len)?;
        if head >> 5 == 7 && data.first() == Some(&0x06) && len >= 3 {
            return Some(&data[1..]);
        }
        blocks = &rest[len..];
    }
    None
}

fn hdr_static_in_extension(block: &[u8]) -> Option<&[u8]> {
    match block[0] {
        CTA_EXTENSION => {
            let end = usize::from(block[2]);
            // 0 means that the block holds neither data blocks nor timings.
            find_hdr_static(block.get(4..end)?)
        }
        DISPLAYID_EXTENSION => {
            let len = usize::from(block[2]);
            let mut rest = block.get(5..(5 + len).min(EDID_BLOCK - 1))?;
            while rest.len() >= 3 {
                let size = usize::from(rest[2]);
                let data = rest.get(3..3 + size)?;
                if rest[0] == DISPLAYID_CTA_BLOCK
                    && let Some(found) = find_hdr_static(data)
                {
                    return Some(found);
                }
                rest = &rest[3 + size..];
            }
            None
        }
        _ => None,
    }
}

/// The HDR side of an EDID, or `None` when it has no HDR static metadata block (an SDR screen).
#[must_use]
pub fn parse_hdr(edid: &[u8]) -> Option<EdidHdr> {
    parse_edid(edid)?;
    let hdr = edid
        .chunks_exact(EDID_BLOCK)
        .skip(1)
        .find_map(hdr_static_in_extension)?;
    // Static metadata type 1 is the only kind KMS sends.
    let pq = hdr[0] & 0x04 != 0 && hdr[1] & 0x01 != 0;
    let code = |i: usize| hdr.get(i).copied().unwrap_or(0);
    let peak_nits = cta_max_nits(code(2));
    let min_nits = peak_nits.filter(|_| hdr.len() > 4).map(|peak| {
        let cv = f32::from(code(4)) / 255.0;
        peak * cv * cv / 100.0
    });
    let bits = (edid[20] & 0x80 != 0)
        .then_some((edid[20] >> 4) & 0x07)
        .filter(|d| (1..=6).contains(d))
        .map(|d| 4 + 2 * d);
    let chroma = |hi: usize, lo: u8, shift: u8| {
        (u16::from(edid[hi]) << 2 | u16::from((lo >> shift) & 0x03)) as f32 / 1024.0
    };
    let point =
        |hi: usize, lo: u8, shift: u8| (chroma(hi, lo, shift + 2), chroma(hi + 1, lo, shift));
    Some(EdidHdr {
        pq,
        bits,
        peak_nits,
        frame_average_nits: cta_max_nits(code(3)),
        min_nits,
        chromaticities: [
            point(27, edid[25], 4),
            point(29, edid[25], 0),
            point(31, edid[26], 4),
            point(33, edid[26], 0),
        ],
        kernel_max_nits: kernel_max_nits(code(3)),
    })
}

/// Common PNP vendor ids (subset of hwdata `pnp.ids`, as printed by Sway / wlroots).
fn pnp_vendor_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "ACI" => "Ancor Communications Inc",
        "ACR" => "Acer Technologies",
        "AOC" => "AOC",
        "AUO" => "AU Optronics",
        "BNQ" => "BenQ Corporation",
        "BOE" => "BOE",
        "CMN" => "Chimei Innolux Corporation",
        "DEL" => "Dell Inc.",
        "ENC" => "Eizo Nanao Corporation",
        "GBT" => "GIGA-BYTE TECHNOLOGY CO., LTD.",
        "GSM" => "LG Electronics",
        "HPN" => "HP Inc.",
        "HWP" => "Hewlett Packard",
        "IVM" => "Iiyama North America",
        "LEN" => "Lenovo Group Limited",
        "LGD" => "LG Display",
        "MSI" => "Microstep",
        "NEC" => "NEC Corporation",
        "PHL" => "Philips Consumer Electronics Company",
        "SAM" => "Samsung Electric Company",
        "SDC" => "Samsung Display Corp",
        "SHP" => "Sharp Corporation",
        "SNY" => "Sony",
        "VSC" => "ViewSonic Corporation",
        "APP" => "Apple Computer Inc",
        "FUS" => "Fujitsu Siemens Computers GmbH",
        "HSD" => "HannStar Display Corp",
        "IVO" => "InfoVision Optoelectronics (Kunshan) Co.,Ltd China",
        _ => return None,
    })
}

/// Parse the 128-byte EDID base block. Returns `None` for a missing/invalid header.
#[must_use]
pub fn parse_edid(edid: &[u8]) -> Option<EdidInfo> {
    const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    let mfg = u16::from_be_bytes([edid[8], edid[9]]);
    let letter = |shift: u16| -> char {
        let v = ((mfg >> shift) & 0x1f) as u8;
        if (1..=26).contains(&v) {
            char::from(b'A' + v - 1)
        } else {
            '?'
        }
    };
    let pnp: String = [letter(10), letter(5), letter(0)].iter().collect();
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    let serial_num = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);

    let mut model = None;
    let mut serial = None;
    for d in 0..4 {
        let off = 54 + d * 18;
        let desc = &edid[off..off + 18];
        if desc[0] != 0 || desc[1] != 0 {
            continue; // detailed timing descriptor
        }
        let text = || {
            let raw = &desc[5..18];
            let end = raw.iter().position(|&b| b == 0x0a).unwrap_or(raw.len());
            String::from_utf8_lossy(&raw[..end]).trim().to_string()
        };
        match desc[3] {
            0xfc => model = Some(text()),
            0xff => serial = Some(text()),
            _ => {}
        }
    }

    Some(EdidInfo {
        make: pnp_vendor_name(&pnp).map_or(pnp, str::to_string),
        model: model
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("0x{product:04X}")),
        serial: serial.filter(|s| !s.is_empty()).unwrap_or_else(|| {
            if serial_num == 0 {
                String::new()
            } else {
                format!("0x{serial_num:08X}")
            }
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_edid() -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        // "DEL" = D(4) E(5) L(12): 00100 00101 01100 -> 0b0_00100_00101_01100 = 0x10AC
        e[8] = 0x10;
        e[9] = 0xac;
        e[10] = 0x34;
        e[11] = 0x12;
        // Descriptor 2: monitor name, descriptor 3: serial string.
        let name = b"DELL U2720Q\n ";
        e[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        e[77..77 + name.len()].copy_from_slice(name);
        let ser = b"ABC1234\n     ";
        e[90..95].copy_from_slice(&[0, 0, 0, 0xff, 0]);
        e[95..95 + ser.len()].copy_from_slice(ser);
        e
    }

    #[test]
    fn decodes_vendor_model_and_serial() {
        let info = parse_edid(&sample_edid()).expect("valid edid");
        assert_eq!(info.make, "Dell Inc.");
        assert_eq!(info.model, "DELL U2720Q");
        assert_eq!(info.serial, "ABC1234");
    }

    /// The CTA extension of a Samsung ATNA40HQ02-0 (a laptop OLED), up to its last used byte.
    const OLED_CTA: [u8; 17] = [
        0x02, 0x03, 0x23, 0x00, 0xe3, 0x05, 0x80, 0x00, 0xe6, 0x06, 0x05, 0x01, 0x8a, 0x6a, 0x01,
        0x73, 0x1a,
    ];

    fn hdr_edid(cta: &[u8]) -> Vec<u8> {
        let mut e = sample_edid();
        e[20] = 0xb5;
        // R .6826,.3164 G .2451,.7139 B .1396,.0439 W .3125,.3291
        let xy = [(699u16, 324u16), (251, 731), (143, 45), (320, 337)];
        for (i, (x, y)) in xy.iter().enumerate() {
            e[27 + 2 * i] = (x >> 2) as u8;
            e[28 + 2 * i] = (y >> 2) as u8;
            let low = ((x & 3) << 2 | (y & 3)) as u8;
            e[25 + i / 2] |= low << (4 * (1 - i % 2));
        }
        let mut ext = cta.to_vec();
        ext.resize(128, 0);
        e.extend(ext);
        e
    }

    #[test]
    fn reads_the_hdr_block_of_an_oled_panel() {
        let hdr = parse_hdr(&hdr_edid(&OLED_CTA)).expect("HDR block");
        assert!(hdr.pq);
        assert_eq!(hdr.bits, Some(10));
        assert!((hdr.peak_nits.unwrap() - 993.4).abs() < 1.0);
        assert!((hdr.frame_average_nits.unwrap() - 496.7).abs() < 1.0);
        assert!((hdr.min_nits.unwrap() - 0.000_15).abs() < 0.000_01);
        // What the kernel makes the top of this panel's backlight.
        assert_eq!(hdr.kernel_max_nits, Some(496));
        for (got, want) in hdr.chromaticities.iter().zip([
            (0.6826, 0.3164),
            (0.2451, 0.7139),
            (0.1396, 0.0439),
            (0.3125, 0.3291),
        ]) {
            assert!((got.0 - want.0).abs() < 1e-3 && (got.1 - want.1).abs() < 1e-3);
        }
    }

    #[test]
    fn a_screen_without_pq_is_not_hdr() {
        assert_eq!(parse_hdr(&sample_edid()), None);
        // SDR and HLG only.
        let mut hlg = OLED_CTA;
        hlg[10] = 0x09;
        assert!(!parse_hdr(&hdr_edid(&hlg)).unwrap().pq);
        // A block that claims more bytes than there are.
        assert_eq!(
            parse_hdr(&hdr_edid(&[0x02, 0x03, 0x06, 0x00, 0xff, 0x06])),
            None
        );
        assert_eq!(parse_hdr(&hdr_edid(&[0x02, 0x03, 0xff, 0x00, 0xe6])), None);
    }

    #[test]
    fn reads_the_hdr_block_inside_displayid() {
        let mut ext = vec![
            DISPLAYID_EXTENSION,
            0x13,
            10,
            0,
            0,
            DISPLAYID_CTA_BLOCK,
            0,
            7,
        ];
        ext.extend(&OLED_CTA[8..15]);
        assert!(parse_hdr(&hdr_edid(&ext)).unwrap().pq);
    }

    #[test]
    fn falls_back_to_codes_and_rejects_garbage() {
        let mut e = sample_edid();
        e[8] = 0x7f; // unknown vendor letters
        e[72..108].fill(0x01);
        let info = parse_edid(&e).expect("valid header");
        assert_eq!(info.model, "0x1234");
        assert!(info.serial.is_empty());
        assert!(parse_edid(&[0u8; 16]).is_none());
    }
}
