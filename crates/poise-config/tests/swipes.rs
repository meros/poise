//! What follows a swipe, by the lines of a config.

use poise_config::Axis::{Horizontal, Vertical};
use poise_config::Follow::{Overview, Strip, Workspace};
use poise_config::sway::parse_sway_config;
use poise_config::{Axis, Follow, PoiseConfig};

fn follow(src: &str, fingers: u32, axis: Axis) -> Vec<Follow> {
    parse_sway_config(src).swipe_follow(fingers, axis)
}

#[test]
fn poise_has_swipes_of_its_own() {
    let cfg = PoiseConfig::default();
    assert_eq!(cfg.swipe_follow(4, Vertical), [Overview]);
    assert_eq!(cfg.swipe_follow(4, Horizontal), [Workspace]);
    assert_eq!(cfg.swipe_follow(3, Horizontal), [Strip]);
    assert_eq!(cfg.swipe_follow(3, Vertical), [Overview]);
    assert_eq!(cfg.swipe_follow(2, Horizontal), []);
    // The two short settings.
    let both = "poise_overview_gesture 3";
    assert_eq!(follow(both, 3, Horizontal), [Strip, Workspace]);
    assert_eq!(follow(both, 3, Vertical), [Overview]);
    assert_eq!(follow(both, 4, Vertical), []);
    assert_eq!(follow("poise_overview_gesture 4", 3, Vertical), []);
    assert_eq!(follow("poise_overview_gesture off", 4, Horizontal), []);
    assert_eq!(follow("poise_strip_gesture off", 3, Horizontal), []);
}

#[test]
fn a_line_counts_for_its_own_direction_only() {
    let src = "bindgesture swipe:4:horizontal poise_follow strip workspace";
    assert_eq!(follow(src, 4, Horizontal), [Strip, Workspace]);
    assert_eq!(follow(src, 4, Vertical), [Overview]);
    // A command of sway's takes the place of Poise's swipe the same way.
    let src = "bindgesture swipe:4:up focus parent";
    assert_eq!(follow(src, 4, Vertical), []);
    assert_eq!(follow(src, 4, Horizontal), [Workspace]);
    for src in ["bindgesture swipe:4 nop", "bindgesture swipe:left+up nop"] {
        assert_eq!(follow(src, 4, Vertical), [], "{src}");
        assert_eq!(follow(src, 4, Horizontal), [], "{src}");
    }
    let src = "bindgesture pinch:4:inward nop";
    assert_eq!(follow(src, 4, Vertical), [Overview]);
}

#[test]
fn a_swipe_can_be_given_back_to_the_app() {
    let off = "unbindgesture swipe:4:horizontal";
    assert_eq!(follow(off, 4, Horizontal), []);
    assert_eq!(follow(off, 4, Vertical), [Overview]);
    // And bound again, by a later file.
    let again = format!("{off}\nbindgesture swipe:4:horizontal poise_follow workspace");
    assert_eq!(follow(&again, 4, Horizontal), [Workspace]);
    // A command that is unbound gives Poise's own swipe back.
    let cfg = parse_sway_config("bindgesture swipe:4:up nop\nunbindgesture swipe:4:up");
    assert!(cfg.gesture_bindings.is_empty() && cfg.parse_warnings.is_empty());
    assert_eq!(cfg.swipe_follow(4, Vertical), [Overview]);
}

#[test]
fn of_two_lines_the_later_counts() {
    let command = "bindgesture swipe:3:left focus left";
    let follows = "bindgesture swipe:3:horizontal poise_follow workspace";
    let cfg = parse_sway_config(&format!("{command}\n{follows}"));
    assert_eq!(cfg.swipe_follow(3, Horizontal), [Workspace]);
    assert!(cfg.gesture_bindings.is_empty());
    let cfg = parse_sway_config(&format!("{follows}\n{command}"));
    assert_eq!(cfg.swipe_follow(3, Horizontal), []);
    assert_eq!(cfg.gesture_bindings.len(), 1);
}

/// The number of fingers for the overview was one number in TOML.
#[test]
fn toml_takes_one_number_of_fingers_or_more() {
    for (src, three, four) in [
        ("overview_swipe_fingers = 4", false, true),
        ("overview_swipe_fingers = [3]", true, false),
        ("overview_swipe_fingers = 0", false, false),
        ("", true, true),
    ] {
        let cfg = PoiseConfig::from_toml(src).expect("valid toml");
        assert_eq!(!cfg.swipe_follow(3, Vertical).is_empty(), three, "{src}");
        assert_eq!(!cfg.swipe_follow(4, Vertical).is_empty(), four, "{src}");
    }
}
