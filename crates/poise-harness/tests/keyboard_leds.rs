//! Tier 3: the keyboard lights follow Caps Lock and Num Lock, and `xkb_numlock enabled` starts
//! with Num Lock on. Headless has no lights to set; `poisectl debug dump` shows what the DRM
//! backend sets on every libinput keyboard.

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use serde_json::Value;

const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;

fn leds(comp: &HeadlessCompositor) -> Value {
    let dump: Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    dump["keyboard_leds"].clone()
}

fn tap(comp: &HeadlessCompositor, code: u32) {
    for down in [1, 0] {
        let reply = comp.run_command(&format!("poise_key {code} {down}"));
        assert!(reply.contains("true"), "poise_key: {reply}");
    }
}

fn config(numlock: bool) -> PoiseConfig {
    let mut cfg = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    cfg.appearance.look = poise_config::LookKind::Fx;
    cfg.input.xkb_numlock = numlock;
    cfg
}

#[test]
fn caps_lock_and_num_lock_lights_follow_the_keys() {
    let comp = HeadlessCompositor::start_with_config(640, 360, config(false));
    let start = leds(&comp);
    assert_eq!(start["caps_lock"], false, "{start}");
    assert_eq!(start["num_lock"], false, "{start}");

    tap(&comp, KEY_CAPSLOCK);
    let on = leds(&comp);
    assert_eq!(on["caps_lock"], true, "Caps Lock light on: {on}");
    assert!(on["generation"].as_u64() > start["generation"].as_u64());

    tap(&comp, KEY_NUMLOCK);
    assert_eq!(leds(&comp)["num_lock"], true);

    tap(&comp, KEY_CAPSLOCK);
    tap(&comp, KEY_NUMLOCK);
    let off = leds(&comp);
    assert_eq!(off["caps_lock"], false, "{off}");
    assert_eq!(off["num_lock"], false, "{off}");
}

#[test]
fn xkb_numlock_enabled_starts_with_num_lock_on() {
    let comp = HeadlessCompositor::start_with_config(640, 360, config(true));
    let start = leds(&comp);
    assert_eq!(start["num_lock"], true, "Num Lock on at start: {start}");
    assert_eq!(start["caps_lock"], false, "{start}");
    // The user can still turn it off.
    tap(&comp, KEY_NUMLOCK);
    assert_eq!(leds(&comp)["num_lock"], false);
}
