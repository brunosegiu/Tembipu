use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AudioBuffer, AudioContext, AudioContextState, AudioWorkletNode, AudioWorkletNodeOptions, Blob,
    BlobEvent, BlobPropertyBag, ChannelCountMode, ChannelInterpretation, Document,
    HtmlAnchorElement, HtmlCanvasElement, HtmlVideoElement, MediaDeviceInfo, MediaDeviceKind,
    MediaRecorder, MediaRecorderOptions, MediaStream, MediaStreamConstraints, MediaStreamTrack,
    MessageEvent, Url,
};

use crate::state::{
    ActivePlaybackNode, CameraTab, DeviceEntry, RecordedVideoTake, StudioState, TrackUiMeta,
    TrackViewMode,
};

/// Minimal Web Audio AudioWorkletProcessor module registered via an in-memory Blob URL
/// so zero external JS files or bundlers are needed.
const INLINE_WORKLET_MODULE: &str = r#"
class TembipuWorkletProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.chunkSize = 1024;
    this.recording = false;
    this.mode = 'stereo';
    this.leftBuf = new Float32Array(this.chunkSize);
    this.rightBuf = new Float32Array(this.chunkSize);
    this.writeIdx = 0;
    this.meterFrames = 0;
    this.peakL = 0;
    this.peakR = 0;
    this.port.onmessage = (e) => {
      const m = e.data;
      if (!m) return;
      if (m.cmd === 'mode') {
        this.mode = m.mode;
      } else if (m.cmd === 'start') {
        this.mode = m.mode || this.mode;
        this.writeIdx = 0;
        this.recording = true;
      } else if (m.cmd === 'stop') {
        if (this.recording && this.writeIdx > 0) this.flush(this.writeIdx);
        this.recording = false;
      }
    };
  }
  flush(n) {
    if (n <= 0) return;
    if (this.mode === 'stereo') {
      const l = this.leftBuf.slice(0, n);
      const r = this.rightBuf.slice(0, n);
      this.port.postMessage({ kind: 'pcm', ch: 2, l, r }, [l.buffer, r.buffer]);
    } else {
      const l = this.leftBuf.slice(0, n);
      this.port.postMessage({ kind: 'pcm', ch: 1, l }, [l.buffer]);
    }
    this.writeIdx = 0;
  }
  process(inputs) {
    const inp = inputs[0];
    if (!inp || inp.length === 0) return true;
    const c0 = inp[0];
    const c1 = inp.length > 1 ? inp[1] : c0;
    const len = c0.length;
    for (let i = 0; i < len; i++) {
      const al = Math.abs(c0[i]);
      const ar = Math.abs(c1[i]);
      if (al > this.peakL) this.peakL = al;
      if (ar > this.peakR) this.peakR = ar;
    }
    this.meterFrames += len;
    if (this.meterFrames >= 1024) {
      this.port.postMessage({ kind: 'meter', pl: this.peakL, pr: this.peakR });
      this.peakL = 0;
      this.peakR = 0;
      this.meterFrames = 0;
    }
    if (!this.recording) return true;
    let off = 0;
    while (off < len) {
      const take = Math.min(this.chunkSize - this.writeIdx, len - off);
      if (this.mode === 'stereo') {
        for (let i = 0; i < take; i++) {
          this.leftBuf[this.writeIdx + i] = c0[off + i];
          this.rightBuf[this.writeIdx + i] = c1[off + i];
        }
      } else if (this.mode === 'mono-right') {
        for (let i = 0; i < take; i++) {
          this.leftBuf[this.writeIdx + i] = c1[off + i];
        }
      } else {
        for (let i = 0; i < take; i++) {
          this.leftBuf[this.writeIdx + i] = c0[off + i];
        }
      }
      this.writeIdx += take;
      off += take;
      if (this.writeIdx >= this.chunkSize) this.flush(this.chunkSize);
    }
    return true;
  }
}
registerProcessor('tembipu-recorder-processor', TembipuWorkletProcessor);
"#;

pub fn show_toast(message: &str, is_error: bool) {
    let Some(win) = web_sys::window() else { return };
    let Some(doc) = win.document() else { return };
    let Some(container) = doc.get_element_by_id("toast-container") else {
        return;
    };
    let Ok(toast) = doc.create_element("div") else {
        return;
    };
    toast.set_class_name(if is_error {
        "toast toast-error"
    } else {
        "toast"
    });
    toast.set_text_content(Some(message));
    let _ = container.append_child(&toast);

    let toast_clone = toast.clone();
    let cb = Closure::once_into_js(move || {
        toast_clone.remove();
    });
    let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.unchecked_ref(),
        4200,
    );
}

pub async fn ensure_audio_context(state: &Rc<RefCell<StudioState>>) -> Result<AudioContext, String> {
    let existing = { state.borrow().audio_ctx.clone() };
    let ctx = if let Some(c) = existing {
        c
    } else {
        let created = AudioContext::new()
            .map_err(|e| format!("Failed to create Web Audio context: {e:?}"))?;
        let sr = created.sample_rate().round().max(8000.0) as u32;
        {
            let mut st = state.borrow_mut();
            if st.dsp.track_count() == 0 {
                st.dsp.set_sample_rate(sr);
            }
            st.audio_ctx = Some(created.clone());
            st.ui_dirty = true;
        }
        created
    };

    if ctx.state() == AudioContextState::Suspended {
        if let Ok(promise) = ctx.resume() {
            let _ = JsFuture::from(promise).await;
        }
    }
    Ok(ctx)
}

pub async fn refresh_media_devices(state: &Rc<RefCell<StudioState>>) {
    let Some(win) = web_sys::window() else { return };
    let Ok(media_devices) = win.navigator().media_devices() else {
        return;
    };
    let Ok(promise) = media_devices.enumerate_devices() else {
        return;
    };
    let Ok(js_val) = JsFuture::from(promise).await else {
        return;
    };
    let list = js_sys::Array::from(&js_val);

    let mut audio_inputs = Vec::new();
    let mut video_inputs = Vec::new();

    for i in 0..list.length() {
        let Ok(info) = list.get(i).dyn_into::<MediaDeviceInfo>() else {
            continue;
        };
        let id = info.device_id();
        let label = info.label();
        match info.kind() {
            MediaDeviceKind::Audioinput => {
                let fallback = format!("Audio Input {} (Enable mic for name)", audio_inputs.len() + 1);
                audio_inputs.push(DeviceEntry {
                    device_id: id,
                    label: if label.is_empty() { fallback } else { label },
                });
            }
            MediaDeviceKind::Videoinput => {
                let fallback = format!("Camera {}", video_inputs.len() + 1);
                video_inputs.push(DeviceEntry {
                    device_id: id,
                    label: if label.is_empty() { fallback } else { label },
                });
            }
            _ => {}
        }
    }

    let mut st = state.borrow_mut();
    st.audio_inputs = audio_inputs;
    st.video_inputs = video_inputs;
    st.devices_dirty = true;
    st.ui_dirty = true;
}

async fn ensure_worklet_registered(
    state: &Rc<RefCell<StudioState>>,
    ctx: &AudioContext,
) -> Result<(), String> {
    if state.borrow().worklet_registered {
        return Ok(());
    }

    let parts = js_sys::Array::of1(&JsValue::from_str(INLINE_WORKLET_MODULE));
    let bag = BlobPropertyBag::new();
    bag.set_type("application/javascript");
    let blob = Blob::new_with_str_sequence_and_options(&parts, &bag)
        .map_err(|e| format!("Failed to construct worklet Blob: {e:?}"))?;
    let blob_url = Url::create_object_url_with_blob(&blob)
        .map_err(|e| format!("Failed to create worklet Blob URL: {e:?}"))?;

    let worklet = ctx
        .audio_worklet()
        .map_err(|e| format!("AudioWorklet unavailable: {e:?}"))?;
    let add_promise = worklet
        .add_module(&blob_url)
        .map_err(|e| format!("AudioWorklet.addModule failed: {e:?}"))?;
    let res = JsFuture::from(add_promise).await;
    let _ = Url::revoke_object_url(&blob_url);
    res.map_err(|e| format!("Failed to load AudioWorklet processor: {e:?}"))?;

    state.borrow_mut().worklet_registered = true;
    Ok(())
}

fn build_raw_audio_constraints(device_id: &str, sample_rate: u32) -> MediaStreamConstraints {
    let audio_obj = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&audio_obj, &"echoCancellation".into(), &JsValue::FALSE);
    let _ = js_sys::Reflect::set(&audio_obj, &"noiseSuppression".into(), &JsValue::FALSE);
    let _ = js_sys::Reflect::set(&audio_obj, &"autoGainControl".into(), &JsValue::FALSE);

    let ch_ideal = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&ch_ideal, &"ideal".into(), &JsValue::from_f64(2.0));
    let _ = js_sys::Reflect::set(&audio_obj, &"channelCount".into(), &ch_ideal);

    let sr_ideal = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&sr_ideal, &"ideal".into(), &JsValue::from_f64(sample_rate as f64));
    let _ = js_sys::Reflect::set(&audio_obj, &"sampleRate".into(), &sr_ideal);

    if !device_id.is_empty() {
        let exact = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&exact, &"exact".into(), &JsValue::from_str(device_id));
        let _ = js_sys::Reflect::set(&audio_obj, &"deviceId".into(), &exact);
    }

    let constraints = MediaStreamConstraints::new();
    constraints.set_audio(&audio_obj);
    constraints.set_video(&JsValue::FALSE);
    constraints
}

fn teardown_audio_input(st: &mut StudioState) {
    if let Some(src) = st.mic_source_node.take() {
        let _ = src.disconnect();
    }
    if let Some(node) = st.worklet_node.take() {
        if let Ok(port) = node.port() {
            port.set_onmessage(None);
        }
        let _ = node.disconnect();
    }
    st.worklet_msg_closure = None;
    if let Some(sink) = st.silent_sink_node.take() {
        let _ = sink.disconnect();
    }
    if let Some(stream) = st.audio_stream.take() {
        let tracks = stream.get_tracks();
        for i in 0..tracks.length() {
            if let Ok(t) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
                t.stop();
            }
        }
    }
}

pub async fn select_audio_input(
    state: &Rc<RefCell<StudioState>>,
    requested_device_id: Option<String>,
) -> Result<(), String> {
    if state.borrow().is_recording {
        return Err("Stop recording before switching audio input devices.".to_string());
    }

    let ctx = ensure_audio_context(state).await?;
    ensure_worklet_registered(state, &ctx).await?;

    let (target_id, sr, mode) = {
        let st = state.borrow();
        (
            requested_device_id.unwrap_or_else(|| st.selected_audio_device_id.clone()),
            st.dsp.sample_rate(),
            st.record_channel_mode,
        )
    };

    let media_devices = web_sys::window()
        .ok_or("No window")?
        .navigator()
        .media_devices()
        .map_err(|e| format!("MediaDevices unavailable: {e:?}"))?;

    let primary_promise = media_devices
        .get_user_media_with_constraints(&build_raw_audio_constraints(&target_id, sr))
        .map_err(|e| format!("getUserMedia error: {e:?}"))?;

    let stream_js = match JsFuture::from(primary_promise).await {
        Ok(s) => s,
        Err(_) if !target_id.is_empty() => {
            let fallback = media_devices
                .get_user_media_with_constraints(&build_raw_audio_constraints("", sr))
                .map_err(|e| format!("Fallback getUserMedia error: {e:?}"))?;
            JsFuture::from(fallback)
                .await
                .map_err(|e| format!("Microphone/interface permission denied: {e:?}"))?
        }
        Err(e) => return Err(format!("Microphone/interface permission denied: {e:?}")),
    };

    let stream: MediaStream = stream_js
        .dyn_into()
        .map_err(|_| "Invalid MediaStream".to_string())?;

    // Extract resolved deviceId from MediaStreamTrack.getSettings()
    let mut resolved_id = target_id;
    let audio_tracks = stream.get_audio_tracks();
    if audio_tracks.length() > 0 {
        if let Ok(track) = audio_tracks.get(0).dyn_into::<MediaStreamTrack>() {
            if let Ok(get_settings_fn) = js_sys::Reflect::get(&track, &"getSettings".into()) {
                if let Ok(func) = get_settings_fn.dyn_into::<js_sys::Function>() {
                    if let Ok(settings) = func.call0(&track) {
                        if let Ok(dev_id) = js_sys::Reflect::get(&settings, &"deviceId".into()) {
                            if let Some(s) = dev_id.as_string() {
                                resolved_id = s;
                            }
                        }
                    }
                }
            }
        }
    }

    let mic_source = ctx
        .create_media_stream_source(&stream)
        .map_err(|e| format!("createMediaStreamSource failed: {e:?}"))?;

    let opts = AudioWorkletNodeOptions::new();
    opts.set_number_of_inputs(1);
    opts.set_number_of_outputs(1);
    opts.set_channel_count_mode(ChannelCountMode::Max);
    opts.set_channel_interpretation(ChannelInterpretation::Discrete);

    let worklet_node =
        AudioWorkletNode::new_with_options(&ctx, "tembipu-recorder-processor", &opts)
            .map_err(|e| format!("AudioWorkletNode creation failed: {e:?}"))?;

    let silent_sink = ctx
        .create_gain()
        .map_err(|e| format!("createGain failed: {e:?}"))?;
    silent_sink.gain().set_value(0.0);

    let state_weak = Rc::downgrade(state);
    let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        let Some(state_rc) = state_weak.upgrade() else {
            return;
        };
        let data = ev.data();
        let Ok(kind_val) = js_sys::Reflect::get(&data, &"kind".into()) else {
            return;
        };
        let Some(kind) = kind_val.as_string() else {
            return;
        };

        if kind == "meter" {
            let pl = js_sys::Reflect::get(&data, &"pl".into())
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            let pr = js_sys::Reflect::get(&data, &"pr".into())
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            if let Ok(mut st) = state_rc.try_borrow_mut() {
                st.input_peak_l = pl;
                st.input_peak_r = pr;
            }
        } else if kind == "pcm" {
            let ch = js_sys::Reflect::get(&data, &"ch".into())
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0) as u8;
            let Ok(l_val) = js_sys::Reflect::get(&data, &"l".into()) else {
                return;
            };
            let left_f32 = js_sys::Float32Array::new(&l_val).to_vec();

            if let Ok(mut st) = state_rc.try_borrow_mut() {
                if let Some(track_id) = st.active_record_track_id {
                    if ch >= 2 {
                        if let Ok(r_val) = js_sys::Reflect::get(&data, &"r".into()) {
                            let right_f32 = js_sys::Float32Array::new(&r_val).to_vec();
                            st.dsp.append_recorded_stereo(track_id, &left_f32, &right_f32);
                        }
                    } else {
                        st.dsp.append_recorded_mono(track_id, &left_f32);
                    }
                    st.bump_track_dirty(track_id);
                }
            }
        }
    });

    if let Ok(port) = worklet_node.port() {
        port.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
        let cfg = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&cfg, &"cmd".into(), &"mode".into());
        let _ = js_sys::Reflect::set(&cfg, &"mode".into(), &mode.as_str().into());
        let _ = port.post_message(&cfg);
    }

    let _ = mic_source.connect_with_audio_node(&worklet_node);
    let _ = worklet_node.connect_with_audio_node(&silent_sink);
    let _ = silent_sink.connect_with_audio_node(&ctx.destination());

    {
        let mut st = state.borrow_mut();
        teardown_audio_input(&mut st);
        st.selected_audio_device_id = resolved_id;
        st.audio_stream = Some(stream);
        st.mic_source_node = Some(mic_source);
        st.worklet_node = Some(worklet_node);
        st.silent_sink_node = Some(silent_sink);
        st.worklet_msg_closure = Some(on_msg);
        st.ui_dirty = true;
    }

    refresh_media_devices(state).await;
    Ok(())
}

pub fn post_worklet_mode(st: &StudioState) {
    if let Some(node) = &st.worklet_node {
        if let Ok(port) = node.port() {
            let msg = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&msg, &"cmd".into(), &"mode".into());
            let _ = js_sys::Reflect::set(
                &msg,
                &"mode".into(),
                &st.record_channel_mode.as_str().into(),
            );
            let _ = port.post_message(&msg);
        }
    }
}

pub async fn set_camera_config(
    state: &Rc<RefCell<StudioState>>,
    enabled: bool,
    requested_device_id: Option<String>,
    preview_video: &HtmlVideoElement,
) -> Result<(), String> {
    if state.borrow().is_recording {
        return Err("Stop recording before changing camera settings.".to_string());
    }

    if !enabled {
        preview_video.set_src_object(None);
        let mut st = state.borrow_mut();
        st.camera_enabled = false;
        if let Some(stream) = st.video_stream.take() {
            let tracks = stream.get_tracks();
            for i in 0..tracks.length() {
                if let Ok(t) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
                    t.stop();
                }
            }
        }
        st.ui_dirty = true;
        return Ok(());
    }

    let target_id = requested_device_id.unwrap_or_else(|| {
        state.borrow().selected_video_device_id.clone()
    });

    let build_vid_constraints = |dev_id: &str| -> MediaStreamConstraints {
        let vid_obj = js_sys::Object::new();
        let w = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&w, &"ideal".into(), &1280.0.into());
        let h = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&h, &"ideal".into(), &720.0.into());
        let _ = js_sys::Reflect::set(&vid_obj, &"width".into(), &w);
        let _ = js_sys::Reflect::set(&vid_obj, &"height".into(), &h);
        if !dev_id.is_empty() {
            let exact = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&exact, &"exact".into(), &dev_id.into());
            let _ = js_sys::Reflect::set(&vid_obj, &"deviceId".into(), &exact);
        }
        let c = MediaStreamConstraints::new();
        c.set_audio(&JsValue::FALSE);
        c.set_video(&vid_obj);
        c
    };

    let media_devices = web_sys::window()
        .ok_or("No window")?
        .navigator()
        .media_devices()
        .map_err(|e| format!("MediaDevices unavailable: {e:?}"))?;

    let p = media_devices
        .get_user_media_with_constraints(&build_vid_constraints(&target_id))
        .map_err(|e| format!("Camera getUserMedia error: {e:?}"))?;

    let stream_js = match JsFuture::from(p).await {
        Ok(s) => s,
        Err(_) if !target_id.is_empty() => {
            let fb = media_devices
                .get_user_media_with_constraints(&build_vid_constraints(""))
                .map_err(|e| format!("Camera fallback error: {e:?}"))?;
            JsFuture::from(fb)
                .await
                .map_err(|e| format!("Camera permission denied: {e:?}"))?
        }
        Err(e) => return Err(format!("Camera permission denied: {e:?}")),
    };

    let stream: MediaStream = stream_js
        .dyn_into()
        .map_err(|_| "Invalid camera MediaStream".to_string())?;

    let mut resolved_vid_id = target_id;
    let v_tracks = stream.get_video_tracks();
    if v_tracks.length() > 0 {
        if let Ok(vt) = v_tracks.get(0).dyn_into::<MediaStreamTrack>() {
            if let Ok(fn_val) = js_sys::Reflect::get(&vt, &"getSettings".into()) {
                if let Ok(func) = fn_val.dyn_into::<js_sys::Function>() {
                    if let Ok(settings) = func.call0(&vt) {
                        if let Ok(did) = js_sys::Reflect::get(&settings, &"deviceId".into()) {
                            if let Some(s) = did.as_string() {
                                resolved_vid_id = s;
                            }
                        }
                    }
                }
            }
        }
    }

    preview_video.set_src_object(Some(&stream));
    if let Ok(play_p) = preview_video.play() {
        let _ = JsFuture::from(play_p).await;
    }

    {
        let mut st = state.borrow_mut();
        if let Some(old) = st.video_stream.take() {
            let tracks = old.get_tracks();
            for i in 0..tracks.length() {
                if let Ok(t) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
                    t.stop();
                }
            }
        }
        st.camera_enabled = true;
        st.camera_tab = CameraTab::Live;
        st.selected_video_device_id = resolved_vid_id;
        st.video_stream = Some(stream);
        st.ui_dirty = true;
    }

    refresh_media_devices(state).await;
    Ok(())
}

pub fn rebuild_track_audio_buffer(st: &mut StudioState, track_id: u32) -> Option<AudioBuffer> {
    let ctx = st.audio_ctx.as_ref()?.clone();
    let channels = st.dsp.get_track_channels(track_id) as u32;
    let length = st.dsp.get_track_length(track_id) as u32;
    if channels == 0 || length == 0 {
        st.audio_buffers.remove(&track_id);
        return None;
    }

    let sr = st.dsp.sample_rate() as f32;
    let buffer = ctx.create_buffer(channels, length, sr).ok()?;
    if let Some(left) = st.dsp.get_track_channel_slice(track_id, 0) {
        let _ = buffer.copy_to_channel(left, 0);
    }
    if channels >= 2 {
        if let Some(right) = st.dsp.get_track_channel_slice(track_id, 1) {
            let _ = buffer.copy_to_channel(right, 1);
        }
    }
    st.audio_buffers.insert(track_id, buffer.clone());
    Some(buffer)
}

pub async fn import_audio_file(
    state: &Rc<RefCell<StudioState>>,
    file: web_sys::File,
) -> Result<u32, String> {
    let ctx = ensure_audio_context(state).await?;
    let ab_js = JsFuture::from(file.array_buffer())
        .await
        .map_err(|e| format!("Failed reading file bytes: {e:?}"))?;
    let array_buf: js_sys::ArrayBuffer = ab_js
        .dyn_into()
        .map_err(|_| "Invalid ArrayBuffer".to_string())?;

    let decode_promise = ctx
        .decode_audio_data(&array_buf)
        .map_err(|e| format!("decodeAudioData call failed: {e:?}"))?;
    let decoded_js = JsFuture::from(decode_promise)
        .await
        .map_err(|e| format!("Unsupported or corrupt audio format: {e:?}"))?;
    let decoded: AudioBuffer = decoded_js
        .dyn_into()
        .map_err(|_| "Invalid decoded AudioBuffer".to_string())?;

    let raw_name = file.name();
    let clean_name = raw_name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|s| !s.is_empty())
        .unwrap_or("Backing Track")
        .to_string();

    let num_ch = decoded.number_of_channels();
    let channels: u8 = if num_ch >= 2 { 2 } else { 1 };
    let left_vec = decoded
        .get_channel_data(0)
        .map_err(|e| format!("Failed reading Left channel: {e:?}"))?;

    let mut st = state.borrow_mut();
    let track_id = if channels == 2 {
        let right_vec = decoded
            .get_channel_data(1)
            .map_err(|e| format!("Failed reading Right channel: {e:?}"))?;
        st.dsp.import_stereo_track(&clean_name, &left_vec, &right_vec)
    } else {
        st.dsp.import_mono_track(&clean_name, &left_vec)
    };

    let color = st.next_color();
    st.tracks_meta.insert(
        track_id,
        TrackUiMeta {
            id: track_id,
            name: clean_name,
            channels,
            color,
            view_mode: TrackViewMode::Waveform,
            dirty_generation: 1,
        },
    );
    st.audio_buffers.insert(track_id, decoded);
    if st.is_playing {
        reschedule_all_playing(&mut st);
    }
    st.ui_dirty = true;
    Ok(track_id)
}

pub async fn load_demo_stems(state: &Rc<RefCell<StudioState>>) -> Result<(), String> {
    let _ = ensure_audio_context(state).await?;
    let mut st = state.borrow_mut();
    let (backing_id, guitar_id) = st.dsp.generate_demo_stems();

    let c1 = st.next_color();
    let name1 = st.dsp.get_track_name(backing_id).to_string();
    st.tracks_meta.insert(
        backing_id,
        TrackUiMeta {
            id: backing_id,
            name: name1,
            channels: 2,
            color: c1,
            view_mode: TrackViewMode::Waveform,
            dirty_generation: 1,
        },
    );
    rebuild_track_audio_buffer(&mut st, backing_id);

    let c2 = st.next_color();
    let name2 = st.dsp.get_track_name(guitar_id).to_string();
    st.tracks_meta.insert(
        guitar_id,
        TrackUiMeta {
            id: guitar_id,
            name: name2,
            channels: 1,
            color: c2,
            view_mode: TrackViewMode::Waveform,
            dirty_generation: 1,
        },
    );
    rebuild_track_audio_buffer(&mut st, guitar_id);

    st.ui_dirty = true;
    Ok(())
}

pub fn stop_scheduled_sources(st: &mut StudioState) {
    for (_, node) in st.active_playback.drain() {
        let _ = web_sys::AudioScheduledSourceNode::stop(&node.source);
        let _ = node.source.disconnect();
        let _ = node.gain_node.disconnect();
    }
}

pub fn schedule_single_track(
    st: &mut StudioState,
    track_id: u32,
    playhead_sec: f64,
    ref_ctx_time: f64,
) {
    if !st.audio_buffers.contains_key(&track_id) && st.dsp.get_track_length(track_id) > 0 {
        rebuild_track_audio_buffer(st, track_id);
    }
    let Some(ctx) = st.audio_ctx.as_ref().cloned() else {
        return;
    };
    let Some(buffer) = st.audio_buffers.get(&track_id).cloned() else {
        return;
    };

    let offset_sec = (st.dsp.get_track_latency_offset_ms(track_id) as f64) / 1000.0;
    let rel_pos = playhead_sec - offset_sec;
    if rel_pos >= buffer.duration() {
        return;
    }

    let Ok(source) = ctx.create_buffer_source() else {
        return;
    };
    source.set_buffer(Some(&buffer));

    let Ok(gain_node) = ctx.create_gain() else {
        return;
    };
    let audible = st.dsp.is_track_audible(track_id);
    let eff_gain = if audible {
        st.dsp.get_track_gain(track_id)
    } else {
        0.0
    };
    gain_node.gain().set_value(eff_gain);

    let _ = source.connect_with_audio_node(&gain_node);
    let _ = gain_node.connect_with_audio_node(&ctx.destination());

    if rel_pos >= 0.0 {
        let _ = source.start_with_when_and_grain_offset(ref_ctx_time, rel_pos);
    } else {
        let _ = source.start_with_when_and_grain_offset(ref_ctx_time + rel_pos.abs(), 0.0);
    }

    st.active_playback.insert(
        track_id,
        ActivePlaybackNode {
            source,
            gain_node,
        },
    );
}

pub fn schedule_all_tracks(st: &mut StudioState, playhead_sec: f64, exclude_id: Option<u32>) {
    stop_scheduled_sources(st);
    let Some(now) = st.audio_ctx.as_ref().map(|c| c.current_time()) else {
        return;
    };
    let ids = st.dsp.track_ids();
    for id in ids {
        if Some(id) == exclude_id {
            continue;
        }
        schedule_single_track(st, id, playhead_sec, now);
    }
}

pub fn reschedule_all_playing(st: &mut StudioState) {
    if !st.is_playing {
        return;
    }
    let current = st.current_playhead_sec();
    let Some(now) = st.audio_ctx.as_ref().map(|c| c.current_time()) else {
        return;
    };
    st.playhead_offset_sec = current;
    st.transport_start_ctx_time = now;
    let exclude = st.active_record_track_id;
    schedule_all_tracks(st, current, exclude);
}

pub fn refresh_live_gains(st: &StudioState) {
    let Some(ctx) = &st.audio_ctx else { return };
    let now = ctx.current_time();
    for (&track_id, active) in &st.active_playback {
        let target = if st.dsp.is_track_audible(track_id) {
            st.dsp.get_track_gain(track_id)
        } else {
            0.0
        };
        let _ = active.gain_node.gain().set_target_at_time(target, now, 0.008);
    }
}

pub fn seek_playhead(st: &mut StudioState, target_sec: f64) {
    if st.is_recording {
        return;
    }
    let clamped = target_sec.max(0.0);
    if st.is_playing {
        if let Some(now) = st.audio_ctx.as_ref().map(|c| c.current_time()) {
            st.playhead_offset_sec = clamped;
            st.transport_start_ctx_time = now;
            schedule_all_tracks(st, clamped, None);
        }
    } else {
        st.playhead_offset_sec = clamped;
    }
}

pub async fn toggle_play_pause(state: &Rc<RefCell<StudioState>>) {
    let (recording, playing) = {
        let st = state.borrow();
        (st.is_recording, st.is_playing)
    };
    if recording {
        stop_transport(state).await;
    } else if playing {
        let mut st = state.borrow_mut();
        st.playhead_offset_sec = st.current_playhead_sec();
        st.is_playing = false;
        stop_scheduled_sources(&mut st);
        st.ui_dirty = true;
    } else {
        let Ok(ctx) = ensure_audio_context(state).await else {
            return;
        };
        let mut st = state.borrow_mut();
        let max_dur = st.dsp.max_timeline_duration_sec();
        if max_dur <= 0.0 {
            return;
        }
        if st.playhead_offset_sec >= max_dur - 0.01 {
            st.playhead_offset_sec = 0.0;
        }
        let start_pos = st.playhead_offset_sec;
        st.transport_start_ctx_time = ctx.current_time();
        st.is_playing = true;
        schedule_all_tracks(&mut st, start_pos, None);
        st.ui_dirty = true;
    }
}

fn select_supported_mime(candidates: &[&str]) -> Option<String> {
    for &mime in candidates {
        if MediaRecorder::is_type_supported(mime) {
            return Some(mime.to_string());
        }
    }
    None
}

pub async fn start_recording(state: &Rc<RefCell<StudioState>>) -> Result<(), String> {
    if state.borrow().is_recording {
        return Ok(());
    }
    if state.borrow().is_playing {
        let mut st = state.borrow_mut();
        st.playhead_offset_sec = st.current_playhead_sec();
        st.is_playing = false;
        stop_scheduled_sources(&mut st);
    }

    let ctx = ensure_audio_context(state).await?;
    let needs_input = state.borrow().worklet_node.is_none();
    if needs_input {
        select_audio_input(state, None).await?;
    }

    let mut st = state.borrow_mut();
    let start_sec = st.playhead_offset_sec;
    let start_sample = (start_sec * (st.dsp.sample_rate() as f64)).round().max(0.0) as usize;
    let ch = st.record_channel_mode.track_channels();
    let take_num = st.dsp.track_count() + 1;
    let name = if ch == 2 {
        format!("Take {take_num} (Stereo)")
    } else {
        format!("Take {take_num} (Mono)")
    };

    let track_id = st.dsp.create_track(&name, ch, start_sample);
    let color = st.next_color();
    st.tracks_meta.insert(
        track_id,
        TrackUiMeta {
            id: track_id,
            name,
            channels: ch,
            color,
            view_mode: TrackViewMode::Waveform,
            dirty_generation: 1,
        },
    );

    st.active_record_track_id = Some(track_id);
    st.transport_start_ctx_time = ctx.current_time();
    st.is_recording = true;
    st.is_playing = true;

    // Overdub: play audible backing/previous tracks while capturing clean raw PCM
    schedule_all_tracks(&mut st, start_sec, Some(track_id));

    if let Some(node) = &st.worklet_node {
        if let Ok(port) = node.port() {
            let msg = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&msg, &"cmd".into(), &"start".into());
            let _ = js_sys::Reflect::set(
                &msg,
                &"mode".into(),
                &st.record_channel_mode.as_str().into(),
            );
            let _ = port.post_message(&msg);
        }
    }

    // Start synchronized camera MediaRecorder if Camera Sync is active
    if st.camera_enabled {
        if let Some(v_stream) = st.video_stream.clone() {
            let mime_opt = select_supported_mime(&[
                "video/webm;codecs=vp9",
                "video/webm;codecs=vp8",
                "video/webm",
                "video/mp4",
            ]);
            let recorder_res = if let Some(mime) = mime_opt {
                let opts = MediaRecorderOptions::new();
                opts.set_mime_type(&mime);
                opts.set_video_bits_per_second(3_500_000);
                MediaRecorder::new_with_media_stream_and_media_recorder_options(&v_stream, &opts)
            } else {
                MediaRecorder::new_with_media_stream(&v_stream)
            };

            if let Ok(recorder) = recorder_res {
                st.video_chunks.clear();
                st.video_record_start_sec = start_sec;
                st.video_record_start_wall_ms = web_sys::window()
                    .and_then(|w| w.performance())
                    .map(|p| p.now())
                    .unwrap_or(0.0);

                let state_weak = Rc::downgrade(state);
                let on_data = Closure::<dyn FnMut(BlobEvent)>::new(move |ev: BlobEvent| {
                    if let Some(blob) = ev.data() {
                        if blob.size() > 0.0 {
                            if let Some(s_rc) = state_weak.upgrade() {
                                if let Ok(mut s) = s_rc.try_borrow_mut() {
                                    s.video_chunks.push(blob);
                                }
                            }
                        }
                    }
                });
                recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
                let _ = recorder.start_with_time_slice(250);
                st.video_data_closure = Some(on_data);
                st.video_recorder = Some(recorder);
            }
        }
    }

    st.ui_dirty = true;
    Ok(())
}

pub async fn stop_transport(state: &Rc<RefCell<StudioState>>) {
    let (was_active, maybe_recorder) = {
        let mut st = state.borrow_mut();
        if !st.is_playing && !st.is_recording {
            st.playhead_offset_sec = 0.0;
            st.ui_dirty = true;
            return;
        }
        if st.is_recording {
            if let Some(node) = &st.worklet_node {
                if let Ok(port) = node.port() {
                    let msg = js_sys::Object::new();
                    let _ = js_sys::Reflect::set(&msg, &"cmd".into(), &"stop".into());
                    let _ = port.post_message(&msg);
                }
            }
        }
        (st.is_recording, st.video_recorder.take())
    };

    // Yield briefly so any flushed final PCM chunk from the AudioWorklet arrives on MessagePort
    if was_active {
        let sleep_promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Some(win) = web_sys::window() {
                let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 45);
            }
        });
        let _ = JsFuture::from(sleep_promise).await;
    }

    {
        let mut st = state.borrow_mut();
        let end_sec = st.current_playhead_sec();
        let finished_id = st.active_record_track_id.take();
        st.is_recording = false;
        st.is_playing = false;
        st.playhead_offset_sec = end_sec;
        stop_scheduled_sources(&mut st);

        if let Some(tid) = finished_id {
            rebuild_track_audio_buffer(&mut st, tid);
            st.bump_track_dirty(tid);
        }
        st.ui_dirty = true;
    }

    if let Some(recorder) = maybe_recorder {
        if recorder.state() != web_sys::RecordingState::Inactive {
            let stop_p = js_sys::Promise::new(&mut |resolve, _| {
                recorder.set_onstop(Some(&resolve));
                let _ = recorder.stop();
            });
            let _ = JsFuture::from(stop_p).await;
            recorder.set_onstop(None);
            recorder.set_ondataavailable(None);
        }

        let mut st = state.borrow_mut();
        st.video_data_closure = None;
        if !st.video_chunks.is_empty() {
            let parts = js_sys::Array::new();
            for chunk in st.video_chunks.drain(..) {
                parts.push(&chunk);
            }
            let mime = recorder.mime_type();
            let bag = BlobPropertyBag::new();
            bag.set_type(if mime.is_empty() { "video/webm" } else { &mime });
            if let Ok(blob) = Blob::new_with_blob_sequence_and_options(&parts, &bag) {
                if let Some(prev) = st.recorded_video_take.take() {
                    let _ = Url::revoke_object_url(&prev.url);
                }
                if let Ok(url) = Url::create_object_url_with_blob(&blob) {
                    let now_ms = web_sys::window()
                        .and_then(|w| w.performance())
                        .map(|p| p.now())
                        .unwrap_or(st.video_record_start_wall_ms + 1000.0);
                    let dur_sec = ((now_ms - st.video_record_start_wall_ms) / 1000.0).max(0.1);
                    st.recorded_video_take = Some(RecordedVideoTake {
                        url: url.clone(),
                        start_time_sec: st.video_record_start_sec,
                        duration_sec: dur_sec,
                    });
                    st.camera_tab = CameraTab::Take;
                    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                        if let Some(vid) = doc
                            .get_element_by_id("camera-take-video")
                            .and_then(|e| e.dyn_into::<HtmlVideoElement>().ok())
                        {
                            vid.set_src(&url);
                        }
                    }
                    show_toast(
                        "Camera take recorded! Use 'Export Video + Mix' to mux with audio.",
                        false,
                    );
                }
            }
        }
        st.ui_dirty = true;
    }
}

pub fn trigger_blob_download(doc: &Document, blob: &Blob, filename: &str) -> Result<(), String> {
    let url = Url::create_object_url_with_blob(blob)
        .map_err(|e| format!("createObjectURL failed: {e:?}"))?;
    let a: HtmlAnchorElement = doc
        .create_element("a")
        .map_err(|e| format!("{e:?}"))?
        .dyn_into()
        .map_err(|_| "Anchor cast failed".to_string())?;
    a.set_href(&url);
    a.set_download(filename);
    if let Some(body) = doc.body() {
        let _ = body.append_child(&a);
    }
    a.click();
    a.remove();

    if let Some(win) = web_sys::window() {
        let cb = Closure::once_into_js(move || {
            let _ = Url::revoke_object_url(&url);
        });
        let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.unchecked_ref(),
            5000,
        );
    }
    Ok(())
}

pub fn export_wav_mixdown(st: &StudioState, doc: &Document) -> Result<(), String> {
    let wav_bytes = st.dsp.export_wav();
    if wav_bytes.len() <= 44 {
        return Err(
            "No audible track audio to export. Unmute a track or record/import audio first."
                .to_string(),
        );
    }

    let uint8 = js_sys::Uint8Array::from(wav_bytes.as_slice());
    let parts = js_sys::Array::of1(&uint8);
    let bag = BlobPropertyBag::new();
    bag.set_type("audio/wav");
    let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &bag)
        .map_err(|e| format!("Failed creating WAV Blob: {e:?}"))?;

    let stamp = (js_sys::Date::now() as u64) % 1_000_000;
    trigger_blob_download(doc, &blob, &format!("tembipu-mix-{stamp}.wav"))
}

pub async fn export_video_with_mixed_audio(
    state: &Rc<RefCell<StudioState>>,
    doc: &Document,
    on_progress: impl Fn(f64) + 'static,
) -> Result<(), String> {
    if state.borrow().is_playing || state.borrow().is_recording {
        stop_transport(state).await;
    }

    let ctx = ensure_audio_context(state).await?;
    let (take, mix_l, mix_r, sr) = {
        let st = state.borrow();
        let take = st
            .recorded_video_take
            .clone()
            .ok_or_else(|| "No recorded camera take available to mux.".to_string())?;
        let (l, r) = st.dsp.mixdown_planar();
        (take, l, r, st.dsp.sample_rate())
    };

    let min_frames = ((take.start_time_sec + take.duration_sec + 0.5) * (sr as f64)).ceil() as usize;
    let total_frames = mix_l.len().max(min_frames).max(1);
    let mix_buffer = ctx
        .create_buffer(2, total_frames as u32, sr as f32)
        .map_err(|e| format!("createBuffer failed: {e:?}"))?;
    if !mix_l.is_empty() {
        let _ = mix_buffer.copy_to_channel(&mix_l, 0);
        let _ = mix_buffer.copy_to_channel(&mix_r, 1);
    }

    let video_el: HtmlVideoElement = doc
        .create_element("video")
        .map_err(|e| format!("{e:?}"))?
        .dyn_into()
        .map_err(|_| "Video cast failed".to_string())?;
    video_el.set_src(&take.url);
    video_el.set_muted(true);
    let _ = video_el.set_attribute("playsinline", "true");
    video_el.set_preload("auto");

    let load_p = js_sys::Promise::new(&mut |resolve, reject| {
        video_el.set_onloadeddata(Some(&resolve));
        video_el.set_onerror(Some(&reject));
    });
    JsFuture::from(load_p)
        .await
        .map_err(|_| "Failed loading recorded camera video for muxing.".to_string())?;

    let raw_dur = video_el.duration();
    let known_dur = if raw_dur.is_finite() && raw_dur > 0.0 {
        raw_dur
    } else {
        take.duration_sec
    };

    // Capture video frames stream (captureStream / mozCaptureStream / offscreen Canvas fallback)
    let mut captured_stream: Option<MediaStream> = None;
    for method_name in ["captureStream", "mozCaptureStream"] {
        if let Ok(fn_val) = js_sys::Reflect::get(&video_el, &method_name.into()) {
            if let Ok(func) = fn_val.dyn_into::<js_sys::Function>() {
                if let Ok(res) = func.call0(&video_el) {
                    if let Ok(ms) = res.dyn_into::<MediaStream>() {
                        if ms.get_video_tracks().length() > 0 {
                            captured_stream = Some(ms);
                            break;
                        }
                    }
                }
            }
        }
    }

    if captured_stream.is_none() {
        let canvas: HtmlCanvasElement = doc
            .create_element("canvas")
            .map_err(|e| format!("{e:?}"))?
            .dyn_into()
            .map_err(|_| "Canvas cast failed".to_string())?;
        canvas.set_width(video_el.video_width().max(640));
        canvas.set_height(video_el.video_height().max(360));
        if let Ok(fn_val) = js_sys::Reflect::get(&canvas, &"captureStream".into()) {
            if let Ok(func) = fn_val.dyn_into::<js_sys::Function>() {
                if let Ok(res) = func.call1(&canvas, &30.0.into()) {
                    if let Ok(ms) = res.dyn_into::<MediaStream>() {
                        captured_stream = Some(ms);
                    }
                }
            }
        }
    }

    let vid_stream =
        captured_stream.ok_or_else(|| "Browser does not support video stream capture.".to_string())?;

    let audio_dest = ctx
        .create_media_stream_destination()
        .map_err(|e| format!("createMediaStreamDestination failed: {e:?}"))?;
    let mix_source = ctx
        .create_buffer_source()
        .map_err(|e| format!("createBufferSource failed: {e:?}"))?;
    mix_source.set_buffer(Some(&mix_buffer));
    let _ = mix_source.connect_with_audio_node(&audio_dest);

    let combined_tracks = js_sys::Array::new();
    let v_tracks = vid_stream.get_video_tracks();
    for i in 0..v_tracks.length() {
        combined_tracks.push(&v_tracks.get(i));
    }
    let a_tracks = audio_dest.stream().get_audio_tracks();
    for i in 0..a_tracks.length() {
        combined_tracks.push(&a_tracks.get(i));
    }
    let combined_stream = MediaStream::new_with_tracks(&combined_tracks)
        .map_err(|e| format!("Failed combining video+audio tracks: {e:?}"))?;

    let mux_mime = select_supported_mime(&[
        "video/webm;codecs=vp9,opus",
        "video/webm;codecs=vp8,opus",
        "video/webm",
        "video/mp4",
    ]);

    let mux_recorder = if let Some(mime) = &mux_mime {
        let opts = MediaRecorderOptions::new();
        opts.set_mime_type(mime);
        opts.set_video_bits_per_second(4_000_000);
        opts.set_audio_bits_per_second(192_000);
        MediaRecorder::new_with_media_stream_and_media_recorder_options(&combined_stream, &opts)
            .map_err(|e| format!("Mux MediaRecorder init failed: {e:?}"))?
    } else {
        MediaRecorder::new_with_media_stream(&combined_stream)
            .map_err(|e| format!("Mux MediaRecorder init failed: {e:?}"))?
    };

    let chunks_rc: Rc<RefCell<Vec<Blob>>> = Rc::new(RefCell::new(Vec::new()));
    let chunks_writer = Rc::clone(&chunks_rc);
    let on_data = Closure::<dyn FnMut(BlobEvent)>::new(move |ev: BlobEvent| {
        if let Some(b) = ev.data() {
            if b.size() > 0.0 {
                chunks_writer.borrow_mut().push(b);
            }
        }
    });
    mux_recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));

    let vid_for_prog = video_el.clone();
    let on_timeupdate = Closure::<dyn FnMut()>::new(move || {
        if known_dur > 0.0 {
            on_progress((vid_for_prog.current_time() / known_dur).clamp(0.0, 0.99));
        }
    });
    video_el.set_ontimeupdate(Some(on_timeupdate.as_ref().unchecked_ref()));

    let stop_promise = js_sys::Promise::new(&mut |resolve, _| {
        mux_recorder.set_onstop(Some(&resolve));
    });
    let ended_promise = js_sys::Promise::new(&mut |resolve, _| {
        video_el.set_onended(Some(&resolve));
    });

    let _ = mux_recorder.start_with_time_slice(200);
    let _ = mix_source
        .start_with_when_and_grain_offset(ctx.current_time(), take.start_time_sec.max(0.0));
    if let Ok(play_p) = video_el.play() {
        let _ = JsFuture::from(play_p).await;
    }

    let _ = JsFuture::from(ended_promise).await;
    let _ = web_sys::AudioScheduledSourceNode::stop(&mix_source);
    let _ = mux_recorder.stop();
    let _ = JsFuture::from(stop_promise).await;

    video_el.set_ontimeupdate(None);
    mux_recorder.set_ondataavailable(None);
    let _ = mix_source.disconnect();
    let _ = audio_dest.disconnect();

    let final_mime = mux_recorder.mime_type();
    let mime_str = if final_mime.is_empty() {
        "video/webm"
    } else {
        final_mime.as_str()
    };
    let ext = if mime_str.contains("mp4") {
        "mp4"
    } else {
        "webm"
    };

    let parts = js_sys::Array::new();
    for b in chunks_rc.borrow().iter() {
        parts.push(b);
    }
    let bag = BlobPropertyBag::new();
    bag.set_type(mime_str);
    let out_blob = Blob::new_with_blob_sequence_and_options(&parts, &bag)
        .map_err(|e| format!("Mux Blob creation failed: {e:?}"))?;

    let stamp = (js_sys::Date::now() as u64) % 1_000_000;
    trigger_blob_download(doc, &out_blob, &format!("tembipu-session-{stamp}.{ext}"))
}
