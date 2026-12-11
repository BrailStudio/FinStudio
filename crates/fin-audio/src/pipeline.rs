//! Audio capture -> resample -> per-track gain/mute -> clocked mix -> AAC.
//!
//! Runs on one dedicated thread (WASAPI wants COM initialised on the thread
//! that uses it) and emits encoded AAC packets on an mpsc channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fin_core::error::{FinError, FinResult};
use fin_core::frame::{AudioFrame, AudioSource, EncodedPacket};
use fin_core::settings::AudioSettings;
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::aac_encoder::AacEncoder;
use crate::controls::{apply_track_controls, AudioLevels};
use crate::filters::FilterState;
use crate::mixer::AudioMixer;
use crate::resampler::{Resampler, PIPELINE_SAMPLE_RATE};
use crate::wasapi::WasapiCapture;

const TICK: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct MeterLevels {
    pub desktop: AudioLevels,
    pub microphone: AudioLevels,
}

pub struct AudioPipeline {
    shutdown: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    levels: Arc<Mutex<MeterLevels>>,
    params: ffmpeg_next::codec::Parameters,
    thread: Option<JoinHandle<()>>,
}

struct Source {
    capture: WasapiCapture,
    resampler: Option<Resampler>,
    filters: FilterState,
}

impl AudioPipeline {
    /// `settings` is shared so mute/volume changes apply live. Fails if the
    /// AAC encoder can't start or if every enabled source fails to open.
    pub fn spawn(
        settings: Arc<RwLock<AudioSettings>>,
        session_start: Instant,
    ) -> FinResult<(Self, mpsc::Receiver<EncodedPacket>)> {
        let (packet_tx, packet_rx) = mpsc::channel::<EncodedPacket>(256);
        let (init_tx, init_rx) = std::sync::mpsc::channel::<FinResult<ffmpeg_next::codec::Parameters>>();

        let shutdown = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let levels = Arc::new(Mutex::new(MeterLevels::default()));

        let (shutdown_t, paused_t, levels_t) = (shutdown.clone(), paused.clone(), levels.clone());

        let thread = std::thread::Builder::new()
            .name("fin-audio".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                run(settings, session_start, packet_tx, init_tx, shutdown_t, paused_t, levels_t);
                unsafe {
                    CoUninitialize();
                }
            })
            .map_err(|e| FinError::Internal(format!("failed to spawn audio thread: {e}")))?;

        let params = init_rx
            .recv()
            .map_err(|_| FinError::AudioDeviceError("audio thread exited during startup".into()))??;

        Ok((
            Self { shutdown, paused, levels, params, thread: Some(thread) },
            packet_rx,
        ))
    }

    pub fn audio_parameters(&self) -> ffmpeg_next::codec::Parameters {
        self.params.clone()
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn levels(&self) -> MeterLevels {
        *self.levels.lock()
    }

    /// Stops capture, flushes the encoder and closes the packet channel.
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn open_sources(settings: &AudioSettings) -> (Option<Source>, Option<Source>, Option<String>) {
    let mut last_err = None;

    let desktop = if settings.desktop.enabled {
        match WasapiCapture::open_desktop_loopback() {
            Ok(c) => Some(Source { capture: c, resampler: None, filters: FilterState::default() }),
            Err(e) => {
                tracing::warn!("desktop audio unavailable: {e}");
                last_err = Some(e.to_string());
                None
            }
        }
    } else {
        None
    };

    let mic = if settings.microphone.enabled {
        match WasapiCapture::open_microphone(settings.microphone.device_id.as_deref()) {
            Ok(c) => Some(Source { capture: c, resampler: None, filters: FilterState::default() }),
            Err(e) => {
                tracing::warn!("microphone unavailable: {e}");
                last_err = Some(e.to_string());
                None
            }
        }
    } else {
        None
    };

    (desktop, mic, last_err)
}

fn run(
    settings: Arc<RwLock<AudioSettings>>,
    session_start: Instant,
    packet_tx: mpsc::Sender<EncodedPacket>,
    init_tx: std::sync::mpsc::Sender<FinResult<ffmpeg_next::codec::Parameters>>,
    shutdown: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    levels: Arc<Mutex<MeterLevels>>,
) {
    let initial = settings.read().clone();
    let (mut desktop, mut mic, err) = open_sources(&initial);

    // Nothing to capture although something was requested -> report it.
    if desktop.is_none() && mic.is_none() && (initial.desktop.enabled || initial.microphone.enabled) {
        let _ = init_tx.send(Err(FinError::AudioDeviceError(
            err.unwrap_or_else(|| "no audio device could be opened".into()),
        )));
        return;
    }

    let mut aac = match AacEncoder::new() {
        Ok(a) => a,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };
    let _ = init_tx.send(Ok(aac.codec_parameters()));

    let mut mixer = AudioMixer::new(desktop.is_some(), mic.is_some());
    let mut emitted_samples: i64 = 0;
    let mut paused_total = Duration::ZERO;
    let mut paused_since: Option<Instant> = None;

    let mut send = |packets: Vec<EncodedPacket>| -> bool {
        for p in packets {
            if packet_tx.blocking_send(p).is_err() {
                return false;
            }
        }
        true
    };

    while !shutdown.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
        let current = settings.read().clone();

        for (slot, which) in [(&mut desktop, 0usize), (&mut mic, 1usize)] {
            let Some(source) = slot.as_mut() else { continue };
            let frames = match source.capture.read_available() {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!("audio read failed: {e}");
                    continue;
                }
            };
            for raw in frames {
                if source.resampler.as_ref().map_or(true, |r| !r.matches(raw.sample_rate, raw.channels)) {
                    match Resampler::new(raw.sample_rate, raw.channels) {
                        Ok(r) => source.resampler = Some(r),
                        Err(e) => {
                            tracing::warn!("resampler unavailable: {e}");
                            continue;
                        }
                    }
                }
                let Some(resampler) = source.resampler.as_mut() else { continue };
                let mut converted: AudioFrame = match resampler.resample(&raw) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::warn!("{e}");
                        continue;
                    }
                };
                if converted.samples.is_empty() {
                    continue;
                }
                let track_filters = if which == 0 { &current.desktop.filters } else { &current.microphone.filters };
                source.filters.process_frame(&mut converted, track_filters);
                let lv = apply_track_controls(&mut converted, &current);
                {
                    let mut m = levels.lock();
                    if which == 0 {
                        m.desktop = lv;
                    } else {
                        m.microphone = lv;
                    }
                }
                mixer.push(&converted);
            }
        }

        // Pause bookkeeping: while paused, the timeline (and therefore the
        // AAC pts) doesn't advance, and mixed audio is discarded.
        let is_paused = paused.load(Ordering::Relaxed);
        if is_paused {
            paused_since.get_or_insert_with(Instant::now);
        } else if let Some(since) = paused_since.take() {
            paused_total += since.elapsed();
        }

        let active = match paused_since {
            Some(since) => since.duration_since(session_start).saturating_sub(paused_total),
            None => session_start.elapsed().saturating_sub(paused_total),
        };
        let due = (active.as_secs_f64() * PIPELINE_SAMPLE_RATE as f64) as i64;
        let need = due - emitted_samples;

        if is_paused {
            // Keep the buffers from growing while paused.
            mixer.clear();
            continue;
        }

        if need >= 480 {
            let frame = mixer.take(need as usize, 0);
            emitted_samples += need;
            match aac.submit(&frame) {
                Ok(packets) => {
                    if !send(packets) {
                        return;
                    }
                }
                Err(e) => tracing::warn!("{e}"),
            }
        }
    }

    if let Ok(packets) = aac.flush() {
        let _ = send(packets);
    }
    let _ = AudioSource::Mixed; // (silences unused-import on some cfgs)
}
