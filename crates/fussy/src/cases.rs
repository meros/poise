//! Every case. A new one is a file in `cases/` with a `CASE`, named twice here.

use crate::case::{Case, Group};

mod activation;
mod asks;
mod blur;
mod captures;
mod clipboard;
mod clipboard_manager;
mod colours;
mod content_type;
mod cursor_own;
mod cursor_shapes;
mod decoration;
mod dialog;
mod drag;
mod dragged_by_app;
mod foreign_parent;
mod fractional_scale;
mod frames;
mod gestures;
mod hung;
mod idle_inhibit;
mod lists;
mod lock;
mod machine;
mod notice;
mod notify_actions;
mod notify_odd;
mod panels;
mod parts;
mod pen;
mod players;
mod pointer_confine;
mod pointer_lock;
mod pointer_warp;
mod poise_own;
mod popup_edge;
mod popup_grab;
mod popup_moves;
mod portals;
mod resize_odd;
mod sandbox;
mod screens;
mod scroll;
mod secrets;
mod shortcuts_inhibit;
mod size_limits;
mod text_input;
mod touch;
mod tray;
mod virtual_keyboard;
mod virtual_pointer;
mod window_icon;
mod window_returns;

/// In the order of the window: by group, the hardest to try first.
pub static ALL: &[&Case] = &[
    &pointer_lock::CASE,
    &pointer_confine::CASE,
    &text_input::CASE,
    &shortcuts_inhibit::CASE,
    &idle_inhibit::CASE,
    &pen::CASE,
    &touch::CASE,
    &gestures::CASE,
    &cursor_shapes::CASE,
    &cursor_own::CASE,
    &scroll::CASE,
    &virtual_keyboard::CASE,
    &virtual_pointer::CASE,
    &pointer_warp::CASE,
    &popup_grab::CASE,
    &popup_edge::CASE,
    &popup_moves::CASE,
    &activation::TOKEN,
    &activation::NO_TOKEN,
    &resize_odd::LATE,
    &resize_odd::NEVER,
    &resize_odd::OTHER,
    &hung::CASE,
    &dialog::CASE,
    &size_limits::CASE,
    &asks::FULLSCREEN,
    &asks::MAXIMIZE,
    &asks::MINIMIZE,
    &dragged_by_app::MOVE,
    &dragged_by_app::RESIZE,
    &decoration::XDG,
    &decoration::KDE,
    &window_returns::CASE,
    &window_icon::CASE,
    &content_type::CASE,
    &foreign_parent::CASE,
    &drag::TYPES,
    &drag::CANCEL,
    &drag::WINDOW,
    &clipboard::LARGE,
    &clipboard::SLOW,
    &clipboard::PRIMARY,
    &clipboard_manager::CASE,
    &fractional_scale::CASE,
    &parts::VIEWPORT,
    &frames::HIDDEN,
    &frames::SHOWN,
    &frames::TEARING,
    &colours::HDR,
    &colours::DESCRIPTIONS,
    &colours::REPRESENTATION,
    &panels::BAR,
    &panels::OVERLAY,
    &panels::WALLPAPER,
    &panels::KEYBOARD,
    &lock::CASE,
    &blur::CASE,
    &parts::SUBSURFACES,
    &parts::PIXEL,
    &parts::ALPHA,
    &parts::TURNED,
    &captures::SCREEN,
    &captures::WINDOW,
    &captures::COPY,
    &lists::WINDOWS,
    &lists::WORKSPACES,
    &sandbox::CASE,
    &screens::TEST,
    &screens::POWER,
    &screens::NIGHT,
    &poise_own::VIEW,
    &poise_own::SHORTCUTS,
    &notify_actions::CASE,
    &notify_odd::REPLY,
    &notify_odd::REPLACE,
    &notify_odd::IMAGE,
    &notify_odd::URGENCY,
    &notify_odd::LONG,
    &notify_odd::FLOOD,
    &notify_odd::SOUND,
    &tray::MENU,
    &tray::CHANGES,
    &players::ODD,
    &players::SEVERAL,
    &portals::FILES,
    &portals::SCREENSHOT,
    &portals::SCREENCAST,
    &portals::SHORTCUTS,
    &portals::SETTINGS,
    &portals::INHIBIT,
    &portals::BACKGROUND,
    &portals::OPEN,
    &portals::IDLE,
    &secrets::WIFI,
    &secrets::VPN,
    &secrets::ADMIN,
    &machine::BLUETOOTH,
    &machine::BATTERY,
    &machine::PROFILES,
    &machine::SLEEP,
];

/// The cases that `wanted` names: a case, a group, or `all`.
///
/// # Errors
/// There is no such case or group.
pub fn named(wanted: &str) -> Result<Vec<&'static Case>, String> {
    let group = Group::ALL.iter().find(|g| g.name() == wanted);
    let found: Vec<_> = ALL
        .iter()
        .copied()
        .filter(|c| wanted == "all" || c.name == wanted || Some(&c.group) == group)
        .collect();
    if found.is_empty() && group.is_none() {
        return Err(format!("There is no case or group called \"{wanted}\"."));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::case::Need;
    use crate::protocols;

    #[test]
    fn names_are_plain_and_used_once() {
        for (i, case) in ALL.iter().enumerate() {
            let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
            assert!(case.name.chars().all(plain), "{}", case.name);
            assert!(ALL[..i].iter().all(|c| c.name != case.name));
            assert!(Group::ALL.iter().all(|g| g.name() != case.name));
        }
    }

    #[test]
    fn cases_stand_in_the_order_of_their_groups() {
        assert!(ALL.is_sorted_by_key(|c| c.group));
    }

    #[test]
    fn every_global_that_a_case_needs_is_known() {
        for case in ALL {
            assert!(!case.needs.is_empty(), "{} needs nothing", case.name);
            for need in case.needs {
                if let Need::Global(name, oldest) = need {
                    let known = protocols::version(name);
                    assert!(known.is_some_and(|v| v >= *oldest), "{}: {name}", case.name);
                }
            }
        }
    }
}
