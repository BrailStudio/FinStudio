use fin_core::config::VideoCodec;
use fin_core::error::{FinError, FinResult};
use fin_core::frame::{AudioFrame, EncodedPacket, StreamKind};
use ffmpeg_next as ffmpeg;

use crate::resampler::PIPELINE_SAMPLE_RATE;

/// AAC-LC, 160 kbps stereo at 48 kHz.
const AAC_BITRATE: usize = 160_000;

/// FFmpeg's AAC encoder only accepts frames of exactly `frame_size`
/// samples (1024) in planar float, so incoming interleaved PCM is buffered
/// and cut into those blocks here.
pub struct AacEncoder {
    encoder: ffmpeg::encoder::audio::Encoder,
    pending: Vec<f32>, // interleaved stereo
    frame_size: usize,
    next_pts: i64, // in samples (time base 1/48000)
    codec_parameters: ffmpeg::codec::Parameters,
}

impl AacEncoder {
    pub fn new() -> FinResult<Self> {
        ffmpeg::init().map_err(|e| FinError::EncoderInitFailed(e.to_string()))?;

        let codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC)
            .ok_or_else(|| FinError::EncoderInitFailed("no AAC encoder available in this FFmpeg build".into()))?;

        let context = ffmpeg::codec::Context::new_with_codec(codec);
        let mut encoder = context
            .encoder()
            .audio()
            .map_err(|e| FinError::EncoderInitFailed(e.to_string()))?;

        encoder.set_rate(PIPELINE_SAMPLE_RATE as i32);
        encoder.set_bit_rate(AAC_BITRATE);
        encoder.set_format(ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar));
        encoder.set_channel_layout(ffmpeg::channel_layout::ChannelLayout::default(2));
        encoder.set_time_base(ffmpeg::Rational::new(1, PIPELINE_SAMPLE_RATE as i32));
        encoder.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);

        let opened = encoder
            .open_as(codec)
            .map_err(|e| FinError::EncoderConfigRejected(e.to_string()))?;

        let frame_size = match opened.frame_size() {
            0 => 1024,
            n => n as usize,
        };
        let codec_parameters = ffmpeg::codec::Parameters::from(&opened);

        Ok(Self {
            encoder: opened,
            pending: Vec::new(),
            frame_size,
            next_pts: 0,
            codec_parameters,
        })
    }

    pub fn codec_parameters(&self) -> ffmpeg::codec::Parameters {
        self.codec_parameters.clone()
    }

    /// Feeds 48 kHz stereo f32 PCM; returns any packets that are ready.
    pub fn submit(&mut self, frame: &AudioFrame) -> FinResult<Vec<EncodedPacket>> {
        self.pending.extend(
            frame
                .samples
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
        );

        let mut packets = Vec::new();
        let block = self.frame_size * 2;
        while self.pending.len() >= block {
            let chunk: Vec<f32> = self.pending.drain(..block).collect();
            self.send_block(&chunk, self.frame_size)?;
            self.drain_packets(&mut packets)?;
        }
        Ok(packets)
    }

    pub fn flush(&mut self) -> FinResult<Vec<EncodedPacket>> {
        let mut packets = Vec::new();
        if !self.pending.is_empty() {
            // Pad the final partial block with silence.
            let block = self.frame_size * 2;
            let mut chunk: Vec<f32> = std::mem::take(&mut self.pending);
            chunk.resize(block, 0.0);
            self.send_block(&chunk, self.frame_size)?;
            self.drain_packets(&mut packets)?;
        }
        self.encoder
            .send_eof()
            .map_err(|e| FinError::Internal(format!("AAC flush failed: {e}")))?;
        self.drain_packets(&mut packets)?;
        Ok(packets)
    }

    fn send_block(&mut self, interleaved: &[f32], samples: usize) -> FinResult<()> {
        let mut frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            samples,
            ffmpeg::channel_layout::ChannelLayout::default(2),
        );
        frame.set_rate(PIPELINE_SAMPLE_RATE);
        frame.set_pts(Some(self.next_pts));
        {
            let left = frame.plane_mut::<f32>(0);
            for i in 0..samples {
                left[i] = interleaved[i * 2];
            }
        }
        {
            let right = frame.plane_mut::<f32>(1);
            for i in 0..samples {
                right[i] = interleaved[i * 2 + 1];
            }
        }
        self.next_pts += samples as i64;

        self.encoder
            .send_frame(&frame)
            .map_err(|e| FinError::Internal(format!("AAC send_frame failed: {e}")))
    }

    fn drain_packets(&mut self, out: &mut Vec<EncodedPacket>) -> FinResult<()> {
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    let to_100ns = |t: i64| t * 10_000_000 / PIPELINE_SAMPLE_RATE as i64;
                    let pts = packet.pts().unwrap_or(0);
                    let dts = packet.dts().unwrap_or(pts);
                    out.push(EncodedPacket {
                        data: bytes::Bytes::copy_from_slice(packet.data().unwrap_or(&[])),
                        pts_100ns: to_100ns(pts),
                        dts_100ns: to_100ns(dts),
                        is_keyframe: true,
                        codec: VideoCodec::H264, // unused for audio; `stream` is authoritative
                        stream: StreamKind::Audio,
                    });
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => return Ok(()),
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(e) => return Err(FinError::Internal(format!("AAC receive_packet failed: {e}"))),
            }
        }
    }
}
