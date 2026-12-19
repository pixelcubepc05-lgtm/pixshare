//! Viewers' marks: a see-through picture each viewer draws in the browser and sends to `/annotate`.
//!
//! The picture comes from the network, so it is checked before it is decoded: PNG or WebP only, at most
//! 8 MB, at most 4096 x 4096 pixels (a tiny file can claim a huge picture), with a memory cap. It is kept as
//! premultiplied BGRA at the screen's size, ready for the see-through layer on the owner's screen and for
//! the saved review picture (the full-resolution screen with the marks on top).

use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use image::{ImageFormat, ImageReader, Limits};

use crate::capture::Frame;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;

/// Premultiplied BGRA, `bgra.len() == width * height * 4`.
#[derive(Clone)]
pub struct Layer {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

/// A viewer's picture of marks, at the screen's size. `None`: nothing drawn (all see-through).
pub fn decode(data: &[u8], screen: (usize, usize)) -> Result<Option<Layer>> {
    ensure!(data.len() <= MAX_BYTES, "too big");
    let format = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        ImageFormat::WebP
    } else {
        anyhow::bail!("not a PNG or WebP");
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits);
    let mut rgba = reader.decode().context("bad picture")?.into_rgba8();
    let (w, h) = screen;
    ensure!(w > 0 && h > 0, "the screen size isn't known yet");
    if (rgba.width() as usize, rgba.height() as usize) != (w, h) {
        rgba = image::imageops::resize(&rgba, w as u32, h as u32, image::imageops::FilterType::Triangle);
    }
    if rgba.pixels().all(|p| p[3] == 0) {
        return Ok(None);
    }
    let mut bgra = rgba.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        let a = px[3] as u16;
        let (r, g, b) = (px[0] as u16, px[1] as u16, px[2] as u16);
        *px = [(b * a / 255) as u8, (g * a / 255) as u8, (r * a / 255) as u8, a as u8];
    }
    Ok(Some(Layer {
        width: w,
        height: h,
        bgra,
    }))
}

/// Several viewers' marks in one layer, later ones on top.
pub fn stack(layers: &[&Layer]) -> Option<Layer> {
    let (first, rest) = layers.split_first()?;
    let mut out = (*first).clone();
    for top in rest.iter().filter(|l| (l.width, l.height) == (out.width, out.height)) {
        for (o, t) in out
            .bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(top.bgra.as_chunks::<4>().0)
        {
            *o = over(*t, *o);
        }
    }
    Some(out)
}

/// Premultiplied `top` over `under`.
fn over(top: [u8; 4], under: [u8; 4]) -> [u8; 4] {
    let keep = 255 - top[3] as u16;
    std::array::from_fn(|i| (top[i] as u16 + under[i] as u16 * keep / 255).min(255) as u8)
}

/// The finished review picture: the full-resolution screen with the marks on top, as a lossless PNG.
pub fn review_png(screen: &Frame, marks: Option<&Layer>) -> Result<Vec<u8>> {
    let (w, h) = (screen.width, screen.height);
    let marks = marks.filter(|m| (m.width, m.height) == (w, h));
    let mut rgb = Vec::with_capacity(w * h * 3);
    for (i, px) in screen.bgra.as_chunks::<4>().0.iter().enumerate() {
        let [b, g, r, _] = match marks {
            Some(m) => over(m.bgra.as_chunks::<4>().0[i], [px[0], px[1], px[2], 255]),
            None => *px,
        };
        rgb.extend_from_slice(&[r, g, b]);
    }
    let mut png = Vec::new();
    image::write_buffer_with_format(
        &mut Cursor::new(&mut png),
        &rgb,
        w as u32,
        h as u32,
        image::ExtendedColorType::Rgb8,
        ImageFormat::Png,
    )?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(f(x, y)));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn marks_are_scaled_to_the_screen_and_premultiplied() {
        let red_half = png(20, 10, |x, _| if x < 10 { [255, 0, 0, 128] } else { [0, 0, 0, 0] });
        let layer = decode(&red_half, (40, 20)).unwrap().unwrap();
        assert_eq!((layer.width, layer.height, layer.bgra.len()), (40, 20, 40 * 20 * 4));
        assert_eq!(&layer.bgra[..4], &[0, 0, 128, 128], "BGRA, premultiplied");
        assert_eq!(&layer.bgra[(40 - 1) * 4..40 * 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn nothing_drawn_is_no_layer() {
        assert!(decode(&png(8, 8, |_, _| [9, 9, 9, 0]), (8, 8)).unwrap().is_none());
    }

    #[test]
    fn hostile_pictures_are_refused() {
        assert!(decode(b"GIF89a....", (8, 8)).is_err(), "only PNG or WebP");
        assert!(decode(&vec![0; MAX_BYTES + 1], (8, 8)).is_err(), "too many bytes");
        // a valid header that claims 100000 x 100000 pixels: refused before any memory is taken
        let mut huge = png(1, 1, |_, _| [0, 0, 0, 255]);
        huge[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(decode(&huge, (8, 8)).is_err(), "too many pixels");
        assert!(decode(&png(8, 8, |_, _| [0; 4])[..30], (8, 8)).is_err(), "cut short");
    }

    #[test]
    fn later_marks_go_on_top() {
        let a = Layer {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 255, 255],
        };
        let b = Layer {
            width: 1,
            height: 1,
            bgra: vec![128, 0, 0, 128],
        };
        assert_eq!(stack(&[&a, &b]).unwrap().bgra, vec![128, 0, 127, 255]);
        assert!(stack(&[]).is_none());
    }

    #[test]
    fn the_review_shows_screen_and_marks() {
        let screen = Frame {
            width: 2,
            height: 1,
            bgra: vec![255, 255, 255, 255, 10, 20, 30, 255],
        };
        let marks = Layer {
            width: 2,
            height: 1,
            bgra: vec![0, 0, 255, 255, 0, 0, 0, 0],
        };
        let png = review_png(&screen, Some(&marks)).unwrap();
        let img = image::load_from_memory(&png).unwrap().into_rgb8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0], "a red mark over white");
        assert_eq!(img.get_pixel(1, 0).0, [30, 20, 10], "the screen where nothing is drawn");
    }
}
