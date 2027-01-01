//! Give a libinput device its settings, and read back what it then has.

use input::ffi;
use input::{
    AccelProfile as Accel, AsRaw, ClickMethod as Click, Device, DeviceCapability,
    ScrollButtonLockState, ScrollMethod as Scroll, SendEventsMode, TapButtonMap,
};
use poise_shell::DeviceSettings;
use poise_shell::config::AccelProfile;
use poise_shell::input_settings::{ButtonMap, ClickMethod, DragLock, ScrollMethod, SendEvents};
use poise_types::input::DeviceType;
use tracing::debug;

/// Sway's types of a device. One that is a keyboard and a mouse is two devices for sway.
pub fn types_of(device: &Device) -> Vec<DeviceType> {
    let pointer = if device.config_tap_finger_count() > 0 {
        DeviceType::Touchpad
    } else {
        DeviceType::Pointer
    };
    [
        (DeviceCapability::Keyboard, DeviceType::Keyboard),
        (DeviceCapability::Pointer, pointer),
        (DeviceCapability::Touch, DeviceType::Touch),
        (DeviceCapability::TabletTool, DeviceType::TabletTool),
        (DeviceCapability::TabletPad, DeviceType::TabletPad),
        (DeviceCapability::Switch, DeviceType::Switch),
    ]
    .into_iter()
    .filter(|(capability, _)| device.has_capability(*capability))
    .map(|(_, ty)| ty)
    .collect()
}

/// Set everything that the device has: what is not in `set` goes back to libinput's default, so a
/// setting that left the config leaves the device too. Returns what the device has then.
pub fn configure(device: &mut Device, set: &DeviceSettings) -> DeviceSettings {
    let name = device.name().to_owned();
    let tell = |what: &str, result: input::DeviceConfigResult| {
        if let Err(err) = result {
            debug!(device = %name, what, ?err, "libinput does not take the setting");
        }
    };
    let events = match set.events.unwrap_or(SendEvents::Enabled) {
        SendEvents::Enabled => SendEventsMode::ENABLED,
        SendEvents::Disabled => SendEventsMode::DISABLED,
        SendEvents::DisabledOnExternalMouse => SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE,
    };
    tell("events", device.config_send_events_set_mode(events));

    if device.config_accel_is_available() {
        let profile = set.accel_profile.map(|p| match p {
            AccelProfile::Flat => Accel::Flat,
            AccelProfile::Adaptive => Accel::Adaptive,
        });
        if let Some(profile) = profile.or(device.config_accel_default_profile()) {
            tell("accel_profile", device.config_accel_set_profile(profile));
        }
        let speed = set.pointer_accel;
        let speed = speed.unwrap_or_else(|| device.config_accel_default_speed());
        tell("pointer_accel", device.config_accel_set_speed(speed));
    }
    if device.config_scroll_has_natural_scroll() {
        let on = set
            .natural_scroll
            .unwrap_or_else(|| device.config_scroll_default_natural_scroll_enabled());
        let result = device.config_scroll_set_natural_scroll_enabled(on);
        tell("natural_scroll", result);
    }
    if device.config_left_handed_is_available() {
        let on = set.left_handed;
        let on = on.unwrap_or_else(|| device.config_left_handed_default());
        tell("left_handed", device.config_left_handed_set(on));
    }
    if device.config_middle_emulation_is_available() {
        let on = set
            .middle_emulation
            .unwrap_or_else(|| device.config_middle_emulation_default_enabled());
        let result = device.config_middle_emulation_set_enabled(on);
        tell("middle_emulation", result);
    }
    configure_scrolling(device, set, &tell);
    if device.config_rotation_is_available() {
        let angle = set.rotation_angle;
        let angle = angle.unwrap_or_else(|| device.config_rotation_default_angle());
        tell("rotation_angle", device.config_rotation_set_angle(angle));
    }
    if device.config_calibration_has_matrix() {
        let matrix = set.calibration_matrix;
        if let Some(matrix) = matrix.or_else(|| device.config_calibration_default_matrix()) {
            let result = device.config_calibration_set_matrix(matrix);
            tell("calibration_matrix", result);
        }
    }
    if device.config_dwt_is_available() {
        let on = set
            .dwt
            .unwrap_or_else(|| device.config_dwt_default_enabled());
        tell("dwt", device.config_dwt_set_enabled(on));
    }
    if device.config_dwtp_is_available() {
        let on = set.dwtp;
        let on = on.unwrap_or_else(|| device.config_dwtp_default_enabled());
        tell("dwtp", device.config_dwtp_set_enabled(on));
    }
    if device.config_tap_finger_count() > 0 {
        configure_tapping(device, set, &tell);
    }
    if !device.config_click_methods().is_empty() {
        let method = set.click_method.unwrap_or_else(|| {
            click_method(device.config_click_default_method()).unwrap_or(ClickMethod::None)
        });
        match method {
            ClickMethod::Clickfinger => {
                let result = device.config_click_set_method(Click::Clickfinger);
                tell("click_method", result);
            }
            ClickMethod::ButtonAreas => {
                let result = device.config_click_set_method(Click::ButtonAreas);
                tell("click_method", result);
            }
            ClickMethod::None => {
                let none = ffi::libinput_config_click_method_LIBINPUT_CONFIG_CLICK_METHOD_NONE;
                // SAFETY: the device is alive, and libinput checks the value.
                unsafe {
                    ffi::libinput_device_config_click_set_method(device.as_raw_mut(), none);
                }
            }
        }
    }
    read(device)
}

fn configure_scrolling(
    device: &mut Device,
    set: &DeviceSettings,
    tell: &impl Fn(&str, input::DeviceConfigResult),
) {
    let methods = device.config_scroll_methods();
    if methods.is_empty() {
        return;
    }
    let method = set.scroll_method.map(|m| match m {
        ScrollMethod::None => Scroll::NoScroll,
        ScrollMethod::TwoFinger => Scroll::TwoFinger,
        ScrollMethod::Edge => Scroll::Edge,
        ScrollMethod::OnButtonDown => Scroll::OnButtonDown,
    });
    if let Some(method) = method.or_else(|| device.config_scroll_default_method()) {
        tell("scroll_method", device.config_scroll_set_method(method));
    }
    if methods.contains(&Scroll::OnButtonDown) {
        let button = set.scroll_button;
        let button = button.unwrap_or_else(|| device.config_scroll_default_button());
        tell("scroll_button", device.config_scroll_set_button(button));
        let lock = match set.scroll_button_lock {
            Some(true) => ScrollButtonLockState::Enabled,
            Some(false) => ScrollButtonLockState::Disabled,
            None => device.config_scroll_default_button_lock(),
        };
        let result = device.config_scroll_set_button_lock(lock);
        tell("scroll_button_lock", result);
    }
}

fn configure_tapping(
    device: &mut Device,
    set: &DeviceSettings,
    tell: &impl Fn(&str, input::DeviceConfigResult),
) {
    let on = set.tap;
    let on = on.unwrap_or_else(|| device.config_tap_default_enabled());
    tell("tap", device.config_tap_set_enabled(on));
    let map = set.tap_button_map.map(|m| match m {
        ButtonMap::LeftRightMiddle => TapButtonMap::LeftRightMiddle,
        ButtonMap::LeftMiddleRight => TapButtonMap::LeftMiddleRight,
    });
    if let Some(map) = map.or_else(|| device.config_tap_default_button_map()) {
        tell("tap_button_map", device.config_tap_set_button_map(map));
    }
    let drag = set.drag;
    let drag = drag.unwrap_or_else(|| device.config_tap_default_drag_enabled());
    tell("drag", device.config_tap_set_drag_enabled(drag));
    // Not through the crate, which does not know the sticky one of libinput 1.27.
    // SAFETY: the device is alive, and libinput checks the value.
    unsafe {
        let raw = device.as_raw_mut();
        let lock = match set.drag_lock {
            Some(DragLock::Disabled) => 0,
            Some(DragLock::Enabled) => 1,
            Some(DragLock::EnabledSticky) => 2,
            None => ffi::libinput_device_config_tap_get_default_drag_lock_enabled(raw),
        };
        let status = ffi::libinput_device_config_tap_set_drag_lock_enabled(raw, lock);
        if status != ffi::libinput_config_status_LIBINPUT_CONFIG_STATUS_SUCCESS && lock == 2 {
            // An older libinput: the lock with a time limit is the nearest.
            ffi::libinput_device_config_tap_set_drag_lock_enabled(raw, 1);
        }
    }
}

fn click_method(method: Option<Click>) -> Option<ClickMethod> {
    match method? {
        Click::Clickfinger => Some(ClickMethod::Clickfinger),
        Click::ButtonAreas => Some(ClickMethod::ButtonAreas),
        _ => None,
    }
}

/// What the device has now. What it cannot do is `None`.
fn read(device: &Device) -> DeviceSettings {
    let mode = device.config_send_events_mode();
    let accel = device.config_accel_is_available();
    let taps = device.config_tap_finger_count() > 0;
    let methods = device.config_scroll_methods();
    let button = methods.contains(&Scroll::OnButtonDown);
    DeviceSettings {
        events: Some(if mode.contains(SendEventsMode::DISABLED) {
            SendEvents::Disabled
        } else if mode.contains(SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE) {
            SendEvents::DisabledOnExternalMouse
        } else {
            SendEvents::Enabled
        }),
        accel_profile: device.config_accel_profile().and_then(|p| match p {
            Accel::Flat => Some(AccelProfile::Flat),
            Accel::Adaptive => Some(AccelProfile::Adaptive),
            _ => None,
        }),
        pointer_accel: accel.then(|| device.config_accel_speed()),
        natural_scroll: device
            .config_scroll_has_natural_scroll()
            .then(|| device.config_scroll_natural_scroll_enabled()),
        left_handed: device
            .config_left_handed_is_available()
            .then(|| device.config_left_handed()),
        middle_emulation: device
            .config_middle_emulation_is_available()
            .then(|| device.config_middle_emulation_enabled()),
        scroll_method: (!methods.is_empty()).then(|| match device.config_scroll_method() {
            Some(Scroll::TwoFinger) => ScrollMethod::TwoFinger,
            Some(Scroll::Edge) => ScrollMethod::Edge,
            Some(Scroll::OnButtonDown) => ScrollMethod::OnButtonDown,
            _ => ScrollMethod::None,
        }),
        scroll_button: button.then(|| device.config_scroll_button()),
        scroll_button_lock: button
            .then(|| device.config_scroll_button_lock() == ScrollButtonLockState::Enabled),
        rotation_angle: device
            .config_rotation_is_available()
            .then(|| device.config_rotation_angle()),
        tap: taps.then(|| device.config_tap_enabled()),
        tap_button_map: device
            .config_tap_button_map()
            .filter(|_| taps)
            .map(|m| match m {
                TapButtonMap::LeftMiddleRight => ButtonMap::LeftMiddleRight,
                _ => ButtonMap::LeftRightMiddle,
            }),
        drag: taps.then(|| device.config_tap_drag_enabled()),
        drag_lock: taps.then(|| {
            // SAFETY: the device is alive.
            match unsafe {
                ffi::libinput_device_config_tap_get_drag_lock_enabled(device.as_raw_mut())
            } {
                0 => DragLock::Disabled,
                1 => DragLock::Enabled,
                _ => DragLock::EnabledSticky,
            }
        }),
        dwt: device
            .config_dwt_is_available()
            .then(|| device.config_dwt_enabled()),
        dwtp: device
            .config_dwtp_is_available()
            .then(|| device.config_dwtp_enabled()),
        click_method: (!device.config_click_methods().is_empty())
            .then(|| click_method(device.config_click_method()).unwrap_or(ClickMethod::None)),
        calibration_matrix: device
            .config_calibration_has_matrix()
            .then(|| device.config_calibration_matrix())
            .flatten(),
        ..DeviceSettings::default()
    }
}
