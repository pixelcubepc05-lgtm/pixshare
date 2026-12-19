//! Capture -> scale -> H.264, on one thread, shared by every viewer.
//!
//! Viewers pick a quality (height and frame rate). Each quality in use is a *rendition*: one scaler and encoder,
//! whose pictures go to every viewer of that quality. The screen is captured once per tick for all of them.
//! A rendition nobody watches is dropped; with no renditions nothing is captured or encoded.
//!
//! While the owner hides their screen, every rendition is blurred before encoding, so the real picture never
//! leaves this thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, UsageType};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use tokio::sync::broadcast;

use crate::capture::{self, Frame};

/// Heights a viewer may choose (same list as the viewer page and the Python version).
pub const HEIGHTS: [usize; 6] = [2160, 1440, 1080, 720, 540, 360];
pub const FPS_CHOICES: [u32; 5] = [60, 30, 24, 15, 10];
pub const DEFAULT_QUALITY: Quality = Quality { height: 1080, fps: 30 };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Quality {
    pub height: usize,
    pub fps: u32,
}

impl Quality {
    /// Only the choices the viewer page offers: anything else is refused, so nobody can ask for 100,000 fps.
    pub fn new(height: usize, fps: u32) -> Option<Self> {
        (HEIGHTS.contains(&height) && FPS_CHOICES.contains(&fps)).then_some(Self { height, fps })
    }

    pub fn frame_duration(self) -> Duration {
        Duration::from_secs(1) / self.fps
    }
}

struct Rendition {
    tx: broadcast::Sender<Bytes>,
    keyframe: AtomicBool,
}

struct Shared {
    test_pattern: bool,
    renditions: Mutex<HashMap<Quality, Arc<Rendition>>>,
    /// Size of the captured screen (viewers draw their marks at this size), once known.
    screen: Mutex<(usize, usize)>,
    hidden: AtomicBool,
    error: Mutex<Option<String>>,
    /// waiting for a full-resolution copy of the screen (Save picture, Send picture)
    snapshots: Mutex<Vec<std::sync::mpsc::Sender<Frame>>>,
}

#[derive(Clone)]
pub struct Video(Arc<Shared>);

impl Video {
    /// Starts the video thread. The screen itself is opened only when the first viewer subscribes.
    pub fn start(test_pattern: bool) -> anyhow::Result<Self> {
        let video = Self(Arc::new(Shared {
            test_pattern,
            renditions: Mutex::default(),
            screen: Mutex::default(),
            hidden: AtomicBool::new(false),
            error: Mutex::default(),
            snapshots: Mutex::default(),
        }));
        let worker = video.clone();
        std::thread::Builder::new()
            .name("video".into())
            .spawn(move || worker.run())?;
        Ok(video)
    }

    /// Start receiving pictures of this quality, beginning with a key frame.
    pub fn subscribe(&self, q: Quality) -> broadcast::Receiver<Bytes> {
        let mut all = self.0.renditions.lock().unwrap();
        let r = all.entry(q).or_insert_with(|| {
            // a slow viewer skips pictures (then asks for a key frame) instead of holding everyone up
            Arc::new(Rendition {
                tx: broadcast::channel(8).0,
                keyframe: AtomicBool::new(true),
            })
        });
        r.keyframe.store(true, Ordering::Relaxed);
        r.tx.subscribe()
    }

    /// The next picture of this quality is sent whole, so a viewer that lost packets gets a clean picture again.
    pub fn request_keyframe(&self, q: Quality) {
        if let Some(r) = self.0.renditions.lock().unwrap().get(&q) {
            r.keyframe.store(true, Ordering::Relaxed);
        }
    }

    /// The captured screen's size; before the first picture, the main monitor's.
    pub fn screen_size(&self) -> (usize, usize) {
        match *self.0.screen.lock().unwrap() {
            (0, 0) => capture::screen_size(self.0.test_pattern),
            known => known,
        }
    }

    pub fn set_hidden(&self, hidden: bool) {
        self.0.hidden.store(hidden, Ordering::SeqCst);
        // send a picture at once so viewers see the change now, not at the next screen change
        for r in self.0.renditions.lock().unwrap().values() {
            r.keyframe.store(true, Ordering::Relaxed);
        }
    }

    pub fn hidden(&self) -> bool {
        self.0.hidden.load(Ordering::SeqCst)
    }

    /// The screen as it is now, at full resolution (never the compressed video). Only while someone watches:
    /// the screen isn't captured otherwise.
    pub fn snapshot(&self) -> Option<Frame> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.0.snapshots.lock().unwrap().push(tx);
        rx.recv_timeout(Duration::from_secs(3)).ok()
    }

    /// A problem the owner should see (for example, the screen can't be captured).
    pub fn error(&self) -> Option<String> {
        self.0.error.lock().unwrap().clone()
    }

    fn run(&self) {
        let mut capturer: Option<Box<dyn capture::Capturer>> = None;
        let mut frame = Frame::default();
        let mut resizer = Resizer::new();
        let mut pipelines: HashMap<Quality, Pipeline> = HashMap::new();
        loop {
            let wanted: Vec<(Quality, Arc<Rendition>)> = {
                let mut all = self.0.renditions.lock().unwrap();
                all.retain(|_, r| r.tx.receiver_count() > 0);
                all.iter().map(|(q, r)| (*q, r.clone())).collect()
            };
            pipelines.retain(|q, _| wanted.iter().any(|(w, _)| w == q));
            if wanted.is_empty() {
                std::thread::sleep(Duration::from_millis(30));
                continue;
            }
            let now = Instant::now();
            let due: Vec<_> = wanted
                .iter()
                .filter(|(q, _)| pipelines.get(q).is_none_or(|p| now >= p.next_due))
                .collect();
            if due.is_empty() {
                let next = pipelines.values().map(|p| p.next_due).min().unwrap_or(now);
                std::thread::sleep(next.saturating_duration_since(now).min(Duration::from_millis(30)));
                continue;
            }

            if capturer.is_none() {
                match capture::open(self.0.test_pattern) {
                    Ok(c) => capturer = Some(c),
                    Err(e) => {
                        *self.0.error.lock().unwrap() = Some(format!("Can't capture the screen: {e:#}"));
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                }
            }
            let changed = match capturer.as_mut().expect("opened above").grab(&mut frame) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("capture failed: {e:#}");
                    false
                }
            };
            if frame.width == 0 {
                std::thread::sleep(Duration::from_millis(10)); // no picture yet
                continue;
            }
            *self.0.screen.lock().unwrap() = (frame.width, frame.height);
            for wants in self.0.snapshots.lock().unwrap().drain(..) {
                let _ = wants.send(frame.clone());
            }
            let hidden = self.hidden();

            for (q, r) in due {
                let p = pipelines.entry(*q).or_insert_with(|| Pipeline::new(*q, now));
                p.next_due = (p.next_due + q.frame_duration()).max(now); // fell behind: don't catch up in a burst
                let key = r.keyframe.swap(false, Ordering::Relaxed);
                if !changed && !key {
                    continue; // nothing new: viewers keep showing the last picture
                }
                match p.encode(&mut resizer, &frame, hidden, key) {
                    Ok(Some(data)) => {
                        let _ = r.tx.send(data);
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!("encoding {q:?} failed: {e:#}"),
                }
            }
        }
    }
}

/// One quality's scaler and encoder.
struct Pipeline {
    quality: Quality,
    next_due: Instant,
    encoder: Option<(Encoder, usize, usize, YUVBuffer)>,
    scaled: Vec<u8>,
    tiny: Vec<u8>,
    blurred: Vec<u8>,
}

impl Pipeline {
    fn new(quality: Quality, now: Instant) -> Self {
        Self {
            quality,
            next_due: now,
            encoder: None,
            scaled: Vec::new(),
            tiny: Vec::new(),
            blurred: Vec::new(),
        }
    }

    fn encode(
        &mut self,
        resizer: &mut Resizer,
        frame: &Frame,
        hidden: bool,
        key: bool,
    ) -> anyhow::Result<Option<Bytes>> {
        let (w, h) = fit(frame.width, frame.height, self.quality.height);
        let mut pixels: &[u8] = &frame.bgra;
        if (w, h) != (frame.width, frame.height) {
            let alg = ResizeAlg::Convolution(FilterType::Bilinear);
            scale(
                resizer,
                pixels,
                (frame.width, frame.height),
                (w, h),
                alg,
                &mut self.scaled,
            )?;
            pixels = &self.scaled;
        }
        if hidden {
            // shrink to 48 px wide and back: shapes and colours only, no readable detail (as the Python version)
            let (tw, th) = (48, (48 * h / w).max(2));
            scale(
                resizer,
                pixels,
                (w, h),
                (tw, th),
                ResizeAlg::Convolution(FilterType::Box),
                &mut self.tiny,
            )?;
            let alg = ResizeAlg::Convolution(FilterType::CatmullRom);
            scale(resizer, &self.tiny, (tw, th), (w, h), alg, &mut self.blurred)?;
            pixels = &self.blurred;
        }
        if self.encoder.as_ref().is_none_or(|(_, ew, eh, _)| (*ew, *eh) != (w, h)) {
            self.encoder = Some((new_encoder(self.quality.fps, w, h)?, w, h, YUVBuffer::new(w, h)));
        }
        let (enc, _, _, yuv) = self.encoder.as_mut().expect("encoder was just made");
        yuv.read_bgra8(BgraSliceU8::new(pixels, (w, h)));
        if key {
            enc.force_intra_frame();
        }
        let data = enc.encode(yuv)?.to_vec();
        Ok((!data.is_empty()).then(|| Bytes::from(data)))
    }
}

/// The picture size sent to viewers: at most `max_h` tall and 16:9 of that wide, same shape, even sides (H.264
/// needs them). Never enlarged. Same rule as the Python version's `fit`.
pub fn fit(w: usize, h: usize, max_h: usize) -> (usize, usize) {
    let max_w = max_h * 16 / 9;
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    let (sw, sh) = ((w as f64 * scale) as usize, (h as f64 * scale) as usize);
    (sw.max(2) & !1, sh.max(2) & !1)
}

fn scale(
    resizer: &mut Resizer,
    src: &[u8],
    (sw, sh): (usize, usize),
    (dw, dh): (usize, usize),
    alg: ResizeAlg,
    out: &mut Vec<u8>,
) -> anyhow::Result<()> {
    let src = ImageRef::new(sw as u32, sh as u32, src, PixelType::U8x4)?;
    out.resize(dw * dh * 4, 0);
    let mut dst = Image::from_slice_u8(dw as u32, dh as u32, out, PixelType::U8x4)?;
    resizer.resize(&src, &mut dst, &ResizeOptions::new().resize_alg(alg))?;
    Ok(())
}

/// For `--self-test`: one picture through the scaler and the H.264 encoder.
pub fn self_test() -> anyhow::Result<()> {
    let mut frame = Frame::default();
    capture::Capturer::grab(&mut capture::TestPattern::default(), &mut frame)?;
    let mut p = Pipeline::new(DEFAULT_QUALITY, Instant::now());
    let data = p.encode(&mut Resizer::new(), &frame, false, true)?;
    anyhow::ensure!(data.is_some_and(|d| d.len() > 100), "the encoder gave no picture");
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
    use crate::capture::Capturer;

    #[test]
    fn sizes_fit_the_choice_and_are_even() {
        assert_eq!(fit(2560, 1440, 1080), (1920, 1080));
        assert_eq!(fit(1366, 768, 1080), (1366, 768)); // never enlarged
        assert_eq!(fit(1365, 767, 1080), (1364, 766));
        assert_eq!(fit(3840, 2160, 720), (1280, 720));
        assert_eq!(fit(3440, 1440, 1080), (1920, 802)); // ultra-wide: limited by width
        assert_eq!(fit(1080, 1920, 720), (404, 720)); // portrait
    }

    #[test]
    fn only_offered_qualities_are_accepted() {
        assert!(Quality::new(1080, 30).is_some());
        assert!(Quality::new(1081, 30).is_none());
        assert!(Quality::new(1080, 1000).is_none());
        assert!(Quality::new(0, 0).is_none());
    }

    fn h264_nal_types(data: &[u8]) -> Vec<u8> {
        data.windows(5)
            .filter(|w| w[..4] == [0, 0, 0, 1])
            .map(|w| w[4] & 0x1f)
            .collect()
    }

    #[test]
    fn encodes_a_picture_into_h264() {
        let mut frame = Frame::default();
        crate::capture::TestPattern::default().grab(&mut frame).unwrap();
        let mut p = Pipeline::new(DEFAULT_QUALITY, Instant::now());
        let data = p.encode(&mut Resizer::new(), &frame, false, true).unwrap().unwrap();
        assert_eq!(&data[..4], &[0, 0, 0, 1], "Annex B start code");
        // the first picture carries the stream's settings (SPS, PPS) and a key frame (IDR)
        let types = h264_nal_types(&data);
        assert!(
            types.contains(&7) && types.contains(&8) && types.contains(&5),
            "{types:?}"
        );
    }

    #[test]
    fn hidden_pictures_lose_all_detail() {
        // a fine checker (like text) must not survive the blur: the picture ends up nearly flat
        let (w, h) = (640, 360);
        let mut frame = Frame {
            width: w,
            height: h,
            bgra: vec![0; w * h * 4],
        };
        for (i, px) in frame.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            let v = if (x / 2 + y / 2) % 2 == 0 { 255 } else { 0 };
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let mut p = Pipeline::new(Quality::new(360, 30).unwrap(), Instant::now());
        p.encode(&mut Resizer::new(), &frame, true, true).unwrap();
        let (lo, hi) = p
            .blurred
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[0])
            .fold((255u8, 0u8), |(lo, hi), v| (lo.min(v), hi.max(v)));
        assert!(hi - lo < 40, "blurred picture still has detail: {lo}..{hi}");
    }

    #[test]
    fn renditions_are_shared_and_dropped_when_unwatched() {
        let video = Video::start(true).unwrap();
        let a = video.subscribe(DEFAULT_QUALITY);
        let b = video.subscribe(DEFAULT_QUALITY);
        let _c = video.subscribe(Quality::new(720, 15).unwrap());
        assert_eq!(video.0.renditions.lock().unwrap().len(), 2);
        drop(a);
        drop(b);
        let start = Instant::now();
        while video.0.renditions.lock().unwrap().len() != 1 {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "1080p30 had no viewers left but stayed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[tokio::test]
    async fn each_quality_gets_its_own_size() {
        let video = Video::start(true).unwrap();
        let mut small = video.subscribe(Quality::new(360, 30).unwrap());
        let mut big = video.subscribe(DEFAULT_QUALITY);
        let s = tokio::time::timeout(Duration::from_secs(5), small.recv())
            .await
            .unwrap()
            .unwrap();
        let b = tokio::time::timeout(Duration::from_secs(5), big.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            s.len() < b.len(),
            "360p key frame ({}) should be smaller than 1080p ({})",
            s.len(),
            b.len()
        );
        assert_eq!(video.screen_size(), (1920, 1080));
    }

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
}
