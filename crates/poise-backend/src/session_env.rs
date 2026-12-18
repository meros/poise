//! Desktop-session identity shared by everything Poise spawns.
//!
//! `XDG_CURRENT_DESKTOP` lists Poise first so `xdg-desktop-portal` reads `poise-portals.conf`
//! (`ScreenCast`/`Screenshot` -> `xdg-desktop-portal-wlr`), then `sway` so sway-aware tools keep
//! matching, then `wlroots` for the generic wlroots portal defaults. The bare-metal session exports
//! it to D-Bus/systemd through `PoiseState::start_systemd_session`.

/// `XDG_CURRENT_DESKTOP` for the session: Poise first, then sway-compatible, then wlroots.
pub const XDG_CURRENT_DESKTOP: &str = "poise:sway:wlroots";
