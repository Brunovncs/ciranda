//! The little noises: rendered once per gain, played on one bus through one limiter.

use super::mixer::Source;
use super::{RATE, audio};
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};

/// The little noises, as the old client's 3.x plays them. Rising means arriving or switching on,
/// falling means leaving or switching off; two notes for other people, a triad for you.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cue {
    /// Someone else arrived in your channel, or left it.
    Join,
    Leave,
    /// You connected to voice, or left it.
    Connect,
    Disconnect,
    /// A screen share started or stopped: brighter than arrivals, since it is news.
    StreamStart,
    StreamStop,
    /// Your microphone: short, so it is over before your next word.
    Mute,
    Unmute,
    /// Your ears: lower than mute, to tell them apart without looking.
    Deafen,
    Undeafen,
    Mention,
    /// A message somewhere you are not looking: lower and softer than a mention, which is for you.
    Message,
    /// Someone is calling you: repeated while it rings.
    Ring,
    /// You are calling someone and they have not picked up yet: quieter, repeated.
    RingBack,
}

const C5: f32 = 523.25;
const D5: f32 = 587.33;
const E5: f32 = 659.25;
const G5: f32 = 783.99;
const A5: f32 = 880.;
const B5: f32 = 987.77;
const D6: f32 = 1174.66;
const E6: f32 = 1318.51;
const F6: f32 = 1396.91;
const D4: f32 = 293.66;
const A4: f32 = 440.;

impl Cue {
    /// Its notes (frequency, start in seconds), how long each rings, and its level.
    fn voicing(self) -> (&'static [(f32, f32)], f32, f32) {
        match self {
            Cue::Join => (&[(D5, 0.), (A5, 0.09)], 0.32, 1.),
            Cue::Leave => (&[(A5, 0.), (D5, 0.09)], 0.32, 1.),
            Cue::Connect => (&[(C5, 0.), (E5, 0.07), (G5, 0.14)], 0.4, 1.),
            Cue::Disconnect => (&[(G5, 0.), (E5, 0.07), (C5, 0.14)], 0.4, 1.),
            Cue::StreamStart => (&[(E5, 0.), (B5, 0.07), (E6, 0.14)], 0.45, 0.95),
            Cue::StreamStop => (&[(E6, 0.), (B5, 0.07), (E5, 0.14)], 0.45, 0.95),
            Cue::Mute => (&[(A5, 0.), (D5, 0.055)], 0.2, 0.85),
            Cue::Unmute => (&[(D5, 0.), (A5, 0.055)], 0.2, 0.85),
            Cue::Deafen => (&[(A4, 0.), (D4, 0.07)], 0.28, 0.9),
            Cue::Undeafen => (&[(D4, 0.), (A4, 0.07)], 0.28, 0.9),
            Cue::Mention => (&[(A5, 0.), (D6, 0.08), (F6, 0.16)], 0.3, 0.9),
            Cue::Message => (&[(E5, 0.), (A5, 0.06)], 0.22, 0.6),
            Cue::Ring => (&[(E5, 0.), (G5, 0.12), (E5, 0.24), (G5, 0.36), (E5, 0.9), (G5, 1.02), (E5, 1.14), (G5, 1.26)], 0.3, 0.95),
            Cue::RingBack => (&[(D5, 0.), (D5, 0.45)], 0.35, 0.45),
        }
    }
}

/// Loudest a cue gets at 100%, as a fraction of full scale.
const CUE_PEAK: f32 = 0.32;
/// The partials of each note: multiple of the fundamental, relative level. A bare sine has no
/// harmonics, and the ear judges loudness largely by them.
const PARTIALS: [(f32, f32); 3] = [(1., 1.), (2., 0.32), (3., 0.1)];

/// From `from` to `to` over `span`, exponentially, as Web Audio ramps.
fn ramp(from: f32, to: f32, t: f32, span: f32) -> f32 {
    from * (to / from).powf((t / span).clamp(0., 1.))
}

/// A cue's samples, mono at 48 kHz, at `gain` (0..2, the sound effects volume).
pub fn render(kind: Cue, gain: f32) -> Vec<f32> {
    let (notes, len, level) = kind.voicing();
    let level = gain.clamp(0., 2.) * CUE_PEAK * level;
    if level <= 0. {
        return Vec::new();
    }
    let rate = RATE as f32;
    let total = notes.iter().map(|n| n.1).fold(0., f32::max) + len;
    let mut out = vec![0f32; (total * rate) as usize];
    let n = (len * rate) as usize;
    for &(freq, at) in notes {
        let start = (at * rate) as usize;
        let mut phase = [0f32; PARTIALS.len()];
        for i in 0..n {
            let t = i as f32 / rate;
            // A 6 ms strike, down to a third by a third of the way through, then away.
            let env = if t < 0.006 {
                ramp(0.0001, level, t, 0.006)
            } else if t < len * 0.35 {
                ramp(level, level * 0.35, t - 0.006, len * 0.35 - 0.006)
            } else {
                ramp(level * 0.35, 0.0001, t - len * 0.35, len * 0.65)
            };
            // The settle: 3% sharp at the strike, at pitch 40 ms later. Inaudible as a glide,
            // audible as a softer attack.
            let pitch = freq * ramp(1.03, 1., t, 0.04);
            let mut sum = 0.;
            for (p, &(multiple, weight)) in phase.iter_mut().zip(&PARTIALS) {
                *p = (*p + std::f32::consts::TAU * pitch * multiple / rate) % std::f32::consts::TAU;
                // Higher partials die faster, as on anything struck.
                sum += p.sin() * ramp(weight, weight * 0.05, t, len / multiple);
            }
            if let Some(o) = out.get_mut(start + i) {
                *o += sum * env;
            }
        }
    }
    out
}

/// Plays a cue at `gain` (0..2). Every cue goes through one limiter, so two landing together
/// (someone joins as someone else starts streaming) cannot clip.
pub fn cue(kind: Cue, gain: f32) {
    let samples = rendered(kind, gain);
    if !samples.is_empty() {
        cue_bus().play_cue(samples);
        audio().mixer.wake();
    }
}

/// A cue's samples at `gain`, rendered once: a ring repeats every couple of seconds, and each
/// render is some 10^5 sines and powers on the interface's thread. Only the latest gain is
/// kept, since it changes by a slider.
fn rendered(kind: Cue, gain: f32) -> Arc<[f32]> {
    /// The gain (its bits), and each cue rendered at it so far.
    type Rendered = (u32, Vec<(Cue, Arc<[f32]>)>);
    static CACHE: Mutex<Rendered> = Mutex::new((0, Vec::new()));
    let mut cache = CACHE.lock();
    if cache.0 != gain.to_bits() {
        *cache = (gain.to_bits(), Vec::new());
    }
    if let Some((_, s)) = cache.1.iter().find(|(k, _)| *k == kind) {
        return s.clone();
    }
    let s: Arc<[f32]> = render(kind, gain).into();
    cache.1.push((kind, s.clone()));
    s
}

fn cue_bus() -> &'static Arc<Source> {
    static BUS: OnceLock<Arc<Source>> = OnceLock::new();
    BUS.get_or_init(|| {
        let bus = Source::bus();
        audio().mixer.add(bus.clone());
        bus
    })
}

/// A compressor hard enough to call a limiter: above -6 dBFS, 12:1. The attack is instant, so
/// nothing gets past it; the release takes about 120 ms.
pub(super) struct Limiter {
    envelope: f32,
    /// The release's fall per sample, worked out once rather than per sample on the callback.
    release: f32,
}

impl Default for Limiter {
    fn default() -> Limiter {
        Limiter { envelope: 0., release: (-1. / (0.12 * RATE as f32)).exp() }
    }
}

const LIMIT_AT: f32 = 0.5;
const LIMIT_RATIO: f32 = 12.;

impl Limiter {
    pub(super) fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let peak = l.abs().max(r.abs());
        self.envelope = if peak > self.envelope { peak } else { self.envelope * self.release };
        if self.envelope <= LIMIT_AT {
            return (l, r);
        }
        let g = LIMIT_AT * (self.envelope / LIMIT_AT).powf(1. / LIMIT_RATIO) / self.envelope;
        (l * g, r * g)
    }
}

#[cfg(test)]
mod tests {
    use super::super::mixer::Mixer;
    use super::*;

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0., |p, s| p.max(s.abs()))
    }

    /// 16-bit mono at 48 kHz, for listening to what a test rendered.
    fn write_wav(path: &std::path::Path, samples: &[f32]) {
        let data: Vec<u8> = samples.iter().flat_map(|&s| super::super::pcm::to_i16(s).to_le_bytes()).collect();
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 1 | 1 << 16, RATE, RATE * 2, 2 | 16 << 16] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(&data);
        std::fs::write(path, w).unwrap();
    }

    /// Set `CIRANDA_CUE_WAVS` to a folder to get every cue, and the worst overlap, as WAV files.
    #[test]
    fn cues_are_loud_and_two_together_do_not_clip() {
        let wavs = std::env::var_os("CIRANDA_CUE_WAVS").map(std::path::PathBuf::from);
        use Cue::*;
        for kind in [Join, Leave, Connect, Disconnect, StreamStart, StreamStop, Mute, Unmute, Deafen, Undeafen, Mention] {
            let s = render(kind, 1.);
            let p = peak(&s);
            println!("{kind:?}: {:.0} ms, peak {p:.3}", s.len() as f32 / RATE as f32 * 1000.);
            assert!((0.2..0.5).contains(&p), "{kind:?} peaks at {p}");
            assert!(s.iter().all(|x| x.is_finite()));
            assert!(s.last().unwrap().abs() < 0.001, "{kind:?} ends in a click");
            if let Some(dir) = &wavs {
                write_wav(&dir.join(format!("{kind:?}.wav")), &s);
            }
        }
        assert!(render(Cue::Join, 0.).is_empty());
        assert!((peak(&render(Cue::Join, 2.)) / peak(&render(Cue::Join, 1.)) - 2.).abs() < 0.01);

        // The two longest at 200%, the second 10 ms after the first: past full scale summed.
        let (a, b) = (render(Cue::StreamStart, 2.), render(Cue::Connect, 2.));
        let lag = 480;
        let raw: Vec<f32> = (0..a.len().max(b.len() + lag))
            .map(|i| a.get(i).unwrap_or(&0.) + i.checked_sub(lag).and_then(|j| b.get(j)).unwrap_or(&0.))
            .collect();
        println!("overlap at 200%: raw peak {:.3}", peak(&raw));
        assert!(peak(&raw) > 1.);
        let m = Mixer::new();
        let bus = Source::bus();
        m.add(bus.clone());
        bus.play_cue(a.clone().into());
        let mut out = vec![0.; 2 * lag];
        m.mix(&mut out);
        let mut mixed: Vec<f32> = out.chunks_exact(2).map(|f| f[0]).collect();
        bus.play_cue(b.clone().into());
        let mut out = vec![0.; 2 * raw.len()];
        m.mix(&mut out);
        mixed.extend(out.chunks_exact(2).map(|f| f[0]));
        let limited = peak(&mixed);
        println!("overlap at 200%: through the limiter {limited:.3}");
        // Under the soft clip's knee too: the limiter did this, not the clip.
        assert!(limited < 0.9, "{limited}");
        assert!(bus.is_empty() && m.playing.lock().sources.len() == 1, "the bus stays for the next cue");
        assert!(Arc::ptr_eq(&rendered(Cue::Ring, 0.8), &rendered(Cue::Ring, 0.8)), "a repeated cue is rendered once");
        if let Some(dir) = &wavs {
            write_wav(&dir.join("overlap-raw.wav"), &raw);
            write_wav(&dir.join("overlap-limited.wav"), &mixed);
        }
    }
}
