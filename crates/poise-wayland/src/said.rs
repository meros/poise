//! What apps say of a surface besides its picture, such as its colours. It counts from the surface's
//! next commit on, and a part of a window waits with it for the window, as its picture does.

use std::sync::Arc;

use poise_math::{ColorDescription, RenderingIntent};
use poise_types::{EffectShape, InputRegionOp, SurfaceId};
use smithay::wayland::compositor::{Cacheable, with_states};
use wayland_server::DisplayHandle;

use crate::color_representation::Coding;
use crate::shell::{LayerSaid, ShellSaid};
use crate::surfaces::Only;
use crate::{Clients, ContentType, Surfaces, WindowView};

/// What the app of a surface said of it. Each protocol has its part.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    pub content: ContentType,
    /// It may be shown in the middle of a refresh, which tears, to be there sooner.
    pub tears: bool,
    /// How much of it shows, from 0 to 1, with everything that is drawn for it.
    pub alpha: f32,
    /// What its numbers mean. `None`: what they mean on an ordinary screen.
    pub colors: Option<(ColorDescription, RenderingIntent)>,
    /// How its picture is coded in the buffer.
    pub coding: Option<Coding>,
    /// Behind which part of it there is a blur. `None`: the app did not say.
    pub blur: Option<Arc<[InputRegionOp]>>,
    /// Which parts of it are glass. `None`: the app did not say.
    pub shapes: Option<Arc<[EffectShape]>>,
    /// The windows that show on it, from the bottom up.
    pub views: Vec<WindowView>,
    pub(crate) layer: LayerSaid,
    pub(crate) shell: ShellSaid,
}

impl Default for Said {
    fn default() -> Self {
        Self {
            content: ContentType::Unknown,
            tears: false,
            alpha: 1.0,
            colors: None,
            coding: None,
            blur: None,
            shapes: None,
            views: Vec::new(),
            layer: LayerSaid::default(),
            shell: ShellSaid::default(),
        }
    }
}

/// The copy has what changes with a commit until #292.
impl Cacheable for Said {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

impl Surfaces {
    /// Change what counts from the next commit of `surface` on.
    pub(crate) fn say(&mut self, surface: SurfaceId, change: impl FnOnce(&mut Said)) {
        if let Some((object, kept)) = self.object_and_kept(surface) {
            kept.spoke = true;
            with_states(object, |states| {
                change(states.cached_state.get::<Said>().pending());
            });
        }
    }

    /// The object with which an app said something of `surface` is gone, and with it what it said.
    pub(crate) fn unsay(
        &mut self,
        surface: SurfaceId,
        object: Only,
        change: impl FnOnce(&mut Said),
    ) {
        if let Some(kept) = self.kept(surface) {
            kept.release(object);
            if kept.spoke {
                self.say(surface, change);
            }
        }
    }

    /// What counts from the next commit of `surface` on. `None`: its app never said anything.
    pub(crate) fn about_to_say<T>(
        &self,
        surface: SurfaceId,
        read: impl FnOnce(&Said) -> T,
    ) -> Option<T> {
        let object = self.object_that_spoke(surface)?;
        Some(with_states(object, |states| {
            read(states.cached_state.get::<Said>().pending())
        }))
    }
}

impl<H> Clients<H> {
    /// What `read` finds in what the app of `surface` said of it, as of its last commit. `None`: it
    /// never said anything. That is so for most, and costs a commit nothing.
    pub fn said<T>(&self, surface: SurfaceId, read: impl FnOnce(&Said) -> T) -> Option<T> {
        let object = self.surfaces.object_that_spoke(surface)?;
        Some(with_states(object, |states| {
            read(states.cached_state.get::<Said>().current())
        }))
    }
}
