//! The sound devices: finding them, and the thread that opens, watches and reopens the
//! speakers' and the microphone's streams.

use super::downmix::Downmix;
use super::mixer::Mixer;
use super::resample::Resampler;
use super::{Mic, Near, RATE};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

/// The audio host, made once: PulseAudio's connects to the server, and devices are looked up
/// every second while a chosen one is missing. Let go after something fails, so a server that
/// restarted is connected to again.
static HOST: Mutex<Option<cpal::Host>> = parking_lot::const_mutex(None);

pub(crate) fn with_host<T>(f: impl FnOnce(&cpal::Host) -> T) -> T {
    let mut host = HOST.lock();
    f(host.get_or_insert_with(cpal::default_host))
}

fn forget_host() {
    *HOST.lock() = None;
}

pub fn input_devices() -> Vec<DeviceInfo> {
    let devices = with_host(|h| h.input_devices().map(|d| d.collect::<Vec<_>>()));
    list(devices).into_iter().filter(|d| !not_a_microphone(&d.id)).collect()
}

pub fn output_devices() -> Vec<DeviceInfo> {
    list(with_host(|h| h.output_devices().map(|d| d.collect::<Vec<_>>())))
}

/// Inputs that are not microphones: PulseAudio's monitor of each output, and on macOS the device a
/// share's sound is taken through while it runs.
fn not_a_microphone(id: &str) -> bool {
    id.ends_with(".monitor") || id.contains(super::super::loopback::TAP_DEVICE)
}

fn list(devices: Result<Vec<cpal::Device>, cpal::Error>) -> Vec<DeviceInfo> {
    match devices {
        Ok(d) => d.iter().filter_map(info).collect(),
        Err(e) => {
            log::warn!("audio devices: {e}");
            forget_host();
            Vec::new()
        }
    }
}

fn info(d: &cpal::Device) -> Option<DeviceInfo> {
    Some(DeviceInfo { id: d.id().ok()?.to_string(), name: d.description().ok()?.name().to_string() })
}

fn present(id: &str) -> bool {
    id.parse::<cpal::DeviceId>().is_ok_and(|id| with_host(|h| h.device_by_id(&id).is_some()))
}

fn find(id: &str, input: bool) -> Option<cpal::Device> {
    with_host(|host| {
        if !id.is_empty()
            && let Ok(parsed) = id.parse::<cpal::DeviceId>()
            && let Some(d) = host.device_by_id(&parsed)
        {
            return Some(d);
        }
        // The saved device is gone (unplugged): use the default, without forgetting the choice.
        if input { host.default_input_device() } else { host.default_output_device() }
    })
}

/// Commands for the audio thread, which owns the device streams.
pub(super) enum Command {
    Output(String),
    Input(Option<String>),
    /// The capture's device went away, or it was Windows' default and the default changed.
    InputLost,
    /// The same for the speakers.
    OutputLost,
    /// Something to play while the speakers are closed for the quiet.
    Resume,
}

/// The microphone changed under a capture without anyone choosing it: unplugged, Windows' default
/// moved to another, or the chosen one came back.
#[derive(Clone, Debug)]
pub struct MicSwitch {
    /// The one captured before; `None` when there never was one.
    pub from: Option<DeviceInfo>,
    /// `None` when no microphone is left.
    pub to: Option<DeviceInfo>,
}

type Channel<T> = (async_channel::Sender<T>, async_channel::Receiver<T>);

static MIC_SWITCHES: LazyLock<Channel<MicSwitch>> = LazyLock::new(async_channel::unbounded);

/// Every microphone switch nobody chose, as it happens.
pub fn mic_switches() -> async_channel::Receiver<MicSwitch> {
    MIC_SWITCHES.1.clone()
}

/// Which microphone the capture is on, to tell a switch from a reopen of the same one.
#[derive(Default)]
struct Using {
    /// The last one that opened, kept while none will.
    device: Option<DeviceInfo>,
    missing: bool,
}

impl Using {
    /// Notes what a capture opened on (`None`: nothing would), telling the interface when it
    /// changed and nobody asked.
    fn opened(&mut self, now: Option<DeviceInfo>, asked: bool) {
        let changed = match &now {
            Some(d) => self.missing || self.device.as_ref().is_none_or(|u| u.id != d.id),
            None => !self.missing,
        };
        if changed && !asked {
            let _ = MIC_SWITCHES.0.try_send(MicSwitch { from: self.device.clone(), to: now.clone() });
        }
        self.missing = now.is_none();
        if now.is_some() {
            self.device = now;
        }
    }
}

/// A capture that delivers nothing for this long is taken for dead and opened again: the device
/// was unplugged, went to sleep, or a headset switched mode. Nothing else would notice, since the
/// publisher fills the gap with silence.
const CAPTURE_STALL: Duration = Duration::from_secs(3);
/// How often a microphone that would not open is tried again, for one plugged back in.
const CAPTURE_RETRY: Duration = Duration::from_secs(10);
/// Nothing to play for this long and the speakers are closed, so an idle Ciranda doesn't keep the
/// sound device (and the processor) awake mixing silence. The next sound opens them again.
const SPEAKERS_IDLE: Duration = Duration::from_secs(30);

pub(super) fn device_thread(rx: mpsc::Receiver<Command>, tx: mpsc::Sender<Command>, mixer: Arc<Mixer>, mic: Arc<Mic>, near: Near) {
    let mut output: Option<cpal::Stream> = None;
    let mut input: Option<cpal::Stream> = None;
    // The microphone wanted, while one is; and the frame count last seen, and when it moved.
    let mut wanted: Option<String> = None;
    let mut seen = (0, Instant::now());
    let mut using = Using::default();
    let mut speakers = Speakers { wanted: String::new(), on: None, tried: Instant::now() };
    let idle_frames = SPEAKERS_IDLE.as_secs() as usize * RATE as usize;
    // Closed before opening again: some devices take one capture at a time.
    let reopen = |input: &mut Option<cpal::Stream>, wanted: Option<&str>, using: &mut Using, asked: bool| {
        drop(input.take());
        let opened = open_capture(wanted, &mic, &near, &tx);
        if wanted.is_some() {
            using.opened(opened.as_ref().map(|(_, d)| d.clone()), asked);
        }
        *input = opened.map(|(s, _)| s);
        (mic.frames.load(Ordering::Relaxed), Instant::now())
    };
    loop {
        let command = rx.recv_timeout(Duration::from_secs(1));
        mixer.collect();
        // No callback is running without an output stream: nothing would apply the mixer's
        // changes. Closed for the quiet, though, what was just added is what opens them again.
        let parked = mixer.parked.load(Ordering::Acquire);
        if output.is_none() && !parked {
            mixer.idle();
        }
        match command {
            Ok(Command::Output(id)) => {
                speakers.wanted = id;
                speakers.open(&mut output, &mixer, &tx);
            }
            Ok(Command::OutputLost) => {
                log::warn!("the speakers went away; opening them again");
                speakers.open(&mut output, &mixer, &tx);
            }
            Ok(Command::Resume) => {
                if parked && output.is_none() {
                    speakers.open(&mut output, &mixer, &tx);
                }
            }
            Ok(Command::Input(id)) => {
                wanted = id;
                seen = reopen(&mut input, wanted.as_deref(), &mut using, true);
            }
            Ok(Command::InputLost) => {
                if input.is_some() {
                    seen = reopen(&mut input, wanted.as_deref(), &mut using, false);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Speakers that would not open are tried again now and then; the chosen ones,
                // when they come back after playing on Windows' default meanwhile.
                let back = !speakers.wanted.is_empty()
                    && output.is_some()
                    && speakers.on.as_deref().is_some_and(|on| on != speakers.wanted)
                    && present(&speakers.wanted);
                if back || (output.is_none() && !parked && speakers.tried.elapsed() >= CAPTURE_RETRY) {
                    speakers.open(&mut output, &mixer, &tx);
                } else if output.is_some() && mixer.quiet.load(Ordering::Relaxed) >= idle_frames {
                    // Said first, so a sound that comes as they close asks for them back; and
                    // one that slipped in before is looked for once they are closed.
                    mixer.parked.store(true, Ordering::Release);
                    drop(output.take());
                    log::debug!("nothing to play for {}s: the speakers are closed until there is", SPEAKERS_IDLE.as_secs());
                    if mixer.pending() {
                        speakers.open(&mut output, &mixer, &tx);
                    }
                }
                let Some(w) = wanted.as_deref() else { continue };
                // On Windows' default because the chosen one was gone: back to it once it's in.
                if !w.is_empty() && input.is_some() && using.device.as_ref().is_some_and(|d| d.id != w) && present(w) {
                    seen = reopen(&mut input, Some(w), &mut using, false);
                    continue;
                }
                let frames = mic.frames.load(Ordering::Relaxed);
                if frames != seen.0 {
                    seen = (frames, Instant::now());
                    continue;
                }
                if seen.1.elapsed() >= if input.is_some() { CAPTURE_STALL } else { CAPTURE_RETRY } {
                    if input.is_some() {
                        log::warn!("the microphone stopped delivering sound; opening it again");
                    }
                    seen = reopen(&mut input, Some(w), &mut using, false);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop((output, input));
}

/// The speakers asked for (empty for Windows' default), the ones playing, and when they were
/// last opened.
struct Speakers {
    wanted: String,
    on: Option<String>,
    tried: Instant,
}

impl Speakers {
    fn open(&mut self, output: &mut Option<cpal::Stream>, mixer: &Arc<Mixer>, lost: &mpsc::Sender<Command>) {
        drop(output.take());
        self.tried = Instant::now();
        mixer.quiet.store(0, Ordering::Relaxed);
        mixer.parked.store(false, Ordering::Release);
        match open_output(&self.wanted, mixer.clone(), lost.clone()) {
            Ok((stream, device)) => {
                *output = Some(stream);
                self.on = Some(device.id);
            }
            Err(e) => {
                log::warn!("speakers did not open: {e}");
                self.on = None;
                forget_host();
            }
        }
    }
}

/// Opens the capture for `id`, with the device it landed on; none for `None`, or for a
/// microphone that will not open.
fn open_capture(id: Option<&str>, mic: &Arc<Mic>, near: &Near, tx: &mpsc::Sender<Command>) -> Option<(cpal::Stream, DeviceInfo)> {
    mic.capturing.store(false, Ordering::Relaxed);
    near.0.lock().clear();
    match open_input(id?, near.clone(), mic.clone(), tx.clone()) {
        Ok(s) => {
            mic.capturing.store(true, Ordering::Relaxed);
            Some(s)
        }
        Err(e) => {
            log::warn!("microphone did not open: {e}");
            forget_host();
            None
        }
    }
}

/// `build::<T>(args)?` for the Rust type of whichever sample format `format` is, or `unknown`
/// for one cpal added since: the stream's callback is compiled for each.
macro_rules! for_each_format {
    ($format:expr, $build:ident($($arg:expr),*), $other:ident => $unknown:expr) => {
        match $format {
            cpal::SampleFormat::F32 => $build::<f32>($($arg),*)?,
            cpal::SampleFormat::F64 => $build::<f64>($($arg),*)?,
            cpal::SampleFormat::I8 => $build::<i8>($($arg),*)?,
            cpal::SampleFormat::I16 => $build::<i16>($($arg),*)?,
            cpal::SampleFormat::I24 => $build::<cpal::I24>($($arg),*)?,
            cpal::SampleFormat::I32 => $build::<i32>($($arg),*)?,
            cpal::SampleFormat::I64 => $build::<i64>($($arg),*)?,
            cpal::SampleFormat::U8 => $build::<u8>($($arg),*)?,
            cpal::SampleFormat::U16 => $build::<u16>($($arg),*)?,
            cpal::SampleFormat::U24 => $build::<cpal::U24>($($arg),*)?,
            cpal::SampleFormat::U32 => $build::<u32>($($arg),*)?,
            cpal::SampleFormat::U64 => $build::<u64>($($arg),*)?,
            $other => $unknown,
        }
    };
}

/// An input stream in whatever sample format the device gives (cpal's defaults prefer the
/// device's own, often 32- or 24-bit integers), handed over as f32. The copy is kept between
/// callbacks, so after the first few it allocates nothing.
pub(crate) fn build_input(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    take: impl FnMut(&[f32]) + Send + 'static,
    err: impl FnMut(cpal::Error) + Send + 'static,
) -> anyhow::Result<cpal::Stream> {
    fn build<T: SizedSample>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        mut take: impl FnMut(&[f32]) + Send + 'static,
        err: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        f32: FromSample<T>,
    {
        let mut tmp: Vec<f32> = Vec::with_capacity(16_384);
        let data = move |i: &[T], _: &cpal::InputCallbackInfo| {
            tmp.clear();
            tmp.extend(i.iter().map(|&s| f32::from_sample(s)));
            take(&tmp);
        };
        device.build_input_stream::<T, _, _>(config, data, err, None)
    }
    let c = stream_config(device, config, 10);
    Ok(for_each_format!(config.sample_format(), build(device, c, take, err), other => anyhow::bail!("the device gives {other:?} samples")))
}

/// The device's own config, with a buffer of `ms` where the host would otherwise choose a long
/// one: PulseAudio's default is some two seconds, playing and recording alike, which no call
/// (nor the echo canceller, which looks half a second back) could live with.
fn stream_config(device: &cpal::Device, config: &cpal::SupportedStreamConfig, ms: u32) -> cpal::StreamConfig {
    let c = config.config();
    #[cfg(target_os = "linux")]
    if device.id().is_ok_and(|id| id.host() == cpal::HostId::PulseAudio) {
        let mut frames = (c.sample_rate * ms / 1000).max(1);
        if let cpal::SupportedBufferSize::Range { min, max } = *config.buffer_size() {
            frames = frames.clamp(min, max.max(min));
        }
        return cpal::StreamConfig { buffer_size: cpal::BufferSize::Fixed(frames), ..c };
    }
    let _ = (device, ms);
    c
}

/// The output's counterpart of `build_input`: `fill` mixes in f32, converted to the device's
/// format on the way out.
fn build_output(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    fill: impl FnMut(&mut [f32]) + Send + 'static,
    err: impl FnMut(cpal::Error) + Send + 'static,
) -> anyhow::Result<cpal::Stream> {
    fn build<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        mut fill: impl FnMut(&mut [f32]) + Send + 'static,
        err: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::Error> {
        let mut tmp: Vec<f32> = Vec::with_capacity(16_384);
        let data = move |o: &mut [T], _: &cpal::OutputCallbackInfo| {
            tmp.resize(o.len(), 0.);
            fill(&mut tmp);
            for (d, s) in o.iter_mut().zip(&tmp) {
                *d = T::from_sample(s.clamp(-1., 1.));
            }
        };
        device.build_output_stream::<T, _, _>(config, data, err, None)
    }
    let c = stream_config(device, config, 20);
    Ok(for_each_format!(config.sample_format(), build(device, c, fill, err), other => anyhow::bail!("the speakers want {other:?} samples")))
}

fn open_output(id: &str, mixer: Arc<Mixer>, lost: mpsc::Sender<Command>) -> anyhow::Result<(cpal::Stream, DeviceInfo)> {
    let device = find(id, false).ok_or_else(|| anyhow::anyhow!("no output device"))?;
    let playing = info(&device).ok_or_else(|| anyhow::anyhow!("the speakers have no name"))?;
    let config = device.default_output_config()?;
    let (rate, channels) = (config.sample_rate(), config.channels() as usize);
    let mut resampler = Resampler::new(RATE, rate, 2);
    // Kept between callbacks: after the first few they only reuse their capacity.
    let mut mixed = Vec::new();
    let mut res = Vec::new();
    let mut ready: VecDeque<f32> = VecDeque::new();
    let fill = move |out: &mut [f32]| {
        let channels = channels.max(1);
        let frames = out.len() / channels;
        // Mix in 48 kHz stereo blocks until the device's rate and size are covered.
        while ready.len() / 2 < frames {
            // At least a chunk: the resampler gives nothing back for less.
            let need = (((frames - ready.len() / 2) as f64 * RATE as f64 / rate as f64).ceil() as usize + 2).max(resampler.chunk());
            mixed.resize(need * 2, 0.);
            mixer.mix(&mut mixed);
            res.clear();
            resampler.process(&mixed, &mut res);
            ready.extend(res.iter().copied());
        }
        for f in out.chunks_exact_mut(channels) {
            let (l, r) = (ready.pop_front().unwrap_or(0.), ready.pop_front().unwrap_or(0.));
            match channels {
                1 => f[0] = 0.5 * (l + r),
                _ => {
                    f[0] = l;
                    f[1] = r;
                    for x in f.iter_mut().skip(2) {
                        *x = 0.;
                    }
                }
            }
        }
    };
    // Unplugged, or Windows' default moved: the stream stops for good, and nothing would be
    // heard again until it's opened anew.
    let err = move |e: cpal::Error| {
        warn_stream("speakers", &e);
        if gone(&e) {
            let _ = lost.send(Command::OutputLost);
        }
    };
    let stream = build_output(&device, &config, fill, err)?;
    stream.play()?;
    Ok((stream, playing))
}

/// A stream's error, logged; being refused real-time scheduling is no news worth a warning.
pub(crate) fn warn_stream(what: &str, e: &cpal::Error) {
    if e.kind() == cpal::ErrorKind::RealtimeDenied {
        log::debug!("{what}: {e}");
    } else {
        log::warn!("{what}: {e}");
    }
}

/// Whether a stream's error means its device is gone (or was the default, and moved), so the
/// stream will never deliver again.
pub(crate) fn gone(e: &cpal::Error) -> bool {
    matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::StreamInvalidated)
}

fn open_input(id: &str, near: Near, mic: Arc<Mic>, lost: mpsc::Sender<Command>) -> anyhow::Result<(cpal::Stream, DeviceInfo)> {
    let device = find(id, true).ok_or_else(|| anyhow::anyhow!("no microphone"))?;
    let using = info(&device).ok_or_else(|| anyhow::anyhow!("the microphone has no name"))?;
    let config = device.default_input_config()?;
    let (rate, channels) = (config.sample_rate(), config.channels() as usize);
    let mut resampler = Resampler::new(rate, RATE, 1);
    let mut downmix = Downmix::new(channels, rate);
    let mut mono = Vec::with_capacity(8192);
    let mut out = Vec::with_capacity(8192);
    let take = move |input: &[f32]| {
        mic.frames.fetch_add(1, Ordering::Relaxed);
        mono.clear();
        downmix.process(input, &mut mono);
        out.clear();
        resampler.process(&mono, &mut out);
        let (buf, cv) = &*near;
        let mut b = buf.lock();
        b.extend(out.iter().copied());
        let over = b.len().saturating_sub(RATE as usize / 2);
        b.drain(..over);
        cv.notify_one();
    };
    let err = move |e: cpal::Error| {
        warn_stream("microphone", &e);
        if gone(&e) {
            let _ = lost.send(Command::InputLost);
        }
    };
    let stream = build_input(&device, &config, take, err)?;
    stream.play()?;
    Ok((stream, using))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_microphone_switch_nobody_chose_is_told() {
        let dev = |id: &str| DeviceInfo { id: id.into(), name: id.to_uppercase() };
        let told = || std::iter::from_fn(|| MIC_SWITCHES.1.try_recv().ok()).collect::<Vec<_>>();
        told();
        let mut u = Using::default();
        u.opened(Some(dev("headset")), true);
        u.opened(Some(dev("laptop")), true);
        assert!(told().is_empty(), "choosing one, or joining a call, is no news");
        u.opened(Some(dev("laptop")), false);
        assert!(told().is_empty(), "the same one opened again");
        u.opened(Some(dev("headset")), false);
        let t = told();
        assert_eq!((t[0].from.as_ref().unwrap().id.as_str(), t[0].to.as_ref().unwrap().id.as_str()), ("laptop", "headset"));
        u.opened(None, false);
        u.opened(None, false);
        let t = told();
        assert_eq!(t.len(), 1, "gone is told once, not on every retry");
        assert!(t[0].to.is_none());
        u.opened(Some(dev("headset")), false);
        assert_eq!(told().len(), 1, "back after none is news, even the same one");
    }
}
