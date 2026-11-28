//! Sound files decoded with symphonia (mp3, wav, ogg/vorbis, flac, m4a/AAC), packet by packet, as
//! stereo: whole for a soundpad clip, as it plays for a music track.

use super::RATE;
use super::resample::resample_clip;
use std::sync::Arc;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// A file's bytes for symphonia, shared rather than copied by everyone reading them.
struct Shared(Arc<Vec<u8>>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// A file open on its audio track.
pub struct Opened {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    /// The track's rate as its header gives it; each packet comes with its own.
    pub rate: u32,
    /// Kept from packet to packet: made again only for a bigger one.
    buf: Option<SampleBuffer<f32>>,
    stereo: Vec<f32>,
}

/// Opens a sound file on its audio track: the default one, or else the first that has a codec (an
/// m4a may list others first). `extension` is a hint for the probe, which also looks inside. The
/// encoder's delay and padding are trimmed, so a clip starts and ends on its sound.
pub fn open(bytes: Arc<Vec<u8>>, extension: Option<&str>) -> anyhow::Result<Opened> {
    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(Shared(bytes))), Default::default());
    let mut hint = Hint::new();
    if let Some(e) = extension {
        hint.with_extension(e);
    }
    let options = FormatOptions { enable_gapless: true, ..Default::default() };
    let format = symphonia::default::get_probe().format(&hint, mss, &options, &MetadataOptions::default())?.format;
    let audible = |t: &&symphonia::core::formats::Track| t.codec_params.codec != CODEC_TYPE_NULL;
    let track = format
        .default_track()
        .filter(audible)
        .or_else(|| format.tracks().iter().find(audible))
        .ok_or_else(|| anyhow::anyhow!("no audio in the file"))?;
    let decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let rate = track.codec_params.sample_rate.unwrap_or(44_100);
    Ok(Opened { track: track.id, rate, format, decoder, buf: None, stereo: Vec::new() })
}

/// A frame of any number of channels as stereo: mono doubled, past the first two left out.
pub fn upmix(frame: &[f32]) -> [f32; 2] {
    match *frame {
        [m] => [m, m],
        [l, r, ..] => [l, r],
        [] => [0.; 2],
    }
}

impl Opened {
    /// The next packet of the track as interleaved stereo, with its rate; None at the end of the
    /// file. A packet that does not decode is skipped.
    pub fn next_stereo(&mut self) -> Option<(&[f32], u32)> {
        loop {
            let packet = self.format.next_packet().ok()?;
            if packet.track_id() != self.track {
                continue;
            }
            let Ok(decoded) = self.decoder.decode(&packet) else { continue };
            let spec = *decoded.spec();
            let ch = spec.channels.count();
            if ch == 0 {
                continue;
            }
            if self.buf.as_ref().is_none_or(|b| b.capacity() < decoded.capacity() * ch) {
                self.buf = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
            }
            let b = self.buf.as_mut().expect("made above");
            b.copy_interleaved_ref(decoded);
            self.stereo.clear();
            self.stereo.extend(b.samples().chunks_exact(ch).flat_map(upmix));
            return Some((&self.stereo, spec.rate));
        }
    }

    /// Moves to `ms` into the track; the frames to throw away after, since a seek lands on the
    /// packet before the place asked for.
    pub fn seek_ms(&mut self, ms: f64) -> anyhow::Result<usize> {
        let to = self.format.seek(SeekMode::Accurate, SeekTo::Time { time: Time::from(ms / 1000.), track_id: Some(self.track) })?;
        let tb = self.format.tracks().iter().find(|t| t.id == self.track).and_then(|t| t.codec_params.time_base);
        let late = to.required_ts.saturating_sub(to.actual_ts);
        let skip = match tb {
            Some(tb) => {
                let t = tb.calc_time(late);
                ((t.seconds as f64 + t.frac) * self.rate as f64).round() as usize
            }
            None => late as usize,
        };
        self.decoder.reset();
        Ok(skip)
    }
}

/// Decodes a whole sound file to 48 kHz stereo.
pub fn decode(bytes: Arc<Vec<u8>>) -> anyhow::Result<Vec<f32>> {
    let mut file = open(bytes, None)?;
    let mut stereo = Vec::new();
    let mut rate = None;
    while let Some((packet, r)) = file.next_stereo() {
        rate.get_or_insert(r);
        stereo.extend_from_slice(packet);
    }
    // Whole, so the filter's delay is trimmed and its tail kept.
    Ok(rate.map_or_else(Vec::new, |r| resample_clip(&stereo, r, RATE, 2)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_frame_comes_out_stereo() {
        assert_eq!(upmix(&[0.5]), [0.5, 0.5]);
        assert_eq!(upmix(&[0.1, 0.2]), [0.1, 0.2]);
        assert_eq!(upmix(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]), [0.1, 0.2]);
    }

    #[test]
    fn a_file_decodes_whole_at_48_khz() {
        // 3 s of 1 kHz at 44.1 kHz (see `music`'s tests).
        let bytes = include_bytes!("../testdata/tone.m4a");
        let out = decode(Arc::new(bytes.to_vec())).unwrap();
        let secs = out.len() as f64 / 2. / RATE as f64;
        assert!((secs - 3.).abs() < 0.05, "{secs} s");
        assert!(out.iter().any(|s| s.abs() > 0.001), "the tone is in it");
    }
}
