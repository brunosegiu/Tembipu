use std::collections::HashMap;
use wasm_bindgen::closure::Closure;
use wasm_dsp::DspEngine;
use web_sys::{
    AudioBuffer, AudioBufferSourceNode, AudioContext, AudioWorkletNode, GainNode, MediaRecorder,
    MediaStream, MediaStreamAudioSourceNode, MessageEvent,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordChannelMode {
    Stereo,
    MonoLeft,
    MonoRight,
}

impl RecordChannelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stereo => "stereo",
            Self::MonoLeft => "mono-left",
            Self::MonoRight => "mono-right",
        }
    }

    pub fn from_select_value(val: &str) -> Self {
        match val {
            "mono-left" => Self::MonoLeft,
            "mono-right" => Self::MonoRight,
            _ => Self::Stereo,
        }
    }

    pub fn track_channels(self) -> u8 {
        match self {
            Self::Stereo => 2,
            Self::MonoLeft | Self::MonoRight => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrackViewMode {
    Waveform,
    Spectrogram,
}

impl TrackViewMode {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Waveform => "wave",
            Self::Spectrogram => "spec",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CameraTab {
    Live,
    Take,
}

#[derive(Clone)]
pub struct TrackUiMeta {
    pub id: u32,
    pub name: String,
    pub channels: u8,
    pub color: &'static str,
    pub view_mode: TrackViewMode,
    pub dirty_generation: u64,
}

#[derive(Clone)]
pub struct DeviceEntry {
    pub device_id: String,
    pub label: String,
}

#[derive(Clone)]
pub struct RecordedVideoTake {
    pub url: String,
    pub start_time_sec: f64,
    pub duration_sec: f64,
}

pub struct ActivePlaybackNode {
    pub source: AudioBufferSourceNode,
    pub gain_node: GainNode,
}

pub const TRACK_PALETTE: [&str; 8] = [
    "#38bdf8", "#a78bfa", "#34d399", "#fbbf24", "#f472b6", "#fb923c", "#2dd4bf", "#818cf8",
];

pub struct StudioState {
    pub dsp: DspEngine,
    pub audio_ctx: Option<AudioContext>,
    pub worklet_registered: bool,

    pub tracks_meta: HashMap<u32, TrackUiMeta>,
    pub audio_buffers: HashMap<u32, AudioBuffer>,
    pub active_playback: HashMap<u32, ActivePlaybackNode>,
    pub color_cursor: usize,
    pub ui_dirty: bool,

    // Transport state
    pub is_playing: bool,
    pub is_recording: bool,
    pub playhead_offset_sec: f64,
    pub transport_start_ctx_time: f64,
    pub active_record_track_id: Option<u32>,

    // Timeline viewport
    pub pixels_per_sec: f64,
    pub scroll_start_sec: f64,

    // Audio hardware capture
    pub audio_inputs: Vec<DeviceEntry>,
    pub video_inputs: Vec<DeviceEntry>,
    pub devices_dirty: bool,
    pub selected_audio_device_id: String,
    pub record_channel_mode: RecordChannelMode,
    pub input_peak_l: f32,
    pub input_peak_r: f32,
    pub audio_stream: Option<MediaStream>,
    pub mic_source_node: Option<MediaStreamAudioSourceNode>,
    pub worklet_node: Option<AudioWorkletNode>,
    pub silent_sink_node: Option<GainNode>,
    pub worklet_msg_closure: Option<Closure<dyn FnMut(MessageEvent)>>,

    // Optional Camera Sync capture
    pub camera_enabled: bool,
    pub camera_tab: CameraTab,
    pub selected_video_device_id: String,
    pub video_stream: Option<MediaStream>,
    pub video_recorder: Option<MediaRecorder>,
    pub video_chunks: Vec<web_sys::Blob>,
    pub video_record_start_sec: f64,
    pub video_record_start_wall_ms: f64,
    pub video_data_closure: Option<Closure<dyn FnMut(web_sys::BlobEvent)>>,
    pub recorded_video_take: Option<RecordedVideoTake>,
}

impl StudioState {
    pub fn new() -> Self {
        Self {
            dsp: DspEngine::new(48_000),
            audio_ctx: None,
            worklet_registered: false,
            tracks_meta: HashMap::new(),
            audio_buffers: HashMap::new(),
            active_playback: HashMap::new(),
            color_cursor: 0,
            ui_dirty: true,
            is_playing: false,
            is_recording: false,
            playhead_offset_sec: 0.0,
            transport_start_ctx_time: 0.0,
            active_record_track_id: None,
            pixels_per_sec: 100.0,
            scroll_start_sec: 0.0,
            audio_inputs: Vec::new(),
            video_inputs: Vec::new(),
            devices_dirty: true,
            selected_audio_device_id: String::new(),
            record_channel_mode: RecordChannelMode::Stereo,
            input_peak_l: 0.0,
            input_peak_r: 0.0,
            audio_stream: None,
            mic_source_node: None,
            worklet_node: None,
            silent_sink_node: None,
            worklet_msg_closure: None,
            camera_enabled: false,
            camera_tab: CameraTab::Live,
            selected_video_device_id: String::new(),
            video_stream: None,
            video_recorder: None,
            video_chunks: Vec::new(),
            video_record_start_sec: 0.0,
            video_record_start_wall_ms: 0.0,
            video_data_closure: None,
            recorded_video_take: None,
        }
    }

    pub fn next_color(&mut self) -> &'static str {
        let color = TRACK_PALETTE[self.color_cursor % TRACK_PALETTE.len()];
        self.color_cursor += 1;
        color
    }

    pub fn bump_track_dirty(&mut self, track_id: u32) {
        if let Some(meta) = self.tracks_meta.get_mut(&track_id) {
            meta.dirty_generation = meta.dirty_generation.wrapping_add(1);
        }
    }

    pub fn current_playhead_sec(&self) -> f64 {
        if !self.is_playing && !self.is_recording {
            return self.playhead_offset_sec;
        }
        if let Some(ctx) = &self.audio_ctx {
            let elapsed = (ctx.current_time() - self.transport_start_ctx_time).max(0.0);
            self.playhead_offset_sec + elapsed
        } else {
            self.playhead_offset_sec
        }
    }

    pub fn ordered_tracks(&self) -> Vec<TrackUiMeta> {
        self.dsp
            .track_ids()
            .into_iter()
            .filter_map(|id| self.tracks_meta.get(&id).cloned())
            .collect()
    }
}
