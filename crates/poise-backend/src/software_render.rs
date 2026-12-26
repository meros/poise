//! Fewer llvmpipe rasterizer threads when Poise drives a session on a software renderer.
//!
//! llvmpipe (and lavapipe) wake every rasterizer thread for every scene they rasterize, even
//! when one 64×64 tile changed, and each thread sleeps twice per scene. A Poise frame is two
//! scenes (the linear `F16` scene, then the output), so a blinking cursor on an 8-core machine
//! costs about 40 thread wakeups per frame. Wakeups scale with the thread count: a small frame with
//! its readback took 7 with 1 thread, 12 with 2, 25 with 4 and 54 with 8.
//!
//! [`plan`] decides before any thread starts whether to cap `LP_NUM_THREADS`; [`apply`] sets
//! it, and [`ThreadPlan::log`] reports the choice once logging is up. A user's own
//! `LP_NUM_THREADS` always wins, and nothing here runs for the headless or offscreen
//! backends, so test timings are unchanged.

use std::path::{Path, PathBuf};

/// Rasterizer threads Poise asks llvmpipe for on a software renderer.
pub const SOFTWARE_RASTER_THREADS: u32 = 2;

/// DRM drivers that scan out but cannot render: with only these, EGL and Vulkan fall back to
/// llvmpipe and lavapipe. `virtio_gpu` and `vmwgfx` are left out, as they may accelerate.
const SOFTWARE_ONLY_KMS_DRIVERS: &[&str] = &[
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

/// What [`plan`] decided about `LP_NUM_THREADS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadPlan {
    /// Not a session backend (headless, offscreen): leave llvmpipe alone.
    NotASession,
    /// The user set `LP_NUM_THREADS`; keep it.
    UserSet(String),
    /// A hardware renderer is expected; llvmpipe is not in use.
    Hardware,
    /// A software renderer: cap the rasterizer threads.
    Cap { threads: u32, reason: String },
}

impl ThreadPlan {
    /// Log the decision; call once logging is initialized.
    pub fn log(&self) {
        match self {
            Self::NotASession | Self::Hardware => {}
            Self::UserSet(v) => {
                tracing::info!(LP_NUM_THREADS = %v, "software rasterizer threads set by the user");
            }
            Self::Cap { threads, reason } => tracing::info!(
                threads,
                reason = %reason,
                "software renderer: capping llvmpipe rasterizer threads (LP_NUM_THREADS)"
            ),
        }
    }
}

/// Decide `LP_NUM_THREADS` for a session backend. `session` is false for headless and
/// offscreen runs; `drm_devices` are the `--drm-device` nodes, empty for every card.
#[must_use]
pub fn plan(session: bool, drm_devices: &[PathBuf]) -> ThreadPlan {
    if !session {
        return ThreadPlan::NotASession;
    }
    let env = |k: &str| std::env::var(k).ok();
    let drivers = if drm_devices.is_empty() {
        all_cards().iter().filter_map(|p| kms_driver(p)).collect()
    } else {
        drm_devices
            .iter()
            .filter_map(|p| kms_driver(p))
            .collect::<Vec<_>>()
    };
    decide(
        env("LP_NUM_THREADS").as_deref(),
        env("LIBGL_ALWAYS_SOFTWARE").as_deref(),
        env("GALLIUM_DRIVER").as_deref(),
        &drivers,
    )
}

/// [`plan`] without the environment and the devices, for tests.
fn decide(
    lp_num_threads: Option<&str>,
    libgl_always_software: Option<&str>,
    gallium_driver: Option<&str>,
    kms_drivers: &[String],
) -> ThreadPlan {
    if let Some(v) = lp_num_threads {
        return ThreadPlan::UserSet(v.to_string());
    }
    let cap = |reason: String| ThreadPlan::Cap {
        threads: SOFTWARE_RASTER_THREADS,
        reason,
    };
    if libgl_always_software.is_some_and(|v| !v.is_empty() && v != "0") {
        return cap("LIBGL_ALWAYS_SOFTWARE is set".into());
    }
    if let Some(d @ ("llvmpipe" | "softpipe")) = gallium_driver {
        return cap(format!("GALLIUM_DRIVER={d}"));
    }
    if !kms_drivers.is_empty()
        && kms_drivers
            .iter()
            .all(|d| SOFTWARE_ONLY_KMS_DRIVERS.contains(&d.as_str()))
    {
        return cap(format!(
            "no GPU that renders, only {}",
            kms_drivers.join(", ")
        ));
    }
    ThreadPlan::Hardware
}

/// Set `LP_NUM_THREADS` for [`ThreadPlan::Cap`].
///
/// # Safety
///
/// Changes the process environment: call it before any other thread starts.
pub unsafe fn apply(plan: &ThreadPlan) {
    if let ThreadPlan::Cap { threads, .. } = plan {
        // SAFETY: the caller guarantees no other thread runs yet.
        unsafe { std::env::set_var("LP_NUM_THREADS", threads.to_string()) };
    }
}

/// `/dev/dri/cardN` for every DRM card in sysfs.
fn all_cards() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("card")?;
            n.chars()
                .all(|c| c.is_ascii_digit())
                .then(|| Path::new("/dev/dri").join(&name))
        })
        .collect();
    cards.sort();
    cards
}

/// The kernel driver of a DRM node, from `DRM_IOCTL_VERSION` (which needs no master).
fn kms_driver(node: &Path) -> Option<String> {
    use smithay::reexports::drm::Device;
    struct Node(std::fs::File);
    impl std::os::fd::AsFd for Node {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl Device for Node {}
    let file = std::fs::OpenOptions::new().read(true).open(node).ok()?;
    let driver = Node(file).get_driver().ok()?;
    Some(driver.name().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drivers(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_users_setting_always_wins() {
        assert_eq!(
            decide(Some("8"), Some("1"), None, &drivers(&["vkms"])),
            ThreadPlan::UserSet("8".into())
        );
    }

    #[test]
    fn software_only_cards_cap_the_threads() {
        let plan = decide(None, None, None, &drivers(&["vkms"]));
        assert!(matches!(
            plan,
            ThreadPlan::Cap {
                threads: SOFTWARE_RASTER_THREADS,
                ..
            }
        ));
        let plan = decide(None, None, None, &drivers(&["simpledrm", "qxl"]));
        assert!(matches!(plan, ThreadPlan::Cap { .. }));
    }

    #[test]
    fn any_rendering_gpu_keeps_llvmpipe_alone() {
        assert_eq!(
            decide(None, None, None, &drivers(&["xe", "vkms"])),
            ThreadPlan::Hardware
        );
        assert_eq!(
            decide(None, None, None, &drivers(&["virtio_gpu"])),
            ThreadPlan::Hardware
        );
        assert_eq!(decide(None, None, None, &[]), ThreadPlan::Hardware);
    }

    #[test]
    fn forced_software_rendering_caps_the_threads() {
        assert!(matches!(
            decide(None, Some("1"), None, &drivers(&["xe"])),
            ThreadPlan::Cap { .. }
        ));
        assert!(matches!(
            decide(None, Some("0"), None, &drivers(&["xe"])),
            ThreadPlan::Hardware
        ));
        assert!(matches!(
            decide(None, None, Some("llvmpipe"), &drivers(&["xe"])),
            ThreadPlan::Cap { .. }
        ));
    }

    #[test]
    fn headless_and_offscreen_are_left_alone() {
        assert_eq!(plan(false, &[]), ThreadPlan::NotASession);
    }
}
