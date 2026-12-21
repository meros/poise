//! `kms-watch <card> [--every-ms <n>] [--for-s <n>]`: what a DRM card shows, sampled from outside.
//!
//! Prints one JSON line whenever a plane's CRTC or framebuffer, or a CRTC's ACTIVE, changes:
//! `{"t_ms": <unix ms>, "plane": id, "type": "primary"|"cursor"|"overlay", "crtc": id|null,
//! "fb": id|null}` and `{"t_ms": .., "crtc": id, "active": bool}`. Used by `dev/run-vkms.sh
//! --hosted` to see that the screen never goes dark when Poise is killed, and how long the frame
//! stays frozen. Read-only: it opens the card without DRM master and never commits anything.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smithay::reexports::drm::control::{Device as ControlDevice, ResourceHandle, crtc, plane};
use smithay::reexports::drm::{ClientCapability, Device};

struct Card(OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Device for Card {}
impl ControlDevice for Card {}

fn prop<T: ResourceHandle>(card: &Card, handle: T, name: &[u8]) -> Option<u64> {
    let props = card.get_properties(handle).ok()?;
    let (ids, values) = props.as_props_and_values();
    ids.iter().zip(values).find_map(|(id, value)| {
        let info = card.get_property(*id).ok()?;
        (info.name().to_bytes() == name).then_some(*value)
    })
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: kms-watch <card> [--every-ms <n>] [--for-s <n>]");
        std::process::exit(2);
    };
    let mut every = Duration::from_millis(1);
    let mut until = None;
    while let Some(arg) = args.next() {
        let value: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| {
            eprintln!("{arg} needs a number");
            std::process::exit(2);
        });
        match arg.as_str() {
            "--every-ms" => every = Duration::from_millis(value),
            "--for-s" => until = Some(Instant::now() + Duration::from_secs(value)),
            _ => {
                eprintln!("unknown argument {arg}");
                std::process::exit(2);
            }
        }
    }
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let card = Card(file.into());
    // Opening a card that has no master makes the opener master. Never keep it.
    let _ = card.release_master_lock();
    let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
    // A CRTC's ACTIVE is an atomic property: without this cap it reads as missing (inactive).
    let _ = card.set_client_capability(ClientCapability::Atomic, true);
    let planes: Vec<plane::Handle> = card.plane_handles().unwrap_or_default();
    let kinds: HashMap<plane::Handle, &str> = planes
        .iter()
        .map(|p| {
            let kind = match prop(&card, *p, b"type") {
                Some(1) => "primary",
                Some(2) => "cursor",
                _ => "overlay",
            };
            (*p, kind)
        })
        .collect();
    let crtcs: Vec<crtc::Handle> = card
        .resource_handles()
        .map(|r| r.crtcs().to_vec())
        .unwrap_or_default();
    let mut seen_planes: HashMap<plane::Handle, (Option<u32>, Option<u32>)> = HashMap::new();
    let mut seen_crtcs: HashMap<crtc::Handle, bool> = HashMap::new();
    loop {
        for p in &planes {
            let Ok(info) = card.get_plane(*p) else {
                continue;
            };
            let now = (
                info.crtc().map(u32::from),
                info.framebuffer().map(u32::from),
            );
            if seen_planes.insert(*p, now) != Some(now) {
                println!(
                    "{}",
                    serde_json::json!({
                        "t_ms": now_ms(),
                        "plane": u32::from(*p),
                        "type": kinds[p],
                        "crtc": now.0,
                        "fb": now.1,
                    })
                );
            }
        }
        for c in &crtcs {
            let active = prop(&card, *c, b"ACTIVE") == Some(1);
            if seen_crtcs.insert(*c, active) != Some(active) {
                println!(
                    "{}",
                    serde_json::json!({"t_ms": now_ms(), "crtc": u32::from(*c), "active": active})
                );
            }
        }
        if until.is_some_and(|u| Instant::now() >= u) {
            break;
        }
        std::thread::sleep(every);
    }
}
