//! `poise --nested --renderer vulkan` on the real GPU, in the window of a headless Poise that draws
//! on that GPU too. Nothing of it reaches a screen or the session that runs the test.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use poise_harness::HeadlessCompositor;
use poise_harness::capture::CaptureClient;

/// Ends the nested Poise, and with it the apps in it.
struct Nested(Child);

impl Drop for Nested {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg(self.0.id().to_string()).status();
        let until = Instant::now() + Duration::from_secs(5);
        while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "needs a GPU, alacritty and POISE_BIN; POISE_SHOT_DIR keeps the picture and the log"]
fn a_nested_vulkan_session_shows_an_app() {
    let renderer = nested_shows_an_app("vulkan");
    assert_eq!(renderer["active"], "vulkan", "{renderer}");
    let device = renderer["device"].as_str().unwrap_or_default();
    assert!(!device.contains("llvmpipe"), "a GPU draws: {device}");
}

#[test]
#[ignore = "needs a GPU, alacritty and POISE_BIN, as above"]
fn a_nested_session_takes_vulkan_by_itself() {
    let renderer = nested_shows_an_app("auto");
    assert_eq!(renderer["asked_for"], "auto");
    assert_eq!(renderer["active"], "vulkan", "{renderer}");
}

#[test]
#[ignore = "as above, to compare with"]
fn a_nested_gles_session_shows_an_app() {
    let renderer = nested_shows_an_app("gles");
    assert_eq!(renderer["active"], "gles", "{renderer}");
}

/// The nested session's renderer, after its window has shown a terminal with text.
fn nested_shows_an_app(renderer: &str) -> serde_json::Value {
    let bin = PathBuf::from(std::env::var_os("POISE_BIN").expect("POISE_BIN names poise"));
    let tmp = tempfile::tempdir().unwrap();
    let keep = std::env::var_os("POISE_SHOT_DIR")
        .map_or(tmp.path().to_path_buf(), PathBuf::from)
        .join(renderer);
    std::fs::create_dir_all(&keep).unwrap();
    // This parent offers its clients dmabufs, so the window is on the GPU too.
    let parent = HeadlessCompositor::start_drawing_on_the_gpu_with_vulkan(1280, 800);
    let config = tmp.path().join("config.toml");
    std::fs::write(&config, "").unwrap();
    let ipc = tmp.path().join("ipc.sock");
    let log = std::fs::File::create(keep.join("nested.log")).unwrap();
    let nested = Command::new(&bin)
        .args(["--nested", "--renderer", renderer, "--no-startup"])
        .args(["--exec", "alacritty -e sh -c 'seq 1 60; exec sleep 60'"])
        .arg("--config")
        .arg(&config)
        .arg("--ipc-socket")
        .arg(&ipc)
        .env("WAYLAND_DISPLAY", &parent.wayland_socket)
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("XDG_STATE_HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path())
        .env("POISE_SYSTEMD_SESSION", "0")
        .env("POISE_LOG_JOURNAL", "0")
        .env("POISE_LOG", "info,poise_backend=debug,smithay=warn")
        .env_remove("DISPLAY")
        .env_remove("SWAYSOCK")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("start poise");
    let mut nested = Nested(nested);

    let ctl = bin.with_file_name("poisectl");
    let dump = || {
        let out = Command::new(&ctl)
            .arg("-s")
            .arg(&ipc)
            .args(["debug", "dump"])
            .output()
            .expect("poisectl");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let until = Instant::now() + Duration::from_secs(20);
    let mut last = String::new();
    while Instant::now() < until && !last.contains("Alacritty") {
        assert!(matches!(nested.0.try_wait(), Ok(None)), "poise ended");
        std::thread::sleep(Duration::from_millis(250));
        last = dump();
    }
    std::thread::sleep(Duration::from_secs(1));
    last = dump();
    std::fs::write(keep.join("dump.json"), &last).unwrap();
    let shot = CaptureClient::connect(&parent.wayland_socket)
        .capture_wlr(None)
        .expect("a picture of the parent");
    shot.save_png(keep.join("nested.png")).unwrap();

    assert!(last.contains("Alacritty"), "the app has a window: {last}");
    let dump: serde_json::Value = serde_json::from_str(&last).unwrap();
    // The terminal's light text, which nothing else in the picture has.
    let light = shot
        .data
        .chunks_exact(4)
        .filter(|p| p[..3].iter().all(|c| *c > 150))
        .count();
    assert!(light > 300, "only {light} light pixels in the window");
    dump.pointer("/backend/renderer")
        .cloned()
        .expect("a renderer")
}
