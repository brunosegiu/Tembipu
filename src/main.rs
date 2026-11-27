mod audio;
mod canvas;
mod state;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{
    Document, DragEvent, Event, HtmlButtonElement, HtmlCanvasElement, HtmlDivElement, HtmlElement,
    HtmlInputElement, HtmlOptionElement, HtmlSelectElement, HtmlSpanElement, HtmlVideoElement,
    KeyboardEvent, WheelEvent, Window,
};

use crate::audio::{
    export_video_with_mixed_audio, export_wav_mixdown, import_audio_file, load_demo_stems,
    post_worklet_mode, refresh_media_devices, seek_playhead, select_audio_input, set_camera_config,
    show_toast, start_recording, stop_scheduled_sources, stop_transport, toggle_play_pause,
};
use crate::canvas::{format_timecode_full, RulerView, TrackRowView, Viewport};
use crate::state::{CameraTab, RecordChannelMode, StudioState};

fn el<T: JsCast>(doc: &Document, id: &str) -> T {
    doc.get_element_by_id(id)
        .unwrap_or_else(|| panic!("Missing DOM element #{id}"))
        .dyn_into::<T>()
        .unwrap_or_else(|_| panic!("Element #{id} type mismatch"))
}

struct DomRefs {
    btn_rewind: HtmlButtonElement,
    btn_play: HtmlButtonElement,
    play_icon_wrap: HtmlSpanElement,
    play_label: HtmlSpanElement,
    btn_record: HtmlButtonElement,
    record_label: HtmlSpanElement,
    btn_stop: HtmlButtonElement,
    timecode_current: HtmlSpanElement,
    timecode_total: HtmlSpanElement,

    btn_zoom_out: HtmlButtonElement,
    btn_zoom_in: HtmlButtonElement,
    btn_zoom_fit: HtmlButtonElement,
    zoom_readout: HtmlSpanElement,

    file_import_input: HtmlInputElement,
    btn_export_wav: HtmlButtonElement,
    btn_export_video: HtmlButtonElement,
    btn_install_app: HtmlButtonElement,

    select_audio_input: HtmlSelectElement,
    btn_refresh_devices: HtmlButtonElement,
    select_channel_mode: HtmlSelectElement,
    input_meter_l: HtmlDivElement,
    input_meter_r: HtmlDivElement,

    toggle_camera: HtmlInputElement,
    select_video_input: HtmlSelectElement,
    btn_demo_session: HtmlButtonElement,
    status_pill: HtmlSpanElement,

    dropzone: HtmlDivElement,
    ruler_viewport: HtmlDivElement,
    ruler_canvas: HtmlCanvasElement,
    track_count_label: HtmlSpanElement,
    empty_state: HtmlDivElement,
    tracks_container: HtmlDivElement,
    timeline_scroll: HtmlInputElement,
    sample_rate_readout: HtmlSpanElement,

    btn_empty_arm: HtmlButtonElement,
    btn_empty_import: HtmlButtonElement,
    btn_empty_demo: HtmlButtonElement,

    camera_dock: HtmlElement,
    btn_cam_live: HtmlButtonElement,
    btn_cam_take: HtmlButtonElement,
    camera_preview_video: HtmlVideoElement,
    camera_take_video: HtmlVideoElement,
    camera_rec_badge: HtmlDivElement,

    export_modal: HtmlDivElement,
    export_modal_title: HtmlElement,
    export_modal_desc: HtmlElement,
    export_progress_fill: HtmlDivElement,
}

impl DomRefs {
    fn from_doc(doc: &Document) -> Self {
        Self {
            btn_rewind: el(doc, "btn-rewind"),
            btn_play: el(doc, "btn-play"),
            play_icon_wrap: el(doc, "play-icon-wrap"),
            play_label: el(doc, "play-label"),
            btn_record: el(doc, "btn-record"),
            record_label: el(doc, "record-label"),
            btn_stop: el(doc, "btn-stop"),
            timecode_current: el(doc, "timecode-current"),
            timecode_total: el(doc, "timecode-total"),

            btn_zoom_out: el(doc, "btn-zoom-out"),
            btn_zoom_in: el(doc, "btn-zoom-in"),
            btn_zoom_fit: el(doc, "btn-zoom-fit"),
            zoom_readout: el(doc, "zoom-readout"),

            file_import_input: el(doc, "file-import-input"),
            btn_export_wav: el(doc, "btn-export-wav"),
            btn_export_video: el(doc, "btn-export-video"),
            btn_install_app: el(doc, "btn-install-app"),

            select_audio_input: el(doc, "select-audio-input"),
            btn_refresh_devices: el(doc, "btn-refresh-devices"),
            select_channel_mode: el(doc, "select-channel-mode"),
            input_meter_l: el(doc, "input-meter-l"),
            input_meter_r: el(doc, "input-meter-r"),

            toggle_camera: el(doc, "toggle-camera"),
            select_video_input: el(doc, "select-video-input"),
            btn_demo_session: el(doc, "btn-demo-session"),
            status_pill: el(doc, "engine-status-pill"),

            dropzone: el(doc, "timeline-dropzone"),
            ruler_viewport: el(doc, "ruler-viewport"),
            ruler_canvas: el(doc, "ruler-canvas"),
            track_count_label: el(doc, "track-count-label"),
            empty_state: el(doc, "empty-state"),
            tracks_container: el(doc, "tracks-container"),
            timeline_scroll: el(doc, "timeline-scroll"),
            sample_rate_readout: el(doc, "sample-rate-readout"),

            btn_empty_arm: el(doc, "btn-empty-arm"),
            btn_empty_import: el(doc, "btn-empty-import"),
            btn_empty_demo: el(doc, "btn-empty-demo"),

            camera_dock: el(doc, "camera-dock"),
            btn_cam_live: el(doc, "btn-cam-live"),
            btn_cam_take: el(doc, "btn-cam-take"),
            camera_preview_video: el(doc, "camera-preview-video"),
            camera_take_video: el(doc, "camera-take-video"),
            camera_rec_badge: el(doc, "camera-rec-badge"),

            export_modal: el(doc, "export-modal"),
            export_modal_title: el(doc, "export-modal-title"),
            export_modal_desc: el(doc, "export-modal-desc"),
            export_progress_fill: el(doc, "export-progress-fill"),
        }
    }
}

fn compute_max_scroll_sec(st: &StudioState, view_width_px: f64) -> f64 {
    let visible_sec = view_width_px.max(200.0) / st.pixels_per_sec;
    let total_sec = (st.dsp.max_timeline_duration_sec() + 4.0)
        .max(st.current_playhead_sec() + 2.0);
    (total_sec - visible_sec * 0.5).max(0.0)
}

fn apply_zoom(st: &mut StudioState, dom: &DomRefs, target_px_per_sec: f64) {
    let clamped = target_px_per_sec.clamp(15.0, 2500.0);
    let playhead = st.current_playhead_sec();
    let view_w = (dom.ruler_viewport.client_width() as f64).max(200.0);
    let ratio = (((playhead - st.scroll_start_sec) * st.pixels_per_sec) / view_w).clamp(0.0, 1.0);
    st.pixels_per_sec = clamped;
    st.scroll_start_sec = (playhead - (ratio * view_w) / clamped).max(0.0);
    dom.zoom_readout
        .set_text_content(Some(&format!("{} px/s", clamped.round() as u32)));
}

fn zoom_to_fit(st: &mut StudioState, dom: &DomRefs) {
    let dur = (st.dsp.max_timeline_duration_sec() * 1.08).max(4.0);
    let view_w = (dom.ruler_viewport.client_width() as f64).max(300.0);
    st.pixels_per_sec = (view_w / dur).clamp(15.0, 800.0);
    st.scroll_start_sec = 0.0;
    dom.zoom_readout.set_text_content(Some(&format!(
        "{} px/s",
        st.pixels_per_sec.round() as u32
    )));
}

fn reconcile_ui(
    doc: &Document,
    state: &Rc<RefCell<StudioState>>,
    dom: &DomRefs,
    row_views: &mut HashMap<u32, TrackRowView>,
) {
    let (
        tracks,
        devices_dirty,
        audio_inputs,
        video_inputs,
        sel_audio,
        sel_video,
        cam_enabled,
        cam_tab,
        has_take,
        is_playing,
        is_recording,
        sr,
    ) = {
        let mut st = state.borrow_mut();
        if !st.ui_dirty && !st.devices_dirty {
            return;
        }
        let dev_dirty = st.devices_dirty;
        st.devices_dirty = false;
        st.ui_dirty = false;
        (
            st.ordered_tracks(),
            dev_dirty,
            st.audio_inputs.clone(),
            st.video_inputs.clone(),
            st.selected_audio_device_id.clone(),
            st.selected_video_device_id.clone(),
            st.camera_enabled,
            st.camera_tab,
            st.recorded_video_take.is_some(),
            st.is_playing,
            st.is_recording,
            st.dsp.sample_rate(),
        )
    };

    dom.sample_rate_readout
        .set_text_content(Some(&format!("{sr} Hz · Stereo Out")));

    let count_text = if tracks.len() == 1 {
        "1 Track".to_string()
    } else {
        format!("{} Tracks", tracks.len())
    };
    dom.track_count_label.set_text_content(Some(&count_text));
    dom.empty_state.set_hidden(!tracks.is_empty());

    // Remove deleted TrackRowViews
    row_views.retain(|id, view| {
        let exists = tracks.iter().any(|t| t.id == *id);
        if !exists {
            view.root.remove();
        }
        exists
    });

    // Insert or update TrackRowViews
    for meta in &tracks {
        let view = row_views.entry(meta.id).or_insert_with(|| {
            let (gain, offset) = {
                let st = state.borrow();
                (
                    st.dsp.get_track_gain(meta.id),
                    st.dsp.get_track_latency_offset_ms(meta.id),
                )
            };
            let created = TrackRowView::new(doc, state, meta, gain, offset);
            let _ = dom.tracks_container.append_child(&created.root);
            created
        });
        let st = state.borrow();
        view.sync_controls(&st.dsp, meta.view_mode);
    }

    // Populate audio/video hardware selectors when enumerated
    if devices_dirty {
        dom.select_audio_input.set_inner_html("");
        if audio_inputs.is_empty() {
            let opt: HtmlOptionElement = doc.create_element("option").unwrap().dyn_into().unwrap();
            opt.set_value("");
            opt.set_text_content(Some("Default Microphone / USB Interface"));
            let _ = dom.select_audio_input.append_child(&opt);
        } else {
            for dev in &audio_inputs {
                let opt: HtmlOptionElement =
                    doc.create_element("option").unwrap().dyn_into().unwrap();
                opt.set_value(&dev.device_id);
                opt.set_text_content(Some(&dev.label));
                if dev.device_id == sel_audio {
                    opt.set_selected(true);
                }
                let _ = dom.select_audio_input.append_child(&opt);
            }
        }

        dom.select_video_input.set_inner_html("");
        if video_inputs.is_empty() {
            let opt: HtmlOptionElement = doc.create_element("option").unwrap().dyn_into().unwrap();
            opt.set_value("");
            opt.set_text_content(Some(if cam_enabled {
                "Default Camera"
            } else {
                "Camera Off"
            }));
            let _ = dom.select_video_input.append_child(&opt);
        } else {
            for dev in &video_inputs {
                let opt: HtmlOptionElement =
                    doc.create_element("option").unwrap().dyn_into().unwrap();
                opt.set_value(&dev.device_id);
                opt.set_text_content(Some(&dev.label));
                if dev.device_id == sel_video {
                    opt.set_selected(true);
                }
                let _ = dom.select_video_input.append_child(&opt);
            }
        }
    }

    // Transport buttons
    let playing_only = is_playing && !is_recording;
    let _ = dom
        .btn_play
        .class_list()
        .toggle_with_force("is-playing", playing_only);
    dom.play_label
        .set_text_content(Some(if playing_only { "Pause" } else { "Play" }));
    dom.play_icon_wrap.set_inner_html(if playing_only {
        r#"<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z"/></svg>"#
    } else {
        r#"<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M8 5v14l11-7z"/></svg>"#
    });

    let _ = dom
        .btn_record
        .class_list()
        .toggle_with_force("is-recording", is_recording);
    dom.record_label.set_text_content(Some(if is_recording {
        "Recording…"
    } else {
        "Record"
    }));

    // Camera dock & mux export visibility
    dom.select_video_input.set_disabled(!cam_enabled);
    dom.camera_dock.set_hidden(!cam_enabled && !has_take);
    dom.btn_cam_take.set_disabled(!has_take);
    dom.btn_export_video.set_hidden(!has_take);
    dom.camera_rec_badge.set_hidden(!(is_recording && cam_enabled));

    let active_tab = if is_recording && cam_enabled {
        CameraTab::Live
    } else {
        cam_tab
    };
    let _ = dom
        .btn_cam_live
        .class_list()
        .toggle_with_force("active", active_tab == CameraTab::Live);
    let _ = dom
        .btn_cam_take
        .class_list()
        .toggle_with_force("active", active_tab == CameraTab::Take);
    dom.camera_preview_video
        .set_hidden(active_tab != CameraTab::Live);
    dom.camera_take_video
        .set_hidden(active_tab != CameraTab::Take);
}

fn wire_events(win: &Window, doc: &Document, state: &Rc<RefCell<StudioState>>, dom: &Rc<DomRefs>) {
    // Rewind
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            seek_playhead(&mut st, 0.0);
            st.scroll_start_sec = 0.0;
            dom_c.timeline_scroll.set_value("0");
        });
        let _ = dom
            .btn_rewind
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Play / Pause
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                toggle_play_pause(&s).await;
            });
        });
        let _ = dom
            .btn_play
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Record
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                let rec = s.borrow().is_recording;
                if rec {
                    stop_transport(&s).await;
                } else if let Err(err) = start_recording(&s).await {
                    show_toast(&err, true);
                }
            });
        });
        let _ = dom
            .btn_record
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Stop
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                stop_transport(&s).await;
            });
        });
        let _ = dom
            .btn_stop
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Zoom buttons
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            let next = st.pixels_per_sec * 1.35;
            apply_zoom(&mut st, &dom_c, next);
        });
        let _ = dom
            .btn_zoom_in
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            let next = st.pixels_per_sec / 1.35;
            apply_zoom(&mut st, &dom_c, next);
        });
        let _ = dom
            .btn_zoom_out
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            zoom_to_fit(&mut st, &dom_c);
        });
        let _ = dom
            .btn_zoom_fit
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Ctrl+Wheel zoom & horizontal wheel scroll
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(WheelEvent)>::new(move |e: WheelEvent| {
            if e.ctrl_key() || e.meta_key() {
                e.prevent_default();
                let mut st = st_c.borrow_mut();
                let factor = if e.delta_y() < 0.0 { 1.18 } else { 1.0 / 1.18 };
                let next = st.pixels_per_sec * factor;
                apply_zoom(&mut st, &dom_c, next);
            } else if e.delta_x().abs() > e.delta_y().abs() && e.delta_x().abs() > 0.0 {
                e.prevent_default();
                let mut st = st_c.borrow_mut();
                st.scroll_start_sec = (st.scroll_start_sec + e.delta_x() / st.pixels_per_sec).max(0.0);
            }
        });
        let opts = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&opts, &"passive".into(), &wasm_bindgen::JsValue::FALSE);
        let _ = dom.dropzone.add_event_listener_with_callback_and_add_event_listener_options(
            "wheel",
            cb.as_ref().unchecked_ref(),
            opts.unchecked_ref(),
        );
        cb.forget();
    }

    // Horizontal scrollbar slider
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let ratio = dom_c.timeline_scroll.value().parse::<f64>().unwrap_or(0.0) / 1000.0;
            let view_w = dom_c.ruler_viewport.client_width() as f64;
            let mut st = st_c.borrow_mut();
            let max_scroll = compute_max_scroll_sec(&st, view_w);
            st.scroll_start_sec = ratio * max_scroll;
        });
        let _ = dom
            .timeline_scroll
            .add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Audio Input hot-swap & refresh
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let dev_id = dom_c.select_audio_input.value();
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                match select_audio_input(&s, Some(dev_id)).await {
                    Ok(()) => show_toast("Audio input active (raw unprocessed PCM mode).", false),
                    Err(err) => show_toast(&err, true),
                }
            });
        });
        let _ = dom
            .select_audio_input
            .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                match select_audio_input(&s, None).await {
                    Ok(()) => show_toast("Audio & camera devices refreshed.", false),
                    Err(err) => show_toast(&err, true),
                }
            });
        });
        let _ = dom
            .btn_refresh_devices
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Record channel mode selector
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let val = dom_c.select_channel_mode.value();
            let mut st = st_c.borrow_mut();
            st.record_channel_mode = RecordChannelMode::from_select_value(&val);
            post_worklet_mode(&st);
        });
        let _ = dom
            .select_channel_mode
            .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Optional Camera Sync toggle & device selector
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let enabled = dom_c.toggle_camera.checked();
            let dev_id = dom_c.select_video_input.value();
            let preview = dom_c.camera_preview_video.clone();
            let toggle = dom_c.toggle_camera.clone();
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                if let Err(err) = set_camera_config(&s, enabled, Some(dev_id), &preview).await {
                    toggle.set_checked(false);
                    show_toast(&err, true);
                }
            });
        });
        let _ = dom
            .toggle_camera
            .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            if !dom_c.toggle_camera.checked() {
                return;
            }
            let dev_id = dom_c.select_video_input.value();
            let preview = dom_c.camera_preview_video.clone();
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                if let Err(err) = set_camera_config(&s, true, Some(dev_id), &preview).await {
                    show_toast(&err, true);
                }
            });
        });
        let _ = dom
            .select_video_input
            .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            st.camera_tab = CameraTab::Live;
            st.ui_dirty = true;
        });
        let _ = dom
            .btn_cam_live
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let mut st = st_c.borrow_mut();
            if st.recorded_video_take.is_some() {
                st.camera_tab = CameraTab::Take;
                st.ui_dirty = true;
            }
        });
        let _ = dom
            .btn_cam_take
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Backing Track Import & Drag-and-Drop
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let Some(files) = dom_c.file_import_input.files() else {
                return;
            };
            let mut vec_files = Vec::new();
            for i in 0..files.length() {
                if let Some(f) = files.get(i) {
                    vec_files.push(f);
                }
            }
            dom_c.file_import_input.set_value("");
            if vec_files.is_empty() {
                return;
            }
            let s = Rc::clone(&st_c);
            let d = Rc::clone(&dom_c);
            spawn_local(async move {
                d.status_pill.set_text_content(Some("Importing…"));
                for f in vec_files {
                    let fname = f.name();
                    match import_audio_file(&s, f).await {
                        Ok(_) => show_toast(&format!("Imported \"{fname}\""), false),
                        Err(err) => show_toast(&err, true),
                    }
                }
                d.status_pill.set_text_content(Some("Ready"));
                let mut st = s.borrow_mut();
                zoom_to_fit(&mut st, &d);
            });
        });
        let _ = dom
            .file_import_input
            .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        let dom_c = Rc::clone(dom);
        let on_over = Closure::<dyn FnMut(DragEvent)>::new(move |e: DragEvent| {
            e.prevent_default();
            let _ = dom_c.dropzone.class_list().add_1("drag-over");
        });
        let _ = dom
            .dropzone
            .add_event_listener_with_callback("dragover", on_over.as_ref().unchecked_ref());
        on_over.forget();
    }
    {
        let dom_c = Rc::clone(dom);
        let on_leave = Closure::<dyn FnMut(DragEvent)>::new(move |e: DragEvent| {
            if e.target().as_ref() == Some(dom_c.dropzone.as_ref()) {
                let _ = dom_c.dropzone.class_list().remove_1("drag-over");
            }
        });
        let _ = dom
            .dropzone
            .add_event_listener_with_callback("dragleave", on_leave.as_ref().unchecked_ref());
        on_leave.forget();
    }
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let on_drop = Closure::<dyn FnMut(DragEvent)>::new(move |e: DragEvent| {
            e.prevent_default();
            let _ = dom_c.dropzone.class_list().remove_1("drag-over");
            let Some(dt) = e.data_transfer() else { return };
            let Some(files) = dt.files() else { return };
            let mut vec_files = Vec::new();
            for i in 0..files.length() {
                if let Some(f) = files.get(i) {
                    vec_files.push(f);
                }
            }
            if vec_files.is_empty() {
                return;
            }
            let s = Rc::clone(&st_c);
            let d = Rc::clone(&dom_c);
            spawn_local(async move {
                d.status_pill.set_text_content(Some("Importing…"));
                for f in vec_files {
                    let fname = f.name();
                    match import_audio_file(&s, f).await {
                        Ok(_) => show_toast(&format!("Imported \"{fname}\""), false),
                        Err(err) => show_toast(&err, true),
                    }
                }
                d.status_pill.set_text_content(Some("Ready"));
                let mut st = s.borrow_mut();
                zoom_to_fit(&mut st, &d);
            });
        });
        let _ = dom
            .dropzone
            .add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref());
        on_drop.forget();
    }

    // Empty-state & Demo Stem buttons
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                match select_audio_input(&s, None).await {
                    Ok(()) => show_toast("Audio interface armed — play to test raw PCM meters.", false),
                    Err(err) => show_toast(&err, true),
                }
            });
        });
        let _ = dom
            .btn_empty_arm
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            dom_c.file_import_input.click();
        });
        let _ = dom
            .btn_empty_import
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    for btn in [&dom.btn_demo_session, &dom.btn_empty_demo] {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            let d = Rc::clone(&dom_c);
            spawn_local(async move {
                match load_demo_stems(&s).await {
                    Ok(()) => {
                        let mut st = s.borrow_mut();
                        zoom_to_fit(&mut st, &d);
                        show_toast(
                            "Loaded sample stereo backing stem and aligned lead guitar take.",
                            false,
                        );
                    }
                    Err(err) => show_toast(&err, true),
                }
            });
        });
        let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Export .WAV Mixdown
    {
        let st_c = Rc::clone(state);
        let doc_c = doc.clone();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let st = st_c.borrow();
            match export_wav_mixdown(&st, &doc_c) {
                Ok(()) => show_toast("Downloaded 16-bit PCM Stereo .WAV mixdown.", false),
                Err(err) => show_toast(&err, true),
            }
        });
        let _ = dom
            .btn_export_wav
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Export Video + Mixed Audio
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let doc_c = doc.clone();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            let d = Rc::clone(&dom_c);
            let doc_inner = doc_c.clone();
            spawn_local(async move {
                d.export_modal_title
                    .set_text_content(Some("Exporting Video & Mix…"));
                d.export_modal_desc.set_text_content(Some(
                    "Combining recorded camera video with your final stereo mix…",
                ));
                let _ = d.export_progress_fill.style().set_property("width", "0%");
                d.export_modal.set_hidden(false);

                let prog_bar = d.export_progress_fill.clone();
                let res = export_video_with_mixed_audio(&s, &doc_inner, move |frac| {
                    let pct = (frac * 100.0).round() as u32;
                    let _ = prog_bar.style().set_property("width", &format!("{pct}%"));
                })
                .await;

                d.export_modal.set_hidden(true);
                match res {
                    Ok(()) => show_toast("Exported muxed video + mixed audio.", false),
                    Err(err) => show_toast(&err, true),
                }
            });
        });
        let _ = dom
            .btn_export_video
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Hardware hot-plug devicechange listener
    if let Ok(md) = win.navigator().media_devices() {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s = Rc::clone(&st_c);
            spawn_local(async move {
                refresh_media_devices(&s).await;
            });
        });
        md.set_ondevicechange(Some(cb.as_ref().unchecked_ref()));
        cb.forget();
    }

    // Global studio keyboard shortcuts (Space, R, Home, +/-)
    {
        let st_c = Rc::clone(state);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(KeyboardEvent)>::new(move |e: KeyboardEvent| {
            if let Some(el) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                let tag = el.tag_name();
                if tag == "INPUT" || tag == "SELECT" || tag == "TEXTAREA" {
                    return;
                }
            }
            let code = e.code();
            let key = e.key();
            if code == "Space" {
                e.prevent_default();
                let s = Rc::clone(&st_c);
                spawn_local(async move {
                    toggle_play_pause(&s).await;
                });
            } else if (key == "r" || key == "R") && !e.ctrl_key() && !e.meta_key() {
                e.prevent_default();
                let s = Rc::clone(&st_c);
                spawn_local(async move {
                    if s.borrow().is_recording {
                        stop_transport(&s).await;
                    } else if let Err(err) = start_recording(&s).await {
                        show_toast(&err, true);
                    }
                });
            } else if key == "Home" || key == "0" {
                let mut st = st_c.borrow_mut();
                seek_playhead(&mut st, 0.0);
                st.scroll_start_sec = 0.0;
                dom_c.timeline_scroll.set_value("0");
            } else if key == "=" || key == "+" {
                let mut st = st_c.borrow_mut();
                let next = st.pixels_per_sec * 1.25;
                apply_zoom(&mut st, &dom_c, next);
            } else if key == "-" {
                let mut st = st_c.borrow_mut();
                let next = st.pixels_per_sec / 1.25;
                apply_zoom(&mut st, &dom_c, next);
            }
        });
        let _ = win.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn sync_camera_take_playback(st: &StudioState, video_el: &HtmlVideoElement, playhead_sec: f64) {
    if st.is_recording || st.camera_tab != CameraTab::Take {
        return;
    }
    let Some(take) = &st.recorded_video_take else {
        return;
    };
    let rel = playhead_sec - take.start_time_sec;
    let raw_dur = video_el.duration();
    let max_dur = if raw_dur.is_finite() && raw_dur > 0.0 {
        raw_dur
    } else {
        take.duration_sec
    };

    if rel < 0.0 || rel > max_dur {
        if !video_el.paused() {
            let _ = video_el.pause();
        }
        return;
    }

    if st.is_playing {
        if video_el.paused() {
            video_el.set_current_time(rel);
            let _ = video_el.play();
        } else if (video_el.current_time() - rel).abs() > 0.18 {
            video_el.set_current_time(rel);
        }
    } else {
        if !video_el.paused() {
            let _ = video_el.pause();
        }
        if (video_el.current_time() - rel).abs() > 0.03 {
            video_el.set_current_time(rel);
        }
    }
}

fn sync_online_status(win: &Window, dom: &DomRefs) {
    let online = win.navigator().on_line();
    dom.status_pill
        .set_text_content(Some(if online { "Ready" } else { "Offline · Ready" }));
    let _ = dom
        .status_pill
        .class_list()
        .toggle_with_force("is-offline", !online);
}

fn setup_pwa(win: &Window, dom: &Rc<DomRefs>) {
    // 1. Register Service Worker for offline execution
    if let Ok(sw) = js_sys::Reflect::get(&win.navigator(), &"serviceWorker".into()) {
        if !sw.is_undefined() && !sw.is_null() {
            let sw_container = win.navigator().service_worker();
            let reg_promise = sw_container.register("./sw.js");
            spawn_local(async move {
                let _ = JsFuture::from(reg_promise).await;
            });
        }
    }

    // 2. Sync online/offline indicator
    sync_online_status(win, dom);
    for ev_name in ["online", "offline"] {
        let win_c = win.clone();
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            sync_online_status(&win_c, &dom_c);
        });
        let _ = win.add_event_listener_with_callback(ev_name, cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // 3. Handle ChromeOS / Chromium install prompt
    let deferred_prompt: Rc<RefCell<Option<JsValue>>> = Rc::new(RefCell::new(None));
    {
        let deferred_c = Rc::clone(&deferred_prompt);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
            e.prevent_default();
            *deferred_c.borrow_mut() = Some(e.into());
            dom_c.btn_install_app.set_hidden(false);
        });
        let _ = win.add_event_listener_with_callback("beforeinstallprompt", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        let deferred_c = Rc::clone(&deferred_prompt);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let maybe_ev = deferred_c.borrow_mut().take();
            dom_c.btn_install_app.set_hidden(true);
            if let Some(ev) = maybe_ev {
                if let Ok(prompt_fn) = js_sys::Reflect::get(&ev, &"prompt".into()) {
                    if let Ok(func) = prompt_fn.dyn_into::<js_sys::Function>() {
                        let _ = func.call0(&ev);
                    }
                }
            }
        });
        let _ = dom
            .btn_install_app
            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        let deferred_c = Rc::clone(&deferred_prompt);
        let dom_c = Rc::clone(dom);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            *deferred_c.borrow_mut() = None;
            dom_c.btn_install_app.set_hidden(true);
            show_toast("Tembipu installed — ready for offline use.", false);
        });
        let _ = win.add_event_listener_with_callback("appinstalled", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn main() {
    let win = web_sys::window().expect("Browser window required");
    let doc = win.document().expect("DOM document required");
    let dom = Rc::new(DomRefs::from_doc(&doc));
    let state = Rc::new(RefCell::new(StudioState::new()));

    let ruler = Rc::new(RulerView::new(dom.ruler_canvas.clone(), &state));
    let row_views: Rc<RefCell<HashMap<u32, TrackRowView>>> = Rc::new(RefCell::new(HashMap::new()));

    wire_events(&win, &doc, &state, &dom);
    setup_pwa(&win, &dom);

    // Enumerate initial media devices
    {
        let st_init = Rc::clone(&state);
        spawn_local(async move {
            refresh_media_devices(&st_init).await;
        });
    }

    // Start 60fps requestAnimationFrame render & transport loop
    type RafSlot = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;
    let raf_cell: RafSlot = Rc::new(RefCell::new(None));
    let raf_clone = Rc::clone(&raf_cell);
    let win_loop = win.clone();
    let doc_loop = doc.clone();
    let st_loop = Rc::clone(&state);
    let dom_loop = Rc::clone(&dom);
    let ruler_loop = Rc::clone(&ruler);
    let rows_loop = Rc::clone(&row_views);

    *raf_clone.borrow_mut() = Some(Closure::<dyn FnMut()>::new(move || {
        // Check natural end-of-timeline auto-stop during playback
        {
            let mut st = st_loop.borrow_mut();
            if st.is_playing && !st.is_recording {
                let max_dur = st.dsp.max_timeline_duration_sec();
                let cur = st.current_playhead_sec();
                if max_dur > 0.0 && cur >= max_dur {
                    st.is_playing = false;
                    st.playhead_offset_sec = max_dur;
                    stop_scheduled_sources(&mut st);
                    st.ui_dirty = true;
                }
            }
        }

        reconcile_ui(&doc_loop, &st_loop, &dom_loop, &mut rows_loop.borrow_mut());

        let dpr = win_loop.device_pixel_ratio().clamp(1.0, 2.0);
        let view_w = (dom_loop.ruler_viewport.client_width() as f64).max(200.0);

        let (viewport, total_sec, active, peak_l, peak_r, metas) = {
            let mut st = st_loop.borrow_mut();
            let playhead = st.current_playhead_sec();
            let active = st.is_playing || st.is_recording;

            // Auto-page horizontally when playhead reaches right edge
            if active {
                let vis_sec = view_w / st.pixels_per_sec;
                if playhead > st.scroll_start_sec + vis_sec * 0.92 {
                    st.scroll_start_sec = (playhead - vis_sec * 0.15).max(0.0);
                    let max_sc = compute_max_scroll_sec(&st, view_w);
                    if max_sc > 0.001 {
                        let r = ((st.scroll_start_sec / max_sc).clamp(0.0, 1.0) * 1000.0).round()
                            as u32;
                        dom_loop.timeline_scroll.set_value(&r.to_string());
                    }
                }
            }

            sync_camera_take_playback(&st, &dom_loop.camera_take_video, playhead);

            let vp = Viewport {
                scroll_start_sec: st.scroll_start_sec,
                pixels_per_sec: st.pixels_per_sec,
                playhead_sec: playhead,
                sample_rate: st.dsp.sample_rate(),
            };
            (
                vp,
                st.dsp.max_timeline_duration_sec(),
                active,
                st.input_peak_l,
                st.input_peak_r,
                st.ordered_tracks(),
            )
        };

        // Live hardware input meters
        let pct_l = ((peak_l * 115.0).clamp(0.0, 100.0)).round() as u32;
        let pct_r = ((peak_r * 115.0).clamp(0.0, 100.0)).round() as u32;
        let _ = dom_loop
            .input_meter_l
            .style()
            .set_property("width", &format!("{pct_l}%"));
        let _ = dom_loop
            .input_meter_r
            .style()
            .set_property("width", &format!("{pct_r}%"));

        dom_loop
            .timecode_current
            .set_text_content(Some(&format_timecode_full(viewport.playhead_sec)));
        dom_loop
            .timecode_total
            .set_text_content(Some(&format_timecode_full(total_sec)));

        ruler_loop.render(viewport, dpr);

        {
            let mut st = st_loop.borrow_mut();
            let mut rows = rows_loop.borrow_mut();
            for meta in &metas {
                if let Some(row_view) = rows.get_mut(&meta.id) {
                    row_view.render_canvases(&mut st.dsp, meta, viewport, active, dpr);
                }
            }
        }

        if let Some(cb) = raf_cell.borrow().as_ref() {
            let _ = win_loop.request_animation_frame(cb.as_ref().unchecked_ref());
        }
    }));

    if let Some(cb) = raf_clone.borrow().as_ref() {
        let _ = win.request_animation_frame(cb.as_ref().unchecked_ref());
    };
}
