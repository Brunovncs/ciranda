//! Decoding pictures for drawing: the format from the content type or the bytes, scaled down to
//! the box they go in, as the BGRA frames GPUI draws. Pure, and slow: run it off the UI thread.

use gpui::RenderImage;
use std::sync::Arc;

/// The image format for a content type, falling back to sniffing the bytes.
pub fn image_format(content_type: &str, bytes: &[u8]) -> Option<image::ImageFormat> {
    use image::ImageFormat;
    Some(match content_type {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::WebP,
        "image/bmp" => ImageFormat::Bmp,
        _ => match bytes {
            [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
            [0xff, 0xd8, ..] => ImageFormat::Jpeg,
            [b'G', b'I', b'F', ..] => ImageFormat::Gif,
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::WebP,
            [b'B', b'M', ..] => ImageFormat::Bmp,
            _ => return None,
        },
    })
}

/// What a picture may cost to decode at all: a bigger one fails rather than taking the memory.
fn decode_limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(16_384);
    l.max_image_height = Some(16_384);
    l.max_alloc = Some(512 << 20);
    l
}

/// The size `w` × `h` scaled down (never up) to fit in `fit`, keeping its shape.
pub fn fit_within(w: u32, h: u32, fit: (u32, u32)) -> (u32, u32) {
    if w <= fit.0 && h <= fit.1 {
        return (w, h);
    }
    let scale = (fit.0 as f64 / w as f64).min(fit.1 as f64 / h as f64);
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

/// Decodes a picture no bigger than `fit`, as the BGRA frames GPUI draws, and what it costs in
/// bytes. Animated GIFs keep their frames, as many as fit in 64 MB, and GPUI animates them. Slow:
/// run it off the UI thread.
pub fn decode_picture(bytes: &[u8], content_type: &str, fit: (u32, u32)) -> anyhow::Result<(Arc<RenderImage>, usize)> {
    let (frames, cost) = decode_bgra(bytes, content_type, fit)?;
    Ok((Arc::new(RenderImage::new(frames)), cost))
}

pub fn decode_bgra(bytes: &[u8], content_type: &str, fit: (u32, u32)) -> anyhow::Result<(Vec<image::Frame>, usize)> {
    use image::{AnimationDecoder, Frame, ImageDecoder, RgbaImage};
    use std::io::Cursor;
    const MAX_FRAMES_BYTES: usize = 64 << 20;
    // Each frame is its own image whatever its size: a GIF of a million 1×1 frames fits in an
    // upload and costs little in pixels, so the count and a per-frame overhead are capped too.
    const MAX_FRAMES: usize = 1000;
    const FRAME_OVERHEAD: usize = 4 << 10;
    let format = image_format(content_type, bytes).ok_or_else(|| anyhow::anyhow!("not a picture"))?;
    let bgra = |mut img: RgbaImage| {
        for px in img.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        img
    };
    let mut frames = Vec::new();
    let mut cost = 0;
    if format == image::ImageFormat::Gif {
        let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
        decoder.set_limits(decode_limits())?;
        for frame in decoder.into_frames() {
            let frame = frame?;
            let delay = frame.delay();
            let buf = frame.into_buffer();
            let (w, h) = fit_within(buf.width(), buf.height(), fit);
            let buf = if (w, h) == buf.dimensions() { buf } else { image::imageops::thumbnail(&buf, w, h) };
            cost += buf.len() + FRAME_OVERHEAD;
            frames.push(Frame::from_parts(bgra(buf), 0, 0, delay));
            if cost >= MAX_FRAMES_BYTES || frames.len() >= MAX_FRAMES {
                break;
            }
        }
        anyhow::ensure!(!frames.is_empty(), "a GIF without frames");
    } else {
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        reader.limits(decode_limits());
        let img = reader.decode()?;
        let img = if img.width() > fit.0 || img.height() > fit.1 { img.thumbnail(fit.0, fit.1) } else { img };
        let buf = img.into_rgba8();
        cost = buf.len();
        frames.push(Frame::new(bgra(buf)));
    }
    Ok((frames, cost))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Twice an attachment's box, as the session decodes them.
    const THUMBNAIL: (u32, u32) = (840, 600);

    #[test]
    fn pictures_shrink_to_fit_and_keep_their_shape() {
        assert_eq!(fit_within(400, 200, THUMBNAIL), (400, 200));
        assert_eq!(fit_within(11_000, 11_000, THUMBNAIL), (600, 600));
        assert_eq!(fit_within(8_400, 1_000, THUMBNAIL), (840, 100));
        assert_eq!(fit_within(10_000, 1, (100, 100)), (100, 1));
    }

    #[test]
    fn a_big_picture_decodes_small_and_a_huge_one_is_refused() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(2000, 1000, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (img, cost) = decode_picture(&png, "image/png", THUMBNAIL).unwrap();
        assert_eq!((img.size(0).width.0, img.size(0).height.0), (840, 420));
        assert_eq!(cost, 840 * 420 * 4);
        // Blue first: GPUI wants BGRA.
        assert_eq!(&img.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        assert!(decode_picture(b"not a picture", "text/plain", THUMBNAIL).is_err());

        // Wider than any picture is allowed to be: refused instead of decoded.
        let mut wide = Vec::new();
        image::GrayImage::new(16_385, 1).write_to(&mut std::io::Cursor::new(&mut wide), image::ImageFormat::Png).unwrap();
        let err = decode_picture(&wide, "image/png", THUMBNAIL).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("limit"), "{err}");
    }
}
