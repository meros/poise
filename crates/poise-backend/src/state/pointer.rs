//! The pointer: motion, buttons and scrolling to the shell or a client, and the cursor.

use std::sync::atomic::Ordering;

use poise_math::{Point, Rect};
use poise_render::CursorDescriptor;
use poise_scene::SurfaceId;
use poise_shell::{Handled, HitTarget, PointerWarp};
use poise_types::{OutputId, WindowId};
use smithay::backend::input::AxisSource;
use smithay::input::pointer::{AxisFrame, ClickGrab, CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;

use super::PoiseState;
use crate::xcursor::LoadedCursor;

/// The state of [`PoiseState::rebase_pointer`].
#[derive(Debug, Default)]
pub(super) struct PointerRebase {
    /// The paint list it last looked at: the scene's count of paint-order builds and patches,
    /// and its generation then. The list itself is patched in place where a window moved.
    paint: Option<(u64, u64)>,
    /// The pointer position it last looked at.
    pos: Point,
    /// The surface the pointer was last sent over, and where on it.
    target: Option<(SurfaceId, Point)>,
}

impl PoiseState {
    /// The pointer as an output of `scale` shows it. `named_size` stands in for the size of a themed
    /// pointer, which only the output's theme knows ([`Self::themed_cursor_descriptor`]).
    #[must_use]
    pub fn cursor_descriptor(&self, scale: f32, named_size: (u32, u32)) -> CursorDescriptor {
        let named = CursorDescriptor {
            position: self.pointer_pos,
            hotspot: Point::ZERO,
            surface: None,
            buffer: None,
            size: named_size,
            visible: true,
        };
        let wl_surface = match &self.cursor_status {
            CursorImageStatus::Hidden => {
                return CursorDescriptor {
                    size: (0, 0),
                    visible: false,
                    ..named
                };
            }
            CursorImageStatus::Named(_) => return named,
            CursorImageStatus::Surface(wl_surface) => wl_surface,
        };
        let hotspot = with_states(wl_surface, |states| {
            let data = states.data_map.get::<CursorImageSurfaceData>();
            data.and_then(|d| d.lock().ok()).map_or(Point::ZERO, |g| {
                Point::new(g.hotspot.x as f32, g.hotspot.y as f32)
            })
        });
        let surface = self.surface_to_id.get(&wl_surface.id()).copied();
        let entry = surface.and_then(|id| self.scene.surfaces.get(id));
        let Some((entry, buffer)) = entry.and_then(|s| Some((s, s.effective_buffer(false)?)))
        else {
            return CursorDescriptor {
                hotspot,
                surface,
                ..named
            };
        };
        let scale = scale.max(0.25);
        let (size, hotspot) = if let Some(theme) = self.themed_x11_size(scale) {
            let (x, y) = theme.hotspot;
            (theme.size, Point::new(x as f32 / scale, y as f32 / scale))
        } else if self.is_xwayland_surface(wl_surface) {
            // The pixels of an X11 app are the output's, or enlarged, as in the window it is over.
            let enlarged = self.x11_pointer_enlarged(scale);
            let pixels = |along: u32| (along as f32 * enlarged).round() as u32;
            let hotspot = Point::new(hotspot.x * enlarged / scale, hotspot.y * enlarged / scale);
            ((pixels(buffer.width), pixels(buffer.height)), hotspot)
        } else {
            let (w, h) = entry.placement().logical_size(buffer);
            let pixels = |along: f32| (along * scale).round().max(1.0) as u32;
            ((pixels(w), pixels(h)), hotspot)
        };
        CursorDescriptor {
            hotspot,
            surface,
            buffer: Some(buffer),
            size,
            ..named
        }
    }

    /// The pointer when an output of `scale` draws `image` of its theme for it.
    #[must_use]
    pub fn themed_cursor_descriptor(&self, image: &LoadedCursor, scale: f32) -> CursorDescriptor {
        let scale = scale.max(0.25);
        CursorDescriptor {
            position: self.pointer_pos,
            hotspot: Point::new(
                image.hotspot_x as f32 / scale,
                image.hotspot_y as f32 / scale,
            ),
            surface: None,
            buffer: None,
            size: (image.width, image.height),
            visible: true,
        }
    }

    /// Move the pointer where the shell wants it. For a warp to the focus, whether the pointer is
    /// free is asked here and not when the shell asked: a game that lost the focus has let go now.
    pub(crate) fn warp_pointer(&mut self, warp: PointerWarp) {
        let now = self.now_ms() as u32;
        let from = self.pointer_pos;
        let to = match warp {
            PointerWarp::Relative { dx, dy } => {
                self.along_screens(from, Point::new(from.x + dx, from.y + dy))
            }
            PointerWarp::Absolute(at) => at,
            PointerWarp::ToFocus { to, unless_in } => {
                let there = unless_in.iter().flatten().any(|r| r.contains(from));
                if !there && !self.pointer_in_use() {
                    self.pointer_is_back(false);
                    self.move_pointer(to, now, true);
                    self.cursor_dirty = true;
                }
                return;
            }
        };
        self.forward_pointer_motion_unconstrained(to, now);
    }

    /// Whether moving the pointer now would disturb the user or an app that has it.
    fn pointer_in_use(&self) -> bool {
        !self.buttons_down.is_empty()
            || self.shell_pointer_capture
            || self.app_drag_runs()
            || self.is_session_locked()
            || self.shell_drawn().overlay
            || self.active_pointer_constraint().is_some()
    }

    /// Absolute pointer motion without pointer-constraint handling (see `input_protocols`).
    pub(crate) fn forward_pointer_motion_unconstrained(&mut self, pos: Point, time_msec: u32) {
        self.idle_notifier_state.notify_activity(&self.seat);
        self.move_pointer(pos, time_msec, false);
    }

    /// The pointer is at `pos` now, and the shell and the client there hear of it. `to_focus`: as
    /// [`poise_shell::Event::PointerMotion`] says.
    fn move_pointer(&mut self, pos: Point, time_msec: u32, to_focus: bool) {
        self.pointer_pos = self.on_screens(pos);
        self.pointer_screen = self.output_at(self.pointer_pos);
        self.sync_dnd_icon();

        // The shell holds the pointer (a drag): no client sees it move, and the shell hears of it
        // with the next frame.
        if self.shell_pointer_capture {
            self.held_motion = Some(time_msec);
            self.held_since_ms = self.now_ms();
            return;
        }

        if self.is_session_locked() {
            if let Some(pointer) = self.seat.get_pointer() {
                let focus = self.lock_surface_focus_at(self.pointer_pos);
                let serial = SERIAL_COUNTER.next_serial();
                pointer.motion(
                    self,
                    focus,
                    &smithay::input::pointer::MotionEvent {
                        location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y))
                            .into(),
                        serial,
                        time: time_msec,
                    },
                );
                pointer.frame(self);
            }
            return;
        }

        // An app drags one of its windows. The shell hears of it with the next frame, and what is
        // below that window at once.
        if self.app_drag_carries() {
            self.held_motion = Some(time_msec);
            self.held_since_ms = self.now_ms();
            self.send_motion_to_scene(time_msec);
            return;
        }

        // A motion hits the scene as last drawn and runs no pass of its own (step 7a). While
        // something moves, frames come anyway, and each one looks again under the pointer
        // ([`Self::rebase_pointer`]): a window fading in under it gets the pointer in the first
        // frame where it can be hit. A pass here moved the look to the motion's time, which drew a
        // frame for every event of a 1000 Hz mouse headless and ran a pass for each on a screen.
        if self
            .deliver_pointer_motion(time_msec, to_focus)
            .is_handled()
        {
            // Over an overlay mode the pointer is on no client.
            if self.shell_drawn().overlay
                && let Some(pointer) = self.seat.get_pointer()
                && !pointer.is_grabbed()
                && pointer.current_focus().is_some()
            {
                self.forget_pointer_target();
                self.send_pointer_focus(&pointer, None);
            }
            return;
        }
        self.send_motion_to_scene(time_msec);
    }

    /// The pointer's motion goes to what is under it. A drag of an app does not ask the shell first,
    /// so in an overlay mode it goes to panels only: the windows there are pictures.
    pub(crate) fn send_motion_to_scene(&mut self, time_msec: u32) {
        let pictures = self.app_drag_runs() && self.shell_drawn().overlay;
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos)
            .filter(|hit| hit.is_layer || !pictures);
        self.pointer_rebase.target = hit.map(|h| (h.surface_id, h.local_pos));
        if let Some(pointer) = self.seat.get_pointer() {
            let focus = hit.and_then(|h| {
                let wl_surf = self.surface_id_to_wl.get(&h.surface_id)?.clone();
                if !wl_surf.is_alive() {
                    return None;
                }
                // Virtual focus origin `pointer_pos - hit.local_pos` so Smithay delivers the
                // exact inverse-transformed `hit.local_pos` to Wayland clients under scaling,
                // rotation, 3D perspective and interactive clones.
                let origin_x = f64::from(self.pointer_pos.x) - f64::from(h.local_pos.x);
                let origin_y = f64::from(self.pointer_pos.y) - f64::from(h.local_pos.y);
                Some((
                    wl_surf,
                    SmithayPoint::<f64, Logical>::from((origin_x, origin_y)),
                ))
            });
            self.lead_app_drag_out(&pointer, focus.as_ref(), time_msec);
            let serial = SERIAL_COUNTER.next_serial();
            pointer.motion(
                self,
                focus,
                &smithay::input::pointer::MotionEvent {
                    location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
    }

    /// What is under `at` in the scene as last drawn, as the shell is told.
    fn hit_target(&self, at: Point) -> Option<HitTarget> {
        match poise_input::hit_test_scene(&self.scene, at)? {
            poise_input::SceneHit::Shell { tag, .. } => Some(HitTarget::Shell(tag)),
            poise_input::SceneHit::Surface(h) => match h.window_id {
                Some(window) => Some(HitTarget::Window(window)),
                None => h.is_layer.then_some(HitTarget::Layer),
            },
        }
    }

    pub(super) fn deliver_pointer_motion(&mut self, time_ms: u32, to_focus: bool) -> Handled {
        let at = self.pointer_pos;
        let event = poise_shell::Event::PointerMotion {
            at,
            hit: (!self.shell_pointer_capture)
                .then(|| self.hit_target(at))
                .flatten(),
            time_ms,
            to_focus,
        };
        self.call_shell(|shell, me, fx| shell.event(me, &event, fx))
    }

    /// Whether the pointer moved with what the shell holds, and no frame shows it yet.
    #[must_use]
    pub const fn held_motion_waits(&self) -> bool {
        self.held_motion.is_some()
    }

    /// Tell the shell where the pointer is now, once for all motion since the last frame. Runs
    /// right before a frame is drawn, and before any other event for the shell.
    pub(crate) fn deliver_held_motion(&mut self) {
        let Some(time_ms) = self.held_motion.take() else {
            return;
        };
        if !self.shell_pointer_capture && !self.app_drag_carries() {
            return;
        }
        let _ = self.deliver_pointer_motion(time_ms, false);
        crate::counters::HELD_MOTIONS.fetch_add(1, Ordering::Relaxed);
        // For a shell that asks for no effect after a step: the engine places popups by the plan,
        // and a window that went to another output is told so.
        self.with_shell(|shell, me| {
            if me.refresh_plan_with(shell) {
                let mut fx = std::mem::take(&mut me.effects);
                me.finish_shell_call_in_full(shell, &mut fx);
                me.effects = fx;
            }
        });
    }

    /// Give pointer focus to what is under a cursor that did not move, once the scene changed
    /// under it: a window mapped, closed, moved, resized or went with its workspace. Sway calls
    /// this a cursor rebase. Without it a window that appears under the cursor gets no
    /// `wl_pointer.enter`, and one that leaves keeps getting scrolls, until the mouse moves.
    ///
    /// The backends call it once a frame, after [`Self::sync_scene`], and so does
    /// [`Self::flush_scene_sync`] after the apps' requests. It looks only when the paint
    /// list or the pointer changed, and sends events only when the surface under the cursor or
    /// the position on it did. It never moves keyboard focus: focus follows the mouse only when
    /// the mouse moves, as in sway.
    pub fn rebase_pointer(&mut self) {
        // Brings the paint list up to date, which counts it.
        drop(self.scene.collect_paint_order());
        let paint = (
            self.scene.paint_order_cache_rebuilds(),
            self.scene.generation(),
        );
        let seen =
            self.pointer_rebase.paint == Some(paint) && self.pointer_rebase.pos == self.pointer_pos;
        if seen {
            return;
        }
        // Over an edge of a window the shell has the pointer. The edge may have gone from under it.
        if self.shell_cursor_shape.is_some() && self.scene_may_own_pointer() {
            self.pointer_rebase.paint = Some(paint);
            self.pointer_rebase.pos = self.pointer_pos;
            let now = self.now_ms() as u32;
            let _ = self.deliver_pointer_motion(now, true);
        }
        if !self.scene_owns_pointer() {
            return;
        }
        self.pointer_rebase.paint = Some(paint);
        self.pointer_rebase.pos = self.pointer_pos;
        self.point_pointer_at_scene();
    }

    /// The pointer is over a part of the shell that looks like `shape`: no client has it. `None`:
    /// it goes back to what is under it.
    pub(crate) fn set_shell_cursor(&mut self, shape: Option<poise_shell::CursorShape>) {
        use poise_shell::CursorShape as Shape;
        use smithay::input::pointer::CursorIcon;
        self.shell_cursor_shape = shape;
        let icon = match shape {
            None | Some(Shape::Default) => CursorIcon::Default,
            Some(Shape::Pointer) => CursorIcon::Pointer,
            Some(Shape::Move) => CursorIcon::Move,
            Some(Shape::Grabbing) => CursorIcon::Grabbing,
            Some(Shape::ColResize) => CursorIcon::ColResize,
            Some(Shape::RowResize) => CursorIcon::RowResize,
            Some(Shape::ResizeN) => CursorIcon::NResize,
            Some(Shape::ResizeS) => CursorIcon::SResize,
            Some(Shape::ResizeE) => CursorIcon::EResize,
            Some(Shape::ResizeW) => CursorIcon::WResize,
            Some(Shape::ResizeNe) => CursorIcon::NeResize,
            Some(Shape::ResizeNw) => CursorIcon::NwResize,
            Some(Shape::ResizeSe) => CursorIcon::SeResize,
            Some(Shape::ResizeSw) => CursorIcon::SwResize,
        };
        if shape.is_some()
            && let Some(pointer) = self.seat.get_pointer()
            && !pointer.is_grabbed()
            && pointer.current_focus().is_some()
        {
            self.forget_pointer_target();
            self.send_pointer_focus(&pointer, None);
        }
        self.set_cursor_image(CursorImageStatus::Named(icon));
        if shape.is_none() {
            self.refocus_pointer();
        }
    }

    /// The shell holds the pointer from now on, and the client that had it hears that it left, as in
    /// sway. One where a button is down keeps it until that comes up ([`Self::drag_for_client`]).
    pub(crate) fn capture_pointer(&mut self) {
        self.shell_pointer_capture = true;
        // Whatever is below it when the drag ends gets it, also when nothing moved.
        self.pointer_rebase.paint = None;
        self.leave_for_capture();
    }

    /// A client asks for `request`, a drag of its `window`. It gives the button that is down away
    /// with it: it hears that the pointer left, and not of the button any more.
    pub(super) fn drag_for_client(&mut self, window: WindowId, request: poise_shell::Request) {
        let held = self.shell_pointer_capture;
        self.deliver(&poise_shell::Event::Request { window, request });
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if held || !self.shell_pointer_capture {
            return;
        }
        // Not what an app drags out of its window.
        let pressed = pointer.with_grab(|_, grab| grab.is::<ClickGrab<Self>>());
        if pressed == Some(true) {
            let (serial, time) = (SERIAL_COUNTER.next_serial(), self.now_ms() as u32);
            pointer.unset_grab(self, serial, time);
        }
        self.leave_for_capture();
    }

    /// The client that has the pointer hears that it left, unless something of its own holds it.
    fn leave_for_capture(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if pointer.is_grabbed() || pointer.current_focus().is_none() {
            return;
        }
        self.forget_pointer_target();
        // It looks as before until the drag ends, for example as an arrow for the corner.
        let image = self.cursor_image_in_use().clone();
        self.send_pointer_focus(&pointer, None);
        self.set_cursor_image(image);
        self.refresh_pointer_constraint();
    }

    /// The shell lets go of the pointer. The next frame gives it to what is under it
    /// ([`Self::rebase_pointer`]).
    pub(crate) fn release_pointer(&mut self) {
        let held = std::mem::replace(&mut self.shell_pointer_capture, false);
        let on_client = (self.seat.get_pointer()).is_some_and(|p| p.current_focus().is_some());
        if held && !on_client && self.shell_cursor_shape.is_none() {
            // Not that of a client which may not be there any more.
            self.set_cursor_image(CursorImageStatus::default_named());
        }
    }

    /// No surface has the pointer now.
    pub(super) fn forget_pointer_target(&mut self) {
        self.pointer_rebase.target = None;
    }

    /// Give the pointer to what is under it, if the scene decides that.
    pub(crate) fn refocus_pointer(&mut self) {
        self.pointer_rebase.paint = None;
        if self.scene_owns_pointer() {
            self.point_pointer_at_scene();
        }
    }

    /// Whether pointer focus follows the scene under the cursor. A lock, held input, a drag, a
    /// grab, an overlay mode or a pointer constraint each decide themselves where pointer events
    /// go.
    fn scene_owns_pointer(&self) -> bool {
        self.shell_cursor_shape.is_none() && self.scene_may_own_pointer()
    }

    /// The same, if the pointer is not over a part of the shell.
    fn scene_may_own_pointer(&self) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        !(self.is_session_locked()
            || self.input_held
            || self.screen_input.pointer_away
            || self.shell_pointer_capture
            || pointer.is_grabbed()
            || self.shell_drawn().overlay
            || self.active_pointer_constraint().is_some())
    }

    /// Send enter, leave or motion if the surface under the cursor, or the place on it, is not
    /// the one the pointer was last sent over.
    fn point_pointer_at_scene(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos).filter(|h| {
            self.surface_id_to_wl
                .get(&h.surface_id)
                .is_some_and(WlSurface::is_alive)
        });
        let target = hit.map(|h| (h.surface_id, h.local_pos));
        // Smithay's focus, not only what was recorded here: a lock, a mode or a grab may have
        // moved it since.
        let same_surface = pointer.current_focus().as_ref()
            == hit.and_then(|h| self.surface_id_to_wl.get(&h.surface_id));
        let same_place = match (self.pointer_rebase.target, target) {
            (None, None) => true,
            (Some((was, at)), Some((now, to))) => {
                was == now && (at.x - to.x).abs() < 0.5 && (at.y - to.y).abs() < 0.5
            }
            _ => false,
        };
        if same_surface && same_place {
            return;
        }
        self.pointer_rebase.target = target;
        let focus = hit.and_then(|h| {
            let wl_surf = self.surface_id_to_wl.get(&h.surface_id)?.clone();
            let origin_x = f64::from(self.pointer_pos.x) - f64::from(h.local_pos.x);
            let origin_y = f64::from(self.pointer_pos.y) - f64::from(h.local_pos.y);
            Some((
                wl_surf,
                SmithayPoint::<f64, Logical>::from((origin_x, origin_y)),
            ))
        });
        self.send_pointer_focus(&pointer, focus);
    }

    pub(super) fn send_pointer_focus(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
        focus: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
    ) {
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(
            self,
            focus,
            &smithay::input::pointer::MotionEvent {
                location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
                serial,
                time: self.now_ms() as u32,
            },
        );
        pointer.frame(self);
    }

    /// `at`, or the nearest place to it that is on a screen: for a pointer that is put somewhere.
    /// Without a screen it stays where it is.
    pub(crate) fn on_screens(&self, at: Point) -> Point {
        if self.output_at(at).is_some() {
            return at;
        }
        poise_input::nearest_on_screens(&self.screens(), at).unwrap_or(self.pointer_pos)
    }

    /// Where a pointer at `from` comes to when the mouse moves it towards `to`: along the edges of
    /// the screens, and over them only where screens touch.
    pub(crate) fn along_screens(&self, from: Point, to: Point) -> Point {
        let on_one = self
            .world
            .outputs()
            .any(|(_, o)| o.rect.contains(from) && o.rect.contains(to));
        if on_one {
            return to;
        }
        poise_input::move_on_screens(&self.screens(), from, to)
    }

    fn screens(&self) -> Vec<Rect> {
        self.world.outputs().map(|(_, o)| o.rect).collect()
    }

    /// The screen the pointer is on. While outputs change one after another, two of them can be
    /// at the same place for a moment; it stays with the one it was on.
    pub(super) fn screen_with_pointer(&self) -> Option<OutputId> {
        self.pointer_screen
            .filter(|&o| {
                self.output_rect_for(o)
                    .is_some_and(|r| r.contains(self.pointer_pos))
            })
            .or_else(|| self.output_at(self.pointer_pos))
    }

    /// The screen under the pointer went from `was` to `now`: the pointer goes with it.
    pub(super) fn carry_pointer(&mut self, output: OutputId, was: Rect, now: Rect) {
        let at = Point::new(
            self.pointer_pos.x - was.x + now.x,
            self.pointer_pos.y - was.y + now.y,
        );
        let at = poise_input::nearest_on_screens(&[now], at);
        self.put_pointer(at.unwrap_or(self.pointer_pos));
        self.pointer_screen = Some(output);
    }

    /// Bring the pointer back on a screen after one came or went.
    pub(super) fn keep_pointer_on_screens(&mut self) {
        self.put_pointer(self.on_screens(self.pointer_pos));
        self.pointer_screen = self.screen_with_pointer();
    }

    /// Move the pointer without a mouse that moved. The next frame gives it to what is under it
    /// ([`Self::rebase_pointer`]), and tells the shell when it holds something.
    pub(crate) fn put_pointer(&mut self, at: Point) {
        if at == self.pointer_pos {
            return;
        }
        self.pointer_pos = at;
        self.cursor_dirty = true;
        // For that frame; a screen came, went or changed, which draws them all anyway.
        self.scene.damage.mark_full();
        self.sync_dnd_icon();
        if self.shell_pointer_capture || self.app_drag_carries() {
            self.held_since_ms = self.now_ms();
            self.held_motion = Some(self.held_since_ms as u32);
        }
    }

    pub fn forward_pointer_button(&mut self, button_code: u32, pressed: bool, time_msec: u32) {
        self.pointer_is_back(true);
        self.idle_notifier_state.notify_activity(&self.seat);
        if pressed {
            self.buttons_down.insert(button_code);
        } else {
            self.buttons_down.remove(&button_code);
        }

        // The shell holds the pointer (a drag): the button is its, and the last one up ends it.
        if self.shell_pointer_capture {
            // One that went down in a client before comes up there too, unless the client gave it
            // away for this drag. Before the shell hears it, after which the client may enter again.
            if !pressed && self.buttons_to_client.remove(&button_code) {
                self.send_pointer_button(button_code, false, time_msec);
                self.leave_for_capture();
            }
            let _ = self.deliver_pointer_button(button_code, pressed, time_msec);
            if !pressed && self.buttons_down.is_empty() {
                self.release_pointer();
            }
            return;
        }
        if pressed {
            self.dismiss_popups_on_outside_press();
            self.ping_window_under_pointer();
        }

        if self.is_session_locked() {
            // It may have gone down before the lock, or come up after it.
            if pressed {
                self.buttons_to_client.insert(button_code);
            } else {
                self.buttons_to_client.remove(&button_code);
            }
            self.send_pointer_button(button_code, pressed, time_msec);
            return;
        }

        let handled = self.deliver_pointer_button(button_code, pressed, time_msec);
        if pressed && self.shell_pointer_capture {
            // The press started a drag.
            return;
        }
        // A click on a layer surface that takes the keyboard gives it the keyboard; a click
        // elsewhere takes it back.
        if pressed && !handled.is_handled() {
            self.layer_focus_on_press();
        }
        let forward = if pressed {
            !handled.is_handled()
        } else {
            self.buttons_to_client.contains(&button_code)
        };
        if pressed && forward {
            self.buttons_to_client.insert(button_code);
        } else if !pressed {
            self.buttons_to_client.remove(&button_code);
        }
        if forward {
            self.send_pointer_button(button_code, pressed, time_msec);
        }
    }

    /// The client that has the pointer gets this button.
    fn send_pointer_button(&mut self, button: u32, pressed: bool, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        if pressed {
            self.user_acted_on(pointer.current_focus().as_ref(), serial);
        }
        pointer.button(
            self,
            &smithay::input::pointer::ButtonEvent {
                button,
                state: if pressed {
                    smithay::backend::input::ButtonState::Pressed
                } else {
                    smithay::backend::input::ButtonState::Released
                },
                serial,
                time,
            },
        );
        pointer.frame(self);
        self.settle_app_drag();
    }

    pub(super) fn deliver_pointer_button(
        &mut self,
        button: u32,
        pressed: bool,
        time_ms: u32,
    ) -> Handled {
        let at = self.pointer_pos;
        let event = poise_shell::Event::PointerButton {
            button,
            pressed,
            at,
            hit: self.hit_target(at),
            modifiers: self.current_modifiers,
            time_ms,
            from_device: self.keys.on_mouse,
        };
        self.call_shell(|shell, me, fx| shell.event(me, &event, fx))
    }

    pub fn forward_pointer_axis(&mut self, frame: AxisFrame) {
        self.pointer_is_back(true);
        self.idle_notifier_state.notify_activity(&self.seat);
        if self.shell_pointer_capture {
            return;
        }
        if !self.is_session_locked() {
            let (horizontal, vertical) = frame.axis;
            let at = self.pointer_pos;
            let event = poise_shell::Event::PointerAxis {
                axis: poise_shell::Axis {
                    horizontal,
                    vertical,
                    ..poise_shell::Axis::default()
                },
                at,
                hit: self.hit_target(at),
                modifiers: self.current_modifiers,
                time_ms: frame.time,
            };
            if self
                .call_shell(|shell, me, fx| shell.event(me, &event, fx))
                .is_handled()
            {
                return;
            }
        }
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.axis(self, frame);
            pointer.frame(self);
        }
    }

    pub fn forward_pointer_axis_simple(
        &mut self,
        horizontal: f64,
        vertical: f64,
        source: AxisSource,
        time_msec: u32,
    ) {
        let mut frame = AxisFrame::new(time_msec).source(source);
        if horizontal != 0.0 {
            frame = frame.value(smithay::backend::input::Axis::Horizontal, horizontal);
        }
        if vertical != 0.0 {
            frame = frame.value(smithay::backend::input::Axis::Vertical, vertical);
        }
        self.forward_pointer_axis(frame);
    }
}
