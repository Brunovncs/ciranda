//! What the speakers play: the sources (voices, a screen's sound, cues, soundpad clips, music),
//! how a stream from the network is played out at a steady fill, and the mix of them all.

use super::cues::Limiter;
use super::devices::Command;
use super::{AtomicF32, MAX_VOICE_MS, RATE, audio, pcm};
use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceKind {
    /// Someone's microphone: silenced by deafening.
    Voice,
    /// A screen share's sound.
    Stream,
    /// Cues and soundpad clips.
    Effect,
    /// Cirandinha's music: silenced by deafening, as voices are.
    Music,
}

/// Something the speakers play: interleaved stereo at 48 kHz, pushed by whoever produces it.
pub struct Source {
    pub kind: SourceKind,
    feed: Feed,
    pub gain: AtomicF32,
    /// The loudest 10 ms (RMS) since the meter last looked, for speaking rings.
    pub peak: AtomicF32,
    /// Removed from the mix once drained.
    pub one_shot: bool,
}

/// How a source's samples reach the mix.
enum Feed {
    /// Someone's voice or screen, from the network: a lock-free queue to the output callback,
    /// played out at a steady fill. Only pushers take `input`'s lock (one task, two while a
    /// reconnect overlaps) and only the output callback takes `output`'s, so it never waits.
    /// `overflowed`: a push found the queue full.
    Stream { input: Mutex<Producer<f32>>, output: Mutex<Playout>, overflowed: AtomicBool },
    /// Played as it comes.
    Queue { buf: Mutex<VecDeque<f32>> },
    /// The cues' bus: each cue (mono, rendered once and shared) plays from when it arrives, on top
    /// of any still playing, and the sum goes through one limiter. A cue is handed over whole,
    /// as a pointer: `incoming` is only held for a push, and the output callback only tries it,
    /// so neither side waits while the other walks samples. `playing` is the callback's own.
    Bus { incoming: Mutex<Vec<Arc<[f32]>>>, playing: Mutex<Vec<(Arc<[f32]>, usize)>>, limiter: Mutex<Limiter> },
    /// A soundpad clip, played straight from its shared samples (and how far it got) instead of
    /// being copied.
    Clip(Arc<[i16]>, AtomicUsize),
    /// A music track, decoded ahead by a thread of its own (`media::music`) into a queue only the
    /// output callback reads. `played` counts the frames that went out, which is where the track
    /// is; `ended`: the decoder has nothing more to give.
    Track { output: Mutex<Consumer<f32>>, played: AtomicU64, ended: AtomicBool },
}

/// `CIRANDA_AUDIO_DEBUG` is set; looked up once, since it is asked every 10 ms for each stream.
fn audio_debug() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CIRANDA_AUDIO_DEBUG").is_some())
}

impl Source {
    pub fn new(kind: SourceKind, gain: f32, one_shot: bool) -> Arc<Source> {
        let feed = match kind {
            SourceKind::Voice | SourceKind::Stream if !one_shot => {
                let (input, output) = Playout::new(kind);
                Feed::Stream { input: Mutex::new(input), output: Mutex::new(output), overflowed: AtomicBool::new(false) }
            }
            _ => Feed::Queue { buf: Mutex::new(VecDeque::new()) },
        };
        Arc::new(Source { kind, feed, gain: AtomicF32::new(gain), peak: AtomicF32::default(), one_shot })
    }

    /// A music track's source, and the queue's other end for its decoder to fill with
    /// interleaved stereo at 48 kHz. Not in the mix until added.
    pub fn track(gain: f32, capacity: usize) -> (Arc<Source>, Producer<f32>) {
        let (input, output) = RingBuffer::new(capacity);
        let feed = Feed::Track { output: Mutex::new(output), played: AtomicU64::new(0), ended: AtomicBool::new(false) };
        let s = Source { kind: SourceKind::Music, feed, gain: AtomicF32::new(gain), peak: AtomicF32::default(), one_shot: false };
        (Arc::new(s), input)
    }

    /// Frames of a track the speakers have taken so far; 0 for anything else.
    pub fn played(&self) -> u64 {
        match &self.feed {
            Feed::Track { played, .. } => played.load(Ordering::Relaxed),
            _ => 0,
        }
    }

    /// The track's decoder is done: once its queue runs dry, the source has nothing to play.
    pub fn end_track(&self) {
        if let Feed::Track { ended, .. } = &self.feed {
            ended.store(true, Ordering::Relaxed);
        }
    }

    /// The cues' bus, which stays in the mix.
    pub(super) fn bus() -> Arc<Source> {
        Arc::new(Source {
            kind: SourceKind::Effect,
            feed: Feed::Bus {
                incoming: Mutex::new(Vec::with_capacity(BUS_VOICES)),
                playing: Mutex::new(Vec::with_capacity(BUS_VOICES)),
                limiter: Mutex::default(),
            },
            gain: AtomicF32::new(1.),
            peak: AtomicF32::default(),
            one_shot: false,
        })
    }

    /// A cue (mono) to play on the bus from now, over whatever is still playing.
    pub(super) fn play_cue(&self, samples: Arc<[f32]>) {
        if let Feed::Bus { incoming, .. } = &self.feed {
            incoming.lock().push(samples);
        }
    }

    /// Mono or stereo samples in -1..1 at 48 kHz.
    #[cfg(test)]
    pub fn push(&self, samples: &[f32], channels: usize) {
        self.push_with(samples, channels, |s| s);
    }

    pub fn push_i16(&self, samples: &[i16], channels: usize) {
        if audio_debug() {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(200) {
                let sum = samples.iter().map(|&s| pcm::from_i16(s).powi(2)).sum::<f32>();
                let rms = (sum / samples.len().max(1) as f32).sqrt();
                log::info!("remote audio: frame {n}, {} samples x{channels}, rms {rms:.4}", samples.len());
            }
        }
        self.push_with(samples, channels, pcm::from_i16);
    }

    fn push_with<T: Copy>(&self, samples: &[T], channels: usize, to_f32: impl Fn(T) -> f32) {
        let channels = channels.max(1);
        let mut sum = 0.;
        let stereo = samples.chunks_exact(channels).map(|f| {
            let (l, r) = if channels == 1 { (to_f32(f[0]), to_f32(f[0])) } else { (to_f32(f[0]), to_f32(f[1])) };
            sum += 0.25 * (l + r) * (l + r);
            [l, r]
        });
        match &self.feed {
            Feed::Stream { input, overflowed, .. } => {
                let mut input = input.lock();
                let frames = (input.slots() / 2).min(samples.len() / channels);
                if frames < samples.len() / channels {
                    // Only while the speakers are away: when back, they drop what queued meanwhile.
                    overflowed.store(true, Ordering::Relaxed);
                }
                if let Ok(chunk) = input.write_chunk_uninit(frames * 2) {
                    chunk.fill_from_iter(stereo.flatten());
                }
            }
            Feed::Queue { buf } => buf.lock().extend(stereo.flatten()),
            Feed::Clip(..) | Feed::Bus { .. } | Feed::Track { .. } => return,
        }
        let frames = (samples.len() / channels).max(1);
        self.peak.max((sum / frames as f32).sqrt());
    }

    /// Lets go of cues waiting to play, for speakers that aren't there to play them.
    fn drop_cues(&self) {
        if let Feed::Bus { incoming, playing, .. } = &self.feed {
            incoming.lock().clear();
            playing.lock().clear();
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        match &self.feed {
            Feed::Clip(samples, at) => at.load(Ordering::Relaxed) >= samples.len(),
            Feed::Queue { buf } => buf.lock().is_empty(),
            Feed::Stream { output, .. } => output.lock().queue.is_empty(),
            Feed::Bus { incoming, playing, .. } => incoming.lock().is_empty() && playing.lock().is_empty(),
            Feed::Track { output, ended, .. } => ended.load(Ordering::Relaxed) && output.lock().is_empty(),
        }
    }

    /// Adds this source's next `out.len() / 2` frames into `out`, at `gain`. On the output
    /// callback; whatever it is done with goes to `retire` rather than being freed there. False
    /// only for the cues' bus with nothing to play: every other source keeps the speakers open
    /// for as long as it is in the mix.
    fn mix_into(&self, out: &mut [f32], gain: f32, retire: &mut Producer<Retired>) -> bool {
        match &self.feed {
            Feed::Clip(samples, at) => {
                let from = at.load(Ordering::Relaxed).min(samples.len());
                let n = out.len().min(samples.len() - from);
                for (o, &v) in out.iter_mut().zip(&samples[from..from + n]) {
                    *o += pcm::from_i16(v) * gain;
                }
                at.store(from + n, Ordering::Relaxed);
            }
            Feed::Stream { output, overflowed, .. } => output.lock().pull(out, gain, overflowed.swap(false, Ordering::Relaxed)),
            Feed::Track { output, played, .. } => {
                let mut output = output.lock();
                // Whole frames only: the decoder writes them whole, so this never splits one.
                let n = out.len().min(output.slots()) & !1;
                if let Ok(chunk) = output.read_chunk(n) {
                    let (a, b) = chunk.as_slices();
                    for (o, &v) in out.iter_mut().zip(a.iter().chain(b)) {
                        *o += v * gain;
                    }
                    chunk.commit_all();
                }
                played.fetch_add((n / 2) as u64, Ordering::Relaxed);
            }
            Feed::Queue { buf } => {
                let mut buf = buf.lock();
                let n = out.len().min(buf.len());
                for (o, v) in out.iter_mut().zip(buf.drain(..n)) {
                    *o += v * gain;
                }
            }
            Feed::Bus { incoming, playing, limiter } => {
                let mut playing = playing.lock();
                if let Some(mut new) = incoming.try_lock() {
                    for cue in new.drain(..) {
                        // Within the capacity set aside, so pushing never allocates here; a cue
                        // past that many at once would not be heard anyway.
                        if playing.len() < playing.capacity() {
                            playing.push((cue, 0));
                        } else {
                            retire_on(retire, Retired::Cue(cue));
                        }
                    }
                }
                if playing.is_empty() {
                    return false;
                }
                let mut limiter = limiter.lock();
                for (k, o) in out.chunks_exact_mut(2).enumerate() {
                    let v = playing.iter().map(|(s, at)| s.get(at + k).copied().unwrap_or(0.)).sum::<f32>() * gain;
                    let (l, r) = limiter.process(v, v);
                    o[0] += l;
                    o[1] += r;
                }
                let frames = out.len() / 2;
                let mut i = 0;
                while i < playing.len() {
                    playing[i].1 += frames;
                    if playing[i].1 >= playing[i].0.len() {
                        let (cue, _) = playing.swap_remove(i);
                        retire_on(retire, Retired::Cue(cue));
                    } else {
                        i += 1;
                    }
                }
            }
        }
        true
    }
}

/// Cues the bus can play at once.
const BUS_VOICES: usize = 16;

/// What the output callback is done with: freed by whoever collects it, not by the callback.
/// Only ever held, to be dropped elsewhere.
#[allow(dead_code)]
enum Retired {
    Source(Arc<Source>),
    Cue(Arc<[f32]>),
}

fn retire_on(retire: &mut Producer<Retired>, r: Retired) {
    // Full only if nothing has collected for a long while; then the callback frees it itself,
    // which is what used to happen every time.
    if let Err(rtrb::PushError::Full(r)) = retire.push(r) {
        drop(r);
    }
}

/// How a stream is played out, in milliseconds: the fill it is held at, how far it may stray
/// before it is brought back, and the backlog that is dropped outright.
struct Pace {
    target_ms: usize,
    slack_ms: usize,
    cap_ms: usize,
}

impl Pace {
    fn of(kind: SourceKind) -> Pace {
        match kind {
            // Enough for the 10 ms bursts and the scheduling jitter on top, and no more.
            SourceKind::Voice => Pace { target_ms: 30, slack_ms: 8, cap_ms: MAX_VOICE_MS },
            // A screen's sound goes with its video, which arrives later anyway, and is often
            // music, where a dropped or repeated frame is easier to hear: more room, fewer fixes.
            _ => Pace { target_ms: 80, slack_ms: 20, cap_ms: 300 },
        }
    }
}

/// Output frames over which the fill's low point is taken; two windows in a row out of bounds
/// set a correction.
const WINDOW: usize = RATE as usize / 2;
/// 2 ms: starts and stops are faded over this, so they don't click.
const FADE: usize = RATE as usize / 500;
/// Below this (about -50 dBFS) a block is silence, and frames are dropped or repeated in bulk.
const QUIET: f32 = 0.003;

const fn frames(ms: usize) -> usize {
    ms * RATE as usize / 1000
}

/// The output callback's end of a stream. LiveKit hands over remote audio on a 10 ms software
/// timer while the speakers run on their own clock, so a plain queue drifts between running dry
/// and overflowing. This one starts once `target_frames` are queued (again after running dry,
/// instead of crackling sample by sample) and holds the fill near it by dropping or repeating
/// single frames where the sound is quietest.
struct Playout {
    queue: Consumer<f32>,
    /// In frames, a stereo pair each.
    target_frames: usize,
    slack_frames: usize,
    cap_frames: usize,
    playing: bool,
    /// Frames played of the fade-in since playing started.
    faded_in: usize,
    /// The least queued at a pull this window, how much of the window has played, and the last
    /// window's least.
    low: usize,
    seen: usize,
    last_low: Option<usize>,
    /// Frames still to drop (above zero) or repeat (below zero) to get back to target.
    skew: isize,
    /// The block being pulled, copied out of the queue.
    block: Vec<[f32; 2]>,
}

impl Playout {
    fn new(kind: SourceKind) -> (Producer<f32>, Playout) {
        let pace = Pace::of(kind);
        let (target, slack, cap) = (frames(pace.target_ms), frames(pace.slack_ms), frames(pace.cap_ms));
        // Twice the cap, so a backlog shows as one before the pusher has to drop anything.
        let (input, queue) = RingBuffer::new(cap * 4);
        let playout = Playout {
            queue,
            target_frames: target,
            slack_frames: slack,
            cap_frames: cap,
            playing: false,
            faded_in: 0,
            low: usize::MAX,
            seen: 0,
            last_low: None,
            skew: 0,
            block: Vec::with_capacity(frames(40)),
        };
        (input, playout)
    }

    /// Adds the next `out.len() / 2` frames, at `gain`, into `out`. `stale`: the queue overflowed
    /// since the last pull, so what it holds is old.
    fn pull(&mut self, out: &mut [f32], gain: f32, stale: bool) {
        let want = out.len() / 2;
        // A long device block needs a burst and the jitter on top of itself queued.
        let target = self.target_frames.max(want + frames(20));
        let mut queued = self.queue.slots() / 2;
        if stale {
            self.discard(queued);
            self.playing = false;
            return;
        }
        if queued > self.cap_frames.max(2 * target) {
            // A backlog (the speakers were away): only the newest of it is worth playing.
            self.discard(queued - target);
            queued = target;
        }
        if !self.playing {
            if queued < target {
                return;
            }
            self.playing = true;
            self.faded_in = 0;
            (self.low, self.seen, self.last_low, self.skew) = (usize::MAX, 0, None, 0);
        }
        self.low = self.low.min(queued);

        // This block and a few frames over, in case some are dropped.
        let avail = queued.min(want + want / 8 + 1);
        self.block.clear();
        if let Ok(chunk) = self.queue.read_chunk(avail * 2) {
            let (a, b) = chunk.as_slices();
            self.block.extend(a.chunks_exact(2).chain(b.chunks_exact(2)).map(|f| [f[0], f[1]]));
        }
        let peak = self.block.iter().take(want).fold(0f32, |p, f| p.max(f[0].abs()).max(f[1].abs()));
        let room = if want < 16 {
            0
        } else if peak < QUIET {
            want / 8
        } else {
            1
        };
        let (mut drop, mut repeat) = match self.skew {
            s if s > 0 => ((s as usize).min(room).min(avail.saturating_sub(want)), 0),
            s if s < 0 => (0, s.unsigned_abs().min(room)),
            _ => (0, 0),
        };
        let mut take = want + drop - repeat;
        let dry = take > avail;
        if dry {
            (drop, repeat, take) = (0, 0, avail);
        }
        self.skew += repeat as isize - drop as isize;
        let played = if dry { avail } else { want };

        // Where a frame goes or doubles: the quietest one when only one does, else spread out.
        let marks = drop + repeat;
        let energy = |f: &[f32; 2]| f[0].abs() + f[1].abs();
        let quietest = if marks == 1 { (0..take).min_by(|&i, &j| energy(&self.block[i]).total_cmp(&energy(&self.block[j]))) } else { None };
        let mark = |k: usize| quietest.unwrap_or(k * take / (marks + 1));
        let fade_out = if dry { FADE.min(played) } else { 0 };
        let (mut o, mut k) = (0, 0);
        for s in 0..take {
            let copies = if k < marks && s == mark(k + 1) {
                k += 1;
                if drop > 0 { 0 } else { 2 }
            } else {
                1
            };
            for _ in 0..copies {
                let mut g = gain;
                if self.faded_in < FADE {
                    g *= self.faded_in as f32 / FADE as f32;
                    self.faded_in += 1;
                }
                if played - o <= fade_out {
                    g *= (played - o) as f32 / fade_out as f32;
                }
                let [l, r] = self.block[s];
                out[2 * o] += l * g;
                out[2 * o + 1] += r * g;
                o += 1;
            }
        }
        debug_assert_eq!(o, played);
        self.discard(take);
        if dry {
            self.playing = false;
            return;
        }
        self.seen += want;
        if self.seen >= WINDOW {
            self.settle(target);
        }
    }

    /// At the end of a window: when it and the one before both sat outside target ± slack, aims
    /// to bring the fill back by the smaller of their two misses.
    fn settle(&mut self, target: usize) {
        let low = std::mem::replace(&mut self.low, usize::MAX);
        self.seen = 0;
        if let Some(last) = self.last_low.replace(low) {
            let (lo, hi) = (low.min(last), low.max(last));
            if lo > target + self.slack_frames {
                self.skew = (lo - target) as isize;
            } else if hi + self.slack_frames < target {
                self.skew = -((target - hi) as isize);
            }
        }
    }

    fn discard(&mut self, frames: usize) {
        if let Ok(chunk) = self.queue.read_chunk(frames * 2) {
            chunk.commit_all();
        }
    }
}

/// What the speakers play, and the mix the echo canceller listens to.
pub struct Mixer {
    /// Sources added or taken out since the output callback last looked. The callback only ever
    /// tries this lock: while someone holds it, the change waits for the next callback.
    changes: Mutex<Vec<Change>>,
    /// The output callback's own: the sources it plays. Nothing else takes this lock (tests
    /// aside), so the callback never waits on it, nor holds up anyone adding a source while it
    /// works through them.
    pub(super) playing: Mutex<Playing>,
    /// What the callback is done with, freed here instead: dropping the last hold on a soundpad
    /// clip or a stream's queue frees memory, which has no business against the speakers'
    /// deadline. Emptied by `collect`.
    retired: Mutex<Consumer<Retired>>,
    pub deafened: AtomicBool,
    /// The mix, mono, for the echo canceller's reference.
    pub(super) far: Mutex<VecDeque<f32>>,
    /// Frames mixed since anything was there to play: nobody's voice or screen, no clip, the cues'
    /// bus silent. The audio thread closes the speakers once this is long enough.
    pub(super) quiet: AtomicUsize,
    /// The speakers were closed for having nothing to play, and open again for the next sound.
    pub(super) parked: AtomicBool,
    /// The audio thread, to ask for the speakers back.
    pub(super) wake: OnceLock<mpsc::Sender<Command>>,
}

enum Change {
    Add(Arc<Source>),
    /// The source's address: holding no `Arc`, it leaves nothing to drop on the callback.
    Remove(usize),
}

pub(super) struct Playing {
    pub(super) sources: Vec<Arc<Source>>,
    retire: Producer<Retired>,
}

impl Mixer {
    pub(super) fn new() -> Arc<Mixer> {
        let (retire, retired) = RingBuffer::new(256);
        Arc::new(Mixer {
            changes: Mutex::new(Vec::new()),
            // Room for more sources than a call has, so adding one doesn't allocate on the callback.
            playing: Mutex::new(Playing { sources: Vec::with_capacity(64), retire }),
            retired: Mutex::new(retired),
            deafened: AtomicBool::new(false),
            far: Mutex::new(VecDeque::new()),
            quiet: AtomicUsize::new(0),
            parked: AtomicBool::new(false),
            wake: OnceLock::new(),
        })
    }

    pub fn add(&self, s: Arc<Source>) {
        self.changes.lock().push(Change::Add(s));
        self.collect();
        self.wake();
    }

    /// Something is about to play: the speakers come back if they were closed for the quiet.
    pub(super) fn wake(&self) {
        if self.parked.load(Ordering::Acquire)
            && let Some(tx) = self.wake.get()
        {
            let _ = tx.send(Command::Resume);
        }
    }

    /// Whether anything waits to be played: a change not taken in yet, or a source with sound
    /// queued. Off the output callback only (it takes the callback's locks).
    pub(super) fn pending(&self) -> bool {
        !self.changes.lock().is_empty() || self.playing.lock().sources.iter().any(|s| !s.is_empty())
    }

    pub fn remove(&self, s: &Arc<Source>) {
        self.changes.lock().push(Change::Remove(Arc::as_ptr(s) as usize));
        self.collect();
    }

    /// Frees what the output callback is done with.
    pub(super) fn collect(&self) {
        let mut retired = self.retired.lock();
        while let Ok(r) = retired.pop() {
            drop(r);
        }
    }

    /// With no speakers open nothing calls `mix`: the changes are applied here instead, off any
    /// deadline, so a source taken out is freed now and not held until speakers come back. What
    /// would only sound once (a cue, a soundpad clip) is let go too, rather than all of it
    /// sounding at once when they do. Only while no output stream exists.
    pub(super) fn idle(&self) {
        let mut playing = self.playing.lock();
        let sources = &mut playing.sources;
        for change in self.changes.lock().drain(..) {
            match change {
                Change::Add(s) => sources.push(s),
                Change::Remove(id) => sources.retain(|s| Arc::as_ptr(s) as usize != id),
            }
        }
        sources.retain(|s| !s.one_shot);
        for s in sources.iter() {
            s.drop_cues();
        }
        drop(playing);
        self.collect();
    }

    /// Fills `out` (interleaved stereo, 48 kHz).
    pub(super) fn mix(&self, out: &mut [f32]) {
        out.fill(0.);
        let deaf = self.deafened.load(Ordering::Relaxed);
        let mut playing = self.playing.lock();
        let Playing { sources, retire } = &mut *playing;
        if let Some(mut changes) = self.changes.try_lock() {
            for change in changes.drain(..) {
                match change {
                    Change::Add(s) => sources.push(s),
                    Change::Remove(id) => {
                        if let Some(i) = sources.iter().position(|s| Arc::as_ptr(s) as usize == id) {
                            retire_on(retire, Retired::Source(sources.remove(i)));
                        }
                    }
                }
            }
        }
        let mut busy = false;
        for s in sources.iter() {
            let gain = if deaf && matches!(s.kind, SourceKind::Voice | SourceKind::Music) { 0. } else { s.gain.get() };
            busy |= s.mix_into(out, gain, retire);
        }
        if busy {
            self.quiet.store(0, Ordering::Relaxed);
        } else {
            self.quiet.fetch_add(out.len() / 2, Ordering::Relaxed);
        }
        let mut i = 0;
        while i < sources.len() {
            if sources[i].one_shot && sources[i].is_empty() {
                retire_on(retire, Retired::Source(sources.remove(i)));
            } else {
                i += 1;
            }
        }
        drop(playing);
        for o in out.iter_mut() {
            *o = soft_clip(*o);
        }
        let mut far = self.far.lock();
        for f in out.chunks_exact(2) {
            far.push_back(0.5 * (f[0] + f[1]));
        }
        let over = far.len().saturating_sub(RATE as usize / 2);
        far.drain(..over);
    }
}

/// Keeps loud mixes (several people at 350%) from wrapping around.
fn soft_clip(x: f32) -> f32 {
    if x.abs() <= 0.9 { x } else { x.signum() * (0.9 + 0.1 * ((x.abs() - 0.9) / 0.1).tanh()) }
}

/// Plays a clip (interleaved stereo at 48 kHz) once without copying it, so a clip can be shared
/// by every play of it.
pub fn play_shared(samples: Arc<[i16]>, gain: f32) {
    let s = Source {
        kind: SourceKind::Effect,
        feed: Feed::Clip(samples, AtomicUsize::new(0)),
        gain: AtomicF32::new(gain),
        peak: AtomicF32::default(),
        one_shot: true,
    };
    audio().mixer.add(Arc::new(s));
}

#[cfg(test)]
mod tests {
    use super::super::FRAME;
    use super::*;

    #[test]
    fn a_backlog_from_while_the_speakers_were_away_is_dropped() {
        let m = Mixer::new();
        let s = Source::new(SourceKind::Voice, 1., false);
        m.add(s.clone());
        s.push(&vec![0.1; RATE as usize], 1);
        let mut out = vec![0.; 2 * FRAME];
        m.mix(&mut out);
        assert!(out.iter().all(|&x| x == 0.), "the old second is not played");
        // What comes next plays once there is enough of it.
        s.push(&vec![0.3; frames(40)], 1);
        m.mix(&mut out);
        assert!((out[2 * FADE] - 0.3).abs() < 1e-6, "{}", out[2 * FADE]);
    }

    #[test]
    fn the_mix_applies_gains_and_deafening() {
        let m = Mixer::new();
        let voice = Source::new(SourceKind::Voice, 2., false);
        let fx = Source::new(SourceKind::Effect, 1., true);
        voice.push(&[0.1; frames(40)], 1);
        fx.push(&[0.2; FRAME], 1);
        m.add(voice.clone());
        m.add(fx);
        let mut out = vec![0.; 2 * FRAME];
        m.mix(&mut out);
        // Past the voice's fade-in.
        assert!((out[2 * FADE] - 0.4).abs() < 1e-6, "{}", out[2 * FADE]);
        m.deafened.store(true, Ordering::Relaxed);
        voice.push(&[0.1; FRAME], 1);
        m.mix(&mut out);
        assert!(out.iter().all(|&x| x == 0.));
        assert_eq!(m.playing.lock().sources.len(), 1, "the drained effect is gone");
        assert_eq!(m.retired.lock().slots(), 1, "and left to be freed off the callback");
        m.collect();
        m.remove(&voice);
        m.mix(&mut out);
        assert!(m.playing.lock().sources.is_empty());
        m.collect();
        assert_eq!(Arc::strong_count(&voice), 1, "the mixer let go of it");
    }

    #[test]
    fn sources_added_while_the_callback_is_busy_wait_for_the_next() {
        let m = Mixer::new();
        let fx = Source::new(SourceKind::Effect, 1., true);
        fx.push(&[0.25; FRAME], 1);
        let mut out = vec![0.; 2 * FRAME];
        m.add(fx);
        let held = m.changes.lock();
        m.mix(&mut out);
        assert!(out.iter().all(|&x| x == 0.), "the callback doesn't wait for the lock");
        drop(held);
        m.mix(&mut out);
        assert!((out[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn a_stream_waits_for_its_target_before_it_plays_and_after_it_runs_dry() {
        let (mut input, mut p) = Playout::new(SourceKind::Voice);
        let mut out = vec![0.; 2 * FRAME];
        input.push_entire_slice(&[0.5; 2 * FRAME]).unwrap();
        p.pull(&mut out, 1., false);
        assert!(out.iter().all(|&x| x == 0.), "10 ms isn't enough to start on");
        input.push_entire_slice(&vec![0.5; 2 * frames(30)]).unwrap();
        p.pull(&mut out, 1., false);
        assert_eq!(out[0], 0., "it fades in");
        assert_eq!(out[2 * FRAME - 1], 0.5);
        // 30 ms left: three blocks, then dry, the last of it faded out.
        for _ in 0..3 {
            out.fill(0.);
            p.pull(&mut out, 1., false);
        }
        assert!(p.playing);
        out.fill(0.);
        p.pull(&mut out, 1., false);
        assert!(!p.playing && out.iter().all(|&x| x == 0.));
        input.push_entire_slice(&[0.5; 2 * FRAME]).unwrap();
        p.pull(&mut out, 1., false);
        assert!(out.iter().all(|&x| x == 0.), "it fills to target again first");
    }

    /// How a run of `Playout` went: the fill at each pull from 20 s on, in frames, and how often it
    /// ran dry after starting.
    struct Run {
        fills: Vec<usize>,
        dry: usize,
    }

    impl Run {
        fn mean_ms(&self) -> f64 {
            self.fills.iter().sum::<usize>() as f64 / self.fills.len() as f64 * 1000. / RATE as f64
        }
        fn max_ms(&self) -> f64 {
            *self.fills.iter().max().unwrap() as f64 * 1000. / RATE as f64
        }
    }

    /// A minute of a stream: the far end sends 10 ms every 10 ms of its own clock, each late by
    /// up to `jitter_ms`, and the speakers take `block` frames at a time on a clock `ppm` fast
    /// (slow below zero). `sound` is the sample at each frame.
    fn play(kind: SourceKind, ppm: f64, jitter_ms: f64, block: usize, sound: impl Fn(usize) -> f32) -> Run {
        let (mut input, mut p) = Playout::new(kind);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let period = block as f64 / RATE as f64 / (1. + ppm * 1e-6);
        let (mut sent, mut next_send, mut pulls) = (0usize, 0f64, 0usize);
        let mut out = vec![0.; 2 * block];
        let mut run = Run { fills: Vec::new(), dry: 0 };
        let mut started = false;
        while pulls as f64 * period < 60. {
            let pull_at = pulls as f64 * period;
            if next_send <= pull_at {
                let chunk: Vec<f32> = (sent..sent + FRAME).flat_map(|i| [sound(i), sound(i)]).collect();
                input.push_entire_slice(&chunk).unwrap();
                sent += FRAME;
                // In order, as one sender's are.
                next_send = (sent / FRAME) as f64 * 0.01 + random() * jitter_ms / 1000.;
                next_send = next_send.max(pull_at);
                continue;
            }
            if pull_at >= 20. {
                run.fills.push(p.queue.slots() / 2);
            }
            let was = p.playing;
            out.fill(0.);
            p.pull(&mut out, 1., false);
            started |= p.playing;
            if started && was && !p.playing {
                run.dry += 1;
            }
            pulls += 1;
        }
        run
    }

    /// Speech-like: a tone that stops for a breath now and then.
    fn speech(i: usize) -> f32 {
        if i % 24_000 < 16_000 { 0.3 * (i as f32 * 0.05).sin() } else { 0. }
    }

    fn music(i: usize) -> f32 {
        0.3 * (i as f32 * 0.05).sin() + 0.2 * (i as f32 * 0.013).sin()
    }

    #[test]
    fn a_voice_stays_near_its_target_however_the_clocks_drift() {
        let target = Pace::of(SourceKind::Voice).target_ms as f64;
        for ppm in [-2000., -300., 0., 300., 2000.] {
            for block in [FRAME, 441, 1024] {
                let run = play(SourceKind::Voice, ppm, 8., block, speech);
                let target = target.max(block as f64 * 1000. / RATE as f64 + 20.);
                println!(
                    "voice, {ppm} ppm, {block}-frame blocks: fill {:.1} ms on average, {:.1} at most, dry {}",
                    run.mean_ms(),
                    run.max_ms(),
                    run.dry
                );
                assert!((run.mean_ms() - target).abs() < 15., "{ppm} ppm, {block}: {:.1} ms", run.mean_ms());
                assert!(run.max_ms() < target + 30., "{ppm} ppm, {block}: grew to {:.1} ms", run.max_ms());
                assert_eq!(run.dry, 0, "{ppm} ppm, {block}");
            }
        }
    }

    #[test]
    fn music_with_no_pauses_still_keeps_its_fill() {
        let target = Pace::of(SourceKind::Stream).target_ms as f64;
        for ppm in [-1000., 0., 1000.] {
            let run = play(SourceKind::Stream, ppm, 8., FRAME, music);
            println!("screen sound, {ppm} ppm: fill {:.1} ms on average, {:.1} at most, dry {}", run.mean_ms(), run.max_ms(), run.dry);
            assert!((run.mean_ms() - target).abs() < 30., "{ppm} ppm: {:.1} ms", run.mean_ms());
            assert!(run.max_ms() < target + 50., "{ppm} ppm: grew to {:.1} ms", run.max_ms());
            assert_eq!(run.dry, 0, "{ppm} ppm");
        }
    }

    #[test]
    fn the_mix_says_when_there_is_nothing_to_play() {
        let m = Mixer::new();
        let bus = Source::bus();
        m.add(bus.clone());
        let mut out = vec![0.; 2 * FRAME];
        m.mix(&mut out);
        m.mix(&mut out);
        assert_eq!(m.quiet.load(Ordering::Relaxed), 2 * FRAME, "an empty bus is quiet");
        bus.play_cue(vec![0.1; 2 * FRAME].into());
        assert!(m.pending(), "a cue waiting counts");
        m.mix(&mut out);
        assert_eq!(m.quiet.load(Ordering::Relaxed), 0);
        let voice = Source::new(SourceKind::Voice, 1., false);
        m.add(voice.clone());
        for _ in 0..4 {
            m.mix(&mut out);
        }
        assert_eq!(m.quiet.load(Ordering::Relaxed), 0, "someone in the call keeps the speakers, silent or not");
        m.remove(&voice);
        m.mix(&mut out);
        m.mix(&mut out);
        assert!(m.quiet.load(Ordering::Relaxed) > 0);
        assert!(!m.pending());
    }
}
