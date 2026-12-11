use fin_core::error::FinResult;
use fin_core::frame::AudioFrame;

/// The single sample rate / channel count every source is converted to
/// before mixing and encoding, so the mixer is a plain sample sum.
pub const PIPELINE_SAMPLE_RATE: u32 = 48_000;
pub const PIPELINE_CHANNELS: u16 = 2;

/// Pure-Rust resampler + channel mixer: any input rate and channel count
/// becomes 48 kHz stereo f32. Linear interpolation with the phase carried
/// across calls, so chunk boundaries don't click. (Kept in plain Rust on
/// purpose: it has no dependence on FFmpeg's channel-layout API.)
pub struct Resampler {
    input_rate: u32,
    input_channels: u16,
    /// Input samples advanced per output sample.
    step: f64,
    /// Position of the next output sample, in input-sample units relative
    /// to the start of the next chunk. Always >= -1 between calls.
    pos: f64,
    /// Last stereo sample of the previous chunk (index -1 of the next one).
    prev: Option<(f32, f32)>,
}

impl Resampler {
    pub fn new(input_rate: u32, input_channels: u16) -> FinResult<Self> {
        Ok(Self {
            input_rate,
            input_channels: input_channels.max(1),
            step: input_rate.max(1) as f64 / PIPELINE_SAMPLE_RATE as f64,
            pos: 0.0,
            prev: None,
        })
    }

    /// True if this instance still matches the source format (a WASAPI
    /// endpoint's format can change mid-session).
    pub fn matches(&self, rate: u32, channels: u16) -> bool {
        self.input_rate == rate && self.input_channels == channels.max(1)
    }

    /// Folds one interleaved input frame down to stereo.
    fn to_stereo(&self, frame: &[f32]) -> (f32, f32) {
        match frame.len() {
            1 => (frame[0], frame[0]),
            2 => (frame[0], frame[1]),
            n => {
                // Standard layout order: FL FR FC LFE BL BR (SL SR).
                // Centre and surrounds are folded in at -3 dB; LFE is dropped.
                const K: f32 = 0.707;
                let mut l = frame[0];
                let mut r = frame[1];
                if n > 2 {
                    l += K * frame[2];
                    r += K * frame[2];
                }
                if n > 4 {
                    l += K * frame[4];
                }
                if n > 5 {
                    r += K * frame[5];
                }
                if n > 6 {
                    l += K * frame[6];
                }
                if n > 7 {
                    r += K * frame[7];
                }
                ((l * 0.6).clamp(-1.0, 1.0), (r * 0.6).clamp(-1.0, 1.0))
            }
        }
    }

    /// Converts interleaved f32 PCM to 48 kHz stereo f32.
    pub fn resample(&mut self, frame: &AudioFrame) -> FinResult<AudioFrame> {
        let channels = self.input_channels as usize;
        let samples: Vec<f32> = frame
            .samples
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let input: Vec<(f32, f32)> = samples
            .chunks_exact(channels)
            .map(|f| self.to_stereo(f))
            .collect();

        let mut out_frame = AudioFrame {
            samples: bytes::Bytes::new(),
            sample_rate: PIPELINE_SAMPLE_RATE,
            channels: PIPELINE_CHANNELS,
            timestamp_100ns: frame.timestamp_100ns,
            source: frame.source,
        };
        let n = input.len();
        if n == 0 {
            return Ok(out_frame);
        }

        let prev = *self.prev.get_or_insert(input[0]);
        let at = |i: isize| -> (f32, f32) {
            if i < 0 {
                prev
            } else {
                input[i as usize]
            }
        };

        let mut out: Vec<u8> = Vec::with_capacity(((n as f64 / self.step) as usize + 2) * 8);
        let limit = (n - 1) as f64;
        while self.pos < limit {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let a = at(i as isize);
            let b = at(i as isize + 1);
            let l = a.0 + (b.0 - a.0) * frac;
            let r = a.1 + (b.1 - a.1) * frac;
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
            self.pos += self.step;
        }

        self.pos -= n as f64;
        self.prev = Some(input[n - 1]);

        out_frame.samples = bytes::Bytes::from(out);
        Ok(out_frame)
    }
}
