//! Pure output-configuration vocabulary shared by the Sway config parser, Sway IPC `output`
//! commands, and the backend's `wlr-output-management` reconciler.

use serde::{Deserialize, Serialize};

/// When an output runs at a variable refresh rate (VRR, `output <name> adaptive_sync ...`).
///
/// `on` and `off` mean what they mean in Sway. Saved as a boolean for those two, so files and
/// snapshots written before `fullscreen` existed read the same in both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AdaptiveSync {
    /// `off`: always the mode's fixed rate.
    Off,
    /// `fullscreen`, the default where the output supports it: only while something fullscreen
    /// covers the output. The desktop keeps a steady rate (no brightness flicker on OLED) and
    /// the panel's self refresh, which Intel's driver gives up while VRR is on.
    #[default]
    Fullscreen,
    /// `on`: all the time.
    Always,
}

impl AdaptiveSync {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "fullscreen" => Some(Self::Fullscreen),
            _ => parse_bool(s).map(Self::from),
        }
    }

    /// Whether the output may vary its rate at all.
    #[must_use]
    pub const fn allowed(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether the output varies its rate now.
    #[must_use]
    pub const fn wanted(self, covered_by_fullscreen: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Fullscreen => covered_by_fullscreen,
            Self::Always => true,
        }
    }

    /// Config spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fullscreen => "fullscreen",
            Self::Always => "on",
        }
    }
}

impl From<bool> for AdaptiveSync {
    fn from(on: bool) -> Self {
        if on { Self::Always } else { Self::Off }
    }
}

impl Serialize for AdaptiveSync {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => s.serialize_bool(false),
            Self::Always => s.serialize_bool(true),
            Self::Fullscreen => s.serialize_str(self.name()),
        }
    }
}

impl<'de> Deserialize<'de> for AdaptiveSync {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bool(bool),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Bool(on) => Ok(on.into()),
            Raw::Text(t) => Self::parse(&t).ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "adaptive_sync: `{t}` is not on, off or fullscreen"
                ))
            }),
        }
    }
}

/// How a screen is turned: the values of `wl_output.transform`, which count against the clock.
///
/// In text (the config, `output` commands and `get_outputs`) the angle counts with the clock, as in
/// sway: `transform 90` is [`Self::Rotate270`]. Programs that use the Wayland protocols (wlr-randr,
/// kanshi) count against the clock, on sway too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputTransform {
    #[default]
    Normal,
    #[serde(rename = "270")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "90")]
    Rotate270,
    Flipped,
    #[serde(rename = "flipped-270")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-90")]
    Flipped270,
}

impl OutputTransform {
    pub const ALL: [Self; 8] = [
        Self::Normal,
        Self::Rotate90,
        Self::Rotate180,
        Self::Rotate270,
        Self::Flipped,
        Self::Flipped90,
        Self::Flipped180,
        Self::Flipped270,
    ];

    /// Parse Sway's `transform` argument.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "normal" | "0" => Self::Normal,
            "90" => Self::Rotate270,
            "180" => Self::Rotate180,
            "270" => Self::Rotate90,
            "flipped" => Self::Flipped,
            "flipped-90" => Self::Flipped270,
            "flipped-180" => Self::Flipped180,
            "flipped-270" => Self::Flipped90,
            _ => return None,
        })
    }

    /// Sway IPC / config spelling.
    #[must_use]
    pub const fn sway_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Rotate90 => "270",
            Self::Rotate180 => "180",
            Self::Rotate270 => "90",
            Self::Flipped => "flipped",
            Self::Flipped90 => "flipped-270",
            Self::Flipped180 => "flipped-180",
            Self::Flipped270 => "flipped-90",
        }
    }

    /// `wl_output.transform` wire value.
    #[must_use]
    pub const fn wl_value(self) -> u32 {
        match self {
            Self::Normal => 0,
            Self::Rotate90 => 1,
            Self::Rotate180 => 2,
            Self::Rotate270 => 3,
            Self::Flipped => 4,
            Self::Flipped90 => 5,
            Self::Flipped180 => 6,
            Self::Flipped270 => 7,
        }
    }

    #[must_use]
    pub fn from_wl_value(v: u32) -> Option<Self> {
        Self::ALL.get(v as usize).copied()
    }

    /// Whether this transform swaps width and height (90°/270° rotations).
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }

    /// Apply this transform to a physical `(width, height)` mode size.
    #[must_use]
    pub const fn transformed_size(self, w: u32, h: u32) -> (u32, u32) {
        if self.swaps_axes() { (h, w) } else { (w, h) }
    }
}

/// One `output <name> <directive>` statement (config file or runtime IPC command).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum OutputDirective {
    Enable,
    Disable,
    Toggle,
    Mode {
        width: u32,
        height: u32,
        /// Refresh rate in mHz.
        refresh_mhz: Option<u32>,
    },
    Position {
        x: i32,
        y: i32,
    },
    Scale(f32),
    Transform(OutputTransform),
    AdaptiveSync(AdaptiveSync),
    Hdr(bool),
    /// HDR on, and back by itself unless [`Self::Hdr`] follows soon. Only as a command.
    HdrTry,
    /// What SDR white shows as on an HDR output, in cd/m²; `None` follows the backlight.
    SdrBrightness(Option<f32>),
    /// Whether a video may be shown by a layer of its own in the graphics card.
    Overlays(bool),
}

/// Parse the tokens after `output <name>` (e.g. `["mode", "2560x1440@144Hz"]`).
///
/// Returns `None` for directives handled elsewhere (`bg`, `power`/`dpms`) or unknown ones.
#[must_use]
pub fn parse_output_directive(tokens: &[&str]) -> Option<OutputDirective> {
    let (head, rest) = tokens.split_first()?;
    // A word after the value is a setting that nobody knows, not something to pass over.
    let takes = match *head {
        "enable" | "disable" | "toggle" => 0,
        "scale" | "adaptive_sync" | "hdr" | "sdr_brightness" | "overlays" => 1,
        "transform" if matches!(rest.get(1), None | Some(&("clockwise" | "anticlockwise"))) => 2,
        "transform" => 1,
        "pos" | "position" => 2,
        _ => usize::MAX,
    };
    if rest.len() > takes {
        return None;
    }
    match *head {
        "enable" => Some(OutputDirective::Enable),
        "disable" => Some(OutputDirective::Disable),
        "toggle" => Some(OutputDirective::Toggle),
        "mode" | "resolution" | "res" | "custom_mode" => {
            let args: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|t| !t.starts_with("--"))
                .collect();
            parse_mode_args(&args)
        }
        "pos" | "position" => {
            let x = rest.first()?.parse().ok()?;
            let y = rest.get(1)?.parse().ok()?;
            Some(OutputDirective::Position { x, y })
        }
        "scale" => {
            let s: f32 = rest.first()?.parse().ok()?;
            (s.is_finite() && s > 0.0).then_some(OutputDirective::Scale(s))
        }
        "transform" => OutputTransform::parse(rest.first()?).map(OutputDirective::Transform),
        "adaptive_sync" => AdaptiveSync::parse(rest.first()?).map(OutputDirective::AdaptiveSync),
        "hdr" => match *rest.first()? {
            "try" => Some(OutputDirective::HdrTry),
            on => parse_bool(on).map(OutputDirective::Hdr),
        },
        "sdr_brightness" => match *rest.first()? {
            "auto" => Some(OutputDirective::SdrBrightness(None)),
            nits => {
                let nits: f32 = nits.parse().ok()?;
                (nits.is_finite() && nits >= 1.0)
                    .then_some(OutputDirective::SdrBrightness(Some(nits.min(10_000.0))))
            }
        },
        "overlays" => parse_bool(rest.first()?).map(OutputDirective::Overlays),
        _ => None,
    }
}

/// Sway `output` sub-command keywords; each starts a new directive on a combined line such as
/// `output eDP-1 mode 1920x1080 pos 0 0 scale 1.5`.
const OUTPUT_KEYWORDS: &[&str] = &[
    "enable",
    "disable",
    "toggle",
    "mode",
    "resolution",
    "res",
    "custom_mode",
    "pos",
    "position",
    "scale",
    "transform",
    "adaptive_sync",
    "hdr",
    "sdr_brightness",
    "overlays",
    "bg",
    "background",
    "power",
    "dpms",
    "scale_filter",
    "subpixel",
    "max_render_time",
    "render_bit_depth",
    "allow_tearing",
    "color_profile",
    "lock_exempt",
    "modeline",
];

/// Whether sway has this setting of an output and Poise does not.
#[must_use]
pub fn is_unsupported_output_setting(word: &str) -> bool {
    matches!(
        word,
        "allow_tearing"
            | "color_profile"
            | "lock_exempt"
            | "max_render_time"
            | "modeline"
            | "render_bit_depth"
            | "scale_filter"
            | "subpixel"
    )
}

/// Split the tokens after `output <name>` into one token group per directive keyword.
#[must_use]
pub fn split_output_directives<'a>(tokens: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut groups: Vec<Vec<&'a str>> = Vec::new();
    for &tok in tokens {
        if OUTPUT_KEYWORDS.contains(&tok) || groups.is_empty() {
            groups.push(vec![tok]);
        } else if let Some(last) = groups.last_mut() {
            last.push(tok);
        }
    }
    groups
}

/// Parse every recognised configuration directive of a (possibly combined) `output` line.
#[must_use]
pub fn parse_output_directives(tokens: &[&str]) -> Vec<OutputDirective> {
    split_output_directives(tokens)
        .iter()
        .filter_map(|g| parse_output_directive(g))
        .collect()
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "on" | "enable" | "enabled" | "yes" | "true" | "1" => Some(true),
        "off" | "disable" | "disabled" | "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parse `WIDTHxHEIGHT[@RATE[Hz]]` or `WIDTH HEIGHT [RATE[Hz]]`.
fn parse_mode_args(args: &[&str]) -> Option<OutputDirective> {
    let (dims, rate) = match args {
        [single] => match single.split_once('@') {
            Some((d, r)) => (d.to_string(), Some(r)),
            None => ((*single).to_string(), None),
        },
        [w, h] if !w.contains('x') => (format!("{w}x{h}"), None),
        [w, h, r] if !w.contains('x') => (format!("{w}x{h}"), Some(*r)),
        [single, r, ..] => ((*single).to_string(), Some(*r)),
        [] => return None,
    };
    let (w, h) = dims.split_once('x')?;
    let width: u32 = w.trim().parse().ok()?;
    let height: u32 = h.trim().parse().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let refresh_mhz = match rate {
        Some(r) => {
            let hz: f64 = r.trim().trim_end_matches("Hz").trim().parse().ok()?;
            if !hz.is_finite() || hz <= 0.0 {
                return None;
            }
            Some((hz * 1000.0).round() as u32)
        }
        None => None,
    };
    Some(OutputDirective::Mode {
        width,
        height,
        refresh_mhz,
    })
}

/// A display mode advertised by an output (`get_outputs` `modes` / `zwlr_output_mode_v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputModeInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub preferred: bool,
}

/// A connected but disabled output, still listed by Sway IPC `get_outputs` (`active: false`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisabledOutput {
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub modes: Vec<OutputModeInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sway_output_directives() {
        assert_eq!(
            parse_output_directive(&["mode", "2560x1440@143.912Hz"]),
            Some(OutputDirective::Mode {
                width: 2560,
                height: 1440,
                refresh_mhz: Some(143_912)
            })
        );
        assert_eq!(
            parse_output_directive(&["mode", "--custom", "1920x1080"]),
            Some(OutputDirective::Mode {
                width: 1920,
                height: 1080,
                refresh_mhz: None
            })
        );
        assert_eq!(
            parse_output_directive(&["res", "1920", "1080", "60"]),
            Some(OutputDirective::Mode {
                width: 1920,
                height: 1080,
                refresh_mhz: Some(60_000)
            })
        );
        assert_eq!(
            parse_output_directive(&["pos", "1920", "-200"]),
            Some(OutputDirective::Position { x: 1920, y: -200 })
        );
        assert_eq!(
            parse_output_directive(&["scale", "1.5"]),
            Some(OutputDirective::Scale(1.5))
        );
        assert_eq!(parse_output_directive(&["scale", "0"]), None);
        assert_eq!(
            parse_output_directive(&["transform", "flipped-90"]),
            Some(OutputDirective::Transform(OutputTransform::Flipped270))
        );
        assert_eq!(
            parse_output_directive(&["adaptive_sync", "on"]),
            Some(OutputDirective::AdaptiveSync(AdaptiveSync::Always))
        );
        assert_eq!(
            parse_output_directive(&["adaptive_sync", "off"]),
            Some(OutputDirective::AdaptiveSync(AdaptiveSync::Off))
        );
        assert_eq!(
            parse_output_directive(&["adaptive_sync", "fullscreen"]),
            Some(OutputDirective::AdaptiveSync(AdaptiveSync::Fullscreen))
        );
        assert_eq!(parse_output_directive(&["adaptive_sync", "maybe"]), None);
        assert_eq!(
            parse_output_directive(&["disable"]),
            Some(OutputDirective::Disable)
        );
        assert_eq!(parse_output_directive(&["bg", "x.png", "fill"]), None);
    }

    #[test]
    fn parses_overlays() {
        let parse = parse_output_directive;
        assert_eq!(
            parse(&["overlays", "off"]),
            Some(OutputDirective::Overlays(false))
        );
        assert_eq!(
            parse(&["overlays", "on"]),
            Some(OutputDirective::Overlays(true))
        );
        assert_eq!(parse(&["overlays"]), None);
        assert_eq!(parse(&["overlays", "some"]), None);
    }

    #[test]
    fn parses_hdr_directives() {
        let parse = parse_output_directive;
        assert_eq!(parse(&["hdr", "on"]), Some(OutputDirective::Hdr(true)));
        assert_eq!(parse(&["hdr", "off"]), Some(OutputDirective::Hdr(false)));
        assert_eq!(parse(&["hdr", "try"]), Some(OutputDirective::HdrTry));
        assert_eq!(parse(&["hdr", "maybe"]), None);
        let white = |v| Some(OutputDirective::SdrBrightness(v));
        assert_eq!(parse(&["sdr_brightness", "250"]), white(Some(250.0)));
        assert_eq!(parse(&["sdr_brightness", "auto"]), white(None));
        for bad in ["0", "-5", "nan", "inf", "bright"] {
            assert_eq!(parse(&["sdr_brightness", bad]), None, "{bad}");
        }
        assert_eq!(parse(&["sdr_brightness"]), None);
        assert_eq!(
            parse_output_directives(&["hdr", "on", "sdr_brightness", "200", "scale", "2"]),
            vec![
                OutputDirective::Hdr(true),
                OutputDirective::SdrBrightness(Some(200.0)),
                OutputDirective::Scale(2.0),
            ]
        );
    }

    #[test]
    fn splits_combined_output_lines() {
        let d = parse_output_directives(&[
            "mode",
            "1920x1080@60Hz",
            "pos",
            "0",
            "0",
            "scale",
            "1.5",
            "bg",
            "x.png",
            "fill",
        ]);
        assert_eq!(
            d,
            vec![
                OutputDirective::Mode {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: Some(60_000)
                },
                OutputDirective::Position { x: 0, y: 0 },
                OutputDirective::Scale(1.5),
            ]
        );
    }

    #[test]
    fn angles_in_text_count_with_the_clock_as_in_sway() {
        // What apps see on sway 1.12 after `output <name> transform <text>`.
        for (text, wl) in [
            ("normal", 0),
            ("90", 3),
            ("180", 2),
            ("270", 1),
            ("flipped", 4),
            ("flipped-90", 7),
            ("flipped-180", 6),
            ("flipped-270", 5),
        ] {
            let turned = OutputTransform::parse(text).expect(text);
            assert_eq!(turned.wl_value(), wl, "{text}");
            assert_eq!(serde_json::to_value(turned).expect("text"), text);
        }
    }

    #[test]
    fn transform_roundtrips_and_swaps_axes() {
        for t in OutputTransform::ALL {
            assert_eq!(OutputTransform::parse(t.sway_name()), Some(t));
            assert_eq!(OutputTransform::from_wl_value(t.wl_value()), Some(t));
        }
        assert_eq!(
            OutputTransform::Rotate90.transformed_size(1920, 1080),
            (1080, 1920)
        );
        assert_eq!(
            OutputTransform::Flipped.transformed_size(1920, 1080),
            (1920, 1080)
        );
    }
}
