//! Screenshots returned in a command's answer (`inline: true`) instead of
//! a file on the daemon's machine (D53), shared by `media.screenshot`,
//! `physical.screenshot` and `simulator.screenshot`.

use base64::Engine;
use serde_json::{Value, json};

use crate::{JidrError, JidrResult};

/// The largest PNG a command returns inline: 3 MiB, about 4 MiB once
/// base64-encoded, the protocol's line limit.
pub const INLINE_MAX_BYTES: usize = 3 * 1024 * 1024;

/// The smallest `max_size` a screenshot command takes.
pub const MIN_MAX_SIZE: u32 = 16;

/// Checks the shared screenshot params: `inline` and `path` exclude each
/// other, and `max_size` is at least [`MIN_MAX_SIZE`].
pub fn check_params(inline: bool, has_path: bool, max_size: Option<u32>) -> JidrResult<()> {
    if inline && has_path {
        return Err(JidrError::usage(
            "inline returns the PNG in the answer; leave out path",
        ));
    }
    if max_size.is_some_and(|m| m < MIN_MAX_SIZE) {
        return Err(JidrError::usage(format!(
            "max_size must be at least {MIN_MAX_SIZE}"
        )));
    }
    Ok(())
}

/// The answer of an inline screenshot: `{png, width, height, screen?}`,
/// `png` base64, `screen` the screen's own size in pixels when the image was
/// scaled down. `usage` when the PNG is too large to send.
pub fn inline_answer(png: &[u8], screen: Option<(u32, u32)>) -> JidrResult<Value> {
    if png.len() > INLINE_MAX_BYTES {
        return Err(JidrError::usage(format!(
            "the screenshot is {} KB, more than an answer can carry ({} KB); pass max_size",
            png.len() / 1024,
            INLINE_MAX_BYTES / 1024
        )));
    }
    let (w, h) = png_size(png).unwrap_or((0, 0));
    let mut v = json!({
        "png": base64::engine::general_purpose::STANDARD.encode(png),
        "width": w,
        "height": h,
    });
    if let Some((sw, sh)) = screen {
        v["screen"] = json!({ "width": sw, "height": sh });
    }
    Ok(v)
}

/// Width and height from a PNG's IHDR chunk.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.get(..8)? != b"\x89PNG\r\n\x1a\n" || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
    Some((w, h))
}

/// Scales a PNG down to fit a `max`×`max` box (box filter), as the
/// emulator does for its gRPC screenshots; returns (png, width, height).
/// Smaller images come back as they are.
pub fn fit_png(png: &[u8], max: u32) -> JidrResult<(Vec<u8>, u32, u32)> {
    let (buf, w, h, channels) = decode(png)?;
    let k = (f64::from(max) / f64::from(w.max(h).max(1))).min(1.0);
    if k >= 1.0 {
        return Ok((png.to_vec(), w, h));
    }
    let (nw, nh) = scaled(w, h, k);
    let out = box_filter(&buf, (w, h), channels, (nw, nh), 3);
    let mut png_out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_out, nw, nh);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| bad_png(&e))?;
        wr.write_image_data(&out).map_err(|e| bad_png(&e))?;
    }
    Ok((png_out, nw, nh))
}

/// Turns a PNG by `quarter` quarter turns counter-clockwise; returns
/// (png, width, height). No turn gives the PNG back as it is.
pub fn turn_png(png: &[u8], quarter: u8) -> JidrResult<(Vec<u8>, u32, u32)> {
    let quarter = quarter % 4;
    if quarter == 0 {
        let (w, h) = png_size(png).unwrap_or((0, 0));
        return Ok((png.to_vec(), w, h));
    }
    let (buf, w, h, channels) = decode(png)?;
    let (nw, nh) = if quarter == 2 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(buf.len());
    for y in 0..nh {
        for x in 0..nw {
            // The source pixel shown at `x`, `y`.
            let (sx, sy) = match quarter {
                1 => (w - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, h - 1 - x),
            };
            let i = (sy as usize * w as usize + sx as usize) * channels;
            out.extend_from_slice(buf.get(i..i + channels).unwrap_or_default());
        }
    }
    let mut png_out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_out, nw, nh);
        enc.set_color(match channels {
            1 => png::ColorType::Grayscale,
            2 => png::ColorType::GrayscaleAlpha,
            3 => png::ColorType::Rgb,
            _ => png::ColorType::Rgba,
        });
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| bad_png(&e))?;
        wr.write_image_data(&out).map_err(|e| bad_png(&e))?;
    }
    Ok((png_out, nw, nh))
}

/// A PNG's pixels as 8-bit RGBA, top row first: (rgba, width, height). Grey
/// images repeat their one channel; images without alpha are opaque.
pub fn png_rgba(png: &[u8]) -> JidrResult<(Vec<u8>, u32, u32)> {
    let (buf, w, h, channels) = decode(png)?;
    let rgba = match channels {
        4 => buf,
        _ => buf
            .chunks_exact(channels.max(1))
            .flat_map(|px| match *px {
                [g] => [g, g, g, u8::MAX],
                [g, a] => [g, g, g, a],
                [r, g, b] => [r, g, b, u8::MAX],
                _ => [0, 0, 0, u8::MAX],
            })
            .collect(),
    };
    Ok((rgba, w, h))
}

/// Scales `width` × `height` RGBA pixels down to fit a `max_width` ×
/// `max_height` box with the same box filter as [`fit_png`], keeping the
/// aspect ratio; a side of 0 doesn't limit. Returns (rgba, width, height);
/// smaller images come back as they are.
pub fn fit_rgba(
    rgba: Vec<u8>,
    (width, height): (u32, u32),
    (max_width, max_height): (u32, u32),
) -> (Vec<u8>, u32, u32) {
    let side = |max: u32, len: u32| {
        if max == 0 {
            1.0
        } else {
            f64::from(max) / f64::from(len.max(1))
        }
    };
    let k = side(max_width, width).min(side(max_height, height));
    if k >= 1.0 {
        return (rgba, width, height);
    }
    let (nw, nh) = scaled(width, height, k);
    let out = box_filter(&rgba, (width, height), 4, (nw, nh), 4);
    (out, nw, nh)
}

fn bad_png(e: &dyn std::fmt::Display) -> JidrError {
    JidrError::unexpected(format!("screenshot PNG: {e}"))
}

/// A PNG's 8-bit samples: (samples, width, height, samples per pixel).
fn decode(png: &[u8]) -> JidrResult<(Vec<u8>, u32, u32, usize)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| bad_png(&e))?;
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| bad_png(&"too large"))?
    ];
    let info = reader.next_frame(&mut buf).map_err(|e| bad_png(&e))?;
    buf.truncate(info.buffer_size());
    Ok((buf, info.width, info.height, info.color_type.samples()))
}

/// `width` × `height` scaled by `k`, rounded, at least 1 × 1.
fn scaled(width: u32, height: u32, k: f64) -> (u32, u32) {
    (
        ((f64::from(width) * k).round() as u32).max(1),
        ((f64::from(height) * k).round() as u32).max(1),
    )
}

/// The box filter: each pixel of the `nw` × `nh` result is the mean of the
/// source pixels it covers, `out` channels each (a source with fewer
/// channels repeats its last one).
fn box_filter(
    src: &[u8],
    (w, h): (u32, u32),
    channels: usize,
    (nw, nh): (u32, u32),
    out: usize,
) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(nw as usize * nh as usize * out);
    let mut sum = vec![0u32; out];
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            sum.fill(0);
            let mut n = 0;
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let i = (sy * w + sx) as usize * channels;
                    for (c, s) in sum.iter_mut().enumerate() {
                        // Grey images repeat their one channel.
                        *s += u32::from(src.get(i + c.min(channels - 1)).copied().unwrap_or(0));
                    }
                    n += 1;
                }
            }
            pixels.extend(sum.iter().map(|s| (s / n.max(1)) as u8));
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_png(w: u32, h: u32) -> Vec<u8> {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, w, h);
            enc.set_color(png::ColorType::Rgba);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&vec![200u8; (w * h * 4) as usize])
                .unwrap();
        }
        png
    }

    #[test]
    fn screenshots_are_fitted_in_the_box() {
        let png = rgba_png(40, 100);
        let (out, w, h) = fit_png(&png, 50).unwrap();
        assert_eq!((w, h), (20, 50));
        assert_eq!(png_size(&out), Some((20, 50)));
        let (same, w, h) = fit_png(&png, 1024).unwrap();
        assert_eq!(
            (w, h, same == png),
            (40, 100, true),
            "small screens stay as they are"
        );
    }

    #[test]
    fn pngs_turn_counter_clockwise() {
        // a b c
        // d e f
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 3, 2);
            enc.set_color(png::ColorType::Rgb);
            let mut wr = enc.write_header().unwrap();
            let px: Vec<u8> = b"abcdef".iter().flat_map(|p| [*p; 3]).collect();
            wr.write_image_data(&px).unwrap();
        }
        let turned = |quarter| {
            let (out, w, h) = turn_png(&png, quarter).unwrap();
            assert_eq!(png_size(&out), Some((w, h)));
            let (rgba, ..) = png_rgba(&out).unwrap();
            let px: Vec<u8> = rgba.iter().step_by(4).copied().collect();
            (w, h, String::from_utf8(px).unwrap())
        };
        assert_eq!(turned(0), (3, 2, "abcdef".into()));
        // The top edge is on the left: c on top of b on top of a.
        assert_eq!(turned(1), (2, 3, "cfbead".into()));
        assert_eq!(turned(2), (3, 2, "fedcba".into()));
        assert_eq!(turned(3), (2, 3, "daebfc".into()));
        assert_eq!(turned(5), turned(1));
    }

    #[test]
    fn png_pixels_become_rgba_and_are_fitted_in_a_box() {
        let png = rgba_png(40, 100);
        let (rgba, w, h) = png_rgba(&png).unwrap();
        assert_eq!((w, h, rgba.len()), (40, 100, 40 * 100 * 4));
        assert!(rgba.iter().all(|&b| b == 200));
        let (out, w, h) = fit_rgba(rgba.clone(), (40, 100), (20, 1000));
        assert_eq!((w, h, out.len()), (20, 50, 20 * 50 * 4));
        assert!(
            out.iter().all(|&b| b == 200),
            "the box filter keeps a flat colour"
        );
        // The tighter side decides; 0 doesn't limit.
        assert_eq!(fit_rgba(rgba.clone(), (40, 100), (1000, 25)).1, 10);
        assert_eq!(fit_rgba(rgba.clone(), (40, 100), (0, 50)).1, 20);
        let (same, w, h) = fit_rgba(rgba.clone(), (40, 100), (0, 0));
        assert_eq!((w, h, same == rgba), (40, 100, true));
        assert_eq!(fit_rgba(rgba.clone(), (40, 100), (400, 400)).1, 40);
    }

    #[test]
    fn grey_and_rgb_pngs_become_opaque_rgba() {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 2, 1);
            enc.set_color(png::ColorType::Grayscale);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&[10, 20]).unwrap();
        }
        assert_eq!(
            png_rgba(&png).unwrap(),
            (vec![10, 10, 10, 255, 20, 20, 20, 255], 2, 1)
        );
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 1, 1);
            enc.set_color(png::ColorType::Rgb);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&[1, 2, 3]).unwrap();
        }
        assert_eq!(png_rgba(&png).unwrap(), (vec![1, 2, 3, 255], 1, 1));
        assert!(png_rgba(b"not a png").is_err());
    }

    #[test]
    fn png_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(461u32.to_be_bytes());
        png.extend(1024u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((461, 1024)));
        assert_eq!(png_size(b"GIF89a"), None);
    }

    #[test]
    fn inline_answers_carry_base64_and_sizes() {
        let png = rgba_png(4, 8);
        let v = inline_answer(&png, Some((1080, 2400))).unwrap();
        assert_eq!(v["width"], 4);
        assert_eq!(v["height"], 8);
        assert_eq!(v["screen"], json!({ "width": 1080, "height": 2400 }));
        let back = base64::engine::general_purpose::STANDARD
            .decode(v["png"].as_str().unwrap())
            .unwrap();
        assert_eq!(back, png);
        assert!(inline_answer(&png, None).unwrap().get("screen").is_none());
    }

    #[test]
    fn inline_answers_have_a_size_limit() {
        let big = vec![0u8; INLINE_MAX_BYTES + 1];
        let e = inline_answer(&big, None).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::Usage);
        assert!(e.message.contains("max_size"), "{}", e.message);
    }

    #[test]
    fn shared_params_are_checked() {
        assert!(check_params(false, true, None).is_ok());
        assert!(check_params(true, false, Some(1024)).is_ok());
        assert_eq!(
            check_params(true, true, None).unwrap_err().code,
            crate::ErrorCode::Usage
        );
        assert_eq!(
            check_params(false, false, Some(8)).unwrap_err().code,
            crate::ErrorCode::Usage
        );
    }
}
