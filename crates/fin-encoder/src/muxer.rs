use std::path::Path;

use fin_core::config::ContainerFormat;
use fin_core::error::{FinError, FinResult};
use fin_core::frame::{EncodedPacket, StreamKind};
use ffmpeg_next as ffmpeg;

/// Writes encoded video + audio packets to a container file. MKV is the
/// default because an MKV that was never finalized (crash, power loss) is
/// still playable up to the last flushed cluster.
///
/// Packet timestamps arrive in 100ns units and are rescaled to each
/// stream's real time base (which the container may change when the header
/// is written, e.g. Matroska forces 1ms).
pub struct Muxer {
    output: ffmpeg::format::context::Output,
    video_stream_index: usize,
    audio_stream_index: Option<usize>,
    video_tb: ffmpeg::Rational,
    audio_tb: ffmpeg::Rational,
}

impl Muxer {
    /// `video_params` / `audio_params` come from the encoders themselves
    /// (`FfmpegEncoder::codec_parameters`, `AacEncoder::codec_parameters`) so
    /// the container receives the real codec extradata (SPS/PPS, AAC config).
    pub fn create(
        path: &Path,
        container: ContainerFormat,
        video_params: ffmpeg::codec::Parameters,
        frame_rate: u32,
        audio_params: Option<ffmpeg::codec::Parameters>,
    ) -> FinResult<Self> {
        let err = |e: ffmpeg::Error| FinError::OutputFileError(path.display().to_string(), e.to_string());

        ffmpeg::init().map_err(err)?;

        let format_name = match container {
            ContainerFormat::Mkv => "matroska",
            ContainerFormat::Mp4 => "mp4",
            ContainerFormat::WebM => "webm",
        };

        let mut output = ffmpeg::format::output_as(path, format_name).map_err(err)?;

        let video_stream_index = {
            let mut stream = output.add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None)).map_err(err)?;
            stream.set_parameters(video_params);
            stream.set_time_base(ffmpeg::Rational::new(1, frame_rate as i32));
            stream.index()
        };

        let audio_stream_index = match audio_params {
            Some(params) => {
                let mut stream = output.add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None)).map_err(err)?;
                stream.set_parameters(params);
                stream.set_time_base(ffmpeg::Rational::new(1, 48_000));
                Some(stream.index())
            }
            None => None,
        };

        output.write_header().map_err(err)?;

        let video_tb = output.stream(video_stream_index).map(|s| s.time_base()).unwrap_or(ffmpeg::Rational::new(1, 1000));
        let audio_tb = audio_stream_index
            .and_then(|i| output.stream(i))
            .map(|s| s.time_base())
            .unwrap_or(ffmpeg::Rational::new(1, 48_000));

        Ok(Self { output, video_stream_index, audio_stream_index, video_tb, audio_tb })
    }

    pub fn write_packet(&mut self, packet: &EncodedPacket) -> FinResult<()> {
        let (stream_index, tb) = match packet.stream {
            StreamKind::Video => (self.video_stream_index, self.video_tb),
            StreamKind::Audio => (
                self.audio_stream_index
                    .ok_or_else(|| FinError::Internal("audio packet with no audio stream configured".into()))?,
                self.audio_tb,
            ),
        };

        let mut av_packet = ffmpeg::Packet::copy(&packet.data);
        av_packet.set_stream(stream_index);
        av_packet.set_pts(Some(packet.pts_100ns));
        av_packet.set_dts(Some(packet.dts_100ns));
        av_packet.rescale_ts(ffmpeg::Rational::new(1, 10_000_000), tb);
        if packet.is_keyframe {
            av_packet.set_flags(ffmpeg::packet::Flags::KEY);
        }

        av_packet
            .write_interleaved(&mut self.output)
            .map_err(|e| FinError::DiskWriteFailed(e.to_string()))?;
        Ok(())
    }

    pub fn finalize(mut self) -> FinResult<()> {
        self.output
            .write_trailer()
            .map_err(|e| FinError::FinalizationFailed(e.to_string()))?;
        Ok(())
    }
}

/// Remuxes a finished recording to another container without re-encoding.
pub fn remux(input_path: &Path, output_path: &Path) -> FinResult<()> {
    let mut input = ffmpeg::format::input(input_path)
        .map_err(|e| FinError::OutputFileError(input_path.display().to_string(), e.to_string()))?;
    let mut output = ffmpeg::format::output(output_path)
        .map_err(|e| FinError::OutputFileError(output_path.display().to_string(), e.to_string()))?;

    let mut mapping = vec![-1i32; input.nb_streams() as usize];
    let mut out_index = 0;
    for stream in input.streams() {
        let medium = stream.parameters().medium();
        if medium != ffmpeg::media::Type::Video && medium != ffmpeg::media::Type::Audio {
            continue;
        }
        let mut out_stream = output
            .add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None))
            .map_err(|e| FinError::OutputFileError(output_path.display().to_string(), e.to_string()))?;
        out_stream.set_parameters(stream.parameters());
        unsafe {
            (*out_stream.parameters_mut().as_mut_ptr()).codec_tag = 0;
        }
        mapping[stream.index()] = out_index;
        out_index += 1;
    }

    output.write_header().map_err(|e| FinError::FinalizationFailed(e.to_string()))?;

    for (stream, mut packet) in input.packets() {
        let mapped = mapping[stream.index()];
        if mapped < 0 {
            continue;
        }
        let out_tb = output.stream(mapped as usize).map(|s| s.time_base()).unwrap_or(stream.time_base());
        packet.rescale_ts(stream.time_base(), out_tb);
        packet.set_position(-1);
        packet.set_stream(mapped as usize);
        packet
            .write_interleaved(&mut output)
            .map_err(|e| FinError::DiskWriteFailed(e.to_string()))?;
    }

    output.write_trailer().map_err(|e| FinError::FinalizationFailed(e.to_string()))?;
    Ok(())
}
