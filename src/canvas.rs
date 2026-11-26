use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{Clamped, JsCast, JsValue};
use wasm_dsp::DspEngine;
use web_sys::{
    CanvasRenderingContext2d, Document, DomRect, HtmlButtonElement, HtmlCanvasElement,
    HtmlDivElement, HtmlInputElement, HtmlSpanElement, ImageData, PointerEvent,
};

use crate::audio::{refresh_live_gains, reschedule_all_playing, seek_playhead};
use crate::state::{StudioState, TrackUiMeta, TrackViewMode};

#[derive(Clone, Copy)]
pub struct Viewport {
    pub scroll_start_sec: f64,
    pub pixels_per_sec: f64,
    pub playhead_sec: f64,
    pub sample_rate: u32,
}

fn compute_grid_steps(pixels_per_sec: f64) -> (f64, f64) {
    const CANDIDATES: [f64; 13] = [
        0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
    ];
    for step in CANDIDATES {
        if step * pixels_per_sec >= 90.0 {
            return (step, step / 5.0);
        }
    }
    (600.0, 120.0)
}

fn format_ruler_time(sec: f64, major_step: f64) -> String {
    let mins = (sec / 60.0).floor() as u32;
    let rem = sec - (mins as f64) * 60.0;
    if major_step < 1.0 {
        format!("{mins:02}:{rem:05.2}")
    } else {
        format!("{mins:02}:{:02}", rem.floor() as u32)
    }
}

pub fn format_timecode_full(sec: f64) -> String {
    let safe = sec.max(0.0);
    let mins = (safe / 60.0).floor() as u32;
    let secs = (safe % 60.0).floor() as u32;
    let ms = ((safe - safe.floor()) * 1000.0).floor() as u32;
    format!("{mins:02}:{secs:02}.{ms:03}")
}

fn bind_scrub_pointer_events(
    canvas: &HtmlCanvasElement,
    state: &Rc<RefCell<StudioState>>,
    closures_sink: &mut Vec<Closure<dyn FnMut(PointerEvent)>>,
) {
    let dragging = Rc::new(RefCell::new(false));

    let scrub_at = |st: &mut StudioState, client_x: f64, rect: DomRect| {
        let width = rect.width().max(1.0);
        let local_x = (client_x - rect.left()).clamp(0.0, width);
        let target_sec = st.scroll_start_sec + local_x / st.pixels_per_sec;
        seek_playhead(st, target_sec);
    };

    {
        let canvas_c = canvas.clone();
        let state_c = Rc::clone(state);
        let drag_c = Rc::clone(&dragging);
        let on_down = Closure::<dyn FnMut(PointerEvent)>::new(move |e: PointerEvent| {
            if e.button() != 0 {
                return;
            }
            *drag_c.borrow_mut() = true;
            let _ = canvas_c.set_pointer_capture(e.pointer_id());
            let rect = canvas_c.get_bounding_client_rect();
            let mut st = state_c.borrow_mut();
            scrub_at(&mut st, e.client_x() as f64, rect);
        });
        let _ =
            canvas.add_event_listener_with_callback("pointerdown", on_down.as_ref().unchecked_ref());
        closures_sink.push(on_down);
    }

    {
        let canvas_c = canvas.clone();
        let state_c = Rc::clone(state);
        let drag_c = Rc::clone(&dragging);
        let on_move = Closure::<dyn FnMut(PointerEvent)>::new(move |e: PointerEvent| {
            if !*drag_c.borrow() {
                return;
            }
            let rect = canvas_c.get_bounding_client_rect();
            let mut st = state_c.borrow_mut();
            scrub_at(&mut st, e.client_x() as f64, rect);
        });
        let _ =
            canvas.add_event_listener_with_callback("pointermove", on_move.as_ref().unchecked_ref());
        closures_sink.push(on_move);
    }

    for ev_name in ["pointerup", "pointercancel"] {
        let canvas_c = canvas.clone();
        let drag_c = Rc::clone(&dragging);
        let on_up = Closure::<dyn FnMut(PointerEvent)>::new(move |e: PointerEvent| {
            if !*drag_c.borrow() {
                return;
            }
            *drag_c.borrow_mut() = false;
            if canvas_c.has_pointer_capture(e.pointer_id()) {
                let _ = canvas_c.release_pointer_capture(e.pointer_id());
            }
        });
        let _ = canvas.add_event_listener_with_callback(ev_name, on_up.as_ref().unchecked_ref());
        closures_sink.push(on_up);
    }
}

/// Separate per-channel UI `<canvas>` component inside a track row:
/// - Mono tracks instantiate 1 `ChannelCanvasComponent` (`channel_index = 0`).
/// - Stereo tracks instantiate 2 stacked `ChannelCanvasComponent`s (`0` = L, `1` = R).
pub struct ChannelCanvasComponent {
    pub track_id: u32,
    pub channel_index: usize,
    pub root: HtmlDivElement,
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    meter_bar: HtmlDivElement,
    cache_canvas: HtmlCanvasElement,
    cache_ctx: CanvasRenderingContext2d,
    spec_tmp_canvas: HtmlCanvasElement,
    spec_tmp_ctx: CanvasRenderingContext2d,
    cache_key: String,
    accent_color: String,
    fill_color: String,
    peaks_scratch: Vec<f32>,
    rgba_scratch: Vec<u8>,
    _closures: Vec<Closure<dyn FnMut(PointerEvent)>>,
}

impl ChannelCanvasComponent {
    pub fn new(
        doc: &Document,
        state: &Rc<RefCell<StudioState>>,
        track_id: u32,
        channel_index: usize,
        label: &str,
        badge_class: &str,
        accent_color: &str,
    ) -> Self {
        let root: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        root.set_class_name("channel-lane");

        let badge: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        badge.set_class_name(&format!("channel-badge {badge_class}"));
        badge.set_text_content(Some(label));

        let meter_wrap: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        meter_wrap.set_class_name("channel-meter-pill");
        let meter_bar: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        meter_bar.set_class_name("channel-meter-bar");
        let _ = meter_wrap.append_child(&meter_bar);

        let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
        canvas.set_class_name("channel-canvas");
        let ctx: CanvasRenderingContext2d = canvas
            .get_context("2d")
            .unwrap()
            .unwrap()
            .dyn_into()
            .unwrap();

        let cache_canvas: HtmlCanvasElement =
            doc.create_element("canvas").unwrap().dyn_into().unwrap();
        let cache_ctx: CanvasRenderingContext2d = cache_canvas
            .get_context("2d")
            .unwrap()
            .unwrap()
            .dyn_into()
            .unwrap();

        let spec_tmp_canvas: HtmlCanvasElement =
            doc.create_element("canvas").unwrap().dyn_into().unwrap();
        let spec_tmp_ctx: CanvasRenderingContext2d = spec_tmp_canvas
            .get_context("2d")
            .unwrap()
            .unwrap()
            .dyn_into()
            .unwrap();

        let _ = root.append_child(&badge);
        let _ = root.append_child(&meter_wrap);
        let _ = root.append_child(&canvas);

        let mut closures = Vec::new();
        bind_scrub_pointer_events(&canvas, state, &mut closures);

        Self {
            track_id,
            channel_index,
            root,
            canvas,
            ctx,
            meter_bar,
            cache_canvas,
            cache_ctx,
            spec_tmp_canvas,
            spec_tmp_ctx,
            cache_key: String::new(),
            accent_color: accent_color.to_string(),
            fill_color: format!("{accent_color}2e"),
            peaks_scratch: Vec::new(),
            rgba_scratch: Vec::new(),
            _closures: closures,
        }
    }

    pub fn render(
        &mut self,
        dsp: &mut DspEngine,
        view_mode: TrackViewMode,
        dirty_gen: u64,
        viewport: Viewport,
        transport_active: bool,
        dpr: f64,
    ) {
        let rect = self.canvas.get_bounding_client_rect();
        let css_w = rect.width().floor().max(1.0);
        let css_h = rect.height().floor().max(1.0);
        let dev_w = (css_w * dpr).floor().max(1.0) as u32;
        let dev_h = (css_h * dpr).floor().max(1.0) as u32;

        if self.canvas.width() != dev_w || self.canvas.height() != dev_h {
            self.canvas.set_width(dev_w);
            self.canvas.set_height(dev_h);
            self.cache_canvas.set_width(dev_w);
            self.cache_canvas.set_height(dev_h);
            self.cache_key.clear();
        }

        let sr_f = viewport.sample_rate as f64;
        let start_sample = (viewport.scroll_start_sec * sr_f).round() as i64;
        let visible_sec = css_w / viewport.pixels_per_sec;
        let end_sample = ((viewport.scroll_start_sec + visible_sec) * sr_f)
            .round()
            .max((start_sample + 1) as f64) as i64;

        let track_len = dsp.get_track_length(self.track_id);
        let offset_ms = dsp.get_track_latency_offset_ms(self.track_id);

        let key = format!(
            "{}|{}x{}|{}:{}|{}|{}",
            view_mode.as_key(),
            dev_w,
            dev_h,
            start_sample,
            end_sample,
            track_len,
            dirty_gen
        );

        if key != self.cache_key {
            self.cache_key = key;
            self.render_backing_cache(
                dsp,
                view_mode,
                viewport,
                css_w,
                css_h,
                dev_w,
                dev_h,
                dpr,
                start_sample,
                end_sample,
                track_len,
                offset_ms,
            );
        }

        let _ = self.ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        let _ = self
            .ctx
            .draw_image_with_html_canvas_element(&self.cache_canvas, 0.0, 0.0);

        // 60fps playhead overlay
        let playhead_x = (viewport.playhead_sec - viewport.scroll_start_sec) * viewport.pixels_per_sec;
        if playhead_x >= -1.0 && playhead_x <= css_w + 1.0 {
            self.ctx.save();
            let _ = self.ctx.scale(dpr, dpr);
            self.ctx.set_stroke_style_str("#90caf9");
            self.ctx.set_line_width(1.5);
            self.ctx.begin_path();
            self.ctx.move_to(playhead_x, 0.0);
            self.ctx.line_to(playhead_x, css_h);
            self.ctx.stroke();
            self.ctx.restore();
        }

        // Live per-channel L/R level meter
        if transport_active && track_len > 0 && dsp.is_track_audible(self.track_id) {
            let playhead_sample = (viewport.playhead_sec * sr_f).round() as i64;
            let (_, peak) =
                dsp.get_channel_meter(self.track_id, self.channel_index, playhead_sample, 1024);
            let pct = (peak.clamp(0.0, 1.0) * 100.0).round() as u32;
            let _ = self.meter_bar.style().set_property("width", &format!("{pct}%"));
        } else {
            let _ = self.meter_bar.style().set_property("width", "0%");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_backing_cache(
        &mut self,
        dsp: &mut DspEngine,
        view_mode: TrackViewMode,
        viewport: Viewport,
        css_w: f64,
        css_h: f64,
        dev_w: u32,
        dev_h: u32,
        dpr: f64,
        start_sample: i64,
        end_sample: i64,
        track_len: usize,
        offset_ms: f32,
    ) {
        let c = &self.cache_ctx;
        let _ = c.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

        if view_mode == TrackViewMode::Spectrogram {
            let spec_w = (css_w as usize).clamp(1, 1200);
            let spec_h = (css_h as usize).clamp(1, 180);
            dsp.fill_spectrogram_rgba(
                self.track_id,
                self.channel_index,
                start_sample,
                end_sample,
                spec_w,
                spec_h,
                1024,
                -88.0,
                0.0,
                &mut self.rgba_scratch,
            );

            self.spec_tmp_canvas.set_width(spec_w as u32);
            self.spec_tmp_canvas.set_height(spec_h as u32);
            if let Ok(img) = ImageData::new_with_u8_clamped_array_and_sh(
                Clamped(&self.rgba_scratch),
                spec_w as u32,
                spec_h as u32,
            ) {
                let _ = self.spec_tmp_ctx.put_image_data(&img, 0.0, 0.0);
                let _ = c.draw_image_with_html_canvas_element_and_dw_and_dh(
                    &self.spec_tmp_canvas,
                    0.0,
                    0.0,
                    dev_w as f64,
                    dev_h as f64,
                );
            }

            c.save();
            let _ = c.scale(dpr, dpr);
            draw_grid_lines(c, viewport, css_w, css_h, "rgba(255, 255, 255, 0.06)");
            draw_clip_bounds(c, viewport, css_w, css_h, track_len, offset_ms);
            c.set_fill_style_str("rgba(255, 255, 255, 0.6)");
            c.set_font("10px 'Roboto Mono', monospace");
            c.set_text_align("right");
            let _ = c.fill_text("12kHz", css_w - 6.0, 13.0);
            let _ = c.fill_text("2.5kHz", css_w - 6.0, (css_h * 0.52).round());
            let _ = c.fill_text("200Hz", css_w - 6.0, css_h - 5.0);
            c.restore();
            return;
        }

        c.save();
        let _ = c.scale(dpr, dpr);
        c.set_fill_style_str("#141414");
        c.fill_rect(0.0, 0.0, css_w, css_h);

        draw_grid_lines(c, viewport, css_w, css_h, "rgba(255, 255, 255, 0.06)");

        let mid_y = css_h * 0.5;
        c.set_stroke_style_str("rgba(255, 255, 255, 0.14)");
        c.set_line_width(1.0);
        c.begin_path();
        c.move_to(0.0, mid_y);
        c.line_to(css_w, mid_y);
        c.stroke();

        if track_len > 0 {
            let buckets = (css_w as usize).max(1);
            dsp.fill_waveform_peaks(
                self.track_id,
                self.channel_index,
                start_sample,
                end_sample,
                buckets,
                &mut self.peaks_scratch,
            );

            let half_amp = css_h * 0.44;

            // Soft waveform envelope fill
            c.set_fill_style_str(&self.fill_color);
            c.begin_path();
            for x in 0..buckets {
                let mx = self.peaks_scratch[x * 2 + 1].clamp(-1.0, 1.0) as f64;
                let y_top = mid_y - mx * half_amp;
                if x == 0 {
                    c.move_to(0.0, y_top);
                } else {
                    c.line_to(x as f64, y_top);
                }
            }
            for x in (0..buckets).rev() {
                let mn = self.peaks_scratch[x * 2].clamp(-1.0, 1.0) as f64;
                let y_bot = mid_y - mn * half_amp;
                c.line_to(x as f64, y_bot);
            }
            c.close_path();
            c.fill();

            // Crisp vertical transient peak lines
            c.set_stroke_style_str(&self.accent_color);
            c.set_line_width(1.0);
            c.begin_path();
            for x in 0..buckets {
                let mn = self.peaks_scratch[x * 2].clamp(-1.0, 1.0) as f64;
                let mx = self.peaks_scratch[x * 2 + 1].clamp(-1.0, 1.0) as f64;
                if mx - mn < 0.002 && mx.abs() < 0.002 {
                    continue;
                }
                let y_top = mid_y - mx * half_amp;
                let y_bot = (mid_y - mn * half_amp).max(y_top + 0.8);
                let px = (x as f64) + 0.5;
                c.move_to(px, y_top);
                c.line_to(px, y_bot);
            }
            c.stroke();

            draw_clip_bounds(c, viewport, css_w, css_h, track_len, offset_ms);
        }

        c.restore();
    }
}

fn draw_grid_lines(
    c: &CanvasRenderingContext2d,
    viewport: Viewport,
    css_w: f64,
    css_h: f64,
    color: &str,
) {
    let (major_sec, minor_sec) = compute_grid_steps(viewport.pixels_per_sec);
    let first_tick = (viewport.scroll_start_sec / minor_sec).floor() * minor_sec;
    let end_sec = viewport.scroll_start_sec + css_w / viewport.pixels_per_sec;

    c.set_stroke_style_str(color);
    c.set_line_width(1.0);
    c.begin_path();
    let mut t = first_tick;
    while t <= end_sec + minor_sec {
        if t >= 0.0 {
            let is_major = ((t / major_sec).round() * major_sec - t).abs() < 1.0e-4;
            if is_major {
                let x = ((t - viewport.scroll_start_sec) * viewport.pixels_per_sec).round() + 0.5;
                c.move_to(x, 0.0);
                c.line_to(x, css_h);
            }
        }
        t += minor_sec;
    }
    c.stroke();
}

fn draw_clip_bounds(
    c: &CanvasRenderingContext2d,
    viewport: Viewport,
    css_w: f64,
    css_h: f64,
    track_len: usize,
    offset_ms: f32,
) {
    if track_len == 0 {
        return;
    }
    let clip_start_sec = (offset_ms as f64) / 1000.0;
    let clip_end_sec = clip_start_sec + (track_len as f64) / (viewport.sample_rate as f64);

    let start_x = (clip_start_sec - viewport.scroll_start_sec) * viewport.pixels_per_sec;
    let end_x = (clip_end_sec - viewport.scroll_start_sec) * viewport.pixels_per_sec;

    if offset_ms.abs() >= 0.5 && start_x >= 0.0 && start_x <= css_w {
        c.set_stroke_style_str("rgba(251, 191, 36, 0.65)");
        let dash = js_sys::Array::of2(&JsValue::from_f64(3.0), &JsValue::from_f64(3.0));
        let _ = c.set_line_dash(&dash);
        c.begin_path();
        c.move_to(start_x, 0.0);
        c.line_to(start_x, css_h);
        c.stroke();
        let _ = c.set_line_dash(&js_sys::Array::new());
    }

    if end_x >= 0.0 && end_x <= css_w {
        c.set_stroke_style_str("rgba(148, 163, 184, 0.25)");
        c.begin_path();
        c.move_to(end_x, 0.0);
        c.line_to(end_x, css_h);
        c.stroke();
    }
}

pub struct TrackRowView {
    pub track_id: u32,
    pub root: HtmlDivElement,
    mute_btn: HtmlButtonElement,
    solo_btn: HtmlButtonElement,
    wave_btn: HtmlButtonElement,
    spec_btn: HtmlButtonElement,
    channel_components: Vec<ChannelCanvasComponent>,
    _event_closures: Vec<Closure<dyn FnMut(web_sys::Event)>>,
}

impl TrackRowView {
    pub fn new(
        doc: &Document,
        state: &Rc<RefCell<StudioState>>,
        meta: &TrackUiMeta,
        initial_gain: f32,
        initial_offset_ms: f32,
    ) -> Self {
        let track_id = meta.id;
        let root: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        root.set_class_name("track-row");

        let controls: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        controls.set_class_name("track-controls");

        let top_line: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        top_line.set_class_name("track-top-line");

        let color_bar: HtmlSpanElement = doc.create_element("span").unwrap().dyn_into().unwrap();
        color_bar.set_class_name("track-color-bar");
        let _ = color_bar.style().set_property("background", meta.color);

        let name_input: HtmlInputElement =
            doc.create_element("input").unwrap().dyn_into().unwrap();
        name_input.set_type("text");
        name_input.set_class_name("track-name-input");
        name_input.set_value(&meta.name);

        let ch_pill: HtmlSpanElement = doc.create_element("span").unwrap().dyn_into().unwrap();
        ch_pill.set_class_name("track-ch-pill");
        ch_pill.set_text_content(Some(if meta.channels == 2 { "STEREO" } else { "MONO" }));

        let del_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        del_btn.set_type("button");
        del_btn.set_class_name("track-delete-btn");
        del_btn.set_title("Delete Track");
        del_btn.set_inner_html(r#"<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM8 9h8v10H8V9zm7.5-5l-1-1h-5l-1 1H5v2h14V4h-3.5z"/></svg>"#);

        let _ = top_line.append_child(&color_bar);
        let _ = top_line.append_child(&name_input);
        let _ = top_line.append_child(&ch_pill);
        let _ = top_line.append_child(&del_btn);

        let btn_row: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        btn_row.set_class_name("track-btn-row");

        let ms_group: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        ms_group.set_class_name("ms-group");

        let mute_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        mute_btn.set_type("button");
        mute_btn.set_class_name("ms-btn");
        mute_btn.set_text_content(Some("M"));
        mute_btn.set_title("Mute Track");

        let solo_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        solo_btn.set_type("button");
        solo_btn.set_class_name("ms-btn");
        solo_btn.set_text_content(Some("S"));
        solo_btn.set_title("Solo Track");

        let _ = ms_group.append_child(&mute_btn);
        let _ = ms_group.append_child(&solo_btn);

        let view_group: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        view_group.set_class_name("view-toggle-group");

        let wave_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        wave_btn.set_type("button");
        wave_btn.set_class_name("view-btn active");
        wave_btn.set_text_content(Some("Waveform"));

        let spec_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        spec_btn.set_type("button");
        spec_btn.set_class_name("view-btn");
        spec_btn.set_text_content(Some("Spectrogram"));

        let _ = view_group.append_child(&wave_btn);
        let _ = view_group.append_child(&spec_btn);
        let _ = btn_row.append_child(&ms_group);
        let _ = btn_row.append_child(&view_group);

        let param_grid: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        param_grid.set_class_name("track-param-grid");

        let vol_row: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        vol_row.set_class_name("param-row");
        let vol_lbl: HtmlSpanElement = doc.create_element("span").unwrap().dyn_into().unwrap();
        vol_lbl.set_class_name("param-label");
        vol_lbl.set_text_content(Some("Volume"));

        let gain_slider: HtmlInputElement =
            doc.create_element("input").unwrap().dyn_into().unwrap();
        gain_slider.set_type("range");
        gain_slider.set_class_name("param-slider");
        gain_slider.set_min("0");
        gain_slider.set_max("200");
        gain_slider.set_step("1");
        let init_pct = (initial_gain * 100.0).round() as i32;
        gain_slider.set_value(&init_pct.to_string());

        let gain_readout: HtmlSpanElement =
            doc.create_element("span").unwrap().dyn_into().unwrap();
        gain_readout.set_class_name("param-readout");
        gain_readout.set_text_content(Some(&format!("{init_pct}%")));

        let _ = vol_row.append_child(&vol_lbl);
        let _ = vol_row.append_child(&gain_slider);
        let _ = vol_row.append_child(&gain_readout);

        let lat_row: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        lat_row.set_class_name("param-row");
        lat_row.set_title(
            "Latency Offset (ms): negative shifts recorded audio earlier; positive delays later",
        );
        let lat_lbl: HtmlSpanElement = doc.create_element("span").unwrap().dyn_into().unwrap();
        lat_lbl.set_class_name("param-label");
        lat_lbl.set_text_content(Some("Offset ms"));

        let offset_slider: HtmlInputElement =
            doc.create_element("input").unwrap().dyn_into().unwrap();
        offset_slider.set_type("range");
        offset_slider.set_class_name("param-slider");
        offset_slider.set_min("-250");
        offset_slider.set_max("250");
        offset_slider.set_step("1");
        let init_off = initial_offset_ms.round() as i32;
        offset_slider.set_value(&init_off.clamp(-250, 250).to_string());

        let offset_input: HtmlInputElement =
            doc.create_element("input").unwrap().dyn_into().unwrap();
        offset_input.set_type("number");
        offset_input.set_class_name("param-num-input");
        offset_input.set_min("-2000");
        offset_input.set_max("2000");
        offset_input.set_step("1");
        offset_input.set_value(&init_off.to_string());

        let _ = lat_row.append_child(&lat_lbl);
        let _ = lat_row.append_child(&offset_slider);
        let _ = lat_row.append_child(&offset_input);

        let _ = param_grid.append_child(&vol_row);
        let _ = param_grid.append_child(&lat_row);

        let _ = controls.append_child(&top_line);
        let _ = controls.append_child(&btn_row);
        let _ = controls.append_child(&param_grid);

        // Separate per-channel <canvas> components stacked vertically inside the track row
        let stack: HtmlDivElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        stack.set_class_name(if meta.channels == 2 {
            "track-channels-stack is-stereo"
        } else {
            "track-channels-stack is-mono"
        });

        let mut channel_components = Vec::new();
        if meta.channels == 2 {
            let left_comp = ChannelCanvasComponent::new(
                doc,
                state,
                track_id,
                0,
                "L · Left",
                "ch-left",
                "#90caf9",
            );
            let right_comp = ChannelCanvasComponent::new(
                doc,
                state,
                track_id,
                1,
                "R · Right",
                "ch-right",
                "#ce93d8",
            );
            let _ = stack.append_child(&left_comp.root);
            let _ = stack.append_child(&right_comp.root);
            channel_components.push(left_comp);
            channel_components.push(right_comp);
        } else {
            let mono_comp = ChannelCanvasComponent::new(
                doc,
                state,
                track_id,
                0,
                "MONO",
                "ch-mono",
                meta.color,
            );
            let _ = stack.append_child(&mono_comp.root);
            channel_components.push(mono_comp);
        }

        let _ = root.append_child(&controls);
        let _ = root.append_child(&stack);

        // Wire track control callbacks
        let mut closures: Vec<Closure<dyn FnMut(web_sys::Event)>> = Vec::new();

        {
            let st_c = Rc::clone(state);
            let inp_c = name_input.clone();
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let v = inp_c.value();
                let trimmed = v.trim();
                let final_name = if trimmed.is_empty() {
                    format!("Track {track_id}")
                } else {
                    trimmed.to_string()
                };
                inp_c.set_value(&final_name);
                let mut st = st_c.borrow_mut();
                st.dsp.set_track_name(track_id, &final_name);
                if let Some(m) = st.tracks_meta.get_mut(&track_id) {
                    m.name = final_name;
                }
            });
            let _ = name_input.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let mut st = st_c.borrow_mut();
                let next = !st.dsp.get_track_muted(track_id);
                st.dsp.set_track_muted(track_id, next);
                refresh_live_gains(&st);
                st.ui_dirty = true;
            });
            let _ = mute_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let mut st = st_c.borrow_mut();
                let next = !st.dsp.get_track_solo(track_id);
                st.dsp.set_track_solo(track_id, next);
                if next && st.dsp.get_track_muted(track_id) {
                    st.dsp.set_track_muted(track_id, false);
                }
                refresh_live_gains(&st);
                st.ui_dirty = true;
            });
            let _ = solo_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let mut st = st_c.borrow_mut();
                if let Some(m) = st.tracks_meta.get_mut(&track_id) {
                    m.view_mode = TrackViewMode::Waveform;
                    m.dirty_generation = m.dirty_generation.wrapping_add(1);
                }
                st.ui_dirty = true;
            });
            let _ = wave_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let mut st = st_c.borrow_mut();
                if let Some(m) = st.tracks_meta.get_mut(&track_id) {
                    m.view_mode = TrackViewMode::Spectrogram;
                    m.dirty_generation = m.dirty_generation.wrapping_add(1);
                }
                st.ui_dirty = true;
            });
            let _ = spec_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let sl_c = gain_slider.clone();
            let ro_c = gain_readout.clone();
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let pct = sl_c.value().parse::<f32>().unwrap_or(100.0);
                ro_c.set_text_content(Some(&format!("{}%", pct.round() as i32)));
                let mut st = st_c.borrow_mut();
                st.dsp.set_track_gain(track_id, pct / 100.0);
                refresh_live_gains(&st);
                st.bump_track_dirty(track_id);
            });
            let _ = gain_slider.add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let sl_c = offset_slider.clone();
            let num_c = offset_input.clone();
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let ms = sl_c.value().parse::<f32>().unwrap_or(0.0);
                num_c.set_value(&format!("{}", ms.round() as i32));
                let mut st = st_c.borrow_mut();
                st.dsp.set_track_latency_offset_ms(track_id, ms);
                reschedule_all_playing(&mut st);
                st.bump_track_dirty(track_id);
            });
            let _ =
                offset_slider.add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let sl_c = offset_slider.clone();
            let num_c = offset_input.clone();
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let ms = num_c
                    .value()
                    .parse::<f32>()
                    .unwrap_or(0.0)
                    .clamp(-2000.0, 2000.0);
                num_c.set_value(&format!("{}", ms.round() as i32));
                sl_c.set_value(&format!("{}", (ms.round() as i32).clamp(-250, 250)));
                let mut st = st_c.borrow_mut();
                st.dsp.set_track_latency_offset_ms(track_id, ms);
                reschedule_all_playing(&mut st);
                st.bump_track_dirty(track_id);
            });
            let _ =
                offset_input.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        {
            let st_c = Rc::clone(state);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let mut st = st_c.borrow_mut();
                if st.active_record_track_id == Some(track_id) {
                    crate::audio::show_toast(
                        "Stop recording before deleting the active recording track.",
                        true,
                    );
                    return;
                }
                if let Some(active) = st.active_playback.remove(&track_id) {
                    let _ = web_sys::AudioScheduledSourceNode::stop(&active.source);
                    let _ = active.source.disconnect();
                    let _ = active.gain_node.disconnect();
                }
                st.dsp.remove_track(track_id);
                st.tracks_meta.remove(&track_id);
                st.audio_buffers.remove(&track_id);
                refresh_live_gains(&st);
                st.ui_dirty = true;
            });
            let _ = del_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            closures.push(cb);
        }

        Self {
            track_id,
            root,
            mute_btn,
            solo_btn,
            wave_btn,
            spec_btn,
            channel_components,
            _event_closures: closures,
        }
    }

    pub fn sync_controls(&self, dsp: &DspEngine, view_mode: TrackViewMode) {
        let muted = dsp.get_track_muted(self.track_id);
        let solo = dsp.get_track_solo(self.track_id);
        let audible = dsp.is_track_audible(self.track_id);

        let _ = self.mute_btn.class_list().toggle_with_force("mute-active", muted);
        let _ = self.solo_btn.class_list().toggle_with_force("solo-active", solo);
        let _ = self.root.class_list().toggle_with_force("is-silenced", !audible);
        let _ = self
            .wave_btn
            .class_list()
            .toggle_with_force("active", view_mode == TrackViewMode::Waveform);
        let _ = self
            .spec_btn
            .class_list()
            .toggle_with_force("active", view_mode == TrackViewMode::Spectrogram);
    }

    pub fn render_canvases(
        &mut self,
        dsp: &mut DspEngine,
        meta: &TrackUiMeta,
        viewport: Viewport,
        transport_active: bool,
        dpr: f64,
    ) {
        for comp in &mut self.channel_components {
            comp.render(
                dsp,
                meta.view_mode,
                meta.dirty_generation,
                viewport,
                transport_active,
                dpr,
            );
        }
    }
}

pub struct RulerView {
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    _closures: Vec<Closure<dyn FnMut(PointerEvent)>>,
}

impl RulerView {
    pub fn new(canvas: HtmlCanvasElement, state: &Rc<RefCell<StudioState>>) -> Self {
        let ctx: CanvasRenderingContext2d = canvas
            .get_context("2d")
            .unwrap()
            .unwrap()
            .dyn_into()
            .unwrap();
        let mut closures = Vec::new();
        bind_scrub_pointer_events(&canvas, state, &mut closures);
        Self {
            canvas,
            ctx,
            _closures: closures,
        }
    }

    pub fn render(&self, viewport: Viewport, dpr: f64) {
        let rect = self.canvas.get_bounding_client_rect();
        let css_w = rect.width().floor().max(1.0);
        let css_h = rect.height().floor().max(1.0);
        let dev_w = (css_w * dpr).floor().max(1.0) as u32;
        let dev_h = (css_h * dpr).floor().max(1.0) as u32;

        if self.canvas.width() != dev_w || self.canvas.height() != dev_h {
            self.canvas.set_width(dev_w);
            self.canvas.set_height(dev_h);
        }

        let c = &self.ctx;
        let _ = c.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
        c.set_fill_style_str("#1b1b1b");
        c.fill_rect(0.0, 0.0, css_w, css_h);

        let (major_sec, minor_sec) = compute_grid_steps(viewport.pixels_per_sec);
        let first_tick = (viewport.scroll_start_sec / minor_sec).floor() * minor_sec;
        let end_sec = viewport.scroll_start_sec + css_w / viewport.pixels_per_sec;

        c.set_font("11px 'Roboto Mono', monospace");
        c.set_text_baseline("top");

        let mut t = first_tick;
        while t <= end_sec + minor_sec {
            if t >= -1.0e-6 {
                let safe_t = t.max(0.0);
                let x =
                    ((safe_t - viewport.scroll_start_sec) * viewport.pixels_per_sec).round() + 0.5;
                let is_major = ((safe_t / major_sec).round() * major_sec - safe_t).abs() < 1.0e-4;

                c.set_stroke_style_str(if is_major {
                    "rgba(255, 255, 255, 0.32)"
                } else {
                    "rgba(255, 255, 255, 0.10)"
                });
                c.begin_path();
                c.move_to(x, if is_major { 14.0 } else { 24.0 });
                c.line_to(x, css_h);
                c.stroke();

                if is_major {
                    c.set_fill_style_str("rgba(255, 255, 255, 0.70)");
                    let _ = c.fill_text(&format_ruler_time(safe_t, major_sec), x + 4.0, 4.0);
                }
            }
            t += minor_sec;
        }

        let playhead_x = (viewport.playhead_sec - viewport.scroll_start_sec) * viewport.pixels_per_sec;
        if playhead_x >= -8.0 && playhead_x <= css_w + 8.0 {
            c.set_fill_style_str("#90caf9");
            c.begin_path();
            c.move_to(playhead_x - 6.0, 0.0);
            c.line_to(playhead_x + 6.0, 0.0);
            c.line_to(playhead_x + 6.0, 8.0);
            c.line_to(playhead_x, 14.0);
            c.line_to(playhead_x - 6.0, 8.0);
            c.close_path();
            c.fill();

            c.set_stroke_style_str("#90caf9");
            c.set_line_width(1.5);
            c.begin_path();
            c.move_to(playhead_x, 14.0);
            c.line_to(playhead_x, css_h);
            c.stroke();
        }
    }
}
