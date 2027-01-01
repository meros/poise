//! Who may have a picture of a private window (docs/PRIVATE_WINDOWS.md).
//!
//! The capture protocols do not say what a picture is for, and a screenshot tool begins as a
//! recorder does. So it goes by who asks and what it had before: the portal always shares, and a
//! second picture of the same screen on one connection is a stream. Whoever cannot be told is taken
//! for a share.
//!
//! A program that draws a panel gets live pictures of private windows. It shows them on the screen,
//! so its layer surfaces are then left out of what is shared.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use poise_scene::{Covers, SurfaceSet};
use poise_types::{Privacy, SurfaceId, WindowId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::wayland::compositor::get_parent;

use crate::protocols::screencopy::CaptureSource;
use crate::state::{PoiseClientState, PoiseState};

/// A window that closed this long ago is on no picture any more: its fade is over, and panels have
/// drawn again without it.
const CLOSED_MS: u64 = 3_000;

/// What one connection got pictures of.
#[derive(Debug, Default)]
pub struct Asked(Mutex<AskedInner>);

#[derive(Debug, Default)]
struct AskedInner {
    /// Whether its program is a portal, once that was looked up.
    portal: Option<bool>,
    had: Vec<CaptureSource>,
}

#[derive(Debug, Default)]
pub(crate) struct PrivacyState {
    /// By process, the windows whose pictures it got.
    pictured: HashMap<i32, HashSet<WindowId>>,
    /// Private windows that closed, and when.
    closed: Vec<(WindowId, Privacy, u64)>,
}

/// Whether `pid` runs a portal, which takes pictures only to give them to others. All of them are
/// called `xdg-desktop-portal-<something>`.
fn is_portal(pid: i32) -> bool {
    let Ok(program) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
        return true;
    };
    is_portal_name(&program.file_name().unwrap_or_default().to_string_lossy())
}

fn is_portal_name(program: &str) -> bool {
    // Nix wraps a program and calls the real one `.<name>-wrapped`.
    program
        .trim_start_matches('.')
        .starts_with("xdg-desktop-portal")
}

fn pid_of(client: &Client) -> Option<i32> {
    let data = client.get_data::<PoiseClientState>()?;
    let pid = data.host.as_ref().map(|h| h.pid).or(data.pid)?;
    (pid > 0).then_some(pid)
}

fn portal(client: &Client) -> bool {
    let Some(data) = client.get_data::<PoiseClientState>() else {
        return true;
    };
    let Ok(mut asked) = data.asked.0.lock() else {
        return true;
    };
    *asked
        .portal
        .get_or_insert_with(|| pid_of(client).is_none_or(is_portal))
}

fn had(client: &Client, source: CaptureSource) -> bool {
    let data = client.get_data::<PoiseClientState>();
    data.and_then(|d| Some(d.asked.0.lock().ok()?.had.contains(&source)))
        .unwrap_or(true)
}

impl PoiseState {
    /// Which windows a picture of a screen for `client` is without: those as private as this, and
    /// more. `stream`: it asked for the next change, not for a picture.
    pub(crate) fn screen_privacy(
        &self,
        client: Option<&Client>,
        source: CaptureSource,
        stream: bool,
    ) -> Privacy {
        let share = stream || client.is_none_or(|c| had(c, source) || portal(c));
        if share { Privacy::On } else { Privacy::Always }
    }

    /// Whether `client` may have a picture of `window` alone.
    pub(crate) fn may_picture(&self, client: Option<&Client>, window: WindowId) -> bool {
        match self.window_privacy(window) {
            Privacy::Off => true,
            Privacy::Always => false,
            Privacy::On => client.is_some_and(|c| {
                !portal(c) && (self.draws_panel(c) || !had(c, CaptureSource::Toplevel(window)))
            }),
        }
    }

    pub(crate) fn window_privacy(&self, window: WindowId) -> Privacy {
        self.window_plan(window)
            .map_or(Privacy::Off, |plan| plan.private)
    }

    fn draws_panel(&self, client: &Client) -> bool {
        let pid = pid_of(client);
        pid.is_some()
            && self.layer_surfaces.values().any(|l| {
                let owner = l.layer_surface.wl_surface().client();
                owner.is_some_and(|c| pid_of(&c) == pid)
            })
    }

    /// `client` got a picture of `source` without the windows that are as private as `without`.
    pub(crate) fn gave_picture(
        &mut self,
        client: Option<&Client>,
        source: CaptureSource,
        without: Privacy,
    ) {
        let Some(client) = client else {
            return;
        };
        if let Some(data) = client.get_data::<PoiseClientState>()
            && let Ok(mut asked) = data.asked.0.lock()
            && !asked.had.contains(&source)
        {
            asked.had.push(source);
        }
        let Some(pid) = pid_of(client) else {
            return;
        };
        match source {
            // Also of one that is not private: it may become so while the picture is shown.
            CaptureSource::Toplevel(window) => {
                self.privacy.pictured.entry(pid).or_default().insert(window);
            }
            CaptureSource::Output(_) => {
                let shown = (self.plan.windows.iter())
                    .filter(|(_, plan)| plan.private.is_private() && plan.private < without);
                let shown: Vec<WindowId> = shown.map(|(&w, _)| w).collect();
                if !shown.is_empty() {
                    self.privacy.pictured.entry(pid).or_default().extend(shown);
                }
            }
        }
    }

    /// `window` goes: what is still drawn of it stays private.
    pub(crate) fn private_window_goes(&mut self, window: WindowId) {
        let privacy = self.window_privacy(window);
        if privacy.is_private() && !self.privacy.closed.iter().any(|(w, ..)| *w == window) {
            let now = self.now_ms();
            self.privacy.closed.push((window, privacy, now));
        }
    }

    /// What a picture is without that shows no window as private as `at_least`, or more. `None`:
    /// it shows everything.
    pub(crate) fn covers(&mut self, at_least: Privacy) -> Option<Covers> {
        let now = self.now_ms();
        self.privacy
            .closed
            .retain(|(.., at)| now.saturating_sub(*at) < CLOSED_MS);
        let plan = &self.plan.windows;
        let closed = &self.privacy.closed;
        self.privacy.pictured.retain(|_, windows| {
            windows.retain(|w| plan.contains_key(w) || closed.iter().any(|(c, ..)| c == w));
            !windows.is_empty()
        });

        let private = (plan.iter().map(|(&w, plan)| (w, plan.private)))
            .chain(closed.iter().map(|&(w, privacy, _)| (w, privacy)))
            .filter(|(_, privacy)| *privacy >= at_least);
        let private: Vec<WindowId> = private.map(|(w, _)| w).collect();
        let share = at_least == Privacy::On;
        let never = share && self.plan.private_layers.values().any(|&on| on);
        let typed = share && self.scene.tells_typed();
        if private.is_empty() && !never && !typed {
            return None;
        }

        let mut covers = Covers {
            typed,
            ..Covers::default()
        };
        covers.titles.extend(&private);
        for window in &private {
            if let Some(root) = self.window_surface_id(*window) {
                self.cover(root, &mut covers);
            }
        }
        self.cover_leaving(at_least, &mut covers);
        self.cover_view_fades(&private, &mut covers);
        self.cover_engine_nodes(&private, &mut covers);
        self.leave_panels_out(&private, share, &mut covers);
        (!covers.is_empty()).then_some(covers)
    }

    /// A plain area for `root` and what belongs to it.
    fn cover(&self, root: SurfaceId, covers: &mut Covers) {
        let mut parts = SurfaceSet::default();
        self.collect_surface_with_subsurfaces(root, &mut parts);
        parts.remove(&root);
        covers.plain.insert(root);
        covers.left_out.extend(parts);
    }

    /// The menus of private windows, what an input method shows for one, and what is dragged out of
    /// one.
    fn cover_engine_nodes(&self, private: &[WindowId], covers: &mut Covers) {
        if private.is_empty() {
            return;
        }
        for popup in self.popups.popups.values() {
            if popup.window.is_some_and(|w| private.contains(&w)) {
                self.cover(popup.surface_id, covers);
            }
        }
        for popup in self.input_protocols.ime_popups.values() {
            let window = self.root_of(popup.surface.wl_surface());
            let window = self.surface_to_window.get(&window.id());
            if window.is_some_and(|w| private.contains(w)) {
                self.collect_surface_with_subsurfaces(popup.surface_id, &mut covers.left_out);
            }
        }
        if let Some((icon, owner)) = self.dnd_icon.as_ref().and_then(|i| i.owner()) {
            let from_private = private.iter().any(|w| {
                let toplevel = self.window_toplevels.get(w);
                toplevel.and_then(|t| t.wl_surface().client()) == Some(owner.clone())
            });
            if from_private {
                self.collect_surface_with_subsurfaces(icon, &mut covers.left_out);
            }
        }
    }

    /// The panels that may show a picture of one of `private`, and with `share` those that are never
    /// to be shared.
    fn leave_panels_out(&self, private: &[WindowId], share: bool, covers: &mut Covers) {
        for layer in self.layer_surfaces.values() {
            let owner = layer.layer_surface.wl_surface().client();
            let may_show = owner.is_none_or(|c| self.may_show_one_of(&c, private));
            // `off` speaks for the panel itself. A bar without pictures can have a menu with one.
            let (panel_out, menus_out) = match self.plan.private_layers.get(&layer.namespace) {
                Some(true) => (share || may_show, share || may_show),
                Some(false) => (false, may_show),
                None => (may_show, may_show),
            };
            if panel_out {
                self.collect_surface_with_subsurfaces(layer.surface_id, &mut covers.left_out);
            }
            if !menus_out {
                continue;
            }
            let root = layer.layer_surface.wl_surface();
            for popup in self.popups.popups.values() {
                if popup.window.is_none() && self.root_of(popup.surface.wl_surface()) == *root {
                    self.collect_surface_with_subsurfaces(popup.surface_id, &mut covers.left_out);
                }
            }
        }
    }

    fn may_show_one_of(&self, client: &Client, private: &[WindowId]) -> bool {
        if private.is_empty() {
            return false;
        }
        // It lived through a live switch, and what it got before is not known.
        let data = client.get_data::<PoiseClientState>();
        let before = data.is_none_or(|d| d.host.as_ref().is_some_and(|h| h.replay));
        before
            || pid_of(client)
                .and_then(|pid| self.privacy.pictured.get(&pid))
                .is_some_and(|had| private.iter().any(|w| had.contains(w)))
    }

    /// The surface at the bottom of a chain of subsurfaces and popups.
    fn root_of(&self, surface: &WlSurface) -> WlSurface {
        let mut root = surface.clone();
        // The bound is for clients that make popups each other's parent.
        for _ in 0..64 {
            let key = root.id();
            let Some(parent) = get_parent(&root)
                .or_else(|| self.popups.parent_of(&key))
                .or_else(|| self.ime_popup_parent_of(&key))
            else {
                break;
            };
            root = parent;
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portals_go_by_their_name() {
        for name in [
            "xdg-desktop-portal-wlr",
            ".xdg-desktop-portal-wlr-wrapped",
            "xdg-desktop-portal-hyprland",
            "xdg-desktop-portal",
        ] {
            assert!(is_portal_name(name), "{name}");
        }
        for name in ["grim", "wf-recorder", "my-xdg-desktop-portal", ""] {
            assert!(!is_portal_name(name), "{name}");
        }
    }

    #[test]
    fn a_program_that_cannot_be_read_counts_as_a_portal() {
        assert!(!is_portal(std::process::id() as i32));
        assert!(is_portal(i32::MAX));
    }
}
