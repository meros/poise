//! What Poise can only tell from the name of a driver. No other file of this crate goes by one
//! (`dev/check-quirks.py`): a name becomes a value with a meaning, once, when the card appears
//! ([QUIRKS.md](../../../docs/internals/QUIRKS.md#adding-one)).

use smithay::reexports::drm;

/// DRM drivers that scan out but cannot render: with only these, EGL and Vulkan fall back to
/// llvmpipe and lavapipe. `virtio_gpu` and `vmwgfx` are left out, as they may accelerate.
const ONLY_SCAN_OUT: &[&str] = &[
    "vkms",
    "simpledrm",
    "ofdrm",
    "efidrm",
    "vesadrm",
    "bochs-drm",
    "bochs",
    "cirrus",
    "cirrus-qemu",
    "qxl",
    "vboxvideo",
    "hyperv_drm",
    "udl",
    "gud",
    "gm12u320",
    "ast",
    "mgag200",
    "appletbdrm",
];

/// With NVIDIA's own driver, flips that used overlays never came.
const LOSE_FLIPS_WITH_OVERLAYS: &[&str] = &["nvidia-drm"];

/// Mesa's OpenGL on the processor.
const SOFTWARE_GL: &[&str] = &["llvmpipe", "softpipe"];

/// What sets a card's driver apart. A driver that nothing is known of has none of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CardQuirks {
    /// Use overlays where the config says nothing.
    pub overlays: bool,
    /// It may have a GPU: something can draw with it.
    pub renders: bool,
}

impl CardQuirks {
    /// Of the kernel driver with this name.
    pub fn of(driver: &str) -> Self {
        Self {
            overlays: !LOSE_FLIPS_WITH_OVERLAYS.contains(&driver),
            renders: !ONLY_SCAN_OUT.contains(&driver),
        }
    }
}

/// The name of a card's kernel driver, empty when the kernel does not say. It needs no master.
pub(crate) fn driver_of(card: &impl drm::Device) -> String {
    let driver = card.get_driver();
    driver.map_or_else(|_| String::new(), |d| d.name().to_string_lossy().into())
}

/// Whether OpenGL runs on the processor, by what it calls its renderer.
pub(crate) fn is_software_gl(renderer: &str) -> bool {
    SOFTWARE_GL.iter().any(|name| renderer.contains(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_driver_has_no_quirk() {
        let plain = CardQuirks {
            overlays: true,
            renders: true,
        };
        for driver in ["xe", "amdgpu", "virtio_gpu", "a-new-one", ""] {
            assert_eq!(CardQuirks::of(driver), plain, "{driver}");
        }
    }

    #[test]
    fn a_named_driver_has_its_own_quirk_only() {
        let nvidia = CardQuirks::of("nvidia-drm");
        assert!(!nvidia.overlays && nvidia.renders);
        let virtual_card = CardQuirks::of("vkms");
        assert!(virtual_card.overlays && !virtual_card.renders);
    }

    #[test]
    fn opengl_on_the_processor_is_known_by_its_name() {
        assert!(is_software_gl("llvmpipe (LLVM 21.1.8, 256 bits)"));
        assert!(!is_software_gl("Mesa Intel(R) Graphics (LNL)") && !is_software_gl(""));
    }
}
