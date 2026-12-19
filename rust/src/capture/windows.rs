//! Windows: DXGI Desktop Duplication (like dxcam in the Python version). Honours WDA_EXCLUDEFROMCAPTURE,
//! so PixShare's own window and the marks layer stay out of the picture, and shows no capture border.

use windows_capture::dxgi_duplication_api::{DxgiDuplicationApi, DxgiDuplicationFormat, Error};
use windows_capture::monitor::Monitor;

use super::{Capturer, Frame};

pub struct Duplication {
    dup: Option<DxgiDuplicationApi>,
    scratch: Vec<u8>,
}

impl Duplication {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            dup: Some(Self::open()?),
            scratch: Vec::new(),
        })
    }

    fn open() -> anyhow::Result<DxgiDuplicationApi> {
        Ok(DxgiDuplicationApi::new_options(
            Monitor::primary()?,
            &[DxgiDuplicationFormat::Bgra8],
        )?)
    }
}

impl Capturer for Duplication {
    fn grab(&mut self, out: &mut Frame) -> anyhow::Result<bool> {
        let dup = match self.dup.as_mut() {
            Some(d) => d,
            None => self.dup.insert(Self::open()?),
        };
        let mut frame = match dup.acquire_next_frame(0) {
            Ok(f) => f,
            Err(Error::Timeout) => return Ok(false), // nothing changed on screen
            Err(e) => {
                // access lost (UAC prompt, lock screen, display change): open it again next time
                self.dup = None;
                tracing::warn!("screen capture interrupted: {e}");
                return Ok(false);
            }
        };
        if frame.frame_info().LastPresentTime == 0 && !out.bgra.is_empty() {
            return Ok(false); // only the mouse moved; the picture is the same
        }
        let buf = frame.buffer()?;
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        let packed = buf.as_nopadding_buffer(&mut self.scratch);
        out.width = w;
        out.height = h;
        out.bgra.clear();
        out.bgra.extend_from_slice(packed);
        Ok(true)
    }
}
