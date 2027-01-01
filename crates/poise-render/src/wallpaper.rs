//! The picture behind all windows, decoded and sized off the drawing thread for both renderers.
//!
//! Decoding a 4K JPEG and scaling it takes a few hundred milliseconds, which on the drawing
//! thread is a frame that late. `prefetch_wallpaper` starts the decode as soon as a picture is
//! named (config, IPC), and a [`WallpaperJob`] sizes it for the outputs on its own thread. The
//! backend uploads the result in the frame after it is ready ([`WallpaperSource`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;

use poise_types::Wallpaper;
use tracing::{info, warn};

use crate::renderer::{Pixels, Renderer};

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
struct LoadedWallpaper {
    pixels: Vec<u8>,
    native: (u32, u32),
    size: (u32, u32),
    /// From the job's start until the decode was done (zero when the prefetch had finished).
    decode_wait: Duration,
    resize: Duration,
    /// The picture's file and when its job started; `None` for a colour.
    from: Option<(PathBuf, Instant)>,
}

impl LoadedWallpaper {
    fn color(rgb: [u8; 3]) -> Self {
        let [r, g, b] = rgb;
        Self {
            pixels: vec![r, g, b, 255],
            native: (1, 1),
            size: (1, 1),
            decode_wait: Duration::ZERO,
            resize: Duration::ZERO,
            from: None,
        }
    }

    /// Logs how long a picture took, when its upload is done.
    fn log_uploaded(&self, upload: Duration) {
        let Some((path, started)) = &self.from else {
            return;
        };
        info!(
            path = %path.display(),
            native_w = self.native.0,
            native_h = self.native.1,
            w = self.size.0,
            h = self.size.1,
            took_ms = started.elapsed().as_millis() as u64,
            decode_wait_ms = self.decode_wait.as_millis() as u64,
            resize_ms = self.resize.as_millis() as u64,
            upload_ms = upload.as_millis() as u64,
            "wallpaper loaded"
        );
    }
}

/// Sizing one picture for the outputs, on its own thread.
struct WallpaperJob {
    path: PathBuf,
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
                    shrink(&img, size)
                };
                LoadedWallpaper {
                    pixels,
                    native,
                    size,
                    decode_wait,
                    resize: resizing.elapsed(),
                    from: Some((owned, started)),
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
            result,
            collected,
        };
        if let Err(err) = std::thread::Builder::new()
            .name("poise-wallpaper-size".into())
            .spawn(size_on)
        {
            // The closure, and with it the sender, is gone: `poll` and `wait` report it.
            warn!("no thread to size the wallpaper on: {err}");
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

/// A wallpaper picture's own size and the size it was uploaded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperSize {
    native: (u32, u32),
    uploaded: (u32, u32),
}

/// Knows which wallpaper a renderer shows, and loads another when it is due.
#[derive(Default)]
pub struct WallpaperSource {
    shown: Option<Wallpaper>,
    /// `None` when no picture is shown.
    size: Option<WallpaperSize>,
    /// A picture being decoded and sized on its own thread.
    job: Option<WallpaperJob>,
    waker: Option<WallpaperWaker>,
}

impl WallpaperSource {
    /// Called from another thread when a picture [`Self::show_on`] did not wait for is ready; the
    /// caller should then draw a frame.
    pub fn set_waker(&mut self, waker: WallpaperWaker) {
        self.waker = Some(waker);
    }

    /// Whether a picture is being decoded or sized.
    #[must_use]
    pub fn loading(&self) -> bool {
        self.job.is_some()
    }

    /// Has `renderer` show the wallpaper that is `wanted` on `outputs`, which are the sizes in pixels
    /// that it is drawn at. Without outputs it keeps its own size.
    ///
    /// With `wait` a new picture is there afterwards, as a capture needs it. Else the last one stays
    /// until the new one is ready, and the waker asks for the frame that shows it. With none shown
    /// yet this waits either way, so that no frame has the clear colour where a picture belongs.
    pub fn show_on(
        &mut self,
        renderer: &mut (impl Renderer + ?Sized),
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
        wait: bool,
    ) {
        let Some(loaded) = self.update(wanted, outputs, wait) else {
            return;
        };
        let uploading = Instant::now();
        let pixels = loaded.as_ref().map(|l| Pixels::rgba(l.size, &l.pixels));
        match (renderer.set_wallpaper(pixels.as_ref()), &loaded) {
            (Ok(()), Some(loaded)) => loaded.log_uploaded(uploading.elapsed()),
            (Ok(()), None) => {}
            (Err(err), _) => warn!("failed to upload the wallpaper: {err}"),
        }
    }

    /// `None` while the renderer should go on with what it has. Else it drops that, and uploads what
    /// is in the answer, if anything.
    ///
    /// With `wait`, or with no picture shown yet, this waits for a new one. Else the picture shown
    /// so far stays until the new one is ready.
    fn update(
        &mut self,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
        wait: bool,
    ) -> Option<Option<LoadedWallpaper>> {
        // A job for a picture no longer wanted is dropped; its thread ends by itself.
        if self
            .job
            .as_ref()
            .is_some_and(|job| !matches!(wanted, Some(Wallpaper::Image(path)) if *path == job.path))
        {
            self.job = None;
        }
        if self.job.is_none() && self.shown.as_ref() == wanted {
            // The same picture: only an output larger than it was sized for loads it again.
            let size = self.size?;
            let need = wallpaper_upload_size(size.native, outputs.clone());
            if size.uploaded == size.native
                || (need.0 <= size.uploaded.0 && need.1 <= size.uploaded.1)
            {
                return None;
            }
        }
        let loaded = match wanted {
            None => None,
            Some(Wallpaper::Color(rgb)) => Some(LoadedWallpaper::color(*rgb)),
            Some(Wallpaper::Image(path)) => {
                let job = self.job.get_or_insert_with(|| {
                    WallpaperJob::start(path, outputs.collect(), self.waker.clone())
                });
                let done = if wait || self.size.is_none() {
                    job.wait()
                } else {
                    job.poll()?
                };
                done.map_err(|err| warn!("failed to load wallpaper {}: {err}", path.display()))
                    .ok()
            }
        };
        self.job = None;
        self.shown = wanted.cloned();
        self.size = loaded.as_ref().map(|l| WallpaperSize {
            native: l.native,
            uploaded: l.size,
        });
        Some(loaded)
    }
}

/// How much each of the source pixels from `start` on counts in one pixel of the result.
struct Reach {
    start: usize,
    weights: Vec<f32>,
}

/// A tent whose reach grows with the reduction, for each of `to` pixels along a side of `from`.
fn tents(from: u32, to: u32) -> Vec<Reach> {
    let ratio = from as f32 / to as f32;
    let reach = ratio.max(1.0);
    (0..to)
        .map(|i| {
            let centre = (i as f32 + 0.5) * ratio;
            let start = ((centre - reach).floor().max(0.0) as u32).min(from - 1);
            let end = ((centre + reach).ceil() as u32).clamp(start + 1, from);
            let mut weights: Vec<f32> = (start..end)
                .map(|p| (1.0 - ((p as f32 - (centre - 0.5)) / reach).abs()).max(0.0))
                .collect();
            let sum: f32 = weights.iter().sum();
            weights.iter_mut().for_each(|w| *w /= sum);
            Reach {
                start: start as usize,
                weights,
            }
        })
        .collect()
}

/// `img` at the smaller `size`. Every source pixel counts, like an area filter, in the encoded
/// values, as GL's linear filter samples them.
///
/// The result is that of `image::imageops::resize` with its `Triangle` filter, bit for bit. That
/// takes 300 to 500 ms for a 4K picture, which the first frame after a live switch waits for. Here
/// a row is finished before the next, in memory the CPU has at hand, and threads share the rows.
fn shrink(img: &RgbaImage, size: (u32, u32)) -> Vec<u8> {
    let (columns, rows) = (tents(img.width(), size.0), tents(img.height(), size.1));
    let (from_row, to_row) = (img.width() as usize * 4, size.0 as usize * 4);
    let mut out = vec![0; to_row * rows.len()];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let part = rows.len().div_ceil(threads);
    std::thread::scope(|scope| {
        for (rows, out) in rows.chunks(part).zip(out.chunks_mut(part * to_row)) {
            let columns = &columns;
            scope.spawn(move || {
                let mut across = vec![0.0f32; from_row];
                for (row, out) in rows.iter().zip(out.chunks_exact_mut(to_row)) {
                    across.fill(0.0);
                    let lines = img.as_raw()[row.start * from_row..].chunks_exact(from_row);
                    for (line, w) in lines.zip(&row.weights) {
                        for (sum, v) in across.iter_mut().zip(line) {
                            *sum += f32::from(*v) * w;
                        }
                    }
                    for (column, out) in columns.iter().zip(out.chunks_exact_mut(4)) {
                        let mut sum = [0.0f32; 4];
                        let pixels = across[column.start * 4..].chunks_exact(4);
                        for (pixel, w) in pixels.zip(&column.weights) {
                            for (sum, v) in sum.iter_mut().zip(pixel) {
                                *sum += v * w;
                            }
                        }
                        for (out, v) in out.iter_mut().zip(sum) {
                            // `round`, without a call for each value.
                            let whole = v as u8;
                            *out = whole.saturating_add(u8::from(v - f32::from(whole) >= 0.5));
                        }
                    }
                }
            });
        }
    });
    out
}

/// The size to upload a wallpaper picture of `native` pixels at, so that it fills each of
/// `outputs` (their drawn sizes in pixels) by aspect-fill, as the wallpaper is drawn, with no
/// output sampling it finer than 1:1. The largest need wins; a picture is never enlarged, and
/// with no outputs it keeps its size.
#[must_use]
pub fn wallpaper_upload_size(
    native: (u32, u32),
    outputs: impl Iterator<Item = (u32, u32)>,
) -> (u32, u32) {
    let (w, h) = (native.0.max(1) as f64, native.1.max(1) as f64);
    let scale = outputs
        .map(|(ow, oh)| (f64::from(ow) / w).max(f64::from(oh) / h))
        .fold(None, |most: Option<f64>, s| {
            Some(most.map_or(s, |m| m.max(s)))
        });
    match scale {
        Some(s) if s < 1.0 => (
            ((w * s).ceil() as u32).clamp(1, native.0.max(1)),
            ((h * s).ceil() as u32).clamp(1, native.1.max(1)),
        ),
        _ => native,
    }
}

#[cfg(test)]
mod tests {
    use super::{shrink, wallpaper_upload_size};
    use image::{Rgba, RgbaImage, imageops};

    #[test]
    fn a_wallpaper_is_uploaded_as_large_as_its_largest_cover_needs() {
        let outputs = [(2880, 1800), (3840, 2160)];
        // 6240x4160 covering 3840x2160 is scaled by 3840 / 6240: wide enough, and taller.
        assert_eq!(
            wallpaper_upload_size((6240, 4160), outputs.into_iter()),
            (3840, 2560)
        );
        // Cover takes the larger of the two ratios: a tall picture is limited by the width.
        assert_eq!(
            wallpaper_upload_size((4000, 8000), [(2000, 1000)].into_iter()),
            (2000, 4000)
        );
    }

    /// Noise and hard edges, the worst for a filter, at the reductions of real screens.
    #[test]
    fn a_wallpaper_is_scaled_as_the_image_crate_does_it() {
        let mut seed = 1u32;
        let img = RgbaImage::from_fn(768, 512, |x, y| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, _, _] = seed.to_be_bytes();
            let edge = if (x / 9 + y / 7) % 2 == 0 { 255 } else { 0 };
            Rgba([r, edge, (x / 3) as u8, if x < 384 { 255 } else { g }])
        });
        for size in [
            (576, 384),
            (760, 507),
            (384, 256),
            (200, 134),
            (768, 300),
            (1, 1),
        ] {
            let ours = shrink(&img, size);
            let theirs =
                imageops::resize(&img, size.0, size.1, imageops::FilterType::Triangle).into_raw();
            assert!(ours == theirs, "{size:?}");
        }
    }

    #[test]
    fn a_wallpaper_is_never_enlarged_and_keeps_its_size_without_outputs() {
        assert_eq!(
            wallpaper_upload_size((3840, 2160), [(3840, 2160)].into_iter()),
            (3840, 2160)
        );
        assert_eq!(
            wallpaper_upload_size((1920, 1080), [(3840, 2160)].into_iter()),
            (1920, 1080)
        );
        assert_eq!(
            wallpaper_upload_size((6240, 4160), std::iter::empty()),
            (6240, 4160)
        );
    }
}
