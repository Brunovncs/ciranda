//! A device's channels made into the one the call sends.

/// A whole window of a device's frames, half a second, over which each channel's level is taken.
const DOWNMIX_WINDOW_MS: usize = 500;
/// Quieter than this (about -60 dBFS RMS) a channel holds nothing worth switching to.
const DOWNMIX_FLOOR: f32 = 1e-6;
/// How long a change of channel takes, faded, so it never clicks.
const DOWNMIX_FADE_MS: usize = 20;

/// Makes a device's frames the one channel the call sends. Averaging every channel cost a
/// microphone on one input of an audio interface 6 dB on two channels and 18 dB on eight, with the
/// other inputs' hiss on top. So two channels are averaged while both carry the sound (a stereo
/// or doubled-mono microphone) and the louder taken alone when the other is all but silent; more
/// than two, the loudest is taken, measured over half a second and only left for one clearly
/// louder. Changes fade over a few milliseconds. Allocates only when made.
pub(super) struct Downmix {
    channels: usize,
    /// Each channel's share of the output now, and where it is heading.
    weights: Vec<f32>,
    target: Vec<f32>,
    /// Each channel's energy over the window so far, and the frames in it.
    energy: Vec<f32>,
    seen: usize,
    window: usize,
    /// How far a weight moves in a frame.
    step: f32,
    /// The channel taken alone, or none while two are averaged.
    alone: Option<usize>,
}

impl Downmix {
    pub(super) fn new(channels: usize, rate: u32) -> Downmix {
        let channels = channels.max(1);
        let rate = rate.max(1) as usize;
        // Two channels start averaged, as before; more start on the first until one is heard.
        let (target, alone) = match channels {
            2 => (vec![0.5, 0.5], None),
            n => ((0..n).map(|c| if c == 0 { 1. } else { 0. }).collect(), Some(0)),
        };
        Downmix {
            channels,
            weights: target.clone(),
            target,
            energy: vec![0.; channels],
            seen: 0,
            window: (rate * DOWNMIX_WINDOW_MS / 1000).max(1),
            step: 1. / (rate * DOWNMIX_FADE_MS / 1000).max(1) as f32,
            alone,
        }
    }

    /// Appends the mono of `input` (interleaved) to `out`.
    pub(super) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if ch == 1 {
            out.extend_from_slice(input);
            return;
        }
        for frame in input.chunks_exact(ch) {
            let mut v = 0.;
            let channels = frame.iter().zip(self.energy.iter_mut()).zip(self.weights.iter_mut().zip(&self.target));
            for ((&x, energy), (w, &t)) in channels {
                *energy += x * x;
                if *w != t {
                    *w = if *w < t { (*w + self.step).min(t) } else { (*w - self.step).max(t) };
                }
                v += x * *w;
            }
            out.push(v);
            self.seen += 1;
            if self.seen >= self.window {
                self.decide();
            }
        }
    }

    /// At the end of a window: which channels to take from here.
    fn decide(&mut self) {
        let n = self.seen.max(1) as f32;
        let ch = self.channels;
        let loudest = (0..ch).max_by(|&a, &b| self.energy[a].total_cmp(&self.energy[b])).unwrap_or(0);
        let level = |c: usize| self.energy[c] / n;
        if level(loudest) > DOWNMIX_FLOOR {
            if ch == 2 {
                let other = 1 - loudest;
                // 20 dB apart to take one alone, back to both under 15: no flapping in between.
                let ratio = level(loudest) / level(other).max(f32::MIN_POSITIVE);
                match self.alone {
                    None if ratio > 100. => self.alone = Some(loudest),
                    Some(_) if ratio < 30. => self.alone = None,
                    Some(c) if c != loudest && ratio > 100. => self.alone = Some(loudest),
                    _ => {}
                }
            } else if let Some(current) = self.alone
                && loudest != current
                && level(loudest) > 2. * level(current)
            {
                // 3 dB louder than the one taken, or the switch would go back and forth.
                self.alone = Some(loudest);
            }
        }
        for c in 0..ch {
            self.target[c] = match self.alone {
                Some(a) => (c == a) as u8 as f32,
                None => 1. / ch as f32,
            };
        }
        self.energy.iter_mut().for_each(|e| *e = 0.);
        self.seen = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::super::RATE;
    use super::*;

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    /// `secs` of interleaved frames at 48 kHz, each channel's sample from `f(channel, frame)`.
    fn interleaved(channels: usize, secs: f32, f: impl Fn(usize, usize) -> f32) -> Vec<f32> {
        let frames = (secs * RATE as f32) as usize;
        (0..frames).flat_map(|i| (0..channels).map(move |c| (c, i))).map(|(c, i)| f(c, i)).collect()
    }

    /// Through a downmix in device-sized blocks, as callbacks hand them over.
    fn downmixed(channels: usize, input: &[f32]) -> Vec<f32> {
        let mut d = Downmix::new(channels, RATE);
        let mut out = Vec::new();
        for block in input.chunks(441 * channels) {
            d.process(block, &mut out);
        }
        out
    }

    #[test]
    fn a_microphone_on_one_input_keeps_its_level() {
        let voice = |i: usize| 0.3 * (i as f32 * 0.05).sin();
        // Mono passes as it is.
        assert_eq!(downmixed(1, &[0.1, 0.2, 0.3]), [0.1, 0.2, 0.3]);
        // The same on both channels: the average is the sound itself.
        let both = downmixed(2, &interleaved(2, 1., |_, i| voice(i)));
        assert!((rms(&both[24_000..]) - rms(&tone_of(voice, 24_000))).abs() < 1e-3);
        // Only on the right: half a second in, it is taken alone, not halved.
        let right = downmixed(2, &interleaved(2, 2., |c, i| if c == 1 { voice(i) } else { 0. }));
        let full = rms(&tone_of(voice, 48_000));
        assert!((rms(&right[48_000..]) / full - 1.).abs() < 0.01, "{}", rms(&right[48_000..]) / full);
        // Eight inputs, the voice on the sixth and a little hiss on the rest: the voice alone.
        let hiss = |c: usize, i: usize| 0.002 * (((i * 7919 + c * 104_729) % 1000) as f32 / 500. - 1.);
        let eight = downmixed(8, &interleaved(8, 2., |c, i| if c == 5 { voice(i) } else { hiss(c, i) }));
        assert!((rms(&eight[48_000..]) / full - 1.).abs() < 0.01, "{}", rms(&eight[48_000..]) / full);
    }

    fn tone_of(f: impl Fn(usize) -> f32, frames: usize) -> Vec<f32> {
        (0..frames).map(f).collect()
    }

    #[test]
    fn the_downmix_does_not_flap_between_close_channels() {
        // Two inputs a dB apart, swapping which is louder every quarter second: once on one, it
        // stays, since neither is ever 3 dB above the other.
        let mut d = Downmix::new(4, RATE);
        let mut out = Vec::new();
        let input = interleaved(4, 6., |c, i| {
            let swap = (i / 12_000) % 2 == 0;
            match (c, swap) {
                (0, true) | (1, false) => 0.30,
                (0, false) | (1, true) => 0.27,
                _ => 0.,
            }
        });
        let mut picks = Vec::new();
        for block in input.chunks(480 * 4) {
            d.process(block, &mut out);
            picks.push(d.alone);
        }
        picks.dedup();
        assert!(picks.len() <= 2, "{picks:?}");
        // And a change fades: no sample jumps by more than a fade step's worth.
        let mut d = Downmix::new(2, RATE);
        let mut out = Vec::new();
        d.process(&interleaved(2, 1., |c, _| if c == 0 { 0.5 } else { 0. }), &mut out);
        assert!(out.windows(2).all(|w| (w[1] - w[0]).abs() <= 0.5 * d.step + 1e-6));
        assert!((out.last().unwrap() - 0.5).abs() < 1e-6, "{}", out.last().unwrap());
    }
}
