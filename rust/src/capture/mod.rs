//! Screen capture: the primary monitor as tightly packed BGRA.

#[cfg(windows)]
mod windows;

/// One captured picture: `bgra.len() == width * height * 4`, rows without padding.
#[derive(Default, Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

pub trait Capturer: Send {
    /// Fills `out` with a new picture. Returns false when the screen hasn't changed since the last call.
    fn grab(&mut self, out: &mut Frame) -> anyhow::Result<bool>;
}

/// The main monitor's size in real pixels, before any picture has been captured.
pub fn screen_size(test_pattern: bool) -> (usize, usize) {
    if test_pattern {
        return (TP_W, TP_H);
    }
    #[cfg(windows)]
    {
        use windows_capture::monitor::Monitor;
        if let Ok(m) = Monitor::primary()
            && let (Ok(w), Ok(h)) = (m.width(), m.height())
        {
            return (w as usize, h as usize);
        }
    }
    (0, 0)
}

pub fn open(test_pattern: bool) -> anyhow::Result<Box<dyn Capturer>> {
    if test_pattern {
        return Ok(Box::new(TestPattern::default()));
    }
    #[cfg(windows)]
    return Ok(Box::new(windows::Duplication::new()?));
    #[cfg(not(windows))]
    anyhow::bail!("screen capture on this system isn't built yet; use --test-pattern")
}

/// A moving 1920x1080 picture with sharp edges and text-like detail: a stand-in screen for tests.
/// Drawn once at double width; each frame copies a sliding window, so drawing costs almost nothing.
#[derive(Default)]
pub struct TestPattern {
    tick: usize,
    base: Vec<u8>,
}

const TP_W: usize = 1920;
const TP_H: usize = 1080;

impl TestPattern {
    fn draw_base(&mut self) {
        let w2 = TP_W * 2;
        self.base = vec![0; w2 * TP_H * 4];
        for (y, row) in self.base.chunks_exact_mut(w2 * 4).enumerate() {
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let bar = (x / 64) % 2 == 0;
                let fine = (x ^ y) & 4 == 0; // small checker: like text, hard to compress
                px.copy_from_slice(&[
                    if bar { 200 } else { 40 },
                    (y * 255 / TP_H) as u8,
                    if fine { 230 } else { 20 },
                    255,
                ]);
            }
        }
    }
}

impl Capturer for TestPattern {
    fn grab(&mut self, out: &mut Frame) -> anyhow::Result<bool> {
        if self.base.is_empty() {
            self.draw_base();
        }
        out.width = TP_W;
        out.height = TP_H;
        out.bgra.resize(TP_W * TP_H * 4, 0);
        let shift = (self.tick * 8) % TP_W; // multiples of 8 keep the checker aligned
        self.tick += 1;
        for (y, row) in out.bgra.as_chunks_mut::<{ TP_W * 4 }>().0.iter_mut().enumerate() {
            let src = (y * TP_W * 2 + shift) * 4;
            row.copy_from_slice(&self.base[src..src + TP_W * 4]);
        }
        Ok(true)
    }
}
