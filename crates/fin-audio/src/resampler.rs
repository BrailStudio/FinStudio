use fin_core::error::{FinError, FinResult};
use fin_core::frame::AudioFrame;
use ffmpeg_next as ffmpeg;
use ffmpeg_next::software::resampling::Context as SwrContext;

/// The single sample rate / channel count every source is converted to
/// before mixing and encoding, so the mixer is a plain sample sum.
pub const PIPELINE_SAMPLE_RATE: u32 = 48_000;
pub const PIPELINE_CHANNELS: u16 = 2;

const PACKED_F32: ffmpeg::format::Sample = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);

pub struct Resampler {
    ctx: SwrContext,
    input_rate: u32,
    input_channels: u16,
    input_layout: ffmpeg::channel_layout::ChannelLayout,
}

impl Resampler {
    pub fn new(input_rate: u32, input_channels: u16) -> FinResult<Self> {
        ffmpeg::init().map_err(|e| FinError::AudioDeviceError(e.to_string()))?;
        let input_layout = ffmpeg::channel_layout::ChannelLayout::default(input_channels as i32);
        let output_layout = ffmpeg::channel_layout::ChannelLayout::STEREO;

        let ctx = SwrContext::get(
            PACKED_F32,
            input_layout,
            input_rate,
            PACKED_F32,
            output_layout,
            PIPELINE_SAMPLE_RATE,
        )
        .map_err(|e| FinError::AudioDeviceError(format!("resampler init failed: {e}")))?;

        Ok(Self { ctx, input_rate, input_channels, input_layout })
    }

    /// True if this instance still matches the source format (a WASAPI
    /// endpoint's format can change mid-session).
    pub fn matches(&self, rate: u32, channels: u16) -> bool {
        self.input_rate == rate && self.input_channels == channels
    }

    /// Converts interleaved f32 PCM to 48 kHz stereo f32. May return an
    /// empty frame while swresample is still filling its internal delay.
    pub fn resample(&mut self, frame: &AudioFrame) -> FinResult<AudioFrame> {
        let channels = self.input_channels as usize;
        let sample_count = frame.samples.len() / 4 / channels.max(1);

        let mut out_frame = AudioFrame {
            samples: bytes::Bytes::new(),
            sample_rate: PIPELINE_SAMPLE_RATE,
            channels: PIPELINE_CHANNELS,
            timestamp_100ns: frame.timestamp_100ns,
            source: frame.source,
        };
        if sample_count == 0 {
            return Ok(out_frame);
        }

        let mut input = ffmpeg::frame::Audio::new(PACKED_F32, sample_count, self.input_layout);
        input.set_rate(self.input_rate);
        let byte_len = sample_count * channels * 4;
        input.data_mut(0)[..byte_len].copy_from_slice(&frame.samples[..byte_len]);

        let mut output = ffmpeg::frame::Audio::empty();
        self.ctx
            .run(&input, &mut output)
            .map_err(|e| FinError::AudioDeviceError(format!("resample failed: {e}")))?;

        let out_samples = output.samples();
        if out_samples > 0 {
            let out_bytes = out_samples * PIPELINE_CHANNELS as usize * 4;
            out_frame.samples = bytes::Bytes::copy_from_slice(&output.data(0)[..out_bytes]);
        }
        Ok(out_frame)
    }
}
