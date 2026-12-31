//! The pointers of X11 apps, in the size that the pointer has everywhere else.
//!
//! An X11 app loads its pointer from the theme by itself, in the size that `XCURSOR_SIZE` says. X11
//! has no scale, so on a dense screen that is too small, and Xwayland passes on pixels alone: some
//! toolkits (Chromium's) do not even name the pointer. So Poise knows the theme's own pictures. One
//! of them is drawn as Poise's own pointer is, and any other picture is left as the app made it.

use std::collections::HashMap;
use std::sync::Arc;

use calloop::channel::{Event, channel};
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{get_role, with_states};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{debug, warn};

use super::PoiseState;
use super::buffers::{as_shown, stored_turn};
use crate::xcursor::{
    LoadedCursor, PictureSize, ThemePicture, ThemePictures, ThemedPointer, scaled_size,
    theme_to_read,
};

/// The pointers of X11 apps that are the theme's.
#[derive(Default)]
pub(crate) struct X11Pointers {
    /// The themes that `pictures` holds, or that are being read.
    names: Option<Vec<String>>,
    pictures: Option<Arc<ThemePictures>>,
    /// The size of a pointer at scale 1.
    base_size: u32,
    shown: HashMap<ObjectId, ThemePicture>,
}

impl PoiseState {
    /// The pointer to draw from the theme; `None` for a client's own picture and a hidden pointer.
    pub(crate) fn themed_pointer(&self) -> Option<ThemedPointer> {
        match &self.cursor_status {
            CursorImageStatus::Hidden => None,
            CursorImageStatus::Named(icon) => Some(ThemedPointer::Icon(*icon)),
            CursorImageStatus::Surface(surface) => {
                let shown = self.x11_pointers.shown.get(&surface.id());
                shown.copied().map(ThemedPointer::Picture)
            }
        }
    }

    pub(crate) fn theme_pictures(&self) -> Option<&ThemePictures> {
        self.x11_pointers.pictures.as_deref()
    }

    /// How large an X11 app's pointer from the theme is on an output of `scale`.
    pub(crate) fn themed_x11_size(&self, scale: f32) -> Option<PictureSize> {
        let ThemedPointer::Picture(picture) = self.themed_pointer()? else {
            return None;
        };
        let size = scaled_size(self.x11_pointers.base_size, scale);
        self.theme_pictures()?.size_of(picture, size)
    }

    /// How many pixels of an output of `scale` one pixel of the app's own pointer is wide: 1, or
    /// `scale` over a window that satellite lets Poise enlarge, because its app ignores the scale.
    pub(crate) fn x11_pointer_enlarged(&self, scale: f32) -> f32 {
        let focus = self.seat.get_pointer().and_then(|p| p.current_focus());
        let density = focus
            .filter(|surface| self.is_xwayland_surface(surface))
            .and_then(|surface| self.surface_to_id.get(&surface.id()).copied())
            .and_then(|id| self.scene.surfaces.get(id))
            .and_then(|surface| {
                let buffer = surface.effective_buffer(false)?;
                let (width, _) = surface.placement().logical_size(buffer);
                (width > 0.0).then(|| buffer.width as f32 / width)
            });
        // Nearer to 1 than to `scale`: a window that is being resized is not exactly either.
        let enlarged = scale > 1.0 && density.is_some_and(|d| d < f32::midpoint(1.0, scale));
        if enlarged { scale } else { 1.0 }
    }

    /// The pixels and hot spot of a client's pointer in shared memory, as it drew them.
    pub(crate) fn client_pointer_image(&self, surface: &WlSurface) -> Option<LoadedCursor> {
        let buffer = self
            .surface_to_id
            .get(&surface.id())
            .and_then(|sid| self.surface_latest_buffer.get(sid))
            .and_then(|id| self.committed_buffers.get(id))
            .map(|record| record.renderer_buffer.clone())
            .or_else(|| {
                with_states(surface, |states| {
                    states
                        .data_map
                        .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                        .and_then(|d| d.lock().ok())
                        .and_then(|g| g.buffer().cloned())
                })
            })?;
        let hotspot = with_states(surface, |states| {
            let data = states.data_map.get::<CursorImageSurfaceData>();
            data.and_then(|d| d.lock().ok()).map(|d| d.hotspot)
        })
        .unwrap_or_default();
        let turn = with_states(surface, stored_turn);
        with_buffer_contents(&buffer, |ptr, len, spec| {
            let width = usize::try_from(spec.width).ok().filter(|w| *w > 0)?;
            let height = usize::try_from(spec.height).ok().filter(|h| *h > 0)?;
            let stride = usize::try_from(spec.stride).ok()?;
            let offset = usize::try_from(spec.offset).ok()?;
            let row = width.checked_mul(4).filter(|row| *row <= stride)?;
            let size = stride.checked_mul(height - 1)?.checked_add(row)?;
            if offset.checked_add(size)? > len {
                return None;
            }
            // SAFETY: `ptr` is valid for `len` bytes, and `offset + size` is within them.
            let bytes = unsafe { std::slice::from_raw_parts(ptr.add(offset), size) };
            let rows = bytes.chunks(stride).flat_map(|r| &r[..row]);
            let stored = (width as u32, height as u32);
            let ((width, height), argb8888) = as_shown(turn, stored, rows.copied().collect());
            Some(LoadedCursor {
                width,
                height,
                hotspot_x: hotspot.x,
                hotspot_y: hotspot.y,
                argb8888,
            })
        })
        .ok()
        .flatten()
    }

    /// `surface` has new content. If it is the pointer of an X11 app, see whether it is one of the
    /// theme's.
    pub(super) fn x11_pointer_committed(&mut self, surface: &WlSurface) {
        if get_role(surface) == Some("cursor_image") && self.is_xwayland_surface(surface) {
            self.read_theme_pictures();
            self.recognise_x11_pointer(surface);
        }
    }

    pub(super) fn forget_x11_pointer(&mut self, surface: &ObjectId) {
        self.x11_pointers.shown.remove(surface);
    }

    fn recognise_x11_pointer(&mut self, surface: &WlSurface) {
        let pictures = self.x11_pointers.pictures.clone();
        let picture = pictures.and_then(|p| p.find(&self.client_pointer_image(surface)?));
        match picture {
            Some(picture) => self.x11_pointers.shown.insert(surface.id(), picture),
            None => self.x11_pointers.shown.remove(&surface.id()),
        };
    }

    /// Read the theme's pictures on a thread of its own, the first time and when another theme was
    /// configured. Until then the pointer is drawn as the app made it.
    fn read_theme_pictures(&mut self) {
        let (names, base_size, dirs) = theme_to_read();
        self.x11_pointers.base_size = base_size;
        if self.x11_pointers.names.as_ref() == Some(&names) {
            return;
        }
        self.x11_pointers.names = Some(names.clone());
        let (tx, rx) = channel::<(Vec<String>, ThemePictures)>();
        let source = self.loop_handle.insert_source(rx, |event, (), state| {
            if let Event::Msg((names, pictures)) = event {
                state.theme_pictures_read(&names, pictures);
            }
        });
        if let Err(err) = source {
            warn!("cannot wait for the pointer theme's pictures: {err}");
            return;
        }
        let reader = std::thread::Builder::new()
            .name("poise-pointer-theme".into())
            .spawn(move || {
                let pictures = ThemePictures::read(&names, &dirs);
                let _ = tx.send((names, pictures));
            });
        if let Err(err) = reader {
            warn!("cannot read the pointer theme's pictures: {err}");
        }
    }

    fn theme_pictures_read(&mut self, names: &[String], pictures: ThemePictures) {
        if self.x11_pointers.names.as_deref() != Some(names) {
            return;
        }
        debug!(?names, pictures = pictures.len(), "read the pointer theme");
        self.x11_pointers.pictures = Some(Arc::new(pictures));
        self.x11_pointers.shown.clear();
        let hidden = self.screen_input.hidden_cursor.clone();
        for image in [Some(self.cursor_status.clone()), hidden]
            .into_iter()
            .flatten()
        {
            if let CursorImageStatus::Surface(surface) = image
                && self.is_xwayland_surface(&surface)
            {
                self.recognise_x11_pointer(&surface);
            }
        }
        self.cursor_dirty = true;
    }
}
