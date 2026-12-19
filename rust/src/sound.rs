//! What the PC's speakers play (never the microphone), as Opus, shared by every viewer.
//!
//! One thread records the default speaker in loopback (it follows a switch to headphones), cuts the sound into
//! 20 ms pieces on a steady clock (silence when nothing plays, so the stream's timing never jumps), encodes each
//! piece once and hands it to every viewer. It runs only while someone watches. A hidden screen is silent too.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::broadcast;

pub const RATE: u32 = 48_000;
/// 20 ms: the piece size Opus sends
pub const PIECE: usize = 960;
pub const PIECE_TIME: Duration = Duration::from_millis(20);
/// At most this much sound waits before being dropped: keeps the delay low when a viewer's network stalls.
const MAX_DELAY: usize = PIECE * 10;

#[derive(Clone, Default)]
pub struct Sound(Arc<Shared>);

#[derive(Default)]
struct Shared {
    tx: Mutex<Option<broadcast::Sender<Bytes>>>,
    hidden: AtomicBool,
    /// tests and machines without speakers: a steady 440 Hz tone instead
    tone: bool,
}

impl Sound {
    pub fn new(tone: bool) -> Self {
        Self(Arc::new(Shared {
            tone,
            ..Default::default()
        }))
    }

    /// Sound for one more viewer; recording starts with the first.
    pub fn subscribe(&self) -> broadcast::Receiver<Bytes> {
        let mut tx = self.0.tx.lock().unwrap();
        if let Some(t) = tx.as_ref().filter(|t| t.receiver_count() > 0) {
            return t.subscribe();
        }
        let (t, rx) = broadcast::channel(16);
        *tx = Some(t.clone());
        let shared = self.0.clone();
        std::thread::Builder::new()
            .name("pixshare-sound".into())
            .spawn(move || {
                let result = if shared.tone {
                    tone(&t, &shared.hidden)
                } else {
                    record(&t, &shared.hidden)
                };
                if let Err(e) = result {
                    tracing::warn!("sound stopped ({e:#}); the picture goes on");
                }
            })
            .ok();
        rx
    }

    pub fn set_hidden(&self, hidden: bool) {
        self.0.hidden.store(hidden, Ordering::Relaxed);
    }
}

/// Turns 48 kHz stereo float samples into Opus pieces.
pub struct Pieces {
    encoder: opus::Encoder,
    waiting: std::collections::VecDeque<f32>,
    out: Vec<u8>,
}

impl Pieces {
    pub fn new() -> anyhow::Result<Self> {
        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::Audio)?;
        encoder.set_bitrate(opus::Bitrate::Bits(128_000))?; // music and videos sound like music and videos
        Ok(Self {
            encoder,
            waiting: Default::default(),
            out: vec![0; 4000],
        })
    }

    /// Interleaved L R L R samples, as recorded.
    pub fn push(&mut self, samples: impl IntoIterator<Item = f32>) {
        self.waiting.extend(samples);
        let extra = self.waiting.len().saturating_sub(MAX_DELAY * 2);
        self.waiting.drain(..extra);
    }

    /// The next 20 ms, padded with silence if less was recorded.
    pub fn next(&mut self, silent: bool) -> anyhow::Result<Bytes> {
        let take = self.waiting.len().min(PIECE * 2);
        let mut pcm: Vec<f32> = self.waiting.drain(..take).collect();
        pcm.resize(PIECE * 2, 0.0);
        if silent {
            pcm.fill(0.0);
        }
        let n = self.encoder.encode_float(&pcm, &mut self.out)?;
        Ok(Bytes::copy_from_slice(&self.out[..n]))
    }
}

/// A 440 Hz tone on the same 20 ms clock as the real thing.
fn tone(tx: &broadcast::Sender<Bytes>, hidden: &AtomicBool) -> anyhow::Result<()> {
    let mut pieces = Pieces::new()?;
    let mut n = 0u64;
    let mut next = std::time::Instant::now();
    while tx.receiver_count() > 0 {
        pieces.push((0..PIECE).flat_map(|_| {
            n += 1;
            let v = (n as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.3;
            [v, v]
        }));
        let _ = tx.send(pieces.next(hidden.load(Ordering::Relaxed))?);
        next += PIECE_TIME;
        std::thread::sleep(next.saturating_duration_since(std::time::Instant::now()));
    }
    Ok(())
}

#[cfg(windows)]
fn record(tx: &broadcast::Sender<Bytes>, hidden: &AtomicBool) -> anyhow::Result<()> {
    use std::time::Instant;
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};

    let _ = wasapi::initialize_mta();
    // the default speaker, recorded in loopback; Windows converts its mix to 48 kHz stereo float for us
    let mut client = AudioClient::new_default_device_client(Direction::Render).map_err(anyhow::Error::msg)?;
    let format = WaveFormat::new(32, 32, SampleType::Float, RATE as usize, 2, None);
    let (period, _) = client.get_device_period().map_err(anyhow::Error::msg)?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: period,
    };
    client
        .initialize_client(&format, Direction::Capture, mode, None)
        .map_err(anyhow::Error::msg)?;
    let event = client.set_get_eventhandle().map_err(anyhow::Error::msg)?;
    let capture = client.get_audiocaptureclient().map_err(anyhow::Error::msg)?;
    client.start_stream().map_err(anyhow::Error::msg)?;

    let mut pieces = Pieces::new()?;
    let mut bytes = std::collections::VecDeque::new();
    let mut next = Instant::now() + PIECE_TIME;
    while tx.receiver_count() > 0 {
        // nothing playing: Windows sends nothing, and the clock below fills in silence
        let _ = event.wait_for_event(5);
        capture
            .read_from_device_to_deque(&mut bytes)
            .map_err(anyhow::Error::msg)?;
        let whole = bytes.len() / 4 * 4;
        let samples: Vec<f32> = bytes
            .drain(..whole)
            .collect::<Vec<u8>>()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        pieces.push(samples);
        while Instant::now() >= next {
            let _ = tx.send(pieces.next(hidden.load(Ordering::Relaxed))?);
            next += PIECE_TIME;
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

#[cfg(not(windows))]
fn record(_: &broadcast::Sender<Bytes>, _: &AtomicBool) -> anyhow::Result<()> {
    anyhow::bail!("sound isn't recorded on this system yet")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_opus_and_silence_fills_the_gaps() {
        let mut p = Pieces::new().unwrap();
        let tone: Vec<f32> = (0..PIECE * 3)
            .flat_map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5;
                [v, v]
            })
            .collect();
        p.push(tone);
        let loud = p.next(false).unwrap();
        let quiet = p.next(true).unwrap();
        p.next(false).unwrap();
        let empty = p.next(false).unwrap(); // nothing recorded any more: silence, not an error
        assert!(
            loud.len() > quiet.len() && loud.len() > empty.len(),
            "{} {} {}",
            loud.len(),
            quiet.len(),
            empty.len()
        );
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Stereo).unwrap();
        let mut out = vec![0f32; PIECE * 2];
        assert_eq!(decoder.decode_float(&loud, &mut out, false).unwrap(), PIECE);
        assert!(out.iter().any(|v| v.abs() > 0.1), "the tone comes back out");
    }

    #[test]
    fn a_stalled_network_never_builds_up_delay() {
        let mut p = Pieces::new().unwrap();
        p.push(vec![0.1; PIECE * 2 * 100]); // two seconds arrive at once
        assert!(p.waiting.len() <= MAX_DELAY * 2);
    }
}
