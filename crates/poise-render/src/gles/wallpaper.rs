//! Wallpaper pictures decoded and sized off the drawing thread.
//!
//! Decoding a 4K JPEG and scaling it takes a few hundred milliseconds, which on the drawing
//! thread is a frame that late. `prefetch_wallpaper` starts the decode as soon as a picture is
//! named (config, IPC), and a [`WallpaperJob`] sizes it for the outputs on its own thread. The
//! backend uploads the result in the frame after it is ready (`GlesRenderBackend::
//! ensure_wallpaper_in_background`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;

use super::wallpaper_upload_size;

/// Called from the job's thread when a picture is ready, so the drawing thread draws again.
pub type WallpaperWaker = Arc<dyn Fn() + Send + Sync>;

type Decoded = Result<Arc<RgbaImage>, String>;

/// One decode in flight or done.
struct Decode {
    result: Mutex<Option<Decoded>>,
    ready: Condvar,
}

impl Decode {
    fn wait(&self) -> Decoded {
        let mut result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(done) = result.as_ref() {
                return done.clone();
            }
            result = self.ready.wait(result).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The picture named last and its decode.
type NamedDecode = Mutex<Option<(PathBuf, Arc<Decode>)>>;

/// The picture named last and its decode. One only: a decoded picture is tens of megabytes,
/// and it is dropped from here when a job takes it.
fn decodes() -> &'static NamedDecode {
    static DECODES: OnceLock<NamedDecode> = OnceLock::new();
    DECODES.get_or_init(|| Mutex::new(None))
}

/// Start decoding the wallpaper picture at `path` on its own thread, so that it is ready, or
/// nearly, when a frame first needs it. Naming the same picture again starts nothing.
pub fn prefetch_wallpaper(path: &Path) {
    let _ = decoding(path);
}

fn decoding(path: &Path) -> Arc<Decode> {
    let mut slot = decodes().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((named, decode)) = slot.as_ref()
        && named == path
    {
        return decode.clone();
    }
    let decode = Arc::new(Decode {
        result: Mutex::new(None),
        ready: Condvar::new(),
    });
    *slot = Some((path.to_path_buf(), decode.clone()));
    drop(slot);
    let (owned, done) = (path.to_path_buf(), decode.clone());
    let decode_on = move || {
        let result = image::open(&owned)
            .map(|img| Arc::new(img.into_rgba8()))
            .map_err(|e| e.to_string());
        *done.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        done.ready.notify_all();
    };
    if let Err(err) = std::thread::Builder::new()
        .name("poise-wallpaper".into())
        .spawn(decode_on)
    {
        *decode.result.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Err(format!("no thread to decode on: {err}")));
    }
    decode
}

/// Forget `decode` once a job has its picture, unless another picture was named since.
fn taken(path: &Path, decode: &Arc<Decode>) {
    let mut slot = decodes().lock().unwrap_or_else(|e| e.into_inner());
    if slot
        .as_ref()
        .is_some_and(|(named, d)| named == path && Arc::ptr_eq(d, decode))
    {
        *slot = None;
    }
}

/// A picture decoded and sized, ready to upload.
pub(super) struct LoadedWallpaper {
    pub pixels: Vec<u8>,
    pub native: (u32, u32),
    pub size: (u32, u32),
    /// From the job's start until the decode was done (zero when the prefetch had finished).
    pub decode_wait: Duration,
    pub resize: Duration,
}

/// Sizing one picture for the outputs, on its own thread.
pub(super) struct WallpaperJob {
    pub path: PathBuf,
    pub started: Instant,
    result: Receiver<Result<LoadedWallpaper, String>>,
    /// Set by `wait`: the drawing thread takes the result itself and needs no wake-up.
    collected: Arc<AtomicBool>,
}

impl WallpaperJob {
    /// Size the picture at `path` for `outputs` (drawn sizes in pixels, as for
    /// `wallpaper_upload_size`), and call `waker` when it is ready.
    pub fn start(path: &Path, outputs: Vec<(u32, u32)>, waker: Option<WallpaperWaker>) -> Self {
        let started = Instant::now();
        let decode = decoding(path);
        let (send, result) = mpsc::channel();
        let collected = Arc::new(AtomicBool::new(false));
        let (owned, seen) = (path.to_path_buf(), collected.clone());
        let size_on = move || {
            let decoded = decode.wait();
            taken(&owned, &decode);
            drop(decode);
            let decode_wait = started.elapsed();
            let loaded = decoded.map(|img| {
                let native = (img.width(), img.height());
                let size = wallpaper_upload_size(native, outputs.into_iter());
                let resizing = Instant::now();
                let pixels = if size == native {
                    Arc::try_unwrap(img)
                        .unwrap_or_else(|shared| (*shared).clone())
                        .into_raw()
                } else {
                    // A tent whose reach grows with the reduction: every source pixel counts,
                    // like an area filter. In the encoded values, as GL's linear filter
                    // samples them today.
                    image::imageops::resize(
                        &*img,
                        size.0,
                        size.1,
                        image::imageops::FilterType::Triangle,
                    )
                    .into_raw()
                };
                LoadedWallpaper {
                    pixels,
                    native,
                    size,
                    decode_wait,
                    resize: resizing.elapsed(),
                }
            });
            if send.send(loaded).is_ok()
                && !seen.load(Ordering::Acquire)
                && let Some(wake) = waker
            {
                wake();
            }
        };
        let job = Self {
            path: path.to_path_buf(),
            started,
            result,
            collected,
        };
        if let Err(err) = std::thread::Builder::new()
            .name("poise-wallpaper-size".into())
            .spawn(size_on)
        {
            // The closure, and with it the sender, is gone: `poll` and `wait` report it.
            tracing::warn!("no thread to size the wallpaper on: {err}");
        }
        job
    }

    /// The result, if it is ready.
    pub fn poll(&self) -> Option<Result<LoadedWallpaper, String>> {
        match self.result.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the wallpaper thread ended".into())),
        }
    }

    /// Wait for the result.
    pub fn wait(&self) -> Result<LoadedWallpaper, String> {
        self.collected.store(true, Ordering::Release);
        self.result
            .recv()
            .unwrap_or_else(|_| Err("the wallpaper thread ended".into()))
    }
}
