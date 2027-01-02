//! Finds Mesa's Vulkan on the processor (Lavapipe), to load it and no other driver.
//!
//! The Vulkan loader opens every driver that is installed and asks each for its cards. Lavapipe draws
//! when the card's own driver has crashed or hung, so that driver must not be touched again. The
//! loader therefore gets this one driver by hand (`VK_LUNARG_direct_driver_loading`).

use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};

use ash::vk;

/// How Mesa begins the name of Lavapipe's manifest, as in `lvp_icd.x86_64.json`.
const MANIFEST: &str = "lvp_icd";

/// An open Lavapipe. It stays in memory: a driver is not made to be unloaded.
pub(super) struct Lavapipe {
    get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddrLUNARG,
}

impl Lavapipe {
    /// `None` when there is none, or it cannot be opened.
    pub fn open() -> Option<Self> {
        let var = |name: &str| std::env::var_os(name);
        let found = manifests(&var).find_map(|manifest| library(&manifest))?;
        let name = std::ffi::CString::new(found.into_os_string().into_encoded_bytes()).ok()?;
        // SAFETY: Mesa's driver is a normal library, and it is never closed. `dlsym` gets a live
        // handle; the symbol is the entry point that every driver has for the loader.
        unsafe {
            let lib = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let entry: *mut c_void = libc::dlsym(lib, c"vk_icdGetInstanceProcAddr".as_ptr());
            (!entry.is_null()).then(|| Self {
                get_instance_proc_addr: std::mem::transmute::<
                    *mut c_void,
                    vk::PFN_vkGetInstanceProcAddrLUNARG,
                >(entry),
            })
        }
    }

    /// For [`vk::DirectDriverLoadingListLUNARG`].
    pub fn info(&self) -> vk::DirectDriverLoadingInfoLUNARG<'static> {
        vk::DirectDriverLoadingInfoLUNARG {
            pfn_get_instance_proc_addr: self.get_instance_proc_addr,
            ..Default::default()
        }
    }
}

/// Lavapipe's manifests, in the order in which the loader would look. Whoever names the drivers in the
/// environment gets those and no others.
fn manifests(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> impl Iterator<Item = PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let paths = |v: &OsStr| std::env::split_paths(v).collect::<Vec<_>>();
    let named = set("VK_DRIVER_FILES").or_else(|| set("VK_ICD_FILENAMES"));
    let places = named.map_or_else(
        || {
            let mut places = set("VK_ADD_DRIVER_FILES").map_or_else(Vec::new, |v| paths(&v));
            let data = set("XDG_DATA_DIRS").map_or_else(Vec::new, |v| paths(&v));
            let usual = ["/usr/local/share", "/usr/share", "/run/opengl-driver/share"];
            let config = ["/etc", "/usr/local/etc"];
            let all = (config.map(PathBuf::from).into_iter()).chain(data);
            for dir in all.chain(usual.map(PathBuf::from)) {
                places.push(dir.join("vulkan/icd.d"));
            }
            places
        },
        |v| paths(&v),
    );
    places.into_iter().flat_map(|place| {
        let mut found: Vec<PathBuf> = match std::fs::read_dir(&place) {
            Ok(files) => files.flatten().map(|f| f.path()).collect(),
            Err(_) => vec![place],
        };
        found.retain(|file| {
            let name = file.file_name().and_then(OsStr::to_str);
            name.is_some_and(|n| n.starts_with(MANIFEST) && n.ends_with(".json"))
        });
        // That of this processor first, where a 32-bit one is installed beside it.
        found.sort_by_key(|f| !f.to_string_lossy().contains(std::env::consts::ARCH));
        found
    })
}

/// The library that a manifest names. A name without a folder is one for `dlopen` to look up.
fn library(manifest: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&text).ok()?;
    let path = PathBuf::from(parsed["ICD"]["library_path"].as_str()?);
    Some(if path.is_relative() && path.components().count() > 1 {
        manifest.parent()?.join(path)
    } else {
        path
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn found(vars: &[(&str, &Path)]) -> Vec<PathBuf> {
        let vars: Vec<(String, OsString)> = (vars.iter())
            .map(|(k, v)| ((*k).to_string(), v.as_os_str().to_owned()))
            .collect();
        let var = move |name: &str| {
            let var = vars.iter().find(|(k, _)| k == name);
            var.map(|(_, v)| v.clone())
        };
        manifests(&var).collect()
    }

    #[test]
    fn only_lavapipe_is_picked_from_the_drivers() {
        let dir = tempfile::tempdir().unwrap();
        let icd = dir.path().join("vulkan/icd.d");
        std::fs::create_dir_all(&icd).unwrap();
        let ours = format!("lvp_icd.{}.json", std::env::consts::ARCH);
        for name in ["intel_icd.x86_64.json", "lvp_icd.armv7l.json", &ours] {
            std::fs::write(icd.join(name), "{}").unwrap();
        }
        let in_data = found(&[("XDG_DATA_DIRS", dir.path())]);
        assert_eq!(in_data[0], icd.join(&ours), "{in_data:?}");
        assert!(!in_data.iter().any(|f| f.ends_with("intel_icd.x86_64.json")));
        // What the environment names is all there is.
        let intel = icd.join("intel_icd.x86_64.json");
        let none = found(&[("VK_DRIVER_FILES", &intel), ("XDG_DATA_DIRS", dir.path())]);
        assert!(none.is_empty(), "{none:?}");
        let named = found(&[("VK_DRIVER_FILES", &icd.join(&ours))]);
        assert_eq!(named, [icd.join(&ours)]);
    }

    #[test]
    fn a_manifest_names_its_library_from_its_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lvp_icd.json");
        for (path, want) in [
            ("/lib/a.so", PathBuf::from("/lib/a.so")),
            ("a.so", PathBuf::from("a.so")),
            ("../lib/a.so", dir.path().join("../lib/a.so")),
        ] {
            let text = format!(r#"{{"ICD": {{"library_path": "{path}"}}}}"#);
            std::fs::write(&file, text).unwrap();
            assert_eq!(library(&file), Some(want));
        }
        std::fs::write(&file, "{").unwrap();
        assert_eq!(library(&file), None);
    }

    /// Its own process under nextest, so no other test has loaded a driver here.
    #[test]
    fn software_vulkan_loads_no_other_driver() {
        let dev = super::super::device::Device::new(
            super::super::VulkanDevicePreference::Software,
            false,
        )
        .expect("Lavapipe");
        assert!(dev.capabilities.is_software);
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let drivers: std::collections::BTreeSet<_> = (maps.lines())
            .filter_map(|l| l.rsplit('/').next())
            .filter(|l| l.starts_with("libvulkan_"))
            .collect();
        assert_eq!(
            drivers.into_iter().collect::<Vec<_>>(),
            ["libvulkan_lvp.so"]
        );
    }
}
