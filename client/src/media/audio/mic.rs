//! The microphone's processing thread: echo cancellation, noise suppression, the input volume,
//! the automatic gain and the noise gate, every 10 ms on the way to the publisher.

use super::super::deepfilter::{self, DeepFilter};
use super::mixer::Mixer;
use super::pcm::{from_i16, to_i16};
use super::{FRAME, Mic, Near, RATE, Suppressor};
use libwebrtc::native::apm::AudioProcessingModule;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// The processing thread is on the microphone's way to everyone, every 10 ms, so it asks to be
/// scheduled as audio work is: Windows' multimedia class ("Pro Audio"), macOS's user-interactive
/// class. Linux has nothing an unprivileged process can ask for beyond what the audio server
/// already does for its own threads.
fn raise_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{AVRT_PRIORITY_HIGH, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority};
        let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut index = 0u32;
        // SAFETY: a NUL-terminated name and a valid out pointer; the thread keeps the class for
        // its whole life, so the handle is never reverted.
        unsafe {
            let handle = AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index);
            if handle.is_null() {
                log::debug!("the microphone thread stays at normal priority");
            } else {
                AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
        // SAFETY: changes only the calling thread's own class.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    }
}

/// The most DeepFilterNet takes off the noise, in dB. Taken all the way down, the room vanishes
/// between words and comes back under them, which people hear as cuts and a metallic hiss.
const NEURAL_LIMIT_DB: f32 = 30.;

// DeepFilterNet takes the processing module's frames as they come, at the rate it was trained at.
const _: () = assert!(FRAME == deepfilter::HOP && deepfilter::SR == RATE as usize);

/// DeepFilterNet on the processing thread. Building it would stall the microphone, so that
/// happens on a thread of its own the first time it is wanted, with the processing module's
/// suppressor standing in until it is ready, and for good if it fails.
enum Neural {
    Idle,
    Loading(mpsc::Receiver<anyhow::Result<DeepFilter>>),
    Ready(Box<DeepFilter>),
    Failed,
}

impl Neural {
    /// The filter once it is built; the first call starts building it.
    fn get(&mut self) -> Option<&mut DeepFilter> {
        if let Neural::Idle = self {
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new().name("ciranda-deepfilter".into()).spawn(move || {
                let started = Instant::now();
                let loaded = DeepFilter::load().map(|mut df| {
                    df.set_attenuation_limit(NEURAL_LIMIT_DB);
                    df
                });
                log::info!("noise suppression: DeepFilterNet built in {} ms", started.elapsed().as_millis());
                let _ = tx.send(loaded);
            });
            *self = match spawned {
                Ok(_) => Neural::Loading(rx),
                Err(e) => {
                    log::error!("noise suppression: no thread to build DeepFilterNet on, using the processing module's: {e}");
                    Neural::Failed
                }
            };
        }
        if let Neural::Loading(rx) = self {
            match rx.try_recv() {
                Ok(Ok(df)) => *self = Neural::Ready(Box::new(df)),
                Ok(Err(e)) => {
                    log::warn!("noise suppression: DeepFilterNet failed to load, using the processing module's: {e:#}");
                    *self = Neural::Failed;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => *self = Neural::Failed,
            }
        }
        match self {
            Neural::Ready(df) => Some(df),
            _ => None,
        }
    }
}

/// Turns raw microphone audio into what the call sends: echo cancelled against the mix, noise
/// suppressed, at the input volume, evened out, gated.
pub(super) fn dsp_thread(mixer: Arc<Mixer>, mic: Arc<Mic>, near: Near) {
    raise_priority();
    // Made again when echo cancellation or the suppressor it runs itself changes.
    let mut apm: Option<(bool, Suppressor, AudioProcessingModule)> = None;
    // A module of its own, after DeepFilterNet: in the first one it would raise the noise the
    // network then has to take out, and hold its gain down for noise that never gets sent.
    let mut agc: Option<AudioProcessingModule> = None;
    let mut neural = Neural::Idle;
    // Whether the last frame went through it: one that comes back to it after a pause or the
    // other suppressor starts from silence, not from what it heard back then.
    let mut was_neural = false;
    let mut frame = vec![0f32; FRAME];
    let mut clean = vec![0f32; FRAME];
    let mut pcm = vec![0i16; FRAME];
    let mut far = vec![0i16; FRAME];
    // The speakers' mix, taken from the mixer whole and worked through here, so the output
    // callback never waits on the echo canceller for its lock.
    let mut far_in: VecDeque<f32> = VecDeque::new();
    let mut far_pending: VecDeque<f32> = VecDeque::new();
    let mut gate_gain = 0f32;
    let mut held_until = Instant::now();
    let tick = Duration::from_millis(10);
    let mut next_silence = Instant::now() + tick;
    loop {
        // Built ahead, so the first call already has it.
        if mic.suppressor() == Suppressor::Neural {
            neural.get();
        }
        let heard = {
            let (buf, cv) = &*near;
            let mut b = buf.lock();
            loop {
                if b.len() >= FRAME {
                    for (d, s) in frame.iter_mut().zip(b.drain(..FRAME)) {
                        *d = s;
                    }
                    next_silence = Instant::now() + tick;
                    break true;
                }
                if mic.capturing.load(Ordering::Relaxed) {
                    cv.wait_for(&mut b, Duration::from_millis(200));
                } else if !mic.has_sink.load(Ordering::Acquire) {
                    // No microphone and nobody to send to: nothing to do until one of them
                    // comes, which `set_mic_sink` and the capture's first sound both say.
                    cv.wait_for(&mut b, Duration::from_secs(5));
                    next_silence = Instant::now() + tick;
                    // As below for silence: the speakers' mix meanwhile is no reference for the
                    // microphone that opens next.
                    mixer.far.lock().clear();
                    far_pending.clear();
                } else if Instant::now() >= next_silence {
                    next_silence = (next_silence + tick).max(Instant::now());
                    break false;
                } else {
                    cv.wait_until(&mut b, next_silence);
                }
            }
        };
        if !heard {
            mic.open.store(false, Ordering::Relaxed);
            gate_gain = 0.;
            // With no capture there's nothing to cancel the speakers from. Kept, the last half
            // second of them would reach the echo canceller all at once when the microphone opens
            // again, ahead of the first captured frame, and throw its delay estimate off.
            mixer.far.lock().clear();
            far_pending.clear();
            was_neural = false;
            if let Some(sink) = mic.sink.lock().as_mut() {
                pcm.fill(0);
                sink(&pcm);
            }
            continue;
        }
        let (aec, wanted) = (mic.echo_cancellation.load(Ordering::Relaxed), mic.suppressor());
        let mut df = if wanted == Suppressor::Neural { neural.get() } else { None };
        if let Some(df) = df.as_mut()
            && !was_neural
        {
            df.reset();
        }
        was_neural = df.is_some();
        // Never both suppressors: the second would eat what the first left of the voice.
        let own = if wanted == Suppressor::Off || df.is_some() { Suppressor::Off } else { Suppressor::Classic };
        if apm.as_ref().is_none_or(|(a, s, _)| (*a, *s) != (aec, own)) {
            apm = Some((aec, own, AudioProcessingModule::new(aec, false, true, own == Suppressor::Classic)));
        }
        let (_, _, module) = apm.as_mut().unwrap();
        // The far end first: everything the speakers played since the last frame. The swap
        // hands the mixer back an empty queue with its capacity.
        std::mem::swap(&mut *mixer.far.lock(), &mut far_in);
        far_pending.append(&mut far_in);
        let over = far_pending.len().saturating_sub(RATE as usize / 2);
        far_pending.drain(..over);
        while far_pending.len() >= FRAME {
            for (d, s) in far.iter_mut().zip(far_pending.drain(..FRAME)) {
                *d = to_i16(s);
            }
            let _ = module.process_reverse_stream(&mut far, RATE as i32, 1);
        }
        for (d, &s) in pcm.iter_mut().zip(&frame) {
            *d = to_i16(s);
        }
        let _ = module.process_stream(&mut pcm, RATE as i32, 1);
        // After the echo canceller: the network was never taught what an echo is.
        let failed = df.as_mut().is_some_and(|df| {
            for (d, &s) in frame.iter_mut().zip(&pcm) {
                *d = from_i16(s);
            }
            match df.process(&frame, &mut clean) {
                Ok(_) => {
                    for (d, &s) in pcm.iter_mut().zip(&clean) {
                        *d = to_i16(s);
                    }
                    false
                }
                Err(e) => {
                    log::warn!("noise suppression: DeepFilterNet failed, using the processing module's: {e:#}");
                    true
                }
            }
        });
        if failed {
            neural = Neural::Failed;
        }

        let gain = mic.gain.get();
        for s in pcm.iter_mut() {
            *s = (*s as f32 * gain).clamp(-32768., 32767.) as i16;
        }
        let auto_gain = mic.auto_gain.load(Ordering::Relaxed);
        if auto_gain != agc.is_some() {
            agc = auto_gain.then(|| AudioProcessingModule::new(false, true, false, false));
        }
        if let Some(agc) = agc.as_mut() {
            let _ = agc.process_stream(&mut pcm, RATE as i32, 1);
        }
        let sum = pcm.iter().map(|&s| from_i16(s).powi(2)).sum::<f32>();
        let rms = (sum / FRAME as f32).sqrt();
        mic.level.max(rms);

        // The noise gate: opens fast, holds 300 ms, closes softly.
        let threshold = mic.gate.get();
        let open = threshold <= 0. || rms >= threshold;
        if open {
            held_until = Instant::now() + Duration::from_millis(300);
        }
        let target = if open || Instant::now() < held_until { 1. } else { 0. };
        let muted = mic.muted.load(Ordering::Relaxed);
        mic.open.store(target > 0. && !muted, Ordering::Relaxed);
        // Per-sample smoothing: about 5 ms to open, 40 ms to close.
        let coef = if target > gate_gain { 1. - (-1. / (0.005 * RATE as f32)).exp() } else { 1. - (-1. / (0.040 * RATE as f32)).exp() };
        for s in pcm.iter_mut() {
            gate_gain += (target - gate_gain) * coef;
            *s = if muted { 0 } else { (*s as f32 * gate_gain.clamp(0., 1.)) as i16 };
        }
        if let Some(sink) = mic.sink.lock().as_mut() {
            static FRAMES: AtomicU64 = AtomicU64::new(0);
            if FRAMES.fetch_add(1, Ordering::Relaxed).is_multiple_of(500) {
                log::debug!("microphone: frame to the publisher, rms {rms:.4}");
            }
            sink(&pcm);
        }
    }
}
