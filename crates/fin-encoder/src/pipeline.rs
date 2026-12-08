use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fin_core::config::EncoderSettings;
use fin_core::error::FinResult;
use fin_core::frame::{EncodedPacket, VideoFrame};
use fin_core::stats::EncodeStats;
use tokio::sync::{broadcast, mpsc};

use crate::ffmpeg_encoder::FfmpegEncoder;
use crate::traits::VideoEncoder;

/// Bounded so a stalled consumer (slow disk, slow upload) causes drops
/// instead of unbounded memory growth.
const PACKET_CHANNEL_CAPACITY: usize = 256;

pub struct EncodeController {
    stats: Arc<EncodeStatsInner>,
    shutdown: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    video_params: ffmpeg_next::codec::Parameters,
}

struct EncodeStatsInner {
    frames_encoded: AtomicU64,
    frames_dropped: AtomicU64,
}

impl EncodeController {
    /// Spawns the encode loop on a dedicated OS thread. Frames must be CPU
    /// buffers (the capture engine reads GPU textures back inside its
    /// callback). `session_start` is the instant the recording/stream began,
    /// which video and audio share as their time zero.
    pub fn spawn(
        mut frame_rx: broadcast::Receiver<Arc<VideoFrame>>,
        settings: EncoderSettings,
        width: u32,
        height: u32,
        frame_rate: u32,
        session_start: Instant,
    ) -> FinResult<(Self, mpsc::Receiver<EncodedPacket>)> {
        let (packet_tx, packet_rx) = mpsc::channel(PACKET_CHANNEL_CAPACITY);
        let shutdown = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(EncodeStatsInner {
            frames_encoded: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
        });

        let ffmpeg_encoder = FfmpegEncoder::new(settings, width, height, frame_rate)?;
        let video_params = ffmpeg_encoder.codec_parameters();
        let mut encoder_concrete = ffmpeg_encoder;

        let shutdown_t = shutdown.clone();
        let paused_t = paused.clone();
        let stats_t = stats.clone();

        // Pacing: capture may deliver faster than the target rate (144Hz
        // monitor, 60fps recording); ~10% tolerance avoids dropping
        // frames that merely arrive slightly early.
        let interval = 10_000_000i64 / frame_rate as i64;
        let min_gap = interval - interval / 10;

        std::thread::Builder::new()
            .name("fin-encode".into())
            .spawn(move || {
                let mut last_ts = i64::MIN;
                let mut first_frame = true;
                let mut paused_since: Option<Instant> = None;
                let mut paused_total = Duration::ZERO;

                'outer: loop {
                    if shutdown_t.load(Ordering::Relaxed) {
                        break;
                    }

                    let frame = match frame_rx.try_recv() {
                        Ok(f) => f,
                        Err(broadcast::error::TryRecvError::Empty) => {
                            // Static screens produce no frames; polling keeps
                            // shutdown responsive.
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(broadcast::error::TryRecvError::Lagged(n)) => {
                            stats_t.frames_dropped.fetch_add(n, Ordering::Relaxed);
                            continue;
                        }
                        Err(broadcast::error::TryRecvError::Closed) => break,
                    };

                    if paused_t.load(Ordering::Relaxed) {
                        paused_since.get_or_insert_with(Instant::now);
                        continue;
                    }
                    if let Some(since) = paused_since.take() {
                        paused_total += since.elapsed();
                        encoder_concrete.set_pause_offset_100ns((paused_total.as_nanos() / 100) as i64);
                    }

                    if frame.timestamp_100ns - last_ts < min_gap {
                        stats_t.frames_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    last_ts = frame.timestamp_100ns;

                    if first_frame {
                        encoder_concrete
                            .set_start_offset_100ns((session_start.elapsed().as_nanos() / 100) as i64);
                        first_frame = false;
                    }

                    if let Err(e) = encoder_concrete.submit_frame(&frame) {
                        tracing::error!("encoder submit_frame failed: {e}");
                        continue;
                    }

                    loop {
                        match encoder_concrete.receive_packet() {
                            Ok(Some(packet)) => {
                                stats_t.frames_encoded.fetch_add(1, Ordering::Relaxed);
                                if packet_tx.blocking_send(packet).is_err() {
                                    break 'outer;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                tracing::error!("encoder receive_packet failed: {e}");
                                break;
                            }
                        }
                    }
                }

                // Flush so the last buffered frames aren't lost.
                if let Ok(remaining) = encoder_concrete.flush() {
                    for packet in remaining {
                        let _ = packet_tx.blocking_send(packet);
                    }
                }
                // packet_tx drops here, closing the channel for the consumer.
            })
            .expect("failed to spawn fin-encode thread");

        Ok((Self { stats, shutdown, paused, video_params }, packet_rx))
    }

    /// Codec parameters (with extradata) for the muxer / FLV sequence header.
    pub fn video_parameters(&self) -> ffmpeg_next::codec::Parameters {
        self.video_params.clone()
    }

    pub fn stats(&self) -> EncodeStats {
        EncodeStats {
            encode_fps: 0.0,
            avg_encode_latency_ms: 0.0,
            frames_encoded: self.stats.frames_encoded.load(Ordering::Relaxed),
            frames_dropped_encoder_backpressure: self.stats.frames_dropped.load(Ordering::Relaxed),
            encoder_queue_depth: 0,
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

/// Merges the video and (optional) audio packet streams into one receiver,
/// so a single consumer (muxer writer or stream session) sees both.
pub fn merge_packets(
    mut video_rx: mpsc::Receiver<EncodedPacket>,
    audio_rx: Option<mpsc::Receiver<EncodedPacket>>,
) -> mpsc::Receiver<EncodedPacket> {
    let (tx, rx) = mpsc::channel(PACKET_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        match audio_rx {
            None => {
                while let Some(p) = video_rx.recv().await {
                    if tx.send(p).await.is_err() {
                        return;
                    }
                }
            }
            Some(mut audio_rx) => {
                let (mut video_open, mut audio_open) = (true, true);
                while video_open || audio_open {
                    let next = tokio::select! {
                        p = video_rx.recv(), if video_open => { if p.is_none() { video_open = false; } p }
                        p = audio_rx.recv(), if audio_open => { if p.is_none() { audio_open = false; } p }
                    };
                    if let Some(p) = next {
                        if tx.send(p).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });
    rx
}
