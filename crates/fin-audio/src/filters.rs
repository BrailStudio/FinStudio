//! Noise gate and compressor for one audio source (48 kHz stereo f32).

use fin_core::frame::AudioFrame;
use fin_core::settings::AudioFilters;

use crate::resampler::PIPELINE_SAMPLE_RATE;

fn smoothing(ms: f32) -> f32 {
    (-1.0 / (ms * 0.001 * PIPELINE_SAMPLE_RATE as f32)).exp()
}

fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Running state, kept per source across audio blocks.
pub struct FilterState {
    gate_level: f32,
    gate_gain: f32,
    comp_level_db: f32,
}

impl Default for FilterState {
    fn default() -> Self {
        Self { gate_level: 0.0, gate_gain: 1.0, comp_level_db: -120.0 }
    }
}

impl FilterState {
    /// Processes interleaved stereo samples in place.
    pub fn process(&mut self, samples: &mut [f32], f: &AudioFilters) {
        if !f.gate_enabled && !f.comp_enabled {
            return;
        }

        let level_attack = smoothing(2.0);
        let level_release = smoothing(120.0);
        let gate_open = smoothing(5.0);
        let gate_close = smoothing(150.0);
        let comp_attack = smoothing(10.0);
        let comp_release = smoothing(120.0);

        let gate_threshold = db_to_linear(f.gate_threshold_db);
        let ratio = f.comp_ratio.max(1.0);

        for frame in samples.chunks_exact_mut(2) {
            let level = frame[0].abs().max(frame[1].abs());
            let mut gain = 1.0f32;

            if f.gate_enabled {
                let c = if level > self.gate_level { level_attack } else { level_release };
                self.gate_level = c * self.gate_level + (1.0 - c) * level;
                let target = if self.gate_level >= gate_threshold { 1.0 } else { 0.0 };
                let c = if target > self.gate_gain { gate_open } else { gate_close };
                self.gate_gain = c * self.gate_gain + (1.0 - c) * target;
                gain *= self.gate_gain;
            }

            if f.comp_enabled {
                let level_db = 20.0 * level.max(1e-6).log10();
                let c = if level_db > self.comp_level_db { comp_attack } else { comp_release };
                self.comp_level_db = c * self.comp_level_db + (1.0 - c) * level_db;
                let over = self.comp_level_db - f.comp_threshold_db;
                let reduction_db = if over > 0.0 { -over * (1.0 - 1.0 / ratio) } else { 0.0 };
                gain *= db_to_linear(reduction_db + f.makeup_db);
            }

            frame[0] = (frame[0] * gain).clamp(-1.0, 1.0);
            frame[1] = (frame[1] * gain).clamp(-1.0, 1.0);
        }
    }

    /// Convenience wrapper for pipeline frames (little-endian f32 bytes).
    pub fn process_frame(&mut self, frame: &mut AudioFrame, f: &AudioFilters) {
        if !f.gate_enabled && !f.comp_enabled {
            return;
        }
        let mut samples: Vec<f32> = frame
            .samples
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        self.process(&mut samples, f);
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        frame.samples = bytes::Bytes::from(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: f32, frames: usize) -> Vec<f32> {
        (0..frames * 2).map(|i| if (i / 2) % 2 == 0 { amplitude } else { -amplitude }).collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn disabled_filters_leave_audio_untouched() {
        let mut state = FilterState::default();
        let mut audio = tone(0.5, 4800);
        let original = audio.clone();
        state.process(&mut audio, &AudioFilters::default());
        assert_eq!(audio, original);
    }

    #[test]
    fn gate_silences_quiet_audio_but_passes_loud_audio() {
        let filters = AudioFilters { gate_enabled: true, gate_threshold_db: -30.0, ..AudioFilters::default() };

        let mut quiet = tone(0.001, 48_000);
        FilterState::default().process(&mut quiet, &filters);
        assert!(rms(&quiet[quiet.len() / 2..]) < 0.0005);

        let mut loud = tone(0.5, 48_000);
        FilterState::default().process(&mut loud, &filters);
        assert!(rms(&loud[loud.len() / 2..]) > 0.4);
    }

    #[test]
    fn compressor_turns_loud_audio_down() {
        let filters = AudioFilters {
            comp_enabled: true,
            comp_threshold_db: -20.0,
            comp_ratio: 4.0,
            ..AudioFilters::default()
        };
        let mut loud = tone(0.8, 48_000);
        FilterState::default().process(&mut loud, &filters);
        assert!(rms(&loud[loud.len() / 2..]) < 0.6);
    }
}
