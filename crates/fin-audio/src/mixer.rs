use std::collections::VecDeque;

use fin_core::frame::{AudioFrame, AudioSource};

use crate::resampler::{PIPELINE_CHANNELS, PIPELINE_SAMPLE_RATE};

/// Never buffer more than this per source (500 ms of stereo): if a source
/// runs fast relative to the system clock, the oldest samples are dropped
/// rather than letting latency grow.
const MAX_BUFFERED_SAMPLES: usize = (PIPELINE_SAMPLE_RATE as usize / 2) * PIPELINE_CHANNELS as usize;

/// Clock-driven mixer. Desktop loopback delivers *no* packets while nothing
/// is playing, so a mixer that waits for both sources would stall; instead
/// the caller asks for exactly as many samples as wall-clock time says are
/// due, and any source that is short is padded with silence.
pub struct AudioMixer {
    desktop: VecDeque<f32>,
    mic: VecDeque<f32>,
    desktop_enabled: bool,
    mic_enabled: bool,
}

impl AudioMixer {
    pub fn new(desktop_enabled: bool, mic_enabled: bool) -> Self {
        Self {
            desktop: VecDeque::new(),
            mic: VecDeque::new(),
            desktop_enabled,
            mic_enabled,
        }
    }

    /// Adds already-resampled (48 kHz stereo f32) audio.
    pub fn push(&mut self, frame: &AudioFrame) {
        let target = match frame.source {
            AudioSource::Microphone => &mut self.mic,
            AudioSource::DesktopLoopback | AudioSource::Mixed => &mut self.desktop,
        };
        for c in frame.samples.chunks_exact(4) {
            target.push_back(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        while target.len() > MAX_BUFFERED_SAMPLES {
            target.pop_front();
        }
    }

    /// Drops everything buffered (used while paused).
    pub fn clear(&mut self) {
        self.desktop.clear();
        self.mic.clear();
    }

    /// Produces `frames` stereo frames (interleaved) of mixed audio.
    pub fn take(&mut self, frames: usize, timestamp_100ns: i64) -> AudioFrame {
        let total = frames * PIPELINE_CHANNELS as usize;
        let mut out = Vec::with_capacity(total * 4);
        for _ in 0..total {
            let mut sum = 0.0f32;
            if self.desktop_enabled {
                sum += self.desktop.pop_front().unwrap_or(0.0);
            } else {
                self.desktop.pop_front();
            }
            if self.mic_enabled {
                sum += self.mic.pop_front().unwrap_or(0.0);
            } else {
                self.mic.pop_front();
            }
            out.extend_from_slice(&sum.clamp(-1.0, 1.0).to_le_bytes());
        }
        AudioFrame {
            samples: bytes::Bytes::from(out),
            sample_rate: PIPELINE_SAMPLE_RATE,
            channels: PIPELINE_CHANNELS,
            timestamp_100ns,
            source: AudioSource::Mixed,
        }
    }
}
