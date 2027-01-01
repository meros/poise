use poise_render::gles::{GlDevice, OffscreenGlesRenderer};

/// A GLES renderer on the first GPU render node through GBM, as the DRM backend makes it.
pub fn render_node(width: u32, height: u32) -> OffscreenGlesRenderer {
    use poise_buffer::{CardFile, GbmDevice};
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
    let fd = CardFile::new(OwnedFd::from(file));
    let gbm = GbmDevice::new(fd).expect("GBM");
    let device = GlDevice::on_gbm(gbm).expect("EGL on GBM");
    OffscreenGlesRenderer::sized(device, width, height).expect("GLES")
}
