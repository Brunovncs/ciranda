//! Your camera: frames from the device, centre-cropped and scaled to the size sent in I420 (by
//! libyuv, in one pass where it can), its excess light softened and the background replaced if you
//! asked for it (the steps that work in RGBA), then into a WebRTC video source and into your own
//! preview, which the GPU draws mirrored.

use super::background::{Backdrop, Compositor, MaskScratch, Segmenter};
use super::pace::PreviewTick;
use super::soften::Softener;
use super::video::{self, FrameSlot};
use super::worker::Worker;
use super::yuv::{self, Packed};
use crate::core::settings::Background;
use gpui::SurfaceFrame;
use libwebrtc::native::yuv_helper;
use libwebrtc::prelude::VideoBuffer;
use libwebrtc::video_frame::{I420Buffer, VideoFrame, VideoRotation};
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use nokhwa::Camera;
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType};
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// What a camera sends: small, at the frame rate other call apps use.
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 360;
pub const FPS: u32 = 30;
/// Room for 360p at 30 fps to stay clean in motion; WebRTC's own ceiling at this size is 1.7 Mbps.
pub const BITRATE: u64 = 800_000;
/// Bad frames in a row before the camera counts as gone.
const MAX_BAD_FRAMES: u32 = 30;
/// The person-finding model at most this often (12 times a second): a run takes about 20 ms of a
/// core, and the mask is reused and smoothed in between.
const MASK_EVERY: Duration = Duration::from_millis(80);

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Stable enough to save: the device's own name with its index as a fallback.
    pub id: String,
    pub name: String,
}

#[cfg(windows)]
const BACKEND: ApiBackend = ApiBackend::MediaFoundation;
#[cfg(target_os = "macos")]
const BACKEND: ApiBackend = ApiBackend::AVFoundation;
#[cfg(target_os = "linux")]
const BACKEND: ApiBackend = ApiBackend::Video4Linux;

/// The cameras there are. On macOS the first call asks for the camera permission, and lists
/// none until it is given.
fn query() -> Result<Vec<nokhwa::utils::CameraInfo>, nokhwa::NokhwaError> {
    #[cfg(target_os = "macos")]
    if !nokhwa::nokhwa_check() {
        nokhwa::nokhwa_initialize(|granted| log::info!("camera: access granted: {granted}"));
    }
    nokhwa::query(BACKEND)
}

pub fn devices() -> Vec<Device> {
    query().unwrap_or_default().into_iter().map(|c| Device { id: c.human_name(), name: c.human_name() }).collect()
}

/// The pictures that ship with Ciranda, by the name settings store.
pub const BUILTIN: [(&str, &str, &[u8]); 6] = [
    ("aurora", "Aurora", include_bytes!("../../assets/backgrounds/aurora.jpg")),
    ("dusk", "Dusk", include_bytes!("../../assets/backgrounds/dusk.jpg")),
    ("studio", "Studio", include_bytes!("../../assets/backgrounds/studio.jpg")),
    ("ocean", "Ocean", include_bytes!("../../assets/backgrounds/ocean.jpg")),
    ("bokeh", "Bokeh", include_bytes!("../../assets/backgrounds/bokeh.jpg")),
    ("pixels", "Pixels", include_bytes!("../../assets/backgrounds/pixels.jpg")),
];

fn segmenter() -> Option<&'static Segmenter> {
    static S: OnceLock<Option<Segmenter>> = OnceLock::new();
    S.get_or_init(|| match Segmenter::load() {
        Ok(s) => Some(s),
        Err(e) => {
            log::warn!("background replacement is unavailable: {e}");
            None
        }
    })
    .as_ref()
}

/// A background picture, scaled to cover the frame, as RGBA.
fn picture(bg: &Background, w: u32, h: u32) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = match bg {
        Background::Builtin { name } => BUILTIN.iter().find(|b| b.0 == name)?.2.to_vec(),
        Background::Image { path } => std::fs::read(path).ok()?,
        _ => return None,
    };
    let img = image::load_from_memory(&bytes).ok()?;
    let img = img.resize_to_fill(w, h, image::imageops::FilterType::Triangle).to_rgba8();
    Some(img.into_raw())
}

/// The picture of a background, kept while it is the one in use; None for one that can't be read.
type Picture = Option<(Arc<Background>, Option<Vec<u8>>)>;

/// How strongly to blur the room behind a picture that can't be read.
const LOST_PICTURE_BLUR: u32 = 20;

/// What goes behind you for `bg`. A picture of yours that was moved or deleted becomes a blur: the
/// room must not show because a file is gone. It is read again only once you pick it again.
fn backdrop<'a>(bg: &Arc<Background>, kept: &'a mut Picture) -> Backdrop<'a> {
    if let Background::Blur { strength } = **bg {
        return Backdrop::Blur(strength.clamp(2, 30));
    }
    if kept.as_ref().is_none_or(|(of, pic)| **of != **bg || (pic.is_none() && !Arc::ptr_eq(of, bg))) {
        let pic = picture(bg, WIDTH, HEIGHT);
        if pic.is_none() {
            log::warn!("camera: the background picture can't be read; blurring instead");
        }
        *kept = Some((bg.clone(), pic));
    }
    match kept {
        Some((_, Some(pic))) => Backdrop::Image(pic),
        _ => Backdrop::Blur(LOST_PICTURE_BLUR),
    }
}

/// The newest frame a camera sent, for a composition that shows the camera too: Media Foundation
/// opens a device once, so a composition reads the frames of whichever capture has it.
#[derive(Default)]
pub struct Tap {
    frame: Mutex<Option<I420Buffer>>,
    /// Counts the frames put here, so a reader knows a new one from the last.
    serial: std::sync::atomic::AtomicU64,
    /// Someone reads it; until then frames aren't copied here.
    wanted: AtomicBool,
    /// The capture has let go of the camera.
    pub ended: AtomicBool,
}

impl Tap {
    fn put(&self, b: &I420Buffer) {
        if !self.wanted.load(Ordering::Relaxed) {
            return;
        }
        let mut slot = self.frame.lock();
        yuv::scale(b, yuv::pooled(&mut slot, b.width(), b.height()));
        self.serial.fetch_add(1, Ordering::Release);
    }

    pub fn serial(&self) -> u64 {
        self.wanted.store(true, Ordering::Relaxed);
        self.serial.load(Ordering::Acquire)
    }

    /// The newest frame, borrowed while `f` runs.
    pub fn with<T>(&self, f: impl FnOnce(&I420Buffer) -> T) -> Option<T> {
        self.frame.lock().as_ref().map(f)
    }
}

/// The capture that has the camera, or is about to: the device asked for and its frames. One
/// that only lends (a composition's own) gives the camera up to any other that asks for it.
struct Holder {
    device: String,
    tap: Arc<Tap>,
    lends: bool,
    give_up: Arc<AtomicBool>,
}

static HOLDER: Mutex<Option<Holder>> = parking_lot::const_mutex(None);

/// The frames of the capture that has (or is opening) the camera `device`, if one does; else
/// whether some other camera is in use.
pub fn borrow(device: &str) -> Result<Arc<Tap>, bool> {
    match &*HOLDER.lock() {
        Some(h) if !h.tap.ended.load(Ordering::Relaxed) && (h.device == device || h.device.is_empty()) => Ok(h.tap.clone()),
        Some(h) => Err(!h.tap.ended.load(Ordering::Relaxed)),
        None => Err(false),
    }
}

pub struct Capture {
    /// None when the system gave the capture no thread: `error` says so from the start.
    worker: Option<Worker>,
    pub source: NativeVideoSource,
    pub preview: Arc<FrameSlot>,
    /// Shared rather than copied: the capture looks at it every frame.
    background: Arc<Mutex<Arc<Background>>>,
    soften: Arc<AtomicU32>,
    pub error: Arc<Mutex<Option<String>>>,
    pub tap: Arc<Tap>,
}

impl Capture {
    /// Opens the camera (by id, or the first one) and starts sending frames.
    pub fn start(device: &str, background: Background, soften: u32) -> Capture {
        Capture::open_with(device, background, soften, false)
    }

    /// The camera for a composition alone: given up to the call's camera or a preview that asks
    /// for it, whose frames the composition then reads instead.
    pub fn lending(device: &str, background: Background, soften: u32) -> Capture {
        Capture::open_with(device, background, soften, true)
    }

    fn open_with(device: &str, background: Background, soften: u32, lends: bool) -> Capture {
        // The source keeps itself alive with a task on the network runtime.
        let _rt = crate::core::runtime().enter();
        let source = NativeVideoSource::new(VideoResolution { width: WIDTH, height: HEIGHT }, false);
        let preview = Arc::new(FrameSlot::default());
        let background = Arc::new(Mutex::new(Arc::new(background)));
        let soften = Arc::new(AtomicU32::new(soften));
        let error = Arc::new(Mutex::new(None));
        let tap = Arc::new(Tap::default());
        let give_up = Arc::new(AtomicBool::new(false));
        if !lends {
            // Said at once, so a composition waiting for the camera reads this one's frames
            // rather than opening the device itself meanwhile.
            let mut holder = HOLDER.lock();
            if let Some(h) = holder.as_ref().filter(|h| h.lends) {
                h.give_up.store(true, Ordering::Relaxed);
            }
            *holder = Some(Holder { device: device.to_string(), tap: tap.clone(), lends, give_up: give_up.clone() });
        }
        let (src, prev, bg, soft, err, device, tp) =
            (source.clone(), preview.clone(), background.clone(), soften.clone(), error.clone(), device.to_string(), tap.clone());
        let worker = Worker::spawn("ciranda-camera", move |stop| {
            // A panic in here would otherwise leave the camera "in use" by a capture that is
            // gone, with nothing said: it ends the capture like any other failure.
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&device, src, prev, stop, bg, &soft, &tp, lends.then_some(&give_up))
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!(tr!("The camera stopped unexpectedly.", "A câmera parou de repente."))));
            let_go(&tp, &err, out);
        });
        if let Err(e) = &worker {
            log::error!("no thread for the camera: {e}");
            let_go(&tap, &error, Err(anyhow::anyhow!(tr!("The camera could not start.", "A câmera não conseguiu iniciar."))));
        }
        Capture { worker: worker.ok(), source, preview, background, soften, error, tap }
    }

    pub fn set_background(&self, bg: Background) {
        *self.background.lock() = Arc::new(bg);
    }

    pub fn set_soften(&self, amount: u32) {
        self.soften.store(amount, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        if let Some(w) = &self.worker {
            w.stop();
        }
    }
}

/// The end of a capture, however it went: the camera is free for another, and a failure is kept
/// for whoever shows it.
fn let_go(tap: &Arc<Tap>, error: &Mutex<Option<String>>, out: anyhow::Result<()>) {
    tap.ended.store(true, Ordering::Relaxed);
    let mut holder = HOLDER.lock();
    if holder.as_ref().is_some_and(|h| Arc::ptr_eq(&h.tap, tap)) {
        *holder = None;
    }
    drop(holder);
    if let Err(e) = out {
        log::warn!("camera: {e}");
        *error.lock() = Some(e.to_string());
    }
}

/// The camera's mode to use: its full frame rate (up to `FPS`) first, then one in the frame's own
/// shape (up to 720p), since a 4:3 picture loses a quarter of its height, forehead and chin, to the
/// 16:9 crop; then the smallest picture that still covers the frame sent (or else the largest),
/// then the format cheapest to turn into it. NV12 and YUY2 crop and convert in one libyuv pass;
/// MJPEG needs a JPEG decode first, so it wins only when it is the one way to get the shape, the
/// size or the rate.
fn best_format(formats: &[CameraFormat]) -> Option<CameraFormat> {
    let covers = |f: &CameraFormat| f.width() >= WIDTH && f.height() >= HEIGHT;
    // Within 2% of 16:9, and no bigger than 720p, past which the decode costs more than it gives.
    let wide = |f: &CameraFormat| {
        let (a, b) = (f.width() * HEIGHT, f.height() * WIDTH);
        covers(f) && a.abs_diff(b) * 50 <= b && f.width() * f.height() <= 1280 * 720
    };
    let format = |f: &CameraFormat| match f.format() {
        FrameFormat::NV12 => 0,
        FrameFormat::YUYV => 1,
        FrameFormat::MJPEG => 2,
        _ => 3,
    };
    formats
        .iter()
        .min_by_key(|f| {
            let area = f.width() * f.height();
            (Reverse(f.frame_rate().min(FPS)), !covers(f), !wide(f), if covers(f) { area } else { u32::MAX - area }, format(f))
        })
        .copied()
}

fn open(device: &str) -> anyhow::Result<Camera> {
    let cams = query()?;
    let info = cams
        .iter()
        .find(|c| c.human_name() == device)
        .or_else(|| cams.first())
        .ok_or_else(|| anyhow::anyhow!(tr!("No camera found.", "Nenhuma câmera encontrada.")))?;
    let (mut cam, mode) = open_mode(info.index())?;
    log::info!("camera: {}x{} {:?} at {} fps", mode.width(), mode.height(), mode.format(), mode.frame_rate());
    cam.open_stream()?;
    Ok(cam)
}

/// The camera, set to the mode `best_format` picks. nokhwa's own "closest" match gives up when
/// the camera lacks the exact size asked for, and its fallback is the biggest picture there is.
#[cfg(not(target_os = "macos"))]
fn open_mode(index: &CameraIndex) -> anyhow::Result<(Camera, CameraFormat)> {
    let mut cam = Camera::new(index.clone(), RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate))?;
    let mut mode = cam.camera_format();
    if let Some(best) = cam.compatible_camera_formats().ok().and_then(|f| best_format(&f)) {
        match cam.set_camera_requset(RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(best))) {
            Ok(_) => mode = best,
            Err(e) => log::info!("camera: {best} refused: {e}"),
        }
    }
    Ok((cam, mode))
}

/// On macOS nokhwa's list of modes is no use: it keeps the ones *not* of the format asked about,
/// and calls the camera's NV12 modes ("420v", "420f") YUYV. Its frames then come in the format
/// of the mode set, which for a JPEG mode is none a video output gives (an Objective-C exception),
/// and for NV12 the 10-bit kind it maps NV12 to (garbage). So the modes are read from the device
/// itself, and only the uncompressed ones (all labelled YUYV) are used: for those nokhwa asks
/// AVFoundation for 'yuvs' frames, packed Y0 Cb Y1 Cr, which AVFoundation converts any of them to
/// and the converter reads as YUY2.
#[cfg(target_os = "macos")]
fn open_mode(index: &CameraIndex) -> anyhow::Result<(Camera, CameraFormat)> {
    let modes: Vec<CameraFormat> = nokhwa_bindings_macos::AVCaptureDevice::new(index)?
        .supported_formats()?
        .into_iter()
        .filter(|f| f.format() == FrameFormat::YUYV)
        .collect();
    let best = best_format(&modes).ok_or_else(|| {
        anyhow::anyhow!(tr!(
            "The camera offers no picture Ciranda can use.",
            "A câmera não oferece nenhuma imagem que Ciranda consiga usar."
        ))
    })?;
    let mut cam = Camera::new(index.clone(), RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(best)))?;
    // nokhwa sets the mode by size and rate alone, so a JPEG one of the same size could have
    // been taken instead: never streamed from.
    let mode = cam.refresh_camera_format()?;
    anyhow::ensure!(mode.format() == FrameFormat::YUYV, "camera: the {best} mode came out as {mode}");
    Ok((cam, mode))
}

/// The centre of a w × h picture in the shape of the frame sent, as (x, y, width, height), on
/// even pixels.
fn crop_rect(w: u32, h: u32) -> (u32, u32, u32, u32) {
    if w * HEIGHT > h * WIDTH {
        let cw = (h * WIDTH / HEIGHT) & !1;
        (((w - cw) / 2) & !1, 0, cw, h)
    } else {
        let ch = (w * HEIGHT / WIDTH) & !1;
        (0, ((h - ch) / 2) & !1, w, ch)
    }
}

/// Turns the device's frames into the frame sent, keeping its buffers from frame to frame.
#[derive(Default)]
struct Converter {
    /// A whole MJPEG frame: libyuv decodes JPEG only whole, so it is cropped after.
    full: Option<I420Buffer>,
    /// The crop of an uncompressed frame, when it still has to be scaled.
    crop: Option<I420Buffer>,
    /// A JPEG's crop at the size sent, still in JPEG's full range.
    wide: Option<I420Buffer>,
}

impl Converter {
    /// The frame centre-cropped to 16:9 and scaled to `WIDTH` × `HEIGHT`, as I420.
    fn convert(&mut self, frame: &nokhwa::Buffer) -> anyhow::Result<I420Buffer> {
        let res = frame.resolution();
        let (w, h) = (res.width(), res.height());
        let rect = crop_rect(w, h);
        let (_, _, cw, ch) = rect;
        anyhow::ensure!(cw >= 2 && ch >= 2, "{w}x{h} frame");
        let data = frame.buffer();
        // A new buffer every frame: the encoder reads it after it is sent.
        let mut out = I420Buffer::new(WIDTH, HEIGHT);
        let packed = match frame.source_frame_format() {
            FrameFormat::MJPEG => {
                let full = yuv::pooled(&mut self.full, w, h);
                if !decode_jpeg(data, full)? {
                    yuv::scale_rect(full, rect, &mut out);
                    return Ok(out);
                }
                let wide = if (w, h) == (WIDTH, HEIGHT) {
                    full
                } else {
                    let wide = yuv::pooled(&mut self.wide, WIDTH, HEIGHT);
                    yuv::scale_rect(full, rect, wide);
                    wide
                };
                yuv::narrow_range(wide, &mut out);
                return Ok(out);
            }
            FrameFormat::NV12 => Packed::Nv12,
            FrameFormat::YUYV => Packed::Yuy2,
            FrameFormat::RAWRGB => Packed::Raw,
            FrameFormat::RAWBGR => Packed::Rgb24,
            FrameFormat::GRAY => Packed::Gray,
        };
        if (cw, ch) == (WIDTH, HEIGHT) {
            yuv::convert(data, packed, w, h, rect, &mut out)?;
        } else {
            let crop = yuv::pooled(&mut self.crop, cw, ch);
            yuv::convert(data, packed, w, h, rect, crop)?;
            yuv::scale(crop, &mut out);
        }
        Ok(out)
    }
}

/// A whole MJPEG frame into `dst`, its size; whether it came out in JPEG's full range.
fn decode_jpeg(data: &[u8], dst: &mut I420Buffer) -> anyhow::Result<bool> {
    let (w, h) = (dst.width(), dst.height());
    match yuv::mjpeg(data, w, h, dst) {
        Ok(()) => Ok(true),
        Err(e) => {
            // The slower decoder takes a few JPEGs libjpeg-turbo turns down.
            log::debug!("camera: {e}; decoding it with image");
            let rgba = image::load_from_memory_with_format(data, image::ImageFormat::Jpeg)?.to_rgba8();
            anyhow::ensure!(rgba.dimensions() == (w, h), "bad frame");
            rgba_into(&rgba, dst);
            Ok(false)
        }
    }
}

/// Counts a bad frame: fine now and then, the end of the camera when they keep coming.
fn strike(bad: &mut u32, e: anyhow::Error) -> anyhow::Result<()> {
    *bad += 1;
    if *bad >= MAX_BAD_FRAMES {
        return Err(e.context(format!("{MAX_BAD_FRAMES} bad frames in a row")));
    }
    log::debug!("camera: skipped a bad frame: {e}");
    Ok(())
}

/// Lets frames through at no more than `FPS` a second, evenly: a camera at 60 sends every other
/// frame, one at 30 or less sends them all, however unevenly they arrive.
struct Pacer {
    interval: Duration,
    next: Option<Duration>,
}

impl Pacer {
    fn new(fps: u32) -> Pacer {
        Pacer { interval: Duration::from_secs(1) / fps, next: None }
    }

    /// Whether a frame that arrived at `t` goes out.
    fn admit(&mut self, t: Duration) -> bool {
        // A frame a little early still counts, so jitter doesn't cost frames.
        let slack = self.interval / 4;
        match self.next {
            Some(next) if t + slack < next => false,
            Some(next) if t < next + self.interval => {
                self.next = Some(next + self.interval);
                true
            }
            _ => {
                self.next = Some(t + self.interval);
                true
            }
        }
    }
}

/// The person-finding model on a thread of its own, so its time never holds up the camera: it
/// is handed a frame when it is free, and leaves the newest mask behind with the time it took.
struct Masker {
    frames: SyncSender<Vec<u8>>,
    /// The model is waiting for a frame, so one offered now is taken.
    idle: Arc<AtomicBool>,
    /// The last frame the model was handed, back for the next to be copied into.
    spare: Arc<Mutex<Option<Vec<u8>>>>,
    /// The newest mask, how long the model took for it, and whether it came since the last look.
    /// The model's thread swaps its next one in, so neither side allocates one per frame.
    mask: Arc<Mutex<(Vec<f32>, Duration, bool)>>,
}

impl Masker {
    fn start(seg: &'static Segmenter) -> std::io::Result<Masker> {
        // No room for a frame: one is only taken while the model is waiting for it.
        let (frames, rx) = sync_channel::<Vec<u8>>(0);
        let idle = Arc::new(AtomicBool::new(false));
        let spare = Arc::new(Mutex::new(None));
        let mask = Arc::new(Mutex::new((Vec::new(), Duration::ZERO, false)));
        let (out, waiting, returned) = (mask.clone(), idle.clone(), spare.clone());
        std::thread::Builder::new().name("ciranda-segment".into()).spawn(move || {
            let mut scratch = MaskScratch::default();
            let mut made = Vec::new();
            loop {
                waiting.store(true, Ordering::Release);
                let Ok(rgba) = rx.recv() else { break };
                waiting.store(false, Ordering::Relaxed);
                let t = Instant::now();
                match seg.mask(&rgba, WIDTH as usize, HEIGHT as usize, &mut scratch, &mut made) {
                    Ok(()) => {
                        let mut m = out.lock();
                        std::mem::swap(&mut m.0, &mut made);
                        (m.1, m.2) = (t.elapsed(), true);
                    }
                    Err(e) => log::debug!("segmentation: {e}"),
                }
                *returned.lock() = Some(rgba);
            }
        })?;
        Ok(Masker { frames, idle, spare, mask })
    }

    /// Hands the model a frame unless it is still busy with the last one, copying it only then.
    fn offer(&self, rgba: &[u8]) -> bool {
        if !self.idle.load(Ordering::Acquire) {
            return false;
        }
        let mut frame = self.spare.lock().take().unwrap_or_default();
        frame.clear();
        frame.extend_from_slice(rgba);
        match self.frames.try_send(frame) {
            Ok(()) => true,
            // Not quite back at its wait yet.
            Err(TrySendError::Full(frame) | TrySendError::Disconnected(frame)) => {
                *self.spare.lock() = Some(frame);
                false
            }
        }
    }

    /// Hands the newest mask, and how long it took, to `f` if one came since the last.
    fn take_new(&self, f: impl FnOnce(&[f32], Duration)) {
        let mut m = self.mask.lock();
        if std::mem::take(&mut m.2) {
            f(&m.0, m.1);
        }
    }
}

/// With `CIRANDA_VIDEO_STATS` set: frames from the camera and frames sent, and where the time
/// per frame goes, logged every few seconds.
struct Meter {
    since: Instant,
    got: u32,
    sent: u32,
    stages: [(Duration, u32); STAGES.len()],
}

const STAGES: [&str; 6] = ["decode", "segment", "composite", "convert", "preview", "soften"];

impl Meter {
    fn new() -> Meter {
        Meter { since: Instant::now(), got: 0, sent: 0, stages: Default::default() }
    }

    fn add(&mut self, stage: usize, d: Duration) {
        self.stages[stage].0 += d;
        self.stages[stage].1 += 1;
    }

    fn time<T>(&mut self, stage: usize, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let out = f();
        self.add(stage, t.elapsed());
        out
    }

    fn tick(&mut self) {
        let secs = self.since.elapsed().as_secs_f64();
        if secs < 5. {
            return;
        }
        if super::rtc::video_stats() {
            let stages: Vec<String> = STAGES
                .iter()
                .zip(&self.stages)
                .filter(|(_, (_, n))| *n > 0)
                .map(|(name, (d, n))| format!("{name} {:.1} ms ×{n}", d.as_secs_f64() * 1000. / *n as f64))
                .collect();
            log::info!("camera: {:.1} fps in, {:.1} fps sent; {}", self.got as f64 / secs, self.sent as f64 / secs, stages.join(", "));
        }
        *self = Meter::new();
    }
}

/// Held by the capture that has a camera open. Media Foundation fails or blocks when a device is
/// opened twice, so a new capture waits here for the last one to let go: a preview handing over to
/// the call, or a switch to another camera.
static DEVICE: Mutex<()> = parking_lot::const_mutex(());

/// No frame for this long and the camera counts as gone: unplugged, asleep, or taken by the
/// system. nokhwa waits for a frame without a limit (on macOS for ever, once the device has
/// gone), so the frames are read on a thread of their own and this one stops waiting for it.
const FRAME_STALL: Duration = Duration::from_secs(3);
/// Opening, and the first frame after, may take longer: some cameras need a couple of seconds.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// How long a capture that stops waits for its reader to close the camera before leaving it.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

/// What the reading thread hands over.
enum Read {
    /// Open, under this name.
    Opened(String),
    Frame(nokhwa::Buffer),
    /// A frame that failed; the camera may still recover.
    Bad(anyhow::Error),
    /// It would not open.
    Failed(anyhow::Error),
}

/// The thread that owns the camera and reads it, one frame ahead. Dropped, it is told to stop and
/// given a moment to close the camera; one stuck inside nokhwa is left behind, to close it if it
/// ever comes back.
struct Reader {
    frames: Option<Receiver<Read>>,
    worker: Option<Worker>,
}

impl Reader {
    fn start(device: &str) -> anyhow::Result<Reader> {
        let (tx, frames) = sync_channel(1);
        let device = device.to_string();
        let worker = Worker::spawn("ciranda-camera-read", move |stop| {
            let mut cam = match open(&device) {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Read::Failed(e));
                    return;
                }
            };
            if tx.send(Read::Opened(cam.info().human_name())).is_err() {
                return;
            }
            while !stop.load(Ordering::Relaxed) {
                let read = match cam.frame() {
                    Ok(f) => Read::Frame(f),
                    Err(e) => Read::Bad(e.into()),
                };
                let bad = matches!(read, Read::Bad(_));
                // Gone once the capture stopped listening.
                if tx.send(read).is_err() {
                    break;
                }
                if bad {
                    std::thread::sleep(Duration::from_millis(33));
                }
            }
        })?;
        Ok(Reader { frames: Some(frames), worker: Some(worker) })
    }

    /// The next read within `limit`, checking `cancel` every few hundred milliseconds: `Ok(None)`
    /// once it is set, an error if the camera went quiet or its thread ended.
    fn next(&self, limit: Duration, cancel: impl Fn() -> bool) -> anyhow::Result<Option<Read>> {
        let Some(frames) = &self.frames else { return Ok(None) };
        let since = Instant::now();
        loop {
            match frames.recv_timeout(Duration::from_millis(200)) {
                Ok(read) => return Ok(Some(read)),
                Err(RecvTimeoutError::Timeout) if cancel() => return Ok(None),
                Err(RecvTimeoutError::Timeout) if since.elapsed() >= limit => {
                    anyhow::bail!(tr!("The camera stopped sending pictures.", "A câmera parou de enviar imagens."))
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!(tr!("The camera stopped.", "A câmera parou.")),
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(w) = &self.worker {
            w.stop();
        }
        // No one listening: a reader waiting to hand over a frame gives up at once.
        drop(self.frames.take());
        if self.worker.as_mut().is_some_and(|w| !w.join_for(CLOSE_LIMIT)) {
            log::warn!("camera: the device did not let go; leaving it behind");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    device: &str,
    source: NativeVideoSource,
    preview: Arc<FrameSlot>,
    stop: &AtomicBool,
    background: Arc<Mutex<Arc<Background>>>,
    soften: &AtomicU32,
    tap: &Arc<Tap>,
    give_up: Option<&Arc<AtomicBool>>,
) -> anyhow::Result<()> {
    let Some(_device) = DEVICE.try_lock_for(Duration::from_secs(5)) else {
        anyhow::bail!(tr!("The camera is still in use.", "A câmera ainda está em uso."));
    };
    let given_up = || give_up.is_some_and(|g| g.load(Ordering::Relaxed));
    if stop.load(Ordering::Relaxed) || given_up() {
        return Ok(());
    }
    if let Some(give_up) = give_up {
        let mut holder = HOLDER.lock();
        // Another capture asked for the camera while this one waited for it.
        if holder.as_ref().is_some_and(|h| !h.tap.ended.load(Ordering::Relaxed) && !Arc::ptr_eq(&h.tap, tap)) {
            return Ok(());
        }
        *holder = Some(Holder { device: device.to_string(), tap: tap.clone(), lends: true, give_up: give_up.clone() });
    }
    // Declared after the device's lock, so dropped (the camera closed) before it is let go.
    let reader = Reader::start(device)?;
    let cancel = || stop.load(Ordering::Relaxed) || given_up();
    let name = match reader.next(OPEN_LIMIT, cancel)? {
        Some(Read::Opened(name)) => name,
        Some(Read::Failed(e)) => return Err(e),
        Some(_) => anyhow::bail!("camera: a frame before the camera opened"),
        None => return Ok(()),
    };
    // Asked for by id or as "the first one": named now as opened, for a composition to match.
    if let Some(h) = HOLDER.lock().as_mut().filter(|h| Arc::ptr_eq(&h.tap, tap)) {
        h.device = name;
    }
    let mut converter = Converter::default();
    let mut compositor = Compositor::new();
    let mut masker: Option<Masker> = None;
    let mut offered = Instant::now() - MASK_EVERY;
    let mut kept: Picture = None;
    let mut softener = Softener::new();
    // Only filled while the light is softened or a background replaced.
    let mut rgba = Vec::new();
    let mut frames = video::Scratch::default();
    let mut previews = PreviewTick::new(Duration::ZERO);
    let mut pacer = Pacer::new(FPS);
    let mut meter = Meter::new();
    let started = Instant::now();
    let mut bad = 0u32;
    // The first frame may be slow to come; after it, a gap this long means the camera is gone.
    let mut limit = OPEN_LIMIT;
    while !cancel() {
        let frame = match reader.next(limit, cancel)? {
            Some(Read::Frame(f)) => f,
            Some(Read::Bad(e)) => {
                strike(&mut bad, e)?;
                continue;
            }
            Some(Read::Opened(_) | Read::Failed(_)) => continue,
            None => break,
        };
        limit = FRAME_STALL;
        meter.got += 1;
        meter.tick();
        if !pacer.admit(started.elapsed()) {
            continue;
        }
        let mut i420 = match meter.time(0, || converter.convert(&frame)) {
            Ok(b) => b,
            Err(e) => {
                strike(&mut bad, e)?;
                continue;
            }
        };
        bad = 0;

        let bg = background.lock().clone();
        let seg = segmenter().filter(|_| !matches!(*bg, Background::None));
        let softening = softener.set(soften.load(Ordering::Relaxed));
        // These steps work in RGBA; the frame goes there and back once, and only for them.
        let in_rgba = softening || seg.is_some();
        if in_rgba {
            meter.time(3, || i420_to_rgba(&i420, &mut rgba));
        } else if !rgba.is_empty() {
            rgba = Vec::new();
        }
        if softening {
            meter.time(5, || softener.apply(&mut rgba));
        }
        if let Some(seg) = seg {
            let (mw, mh) = seg.input_size();
            if !compositor.has_mask() {
                // The first frame waits for its mask, so the room never shows unreplaced.
                let mut mask = Vec::new();
                let made = meter.time(1, || seg.mask(&rgba, WIDTH as usize, HEIGHT as usize, &mut MaskScratch::default(), &mut mask));
                if made.is_ok() {
                    compositor.update_mask(&mask, mw, mh);
                }
            } else if let Some(m) = &masker {
                m.take_new(|mask, took| {
                    meter.add(1, took);
                    compositor.update_mask(mask, mw, mh);
                });
            }
            if offered.elapsed() >= MASK_EVERY {
                if masker.is_none() {
                    masker = Some(Masker::start(seg)?);
                }
                if masker.as_ref().is_some_and(|m| m.offer(&rgba)) {
                    offered = Instant::now();
                }
            }
            let behind = backdrop(&bg, &mut kept);
            meter.time(2, || compositor.apply(&mut rgba, WIDTH as usize, HEIGHT as usize, &behind));
        } else if compositor.has_mask() {
            // A mask kept from before would show the wrong outline when a background comes back.
            compositor = Compositor::new();
            masker = None;
        }
        if in_rgba {
            // Not sent yet, so it is still this loop's to write.
            meter.time(3, || rgba_into(&rgba, &mut i420));
        }

        let mut vf = VideoFrame::new(VideoRotation::VideoRotation0, i420);
        vf.timestamp_us = started.elapsed().as_micros() as i64;
        source.capture_frame(&vf);
        tap.put(&vf.buffer);
        meter.sent += 1;
        // The encoder only reads the frame, so the preview can be made from it meanwhile.
        if previews.due(&preview) {
            let frame = meter.time(4, || preview_frame(&vf.buffer, preview.id, &mut frames));
            preview.put(frame);
        }
    }
    Ok(())
}

/// RGBA of `dst`'s size into it, as I420 (BT.601, limited range), as encoders expect.
fn rgba_into(rgba: &[u8], dst: &mut I420Buffer) {
    let (w, h) = (dst.width(), dst.height());
    let (sy, su, sv) = dst.strides();
    let (y, u, v) = dst.data_mut();
    // libyuv's ABGR is R, G, B, A in memory.
    yuv_helper::abgr_to_i420(rgba, w * 4, y, sy, u, su, v, sv, w as i32, h as i32);
}

fn i420_to_rgba(src: &I420Buffer, rgba: &mut Vec<u8>) {
    let (w, h) = (src.width(), src.height());
    rgba.resize((w * h * 4) as usize, 0);
    let (sy, su, sv) = src.strides();
    let (y, u, v) = src.data();
    yuv_helper::i420_to_abgr(y, sy, u, su, v, sv, rgba, w * 4, w as i32, h as i32);
}

/// Your own view, as stream `id` of the window, which draws it mirrored as a mirror is.
fn preview_frame(src: &I420Buffer, id: u64, frames: &mut video::Scratch) -> SurfaceFrame {
    frames.of_i420(id, src).mirrored(true)
}

/// A still of a background, for the picker. Yours is read from disk and shrunk to the size of a
/// thumbnail, which takes a moment for a big photo, so ask for it off the UI thread; it would
/// otherwise also sit in the GPU's memory at its full size.
pub fn thumbnail(bg: &Background) -> Option<Arc<gpui::Image>> {
    let bytes = match bg {
        Background::Builtin { name } => BUILTIN.iter().find(|b| b.0 == name)?.2.to_vec(),
        Background::Image { path } => {
            let img = image::load_from_memory(&std::fs::read(path).ok()?).ok()?;
            let small = img.resize_to_fill(256, 144, image::imageops::FilterType::Triangle).to_rgb8();
            let mut out = Vec::new();
            small.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg).ok()?;
            out
        }
        _ => return None,
    };
    let fmt = if bytes.starts_with(&[0x89, b'P']) { gpui::ImageFormat::Png } else { gpui::ImageFormat::Jpeg };
    Some(Arc::new(gpui::Image::from_bytes(fmt, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_to_i420(rgba: &[u8], w: u32, h: u32) -> I420Buffer {
        let mut buf = I420Buffer::new(w, h);
        rgba_into(rgba, &mut buf);
        buf
    }

    #[test]
    fn grey_converts_to_grey() {
        let rgba = vec![128u8; 4 * 2 * 4];
        let buf = rgba_to_i420(&rgba, 4, 2);
        let (y, u, v) = buf.data();
        assert!(y.iter().all(|&p| (125..=127).contains(&p)), "{y:?}");
        assert!(u.iter().chain(v).all(|&p| p == 128));
    }

    #[test]
    fn every_builtin_background_decodes() {
        for (name, _, _) in BUILTIN {
            assert!(picture(&Background::Builtin { name: name.into() }, 64, 36).is_some_and(|p| p.len() == 64 * 36 * 4), "{name}");
        }
    }

    #[test]
    fn a_picture_of_yours_is_shrunk_for_its_thumbnail() {
        let path = std::env::temp_dir().join(format!("ciranda-bg-{}.png", std::process::id()));
        image::RgbImage::from_pixel(1920, 1080, image::Rgb([40, 90, 160])).save(&path).unwrap();
        let thumb = thumbnail(&Background::Image { path: path.to_string_lossy().into() }).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(thumb.format, gpui::ImageFormat::Jpeg);
        let small = image::load_from_memory(&thumb.bytes).unwrap();
        assert_eq!((small.width(), small.height()), (256, 144));
        assert!(thumbnail(&Background::Image { path: path.to_string_lossy().into() }).is_none());
    }

    fn mode(format: FrameFormat, w: u32, h: u32, fps: u32) -> CameraFormat {
        CameraFormat::new(nokhwa::utils::Resolution::new(w, h), format, fps)
    }

    #[test]
    fn the_smallest_full_rate_mode_that_covers_the_frame_wins() {
        // What a cheap USB camera lists: nothing at 640 × 360, 25 and 30 fps everywhere. 720p is
        // the frame's shape, so the whole picture is sent rather than 480p's middle.
        let mut modes = Vec::new();
        for format in [FrameFormat::MJPEG, FrameFormat::NV12] {
            for (w, h) in [(640, 320), (640, 480), (1280, 720), (1920, 1080)] {
                for fps in [25, 30] {
                    modes.push(mode(format, w, h, fps));
                }
            }
        }
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::NV12, 1280, 720, 30)));
        // The shape is worth a JPEG decode...
        let modes = [mode(FrameFormat::NV12, 640, 480, 30), mode(FrameFormat::MJPEG, 1280, 720, 30)];
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::MJPEG, 1280, 720, 30)));
        // ...but not a 1080p one: then 480p's middle it is.
        let modes = [mode(FrameFormat::NV12, 640, 480, 30), mode(FrameFormat::MJPEG, 1920, 1080, 30)];
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::NV12, 640, 480, 30)));
        // The frame rate counts before the size: 720p at 30 beats 480p at 15.
        let modes = [mode(FrameFormat::YUYV, 640, 480, 15), mode(FrameFormat::MJPEG, 1280, 720, 30)];
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::MJPEG, 1280, 720, 30)));
        // Faster than sent buys nothing, so the smaller picture wins.
        let modes = [mode(FrameFormat::MJPEG, 1280, 720, 60), mode(FrameFormat::MJPEG, 640, 360, 30)];
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::MJPEG, 640, 360, 30)));
        // Nothing big enough: the biggest there is.
        let modes = [mode(FrameFormat::MJPEG, 320, 240, 30), mode(FrameFormat::MJPEG, 424, 240, 30)];
        assert_eq!(best_format(&modes), Some(mode(FrameFormat::MJPEG, 424, 240, 30)));
        assert_eq!(best_format(&[]), None);
    }

    #[test]
    fn frames_are_cropped_to_the_middle_in_16_by_9() {
        assert_eq!(crop_rect(640, 480), (0, 60, 640, 360));
        assert_eq!(crop_rect(1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(crop_rect(1280, 1024), (0, 152, 1280, 720));
        assert_eq!(crop_rect(1000, 360), (180, 0, 640, 360));
    }

    #[test]
    fn a_4_by_3_frame_keeps_its_middle_rows() {
        // NV12 whose every row is lit by its own number: the frame sent starts 60 rows down.
        let (w, h) = (640u32, 480u32);
        let mut nv12: Vec<u8> = (0..h).flat_map(|y| std::iter::repeat_n(y as u8, w as usize)).collect();
        nv12.resize(Packed::Nv12.size(w, h), 128);
        let out = Converter::default().convert(&frame(w, h, &nv12, FrameFormat::NV12)).unwrap();
        assert_eq!((out.width(), out.height()), (WIDTH, HEIGHT));
        let (y, _, _) = out.data();
        assert_eq!(y[0], 60);
        assert_eq!(y[(HEIGHT - 1) as usize * out.strides().0 as usize], (60 + HEIGHT - 1) as u8);
    }

    fn frame(w: u32, h: u32, data: &[u8], format: FrameFormat) -> nokhwa::Buffer {
        nokhwa::Buffer::new(nokhwa::utils::Resolution::new(w, h), data, format)
    }

    #[test]
    fn every_format_is_cropped_and_scaled_with_its_colour() {
        let (w, h) = (1280u32, 960u32);
        let colour = [200u8, 120, 40];
        let i420 = rgba_to_i420(&[colour[0], colour[1], colour[2], 255].repeat((w * h) as usize), w, h);
        let (y, u, v) = (i420.data().0[0], i420.data().1[0], i420.data().2[0]);
        let mut nv12 = vec![y; (w * h) as usize];
        nv12.extend([u, v].repeat((w * h / 4) as usize));
        let rgb = colour.repeat((w * h) as usize);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95).encode(&rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
        let frames = [
            (FrameFormat::NV12, nv12),
            (FrameFormat::YUYV, [y, u, y, v].repeat((w * h / 2) as usize)),
            (FrameFormat::RAWRGB, rgb.clone()),
            (FrameFormat::RAWBGR, [colour[2], colour[1], colour[0]].repeat((w * h) as usize)),
            (FrameFormat::MJPEG, jpeg),
        ];
        let mut converter = Converter::default();
        for (format, data) in frames {
            // Twice, so the second runs on kept buffers.
            for _ in 0..2 {
                let out = converter.convert(&frame(w, h, &data, format)).unwrap();
                assert_eq!((out.width(), out.height()), (WIDTH, HEIGHT), "{format:?}");
                let mut px = Vec::new();
                i420_to_rgba(&out, &mut px);
                let p = &px[(WIDTH * 100 + 300) as usize * 4..][..4];
                let near = p.iter().zip(colour).all(|(a, b)| a.abs_diff(b) <= 4) && p[3] == 255;
                assert!(near, "{format:?}: {p:?}");
            }
        }
        let short = frame(w, h, &[0; 100], FrameFormat::NV12);
        assert!(converter.convert(&short).is_err());
    }

    #[test]
    fn the_preview_is_the_frame_sent_drawn_mirrored() {
        // White on the left of the frame sent: the preview holds it as sent, for the GPU to flip.
        let rgba: Vec<u8> = (0..WIDTH * HEIGHT).flat_map(|i| if i % WIDTH < WIDTH / 2 { [255; 4] } else { [0, 0, 0, 255] }).collect();
        let sent = rgba_to_i420(&rgba, WIDTH, HEIGHT);
        let frame = preview_frame(&sent, 7, &mut video::Scratch::default());
        assert!(frame.is_mirrored());
        assert_eq!((frame.id(), frame.width(), frame.height()), (7, WIDTH, HEIGHT));
        let (y, stride) = frame.plane(0);
        let at = |x: usize| y[stride * 10 + x];
        assert!(at(10) > 225 && at(WIDTH as usize - 10) < 30, "{} {}", at(10), at(WIDTH as usize - 10));
    }

    #[test]
    fn a_picture_that_is_gone_blurs_the_room_until_picked_again() {
        let path = std::env::temp_dir().join(format!("ciranda-lost-picture-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let bg = Arc::new(Background::Image { path: path.to_string_lossy().to_string() });
        let mut kept = None;
        assert!(matches!(backdrop(&bg, &mut kept), Backdrop::Blur(LOST_PICTURE_BLUR)));
        image::RgbaImage::from_pixel(32, 18, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
        // Not looked for on every frame...
        assert!(matches!(backdrop(&bg, &mut kept), Backdrop::Blur(LOST_PICTURE_BLUR)));
        // ...but a new pick of the same file is.
        let again = Arc::new((*bg).clone());
        assert!(matches!(backdrop(&again, &mut kept), Backdrop::Image(p) if p.len() == (WIDTH * HEIGHT * 4) as usize));
        // Read once, it stays though the file goes.
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(backdrop(&bg, &mut kept), Backdrop::Image(_)));
        assert!(matches!(backdrop(&Arc::new(Background::Blur { strength: 99 }), &mut kept), Backdrop::Blur(30)));
    }

    #[test]
    fn a_camera_gone_quiet_is_given_up_on() {
        let reader = |rx| Reader { frames: Some(rx), worker: None };
        // Nothing comes: an error once the limit passes, not a wait for ever.
        let (tx, rx) = sync_channel::<Read>(1);
        let started = Instant::now();
        assert!(reader(rx).next(Duration::from_millis(300), || false).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        // Stopped meanwhile: no error, just the end.
        let (_tx2, rx) = sync_channel::<Read>(1);
        assert!(matches!(reader(rx).next(Duration::from_secs(5), || true), Ok(None)));
        // The reading thread gone: an error at once.
        drop(tx);
        let (tx, rx) = sync_channel::<Read>(1);
        drop(tx);
        assert!(reader(rx).next(Duration::from_secs(5), || false).is_err());
        // A frame on time is handed over.
        let (tx, rx) = sync_channel::<Read>(1);
        tx.send(Read::Opened("cam".into())).unwrap();
        assert!(matches!(reader(rx).next(Duration::from_secs(5), || false), Ok(Some(Read::Opened(n))) if n == "cam"));
    }

    /// Frames at `fps` with a few milliseconds of jitter, through a pacer at `FPS`, for 10 s.
    fn paced(fps: f64) -> u32 {
        let mut pacer = Pacer::new(FPS);
        (0..(fps * 10.) as u32)
            .filter(|&i| {
                let jitter = [0., 4., -3., 6., -5., 2.][i as usize % 6] / 1000.;
                pacer.admit(Duration::from_secs_f64((i as f64 / fps + jitter).max(0.)))
            })
            .count() as u32
    }

    #[test]
    fn the_pacer_keeps_every_frame_up_to_its_rate_and_halves_double() {
        assert_eq!(paced(30.), 300);
        assert_eq!(paced(16.7), 167);
        assert!((295..=305).contains(&paced(60.)), "{}", paced(60.));
    }
}
