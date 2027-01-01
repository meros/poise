//! Relative motion, and pointers that an app locks or keeps inside its window.

use poise_input::{RegionOp, confine_point, region_contains};
use poise_math::{Point, Rect};
use smithay::input::pointer::RelativeMotionEvent;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint};
use smithay::wayland::compositor::{RectangleKind, get_parent};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use tracing::debug;
use wayland_server::Resource;

use crate::state::PoiseState;

/// Kind of the pointer constraint currently in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    Locked,
    Confined,
}

/// An active pointer constraint resolved to global geometry.
#[derive(Debug, Clone)]
pub struct ActiveConstraint {
    pub surface: WlSurface,
    pub kind: ConstraintKind,
    pub bounds: Rect,
    pub region: Vec<RegionOp>,
}

impl PoiseState {
    /// Absolute pointer motion (nested winit, tablets, `poise_click`, virtual pointer absolute).
    pub fn forward_pointer_motion(&mut self, pos: Point, time_msec: u32) {
        self.pointer_is_back(false);
        let last_abs = self.input_protocols.last_absolute.replace(pos);
        if let Some(active) = self.active_pointer_constraint() {
            match active.kind {
                ConstraintKind::Locked => {
                    let prev = last_abs.unwrap_or(pos);
                    let (dx, dy) = (f64::from(pos.x - prev.x), f64::from(pos.y - prev.y));
                    self.send_relative_motion(dx, dy, dx, dy, u64::from(time_msec) * 1000);
                    return;
                }
                ConstraintKind::Confined => {
                    let clamped =
                        confine_point(&active.region, active.bounds, self.pointer_pos, pos);
                    self.forward_pointer_motion_unconstrained(clamped, time_msec);
                    self.refresh_pointer_constraint();
                    return;
                }
            }
        }
        self.forward_pointer_motion_unconstrained(pos, time_msec);
        self.refresh_pointer_constraint();
    }

    /// Relative pointer motion from a physical device (libinput) or a virtual pointer.
    /// Moves the cursor (unless locked/confined) and emits `zwp_relative_pointer_v1` events.
    pub fn forward_relative_pointer_motion(
        &mut self,
        dx: f64,
        dy: f64,
        dx_unaccel: f64,
        dy_unaccel: f64,
        utime: u64,
    ) {
        self.pointer_is_back(false);
        let time_msec = (utime / 1000) as u32;
        let target = Point::new(
            self.pointer_pos.x + dx as f32,
            self.pointer_pos.y + dy as f32,
        );
        match self.active_pointer_constraint() {
            Some(active) if active.kind == ConstraintKind::Locked => {
                // The cursor (and the DRM cursor plane) stays where it is.
                self.idle_notifier_state.notify_activity(&self.seat);
            }
            Some(active) => {
                let clamped =
                    confine_point(&active.region, active.bounds, self.pointer_pos, target);
                let at = self.along_screens(self.pointer_pos, clamped);
                self.forward_pointer_motion_unconstrained(at, time_msec);
            }
            None => {
                let at = self.along_screens(self.pointer_pos, target);
                self.forward_pointer_motion_unconstrained(at, time_msec);
            }
        }
        self.send_relative_motion(dx, dy, dx_unaccel, dy_unaccel, utime);
        self.refresh_pointer_constraint();
    }

    fn send_relative_motion(&mut self, dx: f64, dy: f64, ux: f64, uy: f64, utime: u64) {
        if self.is_session_locked() {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let focus = self.pointer_focus_geometry().map(|(s, _, o)| {
            (
                s,
                SmithayPoint::<f64, Logical>::from((f64::from(o.x), f64::from(o.y))),
            )
        });
        pointer.relative_motion(
            self,
            focus,
            &RelativeMotionEvent {
                delta: (dx, dy).into(),
                delta_unaccel: (ux, uy).into(),
                utime,
            },
        );
        pointer.frame(self);
    }

    /// The pointer-focused surface, its visible world-space bounding rectangle, and its virtual
    /// focus origin (`pointer_pos - hit.local_pos`) so Smithay computes exact surface-local
    /// coordinates even under scaling, rotation, perspective and clones.
    fn pointer_focus_geometry(&self) -> Option<(WlSurface, Rect, Point)> {
        let focus = self.seat.get_pointer()?.current_focus()?;
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos)?;
        let hit_surface = self.clients.surfaces.object(hit.surface_id)?;
        if *hit_surface != focus {
            return None;
        }
        let rect = self
            .scene
            .world_bounds(hit.node_id)
            .or_else(|| self.scene.get(hit.node_id).map(|n| n.local_rect))?;
        let virtual_origin = Point::new(
            self.pointer_pos.x - hit.local_pos.x,
            self.pointer_pos.y - hit.local_pos.y,
        );
        Some((focus, rect, virtual_origin))
    }

    /// The constraint currently locking/confining the pointer, if any.
    pub fn active_pointer_constraint(&self) -> Option<ActiveConstraint> {
        let surface = self.input_protocols.constrained_surface.clone()?;
        let pointer = self.seat.get_pointer()?;
        let (focus, bounds, origin) = self.pointer_focus_geometry()?;
        if focus != surface {
            return None;
        }
        with_pointer_constraint(&surface, &pointer, |c| {
            let c = c?;
            if !c.is_active() {
                return None;
            }
            let kind = match &*c {
                PointerConstraint::Locked(_) => ConstraintKind::Locked,
                PointerConstraint::Confined(_) => ConstraintKind::Confined,
            };
            Some(ActiveConstraint {
                surface: surface.clone(),
                kind,
                bounds,
                region: region_ops(c.region(), origin),
            })
        })
    }

    /// After the requests of the apps: one may have ended its lock.
    pub(crate) fn notice_ended_constraint(&mut self) {
        if self.input_protocols.constrained_surface.is_some() {
            self.refresh_pointer_constraint();
        }
    }

    /// Activate the pointer-focused surface's constraint when it also has keyboard focus and the
    /// pointer is inside its region; deactivate a previously active one when focus moved away.
    pub fn refresh_pointer_constraint(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let kb_root = self
            .input_protocols
            .keyboard_focus
            .as_ref()
            .map(root_surface);
        let pointer_focus = pointer.current_focus();
        let locked_session = self.is_session_locked();

        if let Some(prev) = self.input_protocols.constrained_surface.clone() {
            // An app may let go of its lock and take another without the pointer leaving.
            let active =
                with_pointer_constraint(&prev, &pointer, |c| c.is_some_and(|c| c.is_active()));
            let keep = active
                && !locked_session
                && prev.is_alive()
                && pointer_focus.as_ref() == Some(&prev)
                && kb_root.as_ref() == Some(&root_surface(&prev));
            if keep {
                return;
            }
            self.input_protocols.constrained_surface = None;
            let hint = self.input_protocols.lock_hint.take();
            let place = self
                .pointer_focus_geometry()
                .filter(|(s, ..)| *s == prev)
                .zip(hint)
                .map(|((_, bounds, o), h)| (bounds, o.x + h.x as f32, o.y + h.y as f32));
            with_pointer_constraint(&prev, &pointer, |c| {
                if let Some(c) = c.filter(|c| c.is_active()) {
                    c.deactivate();
                }
            });
            debug!("pointer constraint ended");
            // No app puts the pointer outside of its own window.
            if let Some((bounds, x, y)) = place
                && bounds.contains(Point::new(x, y))
            {
                self.put_pointer(self.on_screens(Point::new(x, y)));
            }
        }

        if locked_session {
            return;
        }
        let Some(surface) = pointer_focus else {
            return;
        };
        if kb_root.as_ref() != Some(&root_surface(&surface)) {
            return;
        }
        let Some((_, bounds, origin)) = self.pointer_focus_geometry() else {
            return;
        };
        let pos = self.pointer_pos;
        let activated = with_pointer_constraint(&surface, &pointer, |c| {
            let c = c?;
            // It may have been said before the lock began.
            let hint = match &*c {
                PointerConstraint::Locked(l) => l.cursor_position_hint(),
                PointerConstraint::Confined(_) => None,
            };
            if c.is_active() {
                return Some(hint);
            }
            let ops = region_ops(c.region(), origin);
            if !region_contains(&ops, bounds, pos) {
                return None;
            }
            c.activate();
            Some(hint)
        });
        if let Some(hint) = activated {
            self.input_protocols.lock_hint = hint;
            debug!("pointer constraint activated");
            self.input_protocols.constrained_surface = Some(surface);
        }
    }
}

fn region_ops(
    region: Option<&smithay::wayland::compositor::RegionAttributes>,
    origin: Point,
) -> Vec<RegionOp> {
    region.map_or_else(Vec::new, |r| {
        r.rects
            .iter()
            .map(|(kind, rect)| {
                let g = Rect::new(
                    origin.x + rect.loc.x as f32,
                    origin.y + rect.loc.y as f32,
                    rect.size.w as f32,
                    rect.size.h as f32,
                );
                match kind {
                    RectangleKind::Add => RegionOp::Add(g),
                    RectangleKind::Subtract => RegionOp::Subtract(g),
                }
            })
            .collect()
    })
}

impl PointerConstraintsHandler for PoiseState {
    fn new_constraint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        self.refresh_pointer_constraint();
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        location: SmithayPoint<f64, Logical>,
    ) {
        // For when the lock ends (see `refresh_pointer_constraint`).
        if self.input_protocols.constrained_surface.as_ref() == Some(surface) {
            self.input_protocols.lock_hint = Some(location);
        }
    }
}

fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}
