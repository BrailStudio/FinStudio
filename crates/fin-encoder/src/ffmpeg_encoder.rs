use fin_core::config::{EncoderBackend, EncoderPreset, EncoderSettings, RateControlMode, VideoCodec};
use fin_core::error::{FinError, FinResult};
use fin_core::frame::{EncodedPacket, PixelFormat, StreamKind, VideoFrame, VideoFramePayload};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::codec::Context as CodecContext;
use ffmpeg_next::software::scaling::{Context as Scaler, Flags as ScaleFlags};

use crate::traits::VideoEncoder;

/// `ffmpeg_next`'s swscale wrapper owns a raw `*mut SwsContext`, which has no
/// auto `Send` impl even though a SwsContext holds no thread-affine state —
/// FFmpeg itself moves these contexts between worker threads freely. The
/// encode loop runs on its own thread, so every `VideoEncoder` must be
/// `Send`; this asserts that bound for the scaler alone. The context is only
/// ever used from whichever thread currently owns the `FfmpegEncoder`, never
/// concurrently (`&mut self` on every call).
struct SendScaler(Scaler);
unsafe impl Send for SendScaler {}

/// Maps our backend/codec pair to the exact FFmpeg encoder name.
fn ffmpeg_encoder_name(backend: EncoderBackend, codec: VideoCodec) -> &'static str {
    match (backend, codec) {
        (EncoderBackend::Nvenc, VideoCodec::H264) => "h264_nvenc",
        (EncoderBackend::Nvenc, VideoCodec::Hevc) => "hevc_nvenc",
        (EncoderBackend::Nvenc, VideoCodec::Av1) => "av1_nvenc",
        (EncoderBackend::Amf, VideoCodec::H264) => "h264_amf",
        (EncoderBackend::Amf, VideoCodec::Hevc) => "hevc_amf",
        (EncoderBackend::Amf, VideoCodec::Av1) => "av1_amf",
        (EncoderBackend::Qsv, VideoCodec::H264) => "h264_qsv",
        (EncoderBackend::Qsv, VideoCodec::Hevc) => "hevc_qsv",
        (EncoderBackend::Qsv, VideoCodec::Av1) => "av1_qsv",
        (EncoderBackend::Software, VideoCodec::H264) => "libx264",
        (EncoderBackend::Software, VideoCodec::Hevc) => "libx265",
        (EncoderBackend::Software, VideoCodec::Av1) => "libaom-av1",
    }
}

pub struct FfmpegEncoder {
    encoder: ffmpeg::encoder::video::Encoder,
    settings: EncoderSettings,
    width: u32,
    height: u32,
    frame_rate: u32,
    /// BGRA/NV12 -> NV12 converter (also rescales when the captured size
    /// differs from the configured output size). Rebuilt on source change.
    scaler: Option<(SendScaler, ffmpeg::format::Pixel, u32, u32)>,
    first_ts_100ns: Option<i64>,
    /// Time between "recording started" and the first video frame, so video
    /// lines up with audio, which starts at recording start.
    start_offset_100ns: i64,
    /// Total time spent paused so far (removed from the timeline).
    pause_offset_100ns: i64,
    last_pts: i64,
    codec_parameters: ffmpeg::codec::Parameters,
}

impl FfmpegEncoder {
    pub fn new(
        settings: EncoderSettings,
        width: u32,
        height: u32,
        frame_rate: u32,
    ) -> FinResult<Self> {
        ffmpeg::init().map_err(|e| FinError::EncoderInitFailed(e.to_string()))?;

        // NV12 needs even dimensions.
        let width = width & !1;
        let height = height & !1;

        let name = ffmpeg_encoder_name(settings.backend, settings.codec);
        let codec = ffmpeg::encoder::find_by_name(name)
            .ok_or_else(|| FinError::EncoderInitFailed(format!("{name} not available in this FFmpeg build")))?;

        let context = CodecContext::new_with_codec(codec);
        let mut encoder = context
            .encoder()
            .video()
            .map_err(|e| FinError::EncoderInitFailed(e.to_string()))?;

        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_time_base(ffmpeg::Rational::new(1, frame_rate as i32));
        encoder.set_frame_rate(Some(ffmpeg::Rational::new(frame_rate as i32, 1)));
        encoder.set_format(ffmpeg::format::Pixel::NV12);
        encoder.set_gop((frame_rate as f32 * settings.keyframe_interval_secs).round().max(1.0) as u32);
        encoder.set_max_b_frames(settings.b_frames as usize);
        // Parameter sets go into extradata (needed by MKV/MP4 and by the
        // FLV sequence header) instead of only in-band.
        encoder.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);

        let bitrate = settings.bitrate_kbps.unwrap_or(6000) as usize * 1000;
        match settings.rate_control {
            RateControlMode::Cbr => {
                encoder.set_bit_rate(bitrate);
                encoder.set_max_bit_rate(bitrate);
            }
            RateControlMode::Vbr => {
                encoder.set_bit_rate(bitrate);
                encoder.set_max_bit_rate((bitrate as f64 * 1.5) as usize);
            }
            RateControlMode::Cqp => {}
        }

        let opts = backend_private_options(&settings, bitrate);

        let opened = encoder
            .open_as_with(codec, opts)
            .map_err(|e| FinError::EncoderConfigRejected(e.to_string()))?;

        let codec_parameters = ffmpeg::codec::Parameters::from(&opened);

        Ok(Self {
            encoder: opened,
            settings,
            width,
            height,
            frame_rate,
            scaler: None,
            first_ts_100ns: None,
            start_offset_100ns: 0,
            pause_offset_100ns: 0,
            last_pts: -1,
            codec_parameters,
        })
    }

    /// Stream parameters (including extradata) for the muxer / FLV header.
    pub fn codec_parameters(&self) -> ffmpeg::codec::Parameters {
        self.codec_parameters.clone()
    }

    pub fn set_start_offset_100ns(&mut self, offset: i64) {
        self.start_offset_100ns = offset.max(0);
    }

    pub fn set_pause_offset_100ns(&mut self, offset: i64) {
        self.pause_offset_100ns = offset.max(0);
    }

    fn to_nv12(&mut self, frame: &VideoFrame) -> FinResult<ffmpeg::frame::Video> {
        let VideoFramePayload::CpuBuffer { data, format, stride } = &frame.payload else {
            return Err(FinError::Internal(
                "GPU texture frames must be read back to CPU before encoding".into(),
            ));
        };

        let (src_pixel, planes) = match format {
            PixelFormat::Bgra8 => (ffmpeg::format::Pixel::BGRA, false),
            PixelFormat::Nv12 => (ffmpeg::format::Pixel::NV12, true),
        };
        let (sw, sh) = (frame.width, frame.height);
        let stride = *stride as usize;

        let mut src = ffmpeg::frame::Video::new(src_pixel, sw, sh);
        if !planes {
            let dst_stride = src.stride(0);
            let row_bytes = sw as usize * 4;
            if data.len() < stride * sh as usize {
                return Err(FinError::Internal("short BGRA buffer".into()));
            }
            let dst = src.data_mut(0);
            for row in 0..sh as usize {
                dst[row * dst_stride..row * dst_stride + row_bytes]
                    .copy_from_slice(&data[row * stride..row * stride + row_bytes]);
            }
        } else {
            let y_len = stride * sh as usize;
            let uv_rows = (sh as usize + 1) / 2;
            if data.len() < y_len + stride * uv_rows {
                return Err(FinError::Internal("short NV12 buffer".into()));
            }
            let y_stride = src.stride(0);
            let dst = src.data_mut(0);
            for row in 0..sh as usize {
                dst[row * y_stride..row * y_stride + sw as usize]
                    .copy_from_slice(&data[row * stride..row * stride + sw as usize]);
            }
            let uv_stride = src.stride(1);
            let dst = src.data_mut(1);
            for row in 0..uv_rows {
                let s = y_len + row * stride;
                dst[row * uv_stride..row * uv_stride + sw as usize]
                    .copy_from_slice(&data[s..s + sw as usize]);
            }
        }

        let needs_new = match &self.scaler {
            Some((_, fmt, w, h)) => *fmt != src_pixel || *w != sw || *h != sh,
            None => true,
        };
        if needs_new {
            let scaler = Scaler::get(
                src_pixel,
                sw,
                sh,
                ffmpeg::format::Pixel::NV12,
                self.width,
                self.height,
                ScaleFlags::BILINEAR,
            )
            .map_err(|e| FinError::Internal(format!("scaler init failed: {e}")))?;
            self.scaler = Some((SendScaler(scaler), src_pixel, sw, sh));
        }

        let mut out = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::NV12, self.width, self.height);
        let (scaler, ..) = self.scaler.as_mut().expect("scaler just created");
        scaler
            .0
            .run(&src, &mut out)
            .map_err(|e| FinError::Internal(format!("pixel conversion failed: {e}")))?;
        Ok(out)
    }
}

/// Per-backend private options (same ones you'd pass on the ffmpeg CLI).
fn backend_private_options(settings: &EncoderSettings, bitrate: usize) -> ffmpeg::Dictionary<'static> {
    let mut opts = ffmpeg::Dictionary::new();

    match settings.backend {
        EncoderBackend::Nvenc => {
            let preset = match settings.preset {
                EncoderPreset::Fastest => "p1",
                EncoderPreset::Fast => "p3",
                EncoderPreset::Balanced => "p4",
                EncoderPreset::Quality => "p6",
                EncoderPreset::MaxQuality => "p7",
            };
            opts.set("preset", preset);
            opts.set("tune", "ll");
            if settings.rate_control == RateControlMode::Cqp {
                opts.set("rc", "constqp");
                opts.set("qp", &settings.cqp_level.unwrap_or(23).to_string());
            } else if settings.rate_control == RateControlMode::Vbr {
                opts.set("rc", "vbr");
            } else {
                opts.set("rc", "cbr");
            }
        }
        EncoderBackend::Amf => {
            let quality = match settings.preset {
                EncoderPreset::Fastest | EncoderPreset::Fast => "speed",
                EncoderPreset::Balanced => "balanced",
                EncoderPreset::Quality | EncoderPreset::MaxQuality => "quality",
            };
            opts.set("quality", quality);
            opts.set("usage", "lowlatency");
            match settings.rate_control {
                RateControlMode::Cbr => opts.set("rc", "cbr"),
                RateControlMode::Vbr => opts.set("rc", "vbr_peak"),
                RateControlMode::Cqp => opts.set("rc", "cqp"),
            }
        }
        EncoderBackend::Qsv => {
            let preset = match settings.preset {
                EncoderPreset::Fastest => "veryfast",
                EncoderPreset::Fast => "fast",
                EncoderPreset::Balanced => "medium",
                EncoderPreset::Quality => "slow",
                EncoderPreset::MaxQuality => "veryslow",
            };
            opts.set("preset", preset);
        }
        EncoderBackend::Software => {
            let preset = match settings.preset {
                EncoderPreset::Fastest => "ultrafast",
                EncoderPreset::Fast => "veryfast",
                EncoderPreset::Balanced => "medium",
                EncoderPreset::Quality => "slow",
                EncoderPreset::MaxQuality => "veryslow",
            };
            opts.set("preset", preset);
            opts.set("tune", "zerolatency");
            if settings.rate_control == RateControlMode::Cqp {
                opts.set("crf", &settings.cqp_level.unwrap_or(23).to_string());
            }
        }
    }

    if settings.rate_control != RateControlMode::Cqp {
        // Rate-control buffer: two seconds' worth keeps CBR honest.
        opts.set("bufsize", &(bitrate * 2).to_string());
    }
    opts
}

impl VideoEncoder for FfmpegEncoder {
    fn submit_frame(&mut self, frame: &VideoFrame) -> FinResult<()> {
        let mut av_frame = self.to_nv12(frame)?;

        // PTS comes from the capture timestamp (not a frame counter) so
        // dropped/static-screen frames never speed the video up.
        let first = *self.first_ts_100ns.get_or_insert(frame.timestamp_100ns);
        let elapsed_100ns = (frame.timestamp_100ns - first).max(0) + self.start_offset_100ns
            - self.pause_offset_100ns;
        let mut pts = elapsed_100ns.max(0) * self.frame_rate as i64 / 10_000_000;
        if pts <= self.last_pts {
            pts = self.last_pts + 1;
        }
        self.last_pts = pts;
        av_frame.set_pts(Some(pts));

        self.encoder
            .send_frame(&av_frame)
            .map_err(|e| FinError::Internal(format!("encoder send_frame failed: {e}")))?;
        Ok(())
    }

    fn receive_packet(&mut self) -> FinResult<Option<EncodedPacket>> {
        let mut packet = ffmpeg::Packet::empty();
        match self.encoder.receive_packet(&mut packet) {
            Ok(()) => {
                let to_100ns = |t: i64| t * 10_000_000 / self.frame_rate as i64;
                let pts = packet.pts().unwrap_or(0);
                let dts = packet.dts().unwrap_or(pts);
                Ok(Some(EncodedPacket {
                    data: bytes::Bytes::copy_from_slice(packet.data().unwrap_or(&[])),
                    pts_100ns: to_100ns(pts),
                    dts_100ns: to_100ns(dts),
                    is_keyframe: packet.is_key(),
                    codec: self.settings.codec,
                    stream: StreamKind::Video,
                }))
            }
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => Ok(None),
            Err(ffmpeg::Error::Eof) => Ok(None),
            Err(e) => Err(FinError::Internal(format!("encoder receive_packet failed: {e}"))),
        }
    }

    fn flush(&mut self) -> FinResult<Vec<EncodedPacket>> {
        self.encoder
            .send_eof()
            .map_err(|e| FinError::Internal(format!("encoder flush failed: {e}")))?;

        let mut packets = Vec::new();
        while let Some(packet) = self.receive_packet()? {
            packets.push(packet);
        }
        Ok(packets)
    }

    fn set_bitrate(&mut self, bitrate_kbps: u32) -> FinResult<()> {
        // FFmpeg's safe wrapper has no live-reconfigure call; callers fall
        // back to re-opening the encoder (see fin-streaming::bitrate).
        let _ = bitrate_kbps;
        Err(FinError::UnsupportedConfiguration(
            "live bitrate reconfiguration is not available; the caller re-opens the encoder".into(),
        ))
    }

    fn backend_name(&self) -> &'static str {
        ffmpeg_encoder_name(self.settings.backend, self.settings.codec)
    }
}
