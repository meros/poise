//! What Smithay's window (`backend::winit`) asks of a renderer, until Poise has a window of its own
//! (#278). All of it goes to the renderer below.

use std::fmt;

use poise_buffer::Fence;
use smithay::backend::egl::EGLSurface;
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTarget, GlesTexture,
};
use smithay::backend::renderer::{
    Bind, ContextId, DebugFlags, Renderer, RendererSuper, TextureFilter,
};
use smithay::utils::{Physical, Size, Transform};

use super::{GlDevice, GlTarget};

impl From<GlesRenderer> for GlDevice {
    fn from(gl: GlesRenderer) -> Self {
        Self::around(gl)
    }
}

impl<'a> From<GlesTarget<'a>> for GlTarget<'a> {
    fn from(target: GlesTarget<'a>) -> Self {
        Self(target)
    }
}

impl fmt::Debug for GlDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.gl.fmt(f)
    }
}

impl RendererSuper for GlDevice {
    type Error = GlesError;
    type TextureId = GlesTexture;
    type Framebuffer<'buffer> = GlesTarget<'buffer>;
    type Frame<'frame, 'buffer>
        = GlesFrame<'frame, 'buffer>
    where
        'buffer: 'frame;
}

impl Renderer for GlDevice {
    fn context_id(&self) -> ContextId<GlesTexture> {
        self.gl.context_id()
    }

    fn downscale_filter(&mut self, filter: TextureFilter) -> Result<(), GlesError> {
        self.gl.downscale_filter(filter)
    }

    fn upscale_filter(&mut self, filter: TextureFilter) -> Result<(), GlesError> {
        self.gl.upscale_filter(filter)
    }

    fn set_debug_flags(&mut self, flags: DebugFlags) {
        self.gl.set_debug_flags(flags);
    }

    fn debug_flags(&self) -> DebugFlags {
        self.gl.debug_flags()
    }

    fn render<'frame, 'buffer>(
        &'frame mut self,
        target: &'frame mut GlesTarget<'buffer>,
        size: Size<i32, Physical>,
        transform: Transform,
    ) -> Result<GlesFrame<'frame, 'buffer>, GlesError>
    where
        'buffer: 'frame,
    {
        self.gl.render(target, size, transform)
    }

    fn wait(&mut self, fence: &Fence) -> Result<(), GlesError> {
        self.gl.wait(fence)
    }

    fn cleanup_texture_cache(&mut self) -> Result<(), GlesError> {
        self.gl.cleanup_texture_cache()
    }
}

impl Bind<EGLSurface> for GlDevice {
    fn bind<'a>(&mut self, surface: &'a mut EGLSurface) -> Result<GlesTarget<'a>, GlesError> {
        self.gl.bind(surface)
    }
}
