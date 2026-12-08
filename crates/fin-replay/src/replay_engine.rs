use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fin_core::config::{ContainerFormat, InstantReplaySettings};
use fin_core::error::{FinError, FinResult};
use fin_core::frame::VideoFrame;
use fin_encoder::muxer::Muxer;
use fin_encoder::traits::VideoEncoder;
use fin_encoder::ffmpeg_encoder::FfmpegEncoder;
use tokio::sync::broadcast;

use crate::ring_buffer::RingBuffer;

pub struct ReplayEngine {
    video_params: ffmpeg_next::codec::Parameters,
    frame_rate: u32,
    buffer: Arc<Mutex<RingBuffer>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl ReplayEngine {
    /// Spawns the background encode-into-ring-buffer loop. Mirrors
    /// `fin-encoder::EncodeController`'s structure deliberately (dedicated
    /// OS thread, same pacing/backpressure handling) since the two have
    /// identical real-time constraints — the only difference is the sink
    /// (`RingBuffer` instead of an `mpsc` channel to a muxer/streamer).
    pub fn spawn(
        mut frame_rx: broadcast::Receiver<Arc<VideoFrame>>,
        settings: InstantReplaySettings,
        frame_rate: u32,
    ) -> FinResult<Self> {
        let buffer = Arc::new(Mutex::new(RingBuffer::new(settings.buffer_seconds)));
        let buffer_for_thread = buffer.clone();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

        let mut encoder = FfmpegEncoder::new(
            settings.encoder,
            settings.resolution.width,
            settings.resolution.height,
            frame_rate,
        )?;
        let video_params = encoder.codec_parameters();
        let started = std::time::Instant::now();
        let mut first = true;

        std::thread::Builder::new()
            .name("fin-replay-encode".into())
            .spawn(move || loop {
                if *shutdown_rx.borrow() {
                    break;
                }

                match frame_rx.try_recv() {
                    Err(broadcast::error::TryRecvError::Empty) => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Ok(frame) => {
                        if first {
                            encoder.set_start_offset_100ns((started.elapsed().as_nanos() / 100) as i64);
                            first = false;
                        }
                        if let Err(e) = encoder.submit_frame(&frame) {
                            tracing::warn!("replay encoder submit_frame failed: {e}");
                            continue;
                        }
                        while let Ok(Some(packet)) = encoder.receive_packet() {
                            buffer_for_thread.lock().unwrap().push(packet);
                        }
                    }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(broadcast::error::TryRecvError::Closed) => break,
                }
            })
            .expect("failed to spawn fin-replay-encode thread");

        Ok(Self { video_params, frame_rate, buffer, shutdown_tx })
    }

    /// Drains the current buffer window into a new file at `output_dir`.
    /// Returns the path written. The buffer keeps running unaffected —
    /// this only takes a snapshot copy, per `RingBuffer::snapshot`'s
    /// contract.
    pub fn save_replay(&self, output_dir: &std::path::Path, _has_audio: bool) -> FinResult<PathBuf> {
        let packets = self.buffer.lock().unwrap().snapshot();
        if packets.is_empty() {
            return Err(FinError::Internal("replay buffer is empty (nothing to save yet)".into()));
        }

        let filename = format!("Replay_{}.mkv", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        let path = output_dir.join(filename);

        if !packets.iter().any(|p| p.stream == fin_core::frame::StreamKind::Video) {
            return Err(FinError::Internal("replay buffer has no video packets".into()));
        }

        let mut muxer = Muxer::create(
            &path,
            ContainerFormat::Mkv,
            self.video_params.clone(),
            self.frame_rate,
            None, // the replay buffer holds video only
        )?;

        // Rebase so the clip starts at t=0 rather than at buffer-age.
        let base = packets
            .iter()
            .filter(|p| p.stream == fin_core::frame::StreamKind::Video)
            .map(|p| p.dts_100ns.min(p.pts_100ns))
            .min()
            .unwrap_or(0);
        for packet in &packets {
            if packet.stream != fin_core::frame::StreamKind::Video {
                continue;
            }
            let mut p = packet.clone();
            p.pts_100ns -= base;
            p.dts_100ns -= base;
            muxer.write_packet(&p)?;
        }
        muxer.finalize()?;

        Ok(path)
    }

    pub fn buffered_duration_secs(&self) -> f64 {
        self.buffer.lock().unwrap().buffered_duration_secs()
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}
