//! Converting between rates: the devices' own and the 48 kHz everything inside runs at.

use rubato::Resampler as _;
use rubato::audioadapter_buffers::direct::InterleavedSlice;

/// Input frames the resampler works on at a time: a little over a millisecond, so it adds next to
/// no delay to the speakers or the microphone.
const RESAMPLE_CHUNK: usize = 64;

fn sinc(from: u32, to: u32, sinc_len: usize, chunk: usize, channels: usize) -> rubato::Async<f32> {
    let params = rubato::SincInterpolationParameters::new(sinc_len, rubato::WindowFunction::BlackmanHarris2);
    rubato::Async::new_sinc(to as f64 / from as f64, 1., &params, chunk, channels, rubato::FixedAsync::Input)
        .expect("rates and chunk are positive")
}

/// Converts interleaved audio from one rate to another, keeping its place between calls. What lies
/// above the lower rate's Nyquist frequency is filtered out first (a windowed sinc, rubato's):
/// interpolating without that folded it back as noise, worst on a Bluetooth headset's hands-free
/// 16 or 8 kHz. It works in chunks of `RESAMPLE_CHUNK` input frames, holding back what doesn't
/// fill one, and after its first call allocates nothing, so it can run in a device's callback.
pub struct Resampler {
    channels: usize,
    /// None when both rates are the same: audio passes through as it is.
    sinc: Option<Box<rubato::Async<f32>>>,
    /// Input still short of a whole chunk.
    pending: Vec<f32>,
    /// One chunk's output.
    chunk: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Resampler {
        let channels = channels.max(1);
        // 128 taps: flat to within a few percent of Nyquist, at a cost a callback doesn't notice.
        let sinc = (from != to && from > 0 && to > 0).then(|| Box::new(sinc(from, to, 128, RESAMPLE_CHUNK, channels)));
        let out = sinc.as_ref().map_or(0, |s| s.output_frames_max() * channels);
        Resampler { channels, sinc, pending: Vec::with_capacity(RESAMPLE_CHUNK * channels), chunk: vec![0.; out] }
    }

    /// Input frames it takes to produce any output: worth handing over at least this many.
    pub fn chunk(&self) -> usize {
        if self.sinc.is_some() { RESAMPLE_CHUNK } else { 1 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        let Some(sinc) = self.sinc.as_mut() else {
            out.extend_from_slice(input);
            return;
        };
        let whole = RESAMPLE_CHUNK * ch;
        let mut input = &input[..input.len() / ch * ch];
        while !input.is_empty() {
            let take = (whole - self.pending.len()).min(input.len());
            self.pending.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.pending.len() < whole {
                break;
            }
            let frames_out = self.chunk.len() / ch;
            let made = match (
                InterleavedSlice::new(&self.pending[..], ch, RESAMPLE_CHUNK),
                InterleavedSlice::new_mut(&mut self.chunk[..], ch, frames_out),
            ) {
                (Ok(src), Ok(mut dst)) => sinc.process_into_buffer(&src, &mut dst, None).map_or(0, |(_, n)| n),
                _ => 0,
            };
            out.extend_from_slice(&self.chunk[..made * ch]);
            self.pending.clear();
        }
    }
}

/// A whole clip (interleaved) at another rate, without the filter's delay in front or anything
/// cut off at the end: for sounds decoded ahead of playing, not for a live stream.
pub fn resample_clip(input: &[f32], from: u32, to: u32, channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = input.len() / channels;
    if from == to || from == 0 || to == 0 || frames == 0 {
        return input.to_vec();
    }
    let mut r = sinc(from, to, 256, 1024, channels);
    match InterleavedSlice::new(input, channels, frames).map(|src| r.process_all(&src, frames, None)) {
        Ok(Ok(out)) => out.take_data(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_length_in_proportion() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        for _ in 0..10 {
            r.process(&[0.5; 441], &mut out);
        }
        // Less what is held back short of a chunk.
        let held = (RESAMPLE_CHUNK as f64 * 48_000. / 44_100.).ceil() as i64;
        assert!((4800 - held - 2..=4802).contains(&(out.len() as i64)), "{}", out.len());
        // Past the filter's delay, a constant stays that constant.
        assert!(out.iter().skip(200).all(|&s| (s - 0.5).abs() < 1e-3), "{:?}", &out[200..210]);
        let mut same = Resampler::new(48_000, 48_000, 2);
        let mut out = Vec::new();
        same.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4], "the same rate passes through");
    }

    fn tone(freq: f32, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames).map(|i| 0.5 * (i as f32 * freq * std::f32::consts::TAU / rate as f32).sin()).collect()
    }

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    /// 48 kHz to a hands-free headset's 16 kHz: a 12 kHz tone, above the 8 kHz the lower rate can
    /// hold, has to go rather than fold back to 4 kHz; 1 kHz passes at its level. Fed in uneven
    /// blocks, as a device callback hands them over.
    #[test]
    fn resampling_down_filters_out_what_the_lower_rate_cannot_hold() {
        let through = |freq: f32| {
            let mut r = Resampler::new(48_000, 16_000, 1);
            let mut out = Vec::new();
            for block in tone(freq, 48_000, 48_000).chunks(441) {
                r.process(block, &mut out);
            }
            rms(&out[1600..])
        };
        let (high, low) = (through(12_000.), through(1_000.));
        println!("16 kHz: 12 kHz comes out at {high:.6} rms, 1 kHz at {low:.4}");
        assert!(high < 0.5 / 2f32.sqrt() * 1e-3, "12 kHz aliased at {high} rms (under -60 dB wanted)");
        assert!((low / (0.5 / 2f32.sqrt()) - 1.).abs() < 0.02, "1 kHz came out at {low} rms");

        // And up: 8 kHz to 48 kHz puts nothing near 12 kHz's image (16 - 4 kHz).
        let mut r = Resampler::new(8_000, 48_000, 2);
        let stereo: Vec<f32> = tone(3_000., 8_000, 8_000).into_iter().flat_map(|s| [s, s]).collect();
        let mut out = Vec::new();
        r.process(&stereo, &mut out);
        assert!(out.len() / 2 >= 47_000);
        // 3 kHz is a whole number of samples at 48 kHz, so it is fitted exactly over whole periods.
        let left: Vec<f64> = out.chunks_exact(2).map(|f| f[0] as f64).skip(2000).take(40_000).collect();
        let phase = |i: usize| i as f64 * 3_000. * std::f64::consts::TAU / 48_000.;
        let (c, s) = left.iter().enumerate().fold((0., 0.), |(c, s), (i, &x)| (c + x * phase(i).cos(), s + x * phase(i).sin()));
        let (a, b) = (2. * c / left.len() as f64, 2. * s / left.len() as f64);
        let amp = (a * a + b * b).sqrt();
        // What is left once the 3 kHz is taken out: the images at 5, 11, 13 kHz and on.
        let rest: Vec<f32> = left.iter().enumerate().map(|(i, &x)| (x - a * phase(i).cos() - b * phase(i).sin()) as f32).collect();
        let residue = rms(&rest);
        println!("8 to 48 kHz: 3 kHz at {amp:.4}, everything else {residue:.6} rms");
        assert!((amp - 0.5).abs() < 0.02 && residue < 0.5e-3, "{amp} {residue}");
    }

    #[test]
    fn a_clip_is_resampled_whole() {
        let clip = tone(440., 44_100, 44_100);
        let out = resample_clip(&clip, 44_100, 48_000, 1);
        assert!((out.len() as i64 - 48_000).abs() <= 1, "{}", out.len());
        // No delay in front: it starts where the tone does, rising from zero.
        assert!(out[0].abs() < 0.02 && out[10] > 0.1, "{:?}", &out[..12]);
    }
}
