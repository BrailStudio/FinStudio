import { invoke } from "@tauri-apps/api/core";

// These types mirror fin_core::config / fin_core::profile field-for-field
// (serde's default struct serialization keeps Rust's snake_case field
// names, so the field names below match the Rust struct definitions
// exactly rather than being renamed to JS convention).

export interface Resolution {
  width: number;
  height: number;
}

export type FrameRate = "Fps30" | "Fps60" | "Fps90" | "Fps120";
export type VideoCodec = "H264" | "Hevc" | "Av1";
export type EncoderBackend = "Nvenc" | "Amf" | "Qsv" | "Software";
export type ContainerFormat = "Mkv" | "Mp4" | "WebM";

export interface EncoderSettings {
  backend: EncoderBackend;
  codec: VideoCodec;
  rate_control: "Cbr" | "Vbr" | "Cqp";
  bitrate_kbps: number | null;
  cqp_level: number | null;
  keyframe_interval_secs: number;
  preset: "Fastest" | "Fast" | "Balanced" | "Quality" | "MaxQuality";
  profile: "Baseline" | "Main" | "High";
  b_frames: number;
}

export interface RecordingSettings {
  resolution: Resolution;
  frame_rate: FrameRate;
  encoder: EncoderSettings;
  container: ContainerFormat;
  remux_to: ContainerFormat | null;
  output_dir: string;
  capture_cursor: boolean;
  highlight_cursor: boolean;
}

export interface AudioFilters {
  gate_enabled: boolean;
  gate_threshold_db: number;
  comp_enabled: boolean;
  comp_threshold_db: number;
  comp_ratio: number;
  makeup_db: number;
}

export interface AudioTrackSettings {
  enabled: boolean;
  muted: boolean;
  volume: number;
  device_id: string | null;
  filters: AudioFilters;
}

export interface AudioSettings {
  desktop: AudioTrackSettings;
  microphone: AudioTrackSettings;
  microphone_gain_db: number;
  noise_suppression: boolean;
  auto_gain_control: boolean;
  sample_rate: number;
  separate_tracks: boolean;
}

export interface WebcamOverlaySettings {
  enabled: boolean;
  device_name: string | null;
  width_percent: number;
  anchor: "TopLeft" | "TopRight" | "BottomLeft" | "BottomRight";
  margin_percent: number;
  mirror: boolean;
  corner_radius_px: number;
  border_px: number;
  border_color: string;
  crop: [number, number, number, number];
}

export type AdaptiveMode =
  | "UltraLite" | "LowEnd" | "Balanced" | "Quality" | "Streaming" | "Custom";

export interface PerformanceSettings {
  adaptive_mode: AdaptiveMode;
  auto_optimize: boolean;
  preview_fps: number;
  resource_monitoring: boolean;
  gaming_mode: boolean;
  hardware_acceleration: boolean;
}

export interface GeneralSettings {
  start_with_windows: boolean;
  minimize_to_tray: boolean;
  show_notifications: boolean;
  filename_format: string;
  theme: string;
  language: string;
}

export interface ScreenshotSettings {
  format: "Png" | "Jpeg";
  jpeg_quality: number;
  directory: string;
}

export interface TestResult {
  success: boolean;
  message: string;
  round_trip_ms: number | null;
}

export interface BenchmarkReport {
  duration_secs: number;
  idle_ram_mb: number;
  peak_ram_mb: number;
  mean_ram_mb: number;
  ram_drift_mb: number;
  mean_cpu_percent: number;
  peak_cpu_percent: number;
  mean_gpu_percent: number | null;
  mean_capture_fps: number;
  target_fps: number;
  dropped_frames: number;
  samples_taken: number;
  summary: string;
}

export interface StreamProfile {
  id: string;
  name: string;
  service: "YouTube" | "Twitch" | "Facebook" | "Custom";
  protocol: "Rtmp" | "Rtmps" | "Srt";
  server_url: string;
  resolution: Resolution;
  frame_rate: FrameRate;
  encoder: EncoderSettings;
  reconnect: { enabled: boolean; max_attempts: number; initial_backoff_ms: number; max_backoff_ms: number };
}

export interface AppConfig {
  ui_mode: "Beginner" | "Advanced";
  general: GeneralSettings;
  recording: RecordingSettings;
  audio: AudioSettings;
  webcam: WebcamOverlaySettings;
  overlays: unknown[];
  screenshot: ScreenshotSettings;
  performance: PerformanceSettings;
  stream_and_record: boolean;
  instant_replay: {
    enabled: boolean;
    buffer_seconds: number;
    resolution: Resolution;
    frame_rate: FrameRate;
    encoder: EncoderSettings;
  };
  stream_profiles: StreamProfile[];
  active_stream_profile: string | null;
  hotkeys: Record<string, { ctrl: boolean; shift: boolean; alt: boolean; win: boolean; key: string } | null>;
}

export interface CapabilityProfile {
  cpu_name: string;
  cpu_physical_cores: number;
  cpu_logical_cores: number;
  total_ram_mb: number;
  gpus: { name: string; vendor: string; dedicated_vram_mb: number; is_capture_adapter: boolean }[];
  windows_build: number;
  windows_version_name: string;
  monitors: {
    id: string;
    handle_id: number;
    friendly_name: string;
    resolution: Resolution;
    refresh_rate_hz: number;
    is_primary: boolean;
  }[];
  supported_encoders: {
    backend: EncoderBackend;
    codec: VideoCodec;
    max_resolution: Resolution;
    max_fps_at_max_resolution: number;
    verified: boolean;
  }[];
  recommended_preset: "LowEnd720p30" | "Gaming1080p60" | "HighEnd1440p60" | "Custom";
}

export interface CaptureSourceDto {
  kind: "monitor" | "window";
  id: number;
  label: string;
}

// ---- Scenes (mirror fin_scenes::model; tagged enums use snake_case) ----

export type SourceKind =
  | { type: "display"; monitor_id: number }
  | { type: "window"; hwnd: number; title: string }
  | { type: "image"; path: string }
  | { type: "color"; rgba: [number, number, number, number] }
  | { type: "text"; text: string; size_px: number; rgba: [number, number, number, number] };

export interface SceneItem {
  id: string;
  name: string;
  source: SourceKind;
  x: number;
  y: number;
  width: number;
  height: number;
  opacity: number;
  visible: boolean;
  keep_aspect: boolean;
}

export interface Scene {
  id: string;
  name: string;
  items: SceneItem[];
}

export interface SceneCollection {
  scenes: Scene[];
  active: string | null;
  stinger_path?: string | null;
}

export type TransitionKind =
  | "cut"
  | "fade"
  | "slide_left"
  | "slide_right"
  | "slide_up"
  | "slide_down"
  | "wipe_left"
  | "wipe_right"
  | "wipe_up"
  | "wipe_down"
  | "stinger";

export interface TransitionSettings {
  kind: TransitionKind;
  duration_ms: number;
}

export interface ScenesState {
  canvas_width: number;
  canvas_height: number;
  enabled: boolean;
  running: boolean;
  collection: SceneCollection;
  transition: TransitionSettings;
  program: string | null;
  preview: string | null;
  studio_mode: boolean;
}

// ---- YouTube ----

export interface YoutubeStatus {
  client_id: string;
  has_secret: boolean;
  signed_in: boolean;
  channel: string | null;
}

export interface YtBroadcast {
  id: string;
  title: string;
  description: string;
  scheduled_start: string | null;
  status: string;
  privacy: string;
  stream_id: string | null;
  live_chat_id: string | null;
}

export interface YtChatMessage {
  id: string;
  author: string;
  text: string;
  published_at: string;
  is_owner: boolean;
  is_moderator: boolean;
}

export interface YtChatPage {
  messages: YtChatMessage[];
  next_page_token: string | null;
  polling_interval_ms: number;
}

export const api = {
  getHardwareProfile: () => invoke<CapabilityProfile>("get_hardware_profile"),
  getConfig: () => invoke<AppConfig>("get_config"),
  saveConfig: (config: AppConfig) => invoke<void>("save_config", { config }),
  listCapturableWindows: () => invoke<CaptureSourceDto[]>("list_capturable_windows"),

  scenesGet: () => invoke<ScenesState>("scenes_get"),
  scenesSetEnabled: (enabled: boolean) => invoke<ScenesState>("scenes_set_enabled", { enabled }),
  scenesSave: (collection: SceneCollection) => invoke<ScenesState>("scenes_save", { collection }),
  scenesSwitch: (sceneId: string) => invoke<ScenesState>("scenes_switch", { sceneId }),
  scenesSetTransition: (kind: TransitionKind, durationMs: number) =>
    invoke<ScenesState>("scenes_set_transition", { kind, durationMs }),
  scenesSetStudioMode: (enabled: boolean) =>
    invoke<ScenesState>("scenes_set_studio_mode", { enabled }),
  scenesCommitPreview: () => invoke<ScenesState>("scenes_commit_preview"),
  scenesPreviewStart: () => invoke<ScenesState>("scenes_preview_start"),
  scenesPreviewStop: () => invoke<void>("scenes_preview_stop"),

  addMarker: (label?: string) => invoke<string>("add_marker", { label: label ?? null }),

  youtubeStatus: () => invoke<YoutubeStatus>("youtube_status"),
  youtubeSaveConfig: (clientId: string, clientSecret: string) =>
    invoke<YoutubeStatus>("youtube_save_config", { clientId, clientSecret }),
  youtubeLogin: () => invoke<YoutubeStatus>("youtube_login"),
  youtubeLogout: () => invoke<YoutubeStatus>("youtube_logout"),
  youtubeListBroadcasts: () => invoke<YtBroadcast[]>("youtube_list_broadcasts"),
  youtubeCreateBroadcast: (title: string, description: string, privacy: string) =>
    invoke<YtBroadcast>("youtube_create_broadcast", { title, description, privacy }),
  youtubeDeleteBroadcast: (id: string) => invoke<void>("youtube_delete_broadcast", { id }),
  youtubeTransition: (id: string, status: string) =>
    invoke<void>("youtube_transition", { id, status }),
  youtubeUseForStream: (id: string) => invoke<string>("youtube_use_for_stream", { id }),
  youtubeChatPoll: (liveChatId: string, pageToken: string | null) =>
    invoke<YtChatPage>("youtube_chat_poll", { liveChatId, pageToken }),
  youtubeChatSend: (liveChatId: string, text: string) =>
    invoke<void>("youtube_chat_send", { liveChatId, text }),

  startRecording: (monitorHandleId: number) => invoke<void>("start_recording", { monitorHandleId }),
  stopRecording: () => invoke<void>("stop_recording"),

  startStreaming: (profileId: string) => invoke<void>("start_streaming", { profileId }),
  stopStreaming: () => invoke<void>("stop_streaming"),

  addStreamProfile: (profile: StreamProfile, streamKey: string) =>
    invoke<void>("add_stream_profile", { profile, streamKey }),
  removeStreamProfile: (profileId: string) => invoke<void>("remove_stream_profile", { profileId }),

  saveReplay: () => invoke<string>("save_replay"),

  getActiveEncoderLabel: () => invoke<string>("get_active_encoder_label"),
  takeScreenshot: (monitorHandleId: number) =>
    invoke<string>("take_screenshot", { monitorHandleId }),
  testStreamConnection: (profileId: string) =>
    invoke<TestResult>("test_stream_connection", { profileId }),
  runBenchmark: () => invoke<BenchmarkReport>("run_benchmark"),
  pauseRecording: () => invoke<void>("pause_recording"),
  resumeRecording: () => invoke<void>("resume_recording"),
};
