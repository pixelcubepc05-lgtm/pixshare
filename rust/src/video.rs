//! Capture -> scale -> H.264, on one thread, shared by every viewer.
//!
//! Each encoded picture is broadcast to the viewers' WebRTC tracks. A new viewer asks for a key frame so its
//! picture starts at once. Nothing is captured or encoded while nobody is watching.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fast_image_resize::{
    PixelType, Resizer,
    images::{Image, ImageRef},
};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, UsageType};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use tokio::sync::broadcast;

use crate::capture::{self, Frame};

#[derive(Clone, Copy)]
pub struct Settings {
    pub fps: u32,
    pub max_height: usize,
    pub test_pattern: bool,
}

#[derive(Clone)]
pub struct Video {
    pub settings: Settings,
    tx: broadcast::Sender<Bytes>,
    keyframe: Arc<AtomicBool>,
    /// Size of the captured screen (what viewers draw their marks at), once known.
    pub screen: Arc<std::sync::Mutex<(usize, usize)>>,
}

impl Video {
    pub fn start(settings: Settings) -> anyhow::Result<Self> {
        let (tx, _) = broadcast::channel(8); // a slow viewer skips pictures instead of holding everyone up
        let video = Self {
            settings,
            tx,
            keyframe: Arc::new(AtomicBool::new(true)),
            screen: Default::default(),
        };
        let worker = video.clone();
        let mut capturer = capture::open(settings.test_pattern)?;
        std::thread::Builder::new()
            .name("video".into())
            .spawn(move || worker.run(capturer.as_mut()))?;
        Ok(video)
    }

    /// A new viewer: start sending, beginning with a key frame.
    pub fn subscribe(&self) -> broadcast::Receiver<Bytes> {
        let rx = self.tx.subscribe();
        self.request_keyframe();
        rx
    }

    /// The next picture is sent whole, so a viewer that lost packets gets a clean picture again.
    pub fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }

    pub fn frame_duration(&self) -> Duration {
        Duration::from_secs(1) / self.settings.fps
    }

    fn run(&self, capturer: &mut dyn capture::Capturer) {
        let mut frame = Frame::default();
        let mut scaled: Vec<u8> = Vec::new();
        let mut resizer = Resizer::new();
        let mut encoder: Option<(Encoder, usize, usize, YUVBuffer)> = None;
        let period = self.frame_duration();
        let mut next = Instant::now();
        loop {
            next += period;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now; // fell behind: don't try to catch up with a burst
            }
            if self.tx.receiver_count() == 0 {
                encoder = None; // nobody watching: free the encoder, capture nothing
                self.keyframe.store(true, Ordering::Relaxed);
                continue;
            }
            let changed = match capturer.grab(&mut frame) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("capture failed: {e:#}");
                    continue;
                }
            };
            let want_key = self.keyframe.swap(false, Ordering::Relaxed);
            if frame.width == 0 || (!changed && !want_key) {
                continue; // nothing new: viewers keep showing the last picture
            }
            *self.screen.lock().unwrap() = (frame.width, frame.height);
            let (w, h) = target_size(frame.width, frame.height, self.settings.max_height);
            let pixels = if (w, h) == (frame.width, frame.height) {
                &frame.bgra
            } else {
                match scale(&mut resizer, &frame, w, h, &mut scaled) {
                    Ok(()) => &scaled,
                    Err(e) => {
                        tracing::warn!("scaling failed: {e:#}");
                        continue;
                    }
                }
            };
            if encoder.as_ref().is_none_or(|(_, ew, eh, _)| (*ew, *eh) != (w, h)) {
                match new_encoder(self.settings.fps, w, h) {
                    Ok(e) => encoder = Some((e, w, h, YUVBuffer::new(w, h))),
                    Err(e) => {
                        tracing::error!("H.264 encoder failed to start: {e:#}");
                        continue;
                    }
                }
            }
            let (enc, _, _, yuv) = encoder.as_mut().expect("encoder was just made");
            yuv.read_bgra8(BgraSliceU8::new(pixels, (w, h)));
            if want_key {
                enc.force_intra_frame();
            }
            match enc.encode(yuv) {
                Ok(bits) => {
                    let data = bits.to_vec();
                    if !data.is_empty() {
                        let _ = self.tx.send(Bytes::from(data));
                    }
                }
                Err(e) => tracing::warn!("encode failed: {e:#}"),
            }
        }
    }
}

/// The picture size sent to viewers: at most `max_h` tall, same shape, even sides (H.264 needs them).
pub fn target_size(w: usize, h: usize, max_h: usize) -> (usize, usize) {
    let (w, h) = if h > max_h { (w * max_h / h, max_h) } else { (w, h) };
    (w & !1, h & !1)
}

fn scale(resizer: &mut Resizer, frame: &Frame, w: usize, h: usize, out: &mut Vec<u8>) -> anyhow::Result<()> {
    let src = ImageRef::new(frame.width as u32, frame.height as u32, &frame.bgra, PixelType::U8x4)?;
    let mut dst = Image::new(w as u32, h as u32, PixelType::U8x4);
    resizer.resize(&src, &mut dst, None)?;
    *out = dst.into_vec();
    Ok(())
}

fn new_encoder(fps: u32, w: usize, h: usize) -> anyhow::Result<Encoder> {
    // About 0.1 bit per pixel per frame: sharp text at 1080p30 is about 6 Mbit/s, fine on an office network.
    let bps = ((w * h) as f64 * fps as f64 * 0.1).clamp(1.5e6, 20e6) as u32;
    // Measured on scrolling text (bench_encode_scrolling_text, every frame encoded, none skipped):
    // * OpenH264's screen-content mode: 75 ms per 1080p frame, too slow.
    // * Camera mode, low complexity, one slice: 31 ms; one slice can't use more than one core.
    // * Plus size-limited slices on 4 threads: 14 ms at 1080p, 25 ms at 1440p, 55 ms at 4K (~18 fps on
    //   heavy scrolling; a hardware encoder will cover 4K). More threads gained nothing.
    // Small slices also fit in one network packet each.
    // Frame skipping stays off: with it on, the encoder dropped 83 of 90 frames to hold the bitrate.
    let config = EncoderConfig::new()
        .usage_type(UsageType::CameraVideoRealTime)
        .complexity(Complexity::Low)
        .num_threads(4)
        .max_slice_len(1100)
        .bitrate(BitRate::from_bps(bps))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .skip_frames(false);
    Ok(Encoder::with_api_config(OpenH264API::from_source(), config)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hard content: a page of "text" (random dark marks on white) scrolling up 7 rows a frame, like reading a
    /// document. Every frame changes everywhere and the details are tiny: the worst ordinary case for screen sharing.
    /// Run: cargo test --release bench_ -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_encode_scrolling_text() {
        for &(w, h, fps) in &[
            (1920usize, 1080usize, 30u32),
            (1920, 1080, 60),
            (2560, 1440, 30),
            (3840, 2160, 30),
        ] {
            let page_h = h * 3;
            let mut seed = 12345u32;
            let mut page = vec![255u8; w * page_h * 4];
            for y in (0..page_h).filter(|y| y % 18 < 11) {
                for x in 40..w - 40 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    if seed >> 29 == 0 {
                        let i = (y * w + x) * 4;
                        page[i..i + 3].copy_from_slice(&[30, 30, 30]);
                    }
                }
            }
            let mut enc = new_encoder(fps, w, h).unwrap();
            let mut skipped = 0;
            let mut yuv = YUVBuffer::new(w, h);
            let (frames, mut bytes) = (90usize, 0usize);
            let start = Instant::now();
            for i in 0..frames {
                let top = (i * 7) % (page_h - h);
                yuv.read_bgra8(BgraSliceU8::new(&page[top * w * 4..(top + h) * w * 4], (w, h)));
                let out = enc.encode(&yuv).unwrap();
                if matches!(out.frame_type(), openh264::encoder::FrameType::Skip) {
                    skipped += 1;
                }
                bytes += out.to_vec().len();
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            let budget = 1000.0 / fps as f64;
            println!(
                "{w}x{h}@{fps}: {ms:.1} ms per frame (budget {budget:.1}) -> {}  {:.1} Mbit/s, {skipped}/{frames} skipped",
                if ms < budget { "keeps up" } else { "TOO SLOW" },
                bytes as f64 * 8.0 * fps as f64 / frames as f64 / 1e6
            );
        }
    }

    #[test]
    fn sizes_are_capped_and_even() {
        assert_eq!(target_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(target_size(1366, 768, 1080), (1366, 768));
        assert_eq!(target_size(1365, 767, 1080), (1364, 766));
        assert_eq!(target_size(3840, 2160, 720), (1280, 720));
    }

    #[test]
    fn encodes_a_picture_into_h264() {
        let mut frame = Frame::default();
        use crate::capture::Capturer;
        crate::capture::TestPattern::default().grab(&mut frame).unwrap();
        let mut enc = new_encoder(30, frame.width, frame.height).unwrap();
        let mut yuv = YUVBuffer::new(frame.width, frame.height);
        yuv.read_bgra8(BgraSliceU8::new(&frame.bgra, (frame.width, frame.height)));
        let data = enc.encode(&yuv).unwrap().to_vec();
        assert_eq!(&data[..4], &[0, 0, 0, 1], "Annex B start code");
        // the first picture carries the stream's settings (SPS, PPS) and a key frame (IDR)
        let types: Vec<u8> = data
            .windows(5)
            .filter(|w| w[..4] == [0, 0, 0, 1])
            .map(|w| w[4] & 0x1f)
            .collect();
        assert!(
            types.contains(&7) && types.contains(&8) && types.contains(&5),
            "{types:?}"
        );
    }
}
