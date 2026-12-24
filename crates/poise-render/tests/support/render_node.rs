use poise_render::gles::OffscreenGlesRenderer;

/// A GLES renderer on the first GPU render node through GBM, as the DRM backend makes it.
pub fn render_node(width: u32, height: u32) -> OffscreenGlesRenderer {
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::drm::DrmDeviceFd;
    use smithay::backend::egl::EGLDisplay;
    use smithay::utils::DeviceFd;
    use std::os::fd::OwnedFd;

    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .expect("/dev/dri")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(nodes.first().expect("a render node"))
        .expect("open the render node");
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd).expect("GBM");
    // SAFETY: `gbm` is a valid GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL on GBM");
    OffscreenGlesRenderer::from_egl_display_sized(display, width, height).expect("GLES")
}
