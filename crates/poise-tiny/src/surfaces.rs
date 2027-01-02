//! Surfaces, their pictures and the seat, as far as the copy of Smithay still has them. What is here is
//! what #290, #291 and #292 take away.

use poise_types::SurfaceId;
use poise_wayland::Serial;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
    SubsurfaceCachedState, SurfaceAttributes, TraversalAction, with_states,
    with_surface_tree_upward,
};
use smithay::wayland::shm::{BufferData, ShmHandler, ShmState, with_buffer_contents};
use wayland_server::backend::ClientData;
use wayland_server::protocol::wl_buffer::WlBuffer;
use wayland_server::protocol::wl_callback::WlCallback;
use wayland_server::protocol::wl_shm::Format;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, Resource};

use crate::Tiny;

/// What a surface shows: pixels as an app draws them, `0xAARRGGBB`.
#[derive(Debug, Default)]
pub(crate) struct Picture {
    pub(crate) width: usize,
    pub(crate) pixels: Vec<u32>,
}

impl Picture {
    /// Copy what is in `buffer`. What is not in memory, or lies outside of it, shows nothing.
    fn take(&mut self, buffer: &WlBuffer) {
        self.pixels.clear();
        let _ = with_buffer_contents(buffer, |memory, len, data: BufferData| {
            let [offset, width, height, stride] =
                [data.offset, data.width, data.height, data.stride].map(|n| n.max(0) as usize);
            self.width = width;
            let opaque = if data.format == Format::Xrgb8888 {
                0xff00_0000
            } else {
                0
            };
            self.pixels.reserve(width * height);
            for line in 0..height {
                let from = offset + line * stride;
                if from + width * 4 > len {
                    break;
                }
                // SAFETY: the line ends before `len`, where the memory does. It is the app's, which may write to
                // it at any time, so it is read a number at a time and never borrowed.
                self.pixels.extend((0..width).map(|x| unsafe {
                    memory.add(from + x * 4).cast::<u32>().read_unaligned() | opaque
                }));
            }
        });
    }

    pub(crate) fn height(&self) -> usize {
        self.pixels.len() / self.width.max(1)
    }
}

#[derive(Default)]
pub(crate) struct AppData(CompositorClientState);

impl ClientData for AppData {}

impl CompositorHandler for Tiny {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<AppData>().expect("AppData").0
    }

    fn commit(&mut self, object: &WlSurface) {
        let surface = self.clients.surfaces.name(object);
        let new = with_states(object, |states| {
            let mut said = states.cached_state.get::<SurfaceAttributes>();
            said.current().buffer.take()
        });
        let picture = match new {
            None => None,
            Some(BufferAssignment::Removed) => {
                self.pictures.remove(&surface);
                Some(false)
            }
            Some(BufferAssignment::NewBuffer(buffer)) => {
                self.pictures.entry(surface).or_default().take(&buffer);
                buffer.release();
                Some(true)
            }
        };
        self.committed(surface, picture);
        self.dirty = true;
    }

    fn destroyed(&mut self, object: &WlSurface) {
        if let Some(surface) = self.clients.surfaces.forget(&object.id()) {
            self.pictures.remove(&surface);
            self.changed();
        }
    }
}

impl Tiny {
    /// `surface` and its subsurfaces from the bottom up, and where each is from the corner of `surface`.
    pub(crate) fn parts(&self, surface: SurfaceId) -> Vec<(SurfaceId, (i32, i32))> {
        let mut parts = Vec::new();
        let Some(object) = self.clients.surfaces.object(surface) else {
            return parts;
        };
        with_surface_tree_upward(
            object,
            (0, 0),
            |_, states, at| {
                let mut kept = states.cached_state.get::<SubsurfaceCachedState>();
                let here = kept.current().location;
                TraversalAction::DoChildren((at.0 + here.x, at.1 + here.y))
            },
            |object, states, at| {
                let mut kept = states.cached_state.get::<SubsurfaceCachedState>();
                let here = kept.current().location;
                let surface = self.clients.surfaces.id(object);
                parts.extend(surface.map(|s| (s, (at.0 + here.x, at.1 + here.y))));
            },
            |_, _, _| true,
        );
        parts
    }

    /// Whether `surface` takes input at this place in it.
    pub(crate) fn takes_input(&self, surface: SurfaceId, at: (i32, i32)) -> bool {
        self.clients.surfaces.object(surface).is_some_and(|object| {
            with_states(object, |states| {
                let mut said = states.cached_state.get::<SurfaceAttributes>();
                let region = &said.current().input_region;
                region.as_ref().is_none_or(|region| region.contains(at))
            })
        })
    }

    /// Who waits for the next frame with `surface`.
    pub(crate) fn take_waiting(&self, surface: SurfaceId) -> Vec<WlCallback> {
        let object = self.clients.surfaces.object(surface);
        object.map_or_else(Vec::new, |object| {
            with_states(object, |states| {
                let mut said = states.cached_state.get::<SurfaceAttributes>();
                std::mem::take(&mut said.current().frame_callbacks)
            })
        })
    }

    /// The keyboard goes to `surface`, or nowhere.
    pub(crate) fn give_keyboard(&mut self, surface: Option<SurfaceId>) {
        let object = surface
            .and_then(|s| self.clients.surfaces.object(s))
            .cloned();
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() == object {
            return;
        }
        let serial = Serial::next();
        keyboard.set_focus(self, object, serial.raw().into());
        // After the keyboard: toolkits take what is copied as for the window that has it.
        self.clients.focus_keyboard(surface, serial, self.now_ms);
    }
}

impl SeatHandler for Tiny {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn cursor_image(&mut self, _: &Seat<Self>, _: CursorImageStatus) {}
}

impl BufferHandler for Tiny {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl ShmHandler for Tiny {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

smithay::delegate_compositor!(Tiny);
smithay::delegate_seat!(Tiny);
smithay::delegate_shm!(Tiny);
