//! The sound of a call, done here rather than by WebRTC's device module, so each person can have
//! their own volume (to 350%), deafening silences voices but not the soundpad, and the echo
//! canceller hears exactly what the speakers play.
//!
//! The speakers play a mix of sources (each voice, a screen's audio, cues, soundpad clips). The
//! microphone goes through the audio processing module (echo cancellation, fed the mix as its
//! reference, and the classic noise suppression), then DeepFilterNet when it suppresses the noise
//! instead, then the input volume and the noise gate, then to whatever WebRTC source is
//! listening. Everything inside runs at 48 kHz.
//!
//! A gain, here and wherever it is set from, is the linear factor samples are multiplied by: 1 is
//! as it comes. Settings keep volumes in percent and loudness corrections in dB, and are turned
//! into gains by `gain_from_percent` and `gain_from_db`.
//!
//! The parts live in files of their own under `audio/`, named by path so that this file stays the
//! module's root wherever it is compiled from (the Android app compiles it as well).

#[path = "audio/cues.rs"]
mod cues;
#[path = "audio/decode.rs"]
pub mod decode;
#[path = "audio/devices.rs"]
mod devices;
#[path = "audio/downmix.rs"]
mod downmix;
#[path = "audio/mic.rs"]
mod mic;
#[path = "audio/mixer.rs"]
mod mixer;
#[path = "audio/resample.rs"]
mod resample;

pub use cues::{Cue, cue};
pub use decode::decode;
// For the share's sound on macOS and Linux, which takes it through cpal as the microphone is.
pub use devices::{DeviceInfo, MicSwitch, input_devices, mic_switches, output_devices};
#[allow(unused_imports)]
pub(crate) use devices::{build_input, gone, warn_stream, with_host};
pub use mixer::{Mixer, Source, SourceKind, play_shared};
pub use resample::Resampler;

use crate::core::settings::NoiseSuppressor;
use devices::{Command, device_thread};
use libwebrtc::audio_frame::AudioFrame;
use libwebrtc::audio_source::native::NativeAudioSource;
use mic::dsp_thread;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

/// The one rate everything inside runs at, the network's and the processing module's.
pub const RATE: u32 = 48_000;
/// 10 ms of mono audio: the unit WebRTC and the processing module work in.
pub const FRAME: usize = (RATE / 100) as usize;
/// The most a voice may queue before its oldest audio is dropped, so delay can't build up.
const MAX_VOICE_MS: usize = 160;
/// The highest gain a person's volume or the music can be given: 350%, as in the old client.
pub const MAX_GAIN: f32 = 3.5;

/// A volume setting in percent (100 is as it comes) as the gain the mix multiplies by.
pub fn gain_from_percent(percent: u32) -> f32 {
    percent as f32 / 100.
}

/// A level in decibels as a gain.
pub fn gain_from_db(db: f32) -> f32 {
    10f32.powf(db / 20.)
}

/// Samples as the devices and the mix have them (f32 in -1..1) and as WebRTC and the processing
/// module want them (16 bits). The two directions scale by 32767 and 32768, as they always have.
pub mod pcm {
    /// A sample as 16 bits, clipped to -1..1 first.
    #[inline]
    pub fn to_i16(s: f32) -> i16 {
        (s.clamp(-1., 1.) * 32767.) as i16
    }

    /// 16 bits as a sample in -1..1.
    #[inline]
    pub fn from_i16(s: i16) -> f32 {
        s as f32 / 32768.
    }
}

/// An f32 kept in an atomic, for values the audio thread reads every callback.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> AtomicF32 {
        AtomicF32(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
    /// Raises the value to `v` if it is higher; returns nothing.
    pub fn max(&self, v: f32) {
        let mut cur = self.0.load(Ordering::Relaxed);
        while f32::from_bits(cur) < v {
            match self.0.compare_exchange_weak(cur, v.to_bits(), Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(x) => cur = x,
            }
        }
    }
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// Hands interleaved 48 kHz samples (10 ms of them) to a WebRTC source, borrowed rather than
/// copied: this runs every 10 ms on the microphone's processing thread and the share's sound.
pub fn send_pcm(source: &NativeAudioSource, pcm: &[i16], channels: u32) {
    let channels = channels.max(1);
    let frame =
        AudioFrame { data: pcm.into(), sample_rate: RATE, num_channels: channels, samples_per_channel: pcm.len() as u32 / channels };
    let _ = futures::executor::block_on(source.capture_frame(&frame));
}

/// The noise suppressor the microphone goes through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Suppressor {
    Off,
    /// The processing module's own.
    Classic,
    /// DeepFilterNet (`deepfilter`), with the module's standing in until it is built, and for
    /// good if it fails.
    Neural,
}

impl Suppressor {
    /// As the settings have it: whether noise is suppressed, and by which.
    pub fn from_settings(on: bool, which: NoiseSuppressor) -> Suppressor {
        match (on, which) {
            (false, _) => Suppressor::Off,
            (true, NoiseSuppressor::Classic) => Suppressor::Classic,
            (true, NoiseSuppressor::Neural) => Suppressor::Neural,
        }
    }

    fn from_u8(v: u8) -> Suppressor {
        match v {
            0 => Suppressor::Off,
            1 => Suppressor::Classic,
            _ => Suppressor::Neural,
        }
    }
}

/// The microphone after processing: what the call publishes and what the meter shows.
pub struct Mic {
    /// The input volume as a gain, 0..2 (the setting's 0..200%).
    pub gain: AtomicF32,
    /// Gate threshold as RMS; 0 is off.
    pub gate: AtomicF32,
    pub muted: AtomicBool,
    pub echo_cancellation: AtomicBool,
    /// A `Suppressor`, read by the processing thread every frame.
    suppressor: AtomicU8,
    /// Speech brought to one level after the suppressor, so a quiet microphone is heard as well.
    pub auto_gain: AtomicBool,
    /// Loudest 10 ms since last read, after the input volume and the automatic gain, before the
    /// gate.
    pub level: AtomicF32,
    /// Whether the gate let the last frame through.
    pub open: AtomicBool,
    /// Whether a capture stream is open. While none is (muted, or no device), the publisher still
    /// gets silence every 10 ms, so the people listening don't take the stream for stalled.
    capturing: AtomicBool,
    /// Capture callbacks so far: the audio thread watches it for a microphone that stopped.
    frames: AtomicU64,
    /// Where processed 10 ms frames go: the voice publisher, when there is one.
    sink: Mutex<Option<MicSink>>,
    /// Whether `sink` holds one, read without its lock.
    has_sink: AtomicBool,
    users: AtomicU64,
}

impl Mic {
    pub fn suppressor(&self) -> Suppressor {
        Suppressor::from_u8(self.suppressor.load(Ordering::Relaxed))
    }

    pub fn set_suppressor(&self, s: Suppressor) {
        self.suppressor.store(s as u8, Ordering::Relaxed);
    }
}

/// Raw microphone audio at 48 kHz on its way to the processing thread, which waits on the condvar.
type Near = Arc<(Mutex<VecDeque<f32>>, Condvar)>;

/// Takes each processed 10 ms of microphone audio.
pub type MicSink = Box<dyn FnMut(&[i16]) + Send>;

pub struct Audio {
    pub mixer: Arc<Mixer>,
    pub mic: Arc<Mic>,
    commands: mpsc::Sender<Command>,
    input_id: Mutex<String>,
    near: Near,
}

static AUDIO: OnceLock<Audio> = OnceLock::new();

/// The one audio engine, started the first time it is needed.
pub fn audio() -> &'static Audio {
    AUDIO.get_or_init(Audio::start)
}

impl Audio {
    fn start() -> Audio {
        let mixer = Mixer::new();
        let mic = Arc::new(Mic {
            gain: AtomicF32::new(1.),
            gate: AtomicF32::new(0.),
            muted: AtomicBool::new(false),
            echo_cancellation: AtomicBool::new(true),
            suppressor: AtomicU8::new(Suppressor::Neural as u8),
            auto_gain: AtomicBool::new(true),
            level: AtomicF32::default(),
            open: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            sink: Mutex::new(None),
            has_sink: AtomicBool::new(false),
            users: AtomicU64::new(0),
        });
        let near: Near = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let _ = mixer.wake.set(tx.clone());
        // Without either thread there is no sound at all, and nothing to do about it but say so.
        {
            let (mixer, mic, near, tx) = (mixer.clone(), mic.clone(), near.clone(), tx.clone());
            let spawned = std::thread::Builder::new().name("ciranda-audio".into()).spawn(move || device_thread(rx, tx, mixer, mic, near));
            if let Err(e) = spawned {
                log::error!("no thread for the sound devices: {e}");
            }
        }
        {
            let (mixer, mic, near) = (mixer.clone(), mic.clone(), near.clone());
            let spawned = std::thread::Builder::new().name("ciranda-mic".into()).spawn(move || dsp_thread(mixer, mic, near));
            if let Err(e) = spawned {
                log::error!("no thread for the microphone: {e}");
            }
        }
        let _ = tx.send(Command::Output(String::new()));
        Audio { mixer, mic, commands: tx, input_id: Mutex::new(String::new()), near }
    }

    pub fn set_output(&self, id: &str) {
        let _ = self.commands.send(Command::Output(id.to_string()));
    }

    /// Reopens the capture only when the device actually changes.
    pub fn set_input(&self, id: &str) {
        {
            let mut current = self.input_id.lock();
            if *current == id {
                return;
            }
            *current = id.to_string();
        }
        if self.mic.users.load(Ordering::Relaxed) > 0 {
            let _ = self.commands.send(Command::Input(Some(id.to_string())));
        }
    }

    /// Opens the microphone for as long as the returned guard lives (a call, the settings meter).
    pub fn acquire_mic(&'static self) -> MicGuard {
        if self.mic.users.fetch_add(1, Ordering::Relaxed) == 0 {
            let _ = self.commands.send(Command::Input(Some(self.input_id.lock().clone())));
        }
        MicGuard(self)
    }

    /// Where processed microphone frames go (10 ms, mono, 48 kHz).
    pub fn set_mic_sink(&self, sink: Option<MicSink>) {
        let some = sink.is_some();
        *self.mic.sink.lock() = sink;
        self.mic.has_sink.store(some, Ordering::Release);
        // Under the lock the processing thread checks before it waits, so it can't miss this.
        let (buf, cv) = &*self.near;
        let _held = buf.lock();
        cv.notify_all();
    }
}

pub struct MicGuard(&'static Audio);

impl Drop for MicGuard {
    fn drop(&mut self) {
        if self.0.mic.users.fetch_sub(1, Ordering::Relaxed) == 1 {
            let _ = self.0.commands.send(Command::Input(None));
        }
    }
}
