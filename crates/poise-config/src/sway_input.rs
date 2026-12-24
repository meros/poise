//! Sway's `input <selector> <setting> <value>`.
//!
//! Poise keeps one set of settings for all keyboards, one for all mice and one for all touchpads.
//! `map_to_output` is kept per selector, for touchscreens and pens.
//! Whatever it does not apply as written comes back as the text of a warning.

use crate::{AccelProfile, OutputMapping, PoiseConfig};

/// The devices a setting reaches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Keyboards,
    Mice,
    Touchpads,
}

/// Apply one setting. `Err` says what was not applied as written, and what happens instead.
pub(crate) fn apply(
    cfg: &mut PoiseConfig,
    selector: &str,
    key: &str,
    val: Option<&str>,
) -> Result<(), String> {
    if key == "map_to_output" {
        return map_to_output(&mut cfg.input.map_to_output, selector, val);
    }
    let input = &mut cfg.input;
    let is_touchpad = selector.to_ascii_lowercase().contains("touchpad");
    let pointer_reach = if is_touchpad {
        Reach::Touchpads
    } else {
        Reach::Mice
    };

    let (reach, value) = match key {
        "xkb_layout" => {
            let value = val.map(|v| input.xkb_layout = v.to_string());
            (
                Reach::Keyboards,
                value.ok_or_else(|| "no layout given, ignored".to_string()),
            )
        }
        "xkb_variant" => {
            input.xkb_variant = val.map(ToOwned::to_owned);
            (Reach::Keyboards, Ok(()))
        }
        "xkb_options" => {
            input.xkb_options = val.map(ToOwned::to_owned);
            (Reach::Keyboards, Ok(()))
        }
        "xkb_numlock" => (Reach::Keyboards, set_switch(&mut input.xkb_numlock, val)),
        "repeat_delay" => (
            Reach::Keyboards,
            set_number(&mut input.repeat_delay, val, 50, i32::MAX),
        ),
        "repeat_rate" => (
            Reach::Keyboards,
            set_number(&mut input.repeat_rate, val, 1, i32::MAX),
        ),
        "natural_scroll" => {
            let field = if is_touchpad {
                &mut input.touchpad.natural_scroll
            } else {
                &mut input.pointer.natural_scroll
            };
            (pointer_reach, set_switch(field, val))
        }
        "accel_profile" => {
            let (profile, value) = match val {
                Some("flat") => (AccelProfile::Flat, Ok(())),
                Some("adaptive") => (AccelProfile::Adaptive, Ok(())),
                other => (
                    AccelProfile::Adaptive,
                    Err(format!(
                        "expected flat|adaptive, `{}` is read as `adaptive`",
                        other.unwrap_or_default()
                    )),
                ),
            };
            if is_touchpad {
                input.touchpad.accel_profile = profile;
            } else {
                input.pointer.accel_profile = profile;
            }
            (pointer_reach, value)
        }
        "pointer_accel" => {
            let field = if is_touchpad {
                &mut input.touchpad.pointer_accel
            } else {
                &mut input.pointer.pointer_accel
            };
            (pointer_reach, set_number(field, val, -1.0, 1.0))
        }
        "dwt" => (Reach::Touchpads, set_switch(&mut input.touchpad.dwt, val)),
        "tap" => (Reach::Touchpads, set_switch(&mut input.touchpad.tap, val)),
        "middle_emulation" => (
            Reach::Touchpads,
            set_switch(&mut input.touchpad.middle_emulation, val),
        ),
        "click_method" => {
            if let Some(v) = val {
                input.touchpad.click_method = v.to_string();
            }
            let value = if val == Some("clickfinger") {
                Ok(())
            } else {
                Err(
                    "only `clickfinger` is supported; the touchpad keeps its default click method"
                        .to_string(),
                )
            };
            (Reach::Touchpads, value)
        }
        "scroll_factor" => (
            Reach::Touchpads,
            set_number(&mut input.touchpad.scroll_factor, val, 0.05, f64::MAX),
        ),
        // What Poise sets on every touchpad.
        "scroll_method" if is_touchpad && val == Some("two_finger") => (Reach::Touchpads, Ok(())),
        _ => {
            return Err(effect_without_support(key, is_touchpad).map_or_else(
                || "unknown input setting, ignored".to_string(),
                not_supported,
            ));
        }
    };
    value?;
    check_reach(selector, key, reach)
}

/// The device behind an identifier is not known yet, so one that is no touchscreen or pen gets no
/// warning.
fn map_to_output(
    all: &mut Vec<OutputMapping>,
    selector: &str,
    val: Option<&str>,
) -> Result<(), String> {
    let Some(output) = val.filter(|v| !v.is_empty()) else {
        return Err("no output given, ignored".to_string());
    };
    if selector
        .strip_prefix("type:")
        .is_some_and(|t| !matches!(t, "touch" | "tablet_tool"))
    {
        return Err(
            "only touchscreens (type:touch) and pens (type:tablet_tool) belong to an output, \
             ignored"
                .to_string(),
        );
    }
    all.push(OutputMapping {
        input: selector.to_string(),
        output: output.to_string(),
    });
    Ok(())
}

fn not_supported(effect: &str) -> String {
    format!("not supported by Poise, ignored: {effect}")
}

/// What happens with a setting that sway has and Poise does not. `None` if sway has no such setting.
fn effect_without_support(key: &str, is_touchpad: bool) -> Option<&'static str> {
    Some(match key {
        "map_to_region" => "a touchscreen or pen covers a whole output, see map_to_output",
        "map_from_region" => "the whole touchscreen or tablet is used",
        "tool_mode" => {
            "a pen points at a place on the screen, a tablet's mouse moves the pointer from where \
             it is"
        }
        "scroll_method" if is_touchpad => "touchpads always scroll with two fingers",
        "events" => "the device stays enabled",
        "calibration_matrix"
        | "clickfinger_button_map"
        | "drag"
        | "drag_lock"
        | "dwtp"
        | "left_handed"
        | "rotation_angle"
        | "scroll_button"
        | "scroll_button_lock"
        | "scroll_method"
        | "tap_button_map" => "the device keeps its default",
        "xkb_capslock" => "Caps Lock starts off",
        "xkb_file" => "the keymap comes from xkb_layout, xkb_variant and xkb_options",
        "xkb_model" | "xkb_rules" => "the XKB default is used",
        "xkb_switch_layout" => "the first layout is the active one at start",
        _ => return None,
    })
}

/// Whether the devices the selector names are the devices the setting reaches.
fn check_reach(selector: &str, key: &str, reach: Reach) -> Result<(), String> {
    let (one, many, own_type) = match reach {
        Reach::Keyboards => ("keyboard", "keyboards", "type:keyboard"),
        Reach::Mice => ("mouse", "mice", "type:pointer"),
        Reach::Touchpads => ("touchpad", "touchpads", "type:touchpad"),
    };
    if selector == own_type {
        return Ok(());
    }
    if selector == "*" {
        return match key {
            "natural_scroll" | "accel_profile" | "pointer_accel" => Err(format!(
                "applies to mice only; touchpads need their own `input type:touchpad {key}`"
            )),
            "middle_emulation" | "scroll_factor" => {
                Err("applies to touchpads only; mice keep their default".to_string())
            }
            // Keyboard settings, and settings that only touchpads have.
            _ => Ok(()),
        };
    }
    let known_type = selector.strip_prefix("type:").is_none_or(|t| {
        matches!(
            t,
            "keyboard" | "pointer" | "touchpad" | "touch" | "tablet_tool" | "tablet_pad" | "switch"
        )
    });
    Err(if known_type {
        format!(
            "applies to every {one}: Poise has one `{key}` for all {many} and does not look at \
             `{selector}`"
        )
    } else {
        format!("unknown input type `{selector}`; applies to every {one} instead")
    })
}

/// `enabled` or `disabled`. Anything that is not understood counts as `disabled`.
fn set_switch(field: &mut bool, val: Option<&str>) -> Result<(), String> {
    *field = matches!(val, Some("enabled" | "on" | "true"));
    match val {
        Some("enabled" | "on" | "true" | "disabled" | "disable" | "off" | "false" | "no" | "0") => {
            Ok(())
        }
        other => Err(format!(
            "expected enabled|disabled, `{}` is read as `disabled`",
            other.unwrap_or_default()
        )),
    }
}

/// A number, moved into `min..=max`. One that cannot be read leaves the field as it was.
fn set_number<T>(field: &mut T, val: Option<&str>, min: T, max: T) -> Result<(), String>
where
    T: Copy + PartialOrd + std::str::FromStr + std::fmt::Display,
{
    let text = val.unwrap_or_default();
    // NaN is not comparable with anything, so it counts as unreadable.
    let Some(number) = text
        .parse::<T>()
        .ok()
        .filter(|n| n.partial_cmp(&min).is_some())
    else {
        return Err(format!("expected a number, `{text}` is ignored"));
    };
    let used = if number < min {
        min
    } else if number > max {
        max
    } else {
        number
    };
    *field = used;
    if used == number {
        Ok(())
    } else {
        Err(format!("`{text}` is out of range, Poise uses {used}"))
    }
}
