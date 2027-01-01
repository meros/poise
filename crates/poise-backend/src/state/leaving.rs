//! The last picture of windows that went.
//!
//! The look fades a window out after it closed, but its surface, its buffers and often its client
//! are gone by then. So when a window goes, however it goes, what was drawn of it moves to a
//! surface id of its own, which nothing of the client can reach: a [`Leaving`] for the window and
//! one for each of its subsurfaces. The nodes that drew the surface draw that from then on.
//!
//! The look owns the nodes. Once it took them out of the scene (at its next draw if it does not
//! fade the window, else when the fade is over) the picture and its buffers go. No frame may come
//! to do that on a dark screen, so a timer lets go of what is old.

use std::collections::HashSet;
use std::time::Duration;

use poise_scene::{Covers, HitTag, SceneNodeId};
use poise_shell::Shell;
use poise_types::{Privacy, SurfaceId, WindowId};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::Resource;

use super::PoiseState;

/// No fade lasts this long: a picture this old waits for a frame that does not come.
const OLD_MS: u64 = 10_000;

/// What was drawn of a surface when it went.
#[derive(Debug)]
pub(crate) struct Leaving {
    /// The id of the picture, not the one the client's surface had.
    surface: SurfaceId,
    nodes: Vec<SceneNodeId>,
    /// A subsurface that went while its window was open. A client that quits takes its surfaces
    /// down in any order: if the window is still there at the next draw, only this part went.
    part_of: Option<WindowId>,
    since_ms: u64,
    /// Which pictures of the screen its window is kept out of.
    private: Privacy,
    /// It is a subsurface, and not the main surface of the window.
    is_part: bool,
}

impl PoiseState {
    /// `window` goes: keep what is drawn of it. Call it before anything of its surface is
    /// dropped. Again for the same window it does nothing.
    pub(crate) fn keep_last_picture(&mut self, window: WindowId) {
        self.private_window_goes(window);
        let Some(sid) = self.window_surface_id(window) else {
            return;
        };
        self.keep_picture_of(sid, self.window_privacy(window));
    }

    /// Keep what is drawn of `sid`, the main surface of a window, and of its subsurfaces.
    fn keep_picture_of(&mut self, sid: SurfaceId, private: Privacy) {
        // Nobody sees it fade under the lock. Without a buffer the look takes the window away at
        // once, its outline too, and the unlock shows nothing of it.
        if self.lock_covers_screens() {
            self.scene.surfaces.clear_buffers(sid);
            return;
        }
        if !self.leave_behind(sid, None, (private, false)) {
            return;
        }
        let parts: Vec<SurfaceId> = self
            .subsurfaces
            .iter()
            .filter(|(_, sub)| sub.parent_surface == sid)
            .map(|(&part, _)| part)
            .collect();
        for part in parts {
            if self.leave_behind(part, None, (private, true)) {
                self.subsurfaces.remove(&part);
            }
        }
    }

    /// The subsurface `sid` goes. Its window may be about to go too: keep its picture until the
    /// next draw tells.
    pub(super) fn keep_picture_of_part(&mut self, sid: SurfaceId) {
        let Some(sub) = self.subsurfaces.get(&sid) else {
            return;
        };
        let window = self
            .clients
            .surfaces
            .object(sub.parent_surface)
            .and_then(|wl| self.surface_to_window.get(&wl.id()))
            .copied();
        if let Some(window) = window
            && self.leave_behind(sid, Some(window), (self.window_privacy(window), true))
        {
            self.subsurfaces.remove(&sid);
            self.scene_sync_pending = true;
        }
    }

    /// Move the picture of `sid` to an id of its own. Returns whether there is one to keep.
    fn leave_behind(
        &mut self,
        sid: SurfaceId,
        part_of: Option<WindowId>,
        (private, is_part): (Privacy, bool),
    ) -> bool {
        if self.lock_covers_screens() {
            return false;
        }
        let Some(picture) = self.scene.surfaces.copy_picture(sid) else {
            return false;
        };
        let nodes = self.scene.redirect_surface(sid, picture);
        if nodes.is_empty() {
            self.scene.surfaces.remove(picture);
            return false;
        }
        for &id in &nodes {
            if let Some(node) = self.scene.get_mut(id) {
                node.hit = HitTag::Inert;
            }
        }
        // Its last commit may not be on the GPU yet.
        for upload in &mut self.pending_shm_uploads {
            upload.move_to(sid, picture);
        }
        for import in &mut self.pending_dmabuf_imports {
            if import.surface_id == sid {
                import.surface_id = picture;
            }
        }
        if self.leaving.is_empty() {
            self.watch_leaving();
        }
        self.leaving.push(Leaving {
            surface: picture,
            nodes,
            part_of,
            since_ms: self.now_ms(),
            private,
            is_part,
        });
        true
    }

    /// The last pictures of windows as private as `at_least`.
    pub(crate) fn cover_leaving(&self, at_least: Privacy, covers: &mut Covers) {
        for leaving in self.leaving.iter().filter(|l| l.private >= at_least) {
            let how = if leaving.is_part {
                &mut covers.left_out
            } else {
                &mut covers.plain
            };
            how.insert(leaving.surface);
        }
    }

    /// Before the look draws: a part whose window is still open went alone, and at once.
    pub(super) fn settle_leaving_parts(&mut self) {
        let mut gone = Vec::new();
        for leaving in &mut self.leaving {
            if let Some(window) = leaving.part_of.take()
                && self.world.window(window).is_some()
            {
                gone.append(&mut leaving.nodes);
            }
        }
        for node in gone {
            self.scene.remove_node(node);
        }
    }

    /// After the look drew: let go of what it draws no more.
    pub(super) fn release_leaving(&mut self, shell: &dyn Shell) {
        if self.leaving.is_empty() {
            return;
        }
        let now = self.now_ms();
        let scene = &mut self.scene;
        let before = self.leaving.len();
        self.leaving.retain(|l| {
            let keep = now.saturating_sub(l.since_ms) < OLD_MS
                && l.nodes.iter().any(|&n| scene.get(n).is_some());
            if !keep {
                scene.surfaces.remove(l.surface);
            }
            keep
        });
        if self.leaving.len() < before {
            self.prune_unused_textures_with(shell);
        }
    }

    /// Let go of what is old also when nothing draws.
    fn watch_leaving(&mut self) {
        let timer = Timer::from_duration(Duration::from_millis(OLD_MS));
        let watched = self.loop_handle.insert_source(timer, |_, (), state| {
            state.with_shell(|shell, me| me.release_leaving(shell));
            if state.leaving.is_empty() {
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(Duration::from_millis(OLD_MS))
            }
        });
        if let Err(err) = watched {
            tracing::warn!("no timer for closing windows: {err}");
        }
    }

    /// The buffers that a surface of a client, or the picture of a window that went or changed
    /// size, shows.
    pub(super) fn shown_buffers(&self) -> HashSet<u64> {
        let mut shown = HashSet::new();
        let leaving = self.leaving.iter().map(|l| l.surface);
        let fading = self.window_views.pictures().copied();
        for sid in self.clients.surfaces.ids().chain(leaving).chain(fading) {
            if let Some(src) = self.scene.surfaces.get(sid) {
                shown.extend(src.live_buffer.map(|b| b.id));
                shown.extend(src.frozen_snapshot.map(|b| b.id));
                shown.extend(src.resize_snapshot.map(|s| s.buffer.id));
            }
        }
        shown
    }
}
