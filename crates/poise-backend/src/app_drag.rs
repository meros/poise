//! A drag of an app: a file, some text, or a tab that is dragged out of a browser.
//!
//! What the apps are told is in `poise-wayland`. Here is what holds the pointer for it and, for a drag
//! that takes a window along (`xdg_toplevel_drag_v1`), how that moves: the window is carried by the
//! shell, as any that the pointer takes somewhere ([`Request::Carry`]). It takes no hits then, so the
//! target is what lies below it. The shell hears of the pointer once a frame, as with a drag of its own.

use poise_math::{Point, Rect};
use poise_shell::{Event, Request};
use poise_types::{SurfaceId, WindowId};
use poise_wayland::{DragEvent, DragPlace};
use smithay::input::pointer::Focus;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle,
    RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER, Serial};
use tracing::debug;

use crate::state::PoiseState;

/// The drag that goes on.
#[derive(Debug, Default)]
pub(crate) struct AppDrag {
    /// The window that the shell carries for it.
    carried: Option<WindowId>,
    /// It is over, dropped or not, and the shell does not know yet.
    ended: Option<Dropped>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dropped(bool);

impl PoiseState {
    pub(crate) fn drag_event(&mut self, event: DragEvent) {
        match event {
            DragEvent::Asked { serial, icon } => self.start_app_drag(serial.into(), icon),
            DragEvent::SourceGone => self.cancel_app_drag(),
            DragEvent::WindowAttached { surface } => {
                if self.surface_to_window.contains_key(&surface) {
                    self.clients.dragged_window_shows(surface);
                    self.carry_attached();
                }
            }
        }
    }

    fn start_app_drag(&mut self, serial: Serial, icon: Option<SurfaceId>) {
        let free = !self.clients.drag_runs();
        let pointer = (self.seat.get_pointer()).filter(|p| free && p.has_grab(serial));
        let start = pointer.and_then(|p| Some((p.grab_start_data()?, p)));
        let Some((start, pointer)) = start else {
            debug!("no button is down for this drag");
            self.clients.refuse_drag();
            return;
        };
        let icon = icon.and_then(|icon| self.clients.surfaces.object(icon).cloned());
        if let Some(icon) = icon {
            self.start_dnd_icon(icon);
        }
        self.clients.begin_drag();
        self.app_drag = Some(AppDrag::default());
        pointer.set_grab(self, DragGrab { start }, serial, Focus::Keep);
        self.carry_attached();
        // The target does not wait for the mouse to move.
        self.send_motion_to_scene(self.now_ms() as u32);
    }

    /// The point by which the running drag has the window of `surface`, if it does.
    pub(crate) fn app_drag_holds(&self, surface: SurfaceId) -> Option<(i32, i32)> {
        let (attached, held) = self.clients.dragged_window()?;
        (attached == surface).then_some(held)
    }

    /// Whether an app is in the middle of a drag that can take a window along.
    pub(crate) fn app_drag_runs(&self) -> bool {
        self.clients.drag_can_carry()
    }

    /// Whether the shell carries a window for a drag of an app.
    pub(crate) fn app_drag_carries(&self) -> bool {
        self.app_drag.as_ref().is_some_and(|d| d.carried.is_some())
    }

    /// What tells the shell that the drag has `window`, by the point `held`.
    pub(crate) fn carry_for_app(&mut self, window: WindowId, held: (i32, i32)) -> Event {
        if let Some(drag) = &mut self.app_drag {
            drag.carried = Some(window);
        }
        let held = Point::new(held.0 as f32, held.1 as f32);
        let request = Request::Carry { held };
        Event::Request { window, request }
    }

    /// The window that goes with the drag is there already: the shell carries it.
    fn carry_attached(&mut self) {
        let Some((surface, held)) = self.clients.dragged_window() else {
            return;
        };
        if let Some(&window) = self.surface_to_window.get(&surface) {
            let event = self.carry_for_app(window, held);
            self.deliver(&event);
        }
    }

    /// The window goes away: nothing carries it any more.
    pub(crate) fn drop_carried_window(&mut self, window: WindowId) {
        if let Some(drag) = &mut self.app_drag {
            drag.carried.take_if(|carried| *carried == window);
        }
    }

    /// Give the drag up, if there is one: its app is told so, and a window that it took along is where
    /// it was.
    pub(crate) fn cancel_app_drag(&mut self) {
        if !self.clients.drag_runs() {
            return;
        }
        self.end_drag(Dropped(false));
        if let Some(pointer) = self.seat.get_pointer() {
            let event = MotionEvent {
                location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: self.now_ms() as u32,
            };
            // The end of the grab gives the pointer to what it was over last. The scene decides that
            // after.
            pointer.motion(self, None, &event);
            pointer.unset_grab(self, event.serial, event.time);
            pointer.frame(self);
        }
        self.settle_app_drag();
    }

    /// The apps hear at once that the drag is over, the shell with [`Self::settle_app_drag`].
    fn end_drag(&mut self, dropped: Dropped) {
        if !self.clients.drag_runs() {
            return;
        }
        if dropped.0 {
            self.clients.drop_drag();
        } else {
            self.clients.cancel_drag();
        }
        if let Some(drag) = &mut self.app_drag {
            drag.ended = Some(dropped);
        }
    }

    /// Tell the shell that the drag ended. That is known while the pointer is held, when no call to the
    /// shell can be made: whoever may end the grab calls this after.
    pub(crate) fn settle_app_drag(&mut self) {
        let ended = self.app_drag.as_ref().and_then(|drag| drag.ended);
        let Some(Dropped(dropped)) = ended else {
            return;
        };
        self.end_dnd_icon();
        let carried = self.app_drag.as_ref().and_then(|drag| drag.carried);
        if let Some(window) = carried {
            // It hears first where the pointer went last, so the drag still has the window.
            let request = Request::CarryEnd { dropped };
            self.deliver(&Event::Request { window, request });
            self.set_takes_hits(window, true);
        }
        self.app_drag = None;
        self.refocus_pointer();
    }

    /// The carried window is no target. Runs once the look has drawn it, which can give it new
    /// nodes.
    pub(crate) fn keep_carried_out_of_hits(&mut self) {
        if let Some(window) = self.app_drag.as_ref().and_then(|drag| drag.carried) {
            self.set_takes_hits(window, false);
        }
    }

    fn set_takes_hits(&mut self, window: WindowId, takes: bool) {
        let anchor = self.window_anchor(window);
        // Its frame and all that is in it.
        let frame = anchor.and_then(|node| self.scene.get(node)?.parent);
        if let Some(frame) = frame {
            let place = (!takes).then_some(Rect::ZERO);
            self.scene.set_hit_place(frame, place);
        }
    }
}

type Target = Option<(WlSurface, SmithayPoint<f64, Logical>)>;
type Held<'a> = PointerInnerHandle<'a, PoiseState>;

/// What the pointer does during a drag. No app has it then. Nothing here calls the shell: the pointer
/// is locked.
struct DragGrab {
    start: GrabStartData<PoiseState>,
}

impl PointerGrab<PoiseState> for DragGrab {
    fn motion(
        &mut self,
        state: &mut PoiseState,
        pointer: &mut Held<'_>,
        target: Target,
        event: &MotionEvent,
    ) {
        pointer.motion(state, None, event);
        let surfaces = &mut state.clients.surfaces;
        let place = DragPlace {
            at: event.location.into(),
            over: target.map(|(object, corner)| (surfaces.name(&object), corner.into())),
        };
        state.clients.drag_to(place, event.time);
    }

    fn button(&mut self, state: &mut PoiseState, pointer: &mut Held<'_>, event: &ButtonEvent) {
        if pointer.current_pressed().is_empty() {
            state.end_drag(Dropped(true));
            pointer.unset_grab(self, state, event.serial, event.time, true);
        }
    }

    fn frame(&mut self, state: &mut PoiseState, pointer: &mut Held<'_>) {
        pointer.frame(state);
    }

    fn start_data(&self) -> &GrabStartData<PoiseState> {
        &self.start
    }

    /// Something else takes the pointer, if the drag still runs.
    fn unset(&mut self, state: &mut PoiseState) {
        state.end_drag(Dropped(false));
    }

    // No app has the pointer, so none hears of these.
    fn relative_motion(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: Target,
        _: &RelativeMotionEvent,
    ) {
    }
    fn axis(&mut self, _: &mut PoiseState, _: &mut Held<'_>, _: AxisFrame) {}
    fn gesture_swipe_begin(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GestureSwipeEndEvent,
    ) {
    }
    fn gesture_pinch_begin(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GesturePinchEndEvent,
    ) {
    }
    fn gesture_hold_begin(
        &mut self,
        _: &mut PoiseState,
        _: &mut Held<'_>,
        _: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(&mut self, _: &mut PoiseState, _: &mut Held<'_>, _: &GestureHoldEndEvent) {}
}
