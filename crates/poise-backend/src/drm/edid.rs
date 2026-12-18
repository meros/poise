//! Minimal EDID parsing for output identification (make / model / serial), so Sway-style
//! identifiers (`output "Dell Inc. DELL U2720Q 1234ABC" ...`) and kanshi profiles match.

/// Identification strings decoded from an EDID base block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EdidInfo {
    pub make: String,
    pub model: String,
    pub serial: String,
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
