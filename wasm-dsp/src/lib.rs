use std::f32::consts::PI;

const LVL0_SHIFT: usize = 8; // 256 samples per L0 peak block
const LVL0_SIZE: usize = 1 << LVL0_SHIFT;
const LVL1_SHIFT: usize = 12; // 4096 samples per L1 peak block (16 L0 blocks)
const LVL1_SIZE: usize = 1 << LVL1_SHIFT;
const LVL1_PER_LVL0: usize = LVL1_SIZE / LVL0_SIZE;

/// Multi-resolution single-channel PCM buffer with an O(1) min/max mipmap pyramid
/// for lock-free, 60fps waveform rendering at any zoom level.
#[derive(Clone, Default)]
struct ChannelBuffer {
    samples: Vec<f32>,
    lvl0_min: Vec<f32>,
    lvl0_max: Vec<f32>,
    lvl1_min: Vec<f32>,
    lvl1_max: Vec<f32>,
}

impl ChannelBuffer {
    fn new() -> Self {
        Self::default()
    }

    fn with_silence(num_samples: usize) -> Self {
        if num_samples == 0 {
            return Self::new();
        }
        let samples = vec![0.0; num_samples];
        let n0 = num_samples.div_ceil(LVL0_SIZE);
        let n1 = num_samples.div_ceil(LVL1_SIZE);
        Self {
            samples,
            lvl0_min: vec![0.0; n0],
            lvl0_max: vec![0.0; n0],
            lvl1_min: vec![0.0; n1],
            lvl1_max: vec![0.0; n1],
        }
    }

    fn from_slice(data: &[f32]) -> Self {
        let mut buf = Self {
            samples: Vec::with_capacity(data.len()),
            ..Self::default()
        };
        buf.append(data);
        buf
    }

    #[inline]
    fn len(&self) -> usize {
        self.samples.len()
    }

    fn append(&mut self, chunk: &[f32]) {
        if chunk.is_empty() {
            return;
        }
        let old_len = self.samples.len();
        self.samples.extend_from_slice(chunk);
        let new_len = self.samples.len();

        let start_b0 = old_len >> LVL0_SHIFT;
        let end_b0 = new_len.div_ceil(LVL0_SIZE);
        if self.lvl0_min.len() < end_b0 {
            self.lvl0_min.resize(end_b0, 0.0);
            self.lvl0_max.resize(end_b0, 0.0);
        }

        for b0 in start_b0..end_b0 {
            let s0 = b0 << LVL0_SHIFT;
            let s1 = (s0 + LVL0_SIZE).min(new_len);
            let slice = &self.samples[s0..s1];
            let mut mn = slice[0];
            let mut mx = slice[0];
            for &v in &slice[1..] {
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            self.lvl0_min[b0] = mn;
            self.lvl0_max[b0] = mx;
        }

        let start_b1 = old_len >> LVL1_SHIFT;
        let end_b1 = new_len.div_ceil(LVL1_SIZE);
        if self.lvl1_min.len() < end_b1 {
            self.lvl1_min.resize(end_b1, 0.0);
            self.lvl1_max.resize(end_b1, 0.0);
        }

        for b1 in start_b1..end_b1 {
            let l0_start = b1 * LVL1_PER_LVL0;
            let l0_end = (l0_start + LVL1_PER_LVL0).min(self.lvl0_min.len());
            let mut mn = self.lvl0_min[l0_start];
            let mut mx = self.lvl0_max[l0_start];
            for idx in (l0_start + 1)..l0_end {
                if self.lvl0_min[idx] < mn {
                    mn = self.lvl0_min[idx];
                }
                if self.lvl0_max[idx] > mx {
                    mx = self.lvl0_max[idx];
                }
            }
            self.lvl1_min[b1] = mn;
            self.lvl1_max[b1] = mx;
        }
    }

    /// Computes exact `(min, max)` across `[start, end)` within `self.samples`.
    fn range_min_max(&self, start: usize, end: usize) -> (f32, f32) {
        let len = self.samples.len();
        let s = start.min(len);
        let e = end.min(len);
        if s >= e {
            return (0.0, 0.0);
        }

        let span = e - s;
        if span < LVL0_SIZE * 2 {
            let slice = &self.samples[s..e];
            let mut mn = slice[0];
            let mut mx = slice[0];
            for &v in &slice[1..] {
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            return (mn, mx);
        }

        let mut mn = f32::INFINITY;
        let mut mx = f32::NEG_INFINITY;

        if span >= LVL1_SIZE * 2 {
            let first_b1 = s.div_ceil(LVL1_SIZE);
            let last_b1 = e >> LVL1_SHIFT;
            if first_b1 < last_b1 {
                let head_end = first_b1 << LVL1_SHIFT;
                if s < head_end {
                    let (h_mn, h_mx) = self.range_min_max_lvl0(s, head_end);
                    mn = mn.min(h_mn);
                    mx = mx.max(h_mx);
                }
                for b1 in first_b1..last_b1 {
                    if self.lvl1_min[b1] < mn {
                        mn = self.lvl1_min[b1];
                    }
                    if self.lvl1_max[b1] > mx {
                        mx = self.lvl1_max[b1];
                    }
                }
                let tail_start = last_b1 << LVL1_SHIFT;
                if tail_start < e {
                    let (t_mn, t_mx) = self.range_min_max_lvl0(tail_start, e);
                    mn = mn.min(t_mn);
                    mx = mx.max(t_mx);
                }
                return (mn, mx);
            }
        }

        self.range_min_max_lvl0(s, e)
    }

    fn range_min_max_lvl0(&self, s: usize, e: usize) -> (f32, f32) {
        if s >= e {
            return (0.0, 0.0);
        }
        let first_b0 = s.div_ceil(LVL0_SIZE);
        let last_b0 = e >> LVL0_SHIFT;
        if first_b0 >= last_b0 {
            let slice = &self.samples[s..e];
            let mut mn = slice[0];
            let mut mx = slice[0];
            for &v in &slice[1..] {
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            return (mn, mx);
        }

        let mut mn = f32::INFINITY;
        let mut mx = f32::NEG_INFINITY;

        let head_end = first_b0 << LVL0_SHIFT;
        for &v in &self.samples[s..head_end] {
            if v < mn {
                mn = v;
            }
            if v > mx {
                mx = v;
            }
        }
        for b0 in first_b0..last_b0 {
            if self.lvl0_min[b0] < mn {
                mn = self.lvl0_min[b0];
            }
            if self.lvl0_max[b0] > mx {
                mx = self.lvl0_max[b0];
            }
        }
        let tail_start = last_b0 << LVL0_SHIFT;
        for &v in &self.samples[tail_start..e] {
            if v < mn {
                mn = v;
            }
            if v > mx {
                mx = v;
            }
        }
        (mn, mx)
    }
}

#[derive(Clone)]
struct Track {
    id: u32,
    name: String,
    channels: u8,
    left: ChannelBuffer,
    right: ChannelBuffer,
    gain: f32,
    muted: bool,
    solo: bool,
    latency_offset_ms: f32,
}

impl Track {
    #[inline]
    fn len(&self) -> usize {
        self.left.len()
    }

    #[inline]
    fn offset_samples(&self, sample_rate: u32) -> i64 {
        ((self.latency_offset_ms as f64 / 1000.0) * sample_rate as f64).round() as i64
    }

    #[inline]
    fn timeline_end_sample(&self, sample_rate: u32) -> usize {
        let len = self.len();
        if len == 0 {
            return 0;
        }
        (len as i64 + self.offset_samples(sample_rate)).max(0) as usize
    }

    #[inline]
    fn channel_buffer(&self, channel: usize) -> Option<&ChannelBuffer> {
        match channel {
            0 => Some(&self.left),
            1 if self.channels >= 2 => Some(&self.right),
            _ => None,
        }
    }
}

/// Precomputed in-place Radix-2 Cooley-Tukey FFT plan with Hann window and zero-alloc scratch buffers.
struct FftPlan {
    size: usize,
    bit_rev: Vec<usize>,
    hann: Vec<f32>,
    twiddle_re: Vec<f32>,
    twiddle_im: Vec<f32>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
    mag_db: Vec<f32>,
}

impl FftPlan {
    fn new(raw_size: usize) -> Self {
        let size = raw_size.next_power_of_two().clamp(128, 4096);
        let bits = size.trailing_zeros() as usize;

        let mut bit_rev = vec![0usize; size];
        for (i, slot) in bit_rev.iter_mut().enumerate() {
            *slot = i.reverse_bits() >> (usize::BITS as usize - bits);
        }

        let denom = (size - 1).max(1) as f32;
        let hann: Vec<f32> = (0..size)
            .map(|n| 0.5 * (1.0 - (2.0 * PI * n as f32 / denom).cos()))
            .collect();

        let half = size / 2;
        let mut twiddle_re = Vec::with_capacity(half);
        let mut twiddle_im = Vec::with_capacity(half);
        for k in 0..half {
            let angle = -2.0 * PI * (k as f32) / (size as f32);
            twiddle_re.push(angle.cos());
            twiddle_im.push(angle.sin());
        }

        Self {
            size,
            bit_rev,
            hann,
            twiddle_re,
            twiddle_im,
            work_re: vec![0.0; size],
            work_im: vec![0.0; size],
            mag_db: vec![-120.0; half + 1],
        }
    }

    fn compute_window_db(&mut self, samples: &[f32], window_start: i64) {
        let n = self.size;
        let buf_len = samples.len() as i64;

        for i in 0..n {
            let src_idx = window_start + i as i64;
            let sample = if src_idx >= 0 && src_idx < buf_len {
                samples[src_idx as usize]
            } else {
                0.0
            };
            let dst = self.bit_rev[i];
            self.work_re[dst] = sample * self.hann[i];
            self.work_im[dst] = 0.0;
        }

        let mut stage_len = 2;
        while stage_len <= n {
            let half = stage_len >> 1;
            let step = n / stage_len;
            let mut base = 0;
            while base < n {
                for j in 0..half {
                    let tw_idx = j * step;
                    let wr = self.twiddle_re[tw_idx];
                    let wi = self.twiddle_im[tw_idx];

                    let even_idx = base + j;
                    let odd_idx = even_idx + half;

                    let ur = self.work_re[even_idx];
                    let ui = self.work_im[even_idx];
                    let or = self.work_re[odd_idx];
                    let oi = self.work_im[odd_idx];

                    let vr = or * wr - oi * wi;
                    let vi = or * wi + oi * wr;

                    self.work_re[even_idx] = ur + vr;
                    self.work_im[even_idx] = ui + vi;
                    self.work_re[odd_idx] = ur - vr;
                    self.work_im[odd_idx] = ui - vi;
                }
                base += stage_len;
            }
            stage_len <<= 1;
        }

        let norm = 4.0 / (n as f32);
        let num_bins = (n >> 1) + 1;
        for k in 0..num_bins {
            let re = self.work_re[k];
            let im = self.work_im[k];
            let mag = (re * re + im * im).sqrt() * norm;
            self.mag_db[k] = 20.0 * mag.max(1.0e-6).log10();
        }
    }
}

fn build_spectrogram_lut() -> [[u8; 4]; 256] {
    const STOPS: [(f32, [f32; 3]); 6] = [
        (0.00, [10.0, 12.0, 22.0]),
        (0.20, [38.0, 16.0, 78.0]),
        (0.42, [118.0, 24.0, 108.0]),
        (0.64, [202.0, 54.0, 72.0]),
        (0.84, [248.0, 142.0, 32.0]),
        (1.00, [252.0, 250.0, 196.0]),
    ];

    let mut lut = [[0u8; 4]; 256];
    for (i, entry) in lut.iter_mut().enumerate() {
        let t = (i as f32) / 255.0;
        let mut seg = 0;
        while seg + 1 < STOPS.len() - 1 && t > STOPS[seg + 1].0 {
            seg += 1;
        }
        let (t0, c0) = STOPS[seg];
        let (t1, c1) = STOPS[seg + 1];
        let local = ((t - t0) / (t1 - t0).max(1.0e-6)).clamp(0.0, 1.0);
        entry[0] = (c0[0] + (c1[0] - c0[0]) * local).round() as u8;
        entry[1] = (c0[1] + (c1[1] - c0[1]) * local).round() as u8;
        entry[2] = (c0[2] + (c1[2] - c0[2]) * local).round() as u8;
        entry[3] = 255;
    }
    lut
}

/// Smooth C1-continuous knee soft-clipper above 0.9 amplitude, strictly bounded in [-1.0, 1.0].
#[inline]
pub fn soft_clip_sample(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let abs_x = x.abs();
    if abs_x <= 0.9 {
        x
    } else {
        let excess = (abs_x - 0.9) * 10.0;
        x.signum() * (0.9 + 0.1 * excess.tanh()).min(1.0)
    }
}

/// Encodes interleaved stereo `[-1.0, 1.0]` samples into a 16-bit PCM RIFF WAVE byte vector.
pub fn encode_wav_stereo_16bit(interleaved_stereo: &[f32], sample_rate: u32) -> Vec<u8> {
    let num_frames = interleaved_stereo.len() / 2;
    let num_channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = num_channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * (block_align as u32);
    let data_bytes_u64 = (num_frames as u64) * (block_align as u64);
    let data_bytes = data_bytes_u64.min(u32::MAX as u64 - 36) as u32;
    let max_samples = (data_bytes as usize) / 2;
    let riff_chunk_size = 36u32.saturating_add(data_bytes);

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (Linear PCM)
    wav.extend_from_slice(&num_channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    for &sample in interleaved_stereo.iter().take(max_samples) {
        let clamped = sample.clamp(-1.0, 1.0);
        let quantized = if clamped >= 0.0 {
            (clamped * 32767.0).round() as i16
        } else {
            (clamped * 32768.0).round().clamp(-32768.0, 32767.0) as i16
        };
        wav.extend_from_slice(&quantized.to_le_bytes());
    }

    wav
}

pub struct DspEngine {
    sample_rate: u32,
    tracks: Vec<Track>,
    next_track_id: u32,
    fft_plan: FftPlan,
    spectrogram_lut: [[u8; 4]; 256],
}

impl DspEngine {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            tracks: Vec::new(),
            next_track_id: 1,
            fft_plan: FftPlan::new(1024),
            spectrogram_lut: build_spectrogram_lut(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(1);
    }

    pub fn create_track(&mut self, name: &str, channels: u8, start_sample: usize) -> u32 {
        let ch = if channels >= 2 { 2 } else { 1 };
        let id = self.next_track_id;
        self.next_track_id += 1;

        let left = ChannelBuffer::with_silence(start_sample);
        let right = if ch == 2 {
            ChannelBuffer::with_silence(start_sample)
        } else {
            ChannelBuffer::new()
        };

        self.tracks.push(Track {
            id,
            name: name.to_string(),
            channels: ch,
            left,
            right,
            gain: 1.0,
            muted: false,
            solo: false,
            latency_offset_ms: 0.0,
        });
        id
    }

    pub fn import_mono_track(&mut self, name: &str, samples: &[f32]) -> u32 {
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.tracks.push(Track {
            id,
            name: name.to_string(),
            channels: 1,
            left: ChannelBuffer::from_slice(samples),
            right: ChannelBuffer::new(),
            gain: 1.0,
            muted: false,
            solo: false,
            latency_offset_ms: 0.0,
        });
        id
    }

    pub fn import_stereo_track(&mut self, name: &str, left: &[f32], right: &[f32]) -> u32 {
        let id = self.next_track_id;
        self.next_track_id += 1;
        let len = left.len().min(right.len());
        self.tracks.push(Track {
            id,
            name: name.to_string(),
            channels: 2,
            left: ChannelBuffer::from_slice(&left[..len]),
            right: ChannelBuffer::from_slice(&right[..len]),
            gain: 1.0,
            muted: false,
            solo: false,
            latency_offset_ms: 0.0,
        });
        id
    }

    pub fn append_recorded_mono(&mut self, track_id: u32, chunk: &[f32]) -> usize {
        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            track.left.append(chunk);
            if track.channels >= 2 {
                track.right.append(chunk);
            }
            track.len()
        } else {
            0
        }
    }

    pub fn append_recorded_stereo(
        &mut self,
        track_id: u32,
        left_chunk: &[f32],
        right_chunk: &[f32],
    ) -> usize {
        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            let n = left_chunk.len().min(right_chunk.len());
            track.left.append(&left_chunk[..n]);
            if track.channels >= 2 {
                track.right.append(&right_chunk[..n]);
            }
            track.len()
        } else {
            0
        }
    }

    pub fn remove_track(&mut self, track_id: u32) -> bool {
        if let Some(pos) = self.tracks.iter().position(|t| t.id == track_id) {
            self.tracks.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    pub fn track_ids(&self) -> Vec<u32> {
        self.tracks.iter().map(|t| t.id).collect()
    }

    pub fn get_track_name(&self, track_id: u32) -> &str {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.name.as_str())
            .unwrap_or("")
    }

    pub fn set_track_name(&mut self, track_id: u32, name: &str) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            t.name = name.to_string();
        }
    }

    pub fn get_track_channels(&self, track_id: u32) -> u8 {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.channels)
            .unwrap_or(0)
    }

    pub fn get_track_length(&self, track_id: u32) -> usize {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.len())
            .unwrap_or(0)
    }

    pub fn get_track_gain(&self, track_id: u32) -> f32 {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.gain)
            .unwrap_or(1.0)
    }

    pub fn set_track_gain(&mut self, track_id: u32, gain: f32) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            t.gain = gain.clamp(0.0, 4.0);
        }
    }

    pub fn get_track_muted(&self, track_id: u32) -> bool {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.muted)
            .unwrap_or(false)
    }

    pub fn set_track_muted(&mut self, track_id: u32, muted: bool) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            t.muted = muted;
        }
    }

    pub fn get_track_solo(&self, track_id: u32) -> bool {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.solo)
            .unwrap_or(false)
    }

    pub fn set_track_solo(&mut self, track_id: u32, solo: bool) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            t.solo = solo;
        }
    }

    pub fn get_track_latency_offset_ms(&self, track_id: u32) -> f32 {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.latency_offset_ms)
            .unwrap_or(0.0)
    }

    pub fn set_track_latency_offset_ms(&mut self, track_id: u32, offset_ms: f32) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == track_id) {
            t.latency_offset_ms = offset_ms.clamp(-2000.0, 2000.0);
        }
    }

    pub fn is_track_audible(&self, track_id: u32) -> bool {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        if let Some(t) = self.tracks.iter().find(|t| t.id == track_id) {
            if any_solo {
                t.solo && !t.muted
            } else {
                !t.muted
            }
        } else {
            false
        }
    }

    pub fn get_track_channel_slice(&self, track_id: u32, channel: usize) -> Option<&[f32]> {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .and_then(|t| t.channel_buffer(channel))
            .map(|b| b.samples.as_slice())
    }

    pub fn max_timeline_samples(&self) -> usize {
        self.tracks
            .iter()
            .map(|t| t.timeline_end_sample(self.sample_rate))
            .max()
            .unwrap_or(0)
    }

    pub fn max_timeline_duration_sec(&self) -> f64 {
        (self.max_timeline_samples() as f64) / (self.sample_rate as f64)
    }

    /// Computes min/max waveform peak buckets for `channel` (`0` = L/Mono, `1` = R)
    /// into `out` as interleaved `[min_0, max_0, min_1, max_1, ...]`.
    pub fn fill_waveform_peaks(
        &self,
        track_id: u32,
        channel: usize,
        start_sample: i64,
        end_sample: i64,
        num_buckets: usize,
        out: &mut Vec<f32>,
    ) {
        out.clear();
        if num_buckets == 0 || end_sample <= start_sample {
            return;
        }
        out.resize(num_buckets * 2, 0.0);

        let Some(track) = self.tracks.iter().find(|t| t.id == track_id) else {
            return;
        };
        let Some(chan_buf) = track.channel_buffer(channel) else {
            return;
        };
        let buf_len = chan_buf.len() as i64;
        if buf_len == 0 {
            return;
        }

        let offset = track.offset_samples(self.sample_rate);
        let total_span = (end_sample - start_sample) as f64;
        let gain = track.gain;

        for b in 0..num_buckets {
            let t0 = start_sample + ((b as f64) * total_span / (num_buckets as f64)).floor() as i64;
            let t1 = start_sample
                + (((b + 1) as f64) * total_span / (num_buckets as f64))
                    .ceil()
                    .max((t0 - start_sample + 1) as f64) as i64;

            let s0 = t0 - offset;
            let s1 = t1 - offset;
            if s1 <= 0 || s0 >= buf_len {
                continue;
            }

            let clamped_s0 = s0.max(0) as usize;
            let clamped_s1 = s1.min(buf_len) as usize;
            let (mut mn, mut mx) = chan_buf.range_min_max(clamped_s0, clamped_s1);

            if s0 < 0 || s1 > buf_len {
                mn = mn.min(0.0);
                mx = mx.max(0.0);
            }

            out[b * 2] = (mn * gain).clamp(-1.2, 1.2);
            out[b * 2 + 1] = (mx * gain).clamp(-1.2, 1.2);
        }
    }

    pub fn get_waveform_peaks(
        &self,
        track_id: u32,
        channel: usize,
        start_sample: i64,
        end_sample: i64,
        num_buckets: usize,
    ) -> Vec<f32> {
        let mut out = Vec::new();
        self.fill_waveform_peaks(track_id, channel, start_sample, end_sample, num_buckets, &mut out);
        out
    }

    /// Computes `(rms, peak)` for a channel around `timeline_sample`.
    pub fn get_channel_meter(
        &self,
        track_id: u32,
        channel: usize,
        timeline_sample: i64,
        window_samples: usize,
    ) -> (f32, f32) {
        let Some(track) = self.tracks.iter().find(|t| t.id == track_id) else {
            return (0.0, 0.0);
        };
        let Some(chan_buf) = track.channel_buffer(channel) else {
            return (0.0, 0.0);
        };
        let buf_len = chan_buf.len() as i64;
        let win = window_samples.max(64) as i64;
        let center = timeline_sample - track.offset_samples(self.sample_rate);
        let s0 = (center - win / 2).clamp(0, buf_len) as usize;
        let s1 = (center + win / 2).clamp(0, buf_len) as usize;
        if s0 >= s1 {
            return (0.0, 0.0);
        }

        let gain = track.gain;
        let mut sum_sq = 0.0f32;
        let mut peak = 0.0f32;
        for &v in &chan_buf.samples[s0..s1] {
            let sv = (v * gain).abs();
            sum_sq += sv * sv;
            if sv > peak {
                peak = sv;
            }
        }
        let rms = (sum_sq / ((s1 - s0) as f32)).sqrt();
        (rms.min(1.5), peak.min(1.5))
    }

    pub fn compute_spectrogram_bins(
        &mut self,
        track_id: u32,
        channel: usize,
        start_sample: i64,
        end_sample: i64,
        num_columns: usize,
        fft_size: usize,
    ) -> Vec<f32> {
        let target_fft = fft_size.next_power_of_two().clamp(128, 4096);
        if self.fft_plan.size != target_fft {
            self.fft_plan = FftPlan::new(target_fft);
        }
        let num_bins = (target_fft >> 1) + 1;
        if num_columns == 0 || end_sample <= start_sample {
            return Vec::new();
        }

        let mut out = vec![-120.0f32; num_columns * num_bins];
        let Some(track_idx) = self.tracks.iter().position(|t| t.id == track_id) else {
            return out;
        };

        let offset = self.tracks[track_idx].offset_samples(self.sample_rate);
        let gain_db = if self.tracks[track_idx].gain > 1.0e-6 {
            20.0 * self.tracks[track_idx].gain.log10()
        } else {
            -120.0
        };

        let Some(chan_buf) = self.tracks[track_idx].channel_buffer(channel) else {
            return out;
        };
        let samples = &chan_buf.samples;
        if samples.is_empty() {
            return out;
        }

        let buf_len = samples.len() as i64;
        let half_fft = (target_fft / 2) as i64;
        let span = (end_sample - start_sample) as f64;

        for col in 0..num_columns {
            let center_tl =
                start_sample + (((col as f64) + 0.5) * span / (num_columns as f64)).round() as i64;
            let win_start = center_tl - offset - half_fft;
            if win_start + (target_fft as i64) <= 0 || win_start >= buf_len {
                continue;
            }
            self.fft_plan.compute_window_db(samples, win_start);
            let dst = &mut out[col * num_bins..(col + 1) * num_bins];
            for (d, &db) in dst.iter_mut().zip(self.fft_plan.mag_db.iter()) {
                *d = db + gain_db;
            }
        }

        out
    }

    /// Computes a perceptual-Mel-scaled RGBA spectrogram image (`width * height * 4` bytes)
    /// into `rgba` for `channel` (`0` = L/Mono, `1` = R) using an in-place Hann-windowed Radix-2 FFT.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_spectrogram_rgba(
        &mut self,
        track_id: u32,
        channel: usize,
        start_sample: i64,
        end_sample: i64,
        width: usize,
        height: usize,
        fft_size: usize,
        min_db: f32,
        max_db: f32,
        rgba: &mut Vec<u8>,
    ) {
        rgba.clear();
        if width == 0 || height == 0 {
            return;
        }

        let target_fft = fft_size.next_power_of_two().clamp(128, 4096);
        if self.fft_plan.size != target_fft {
            self.fft_plan = FftPlan::new(target_fft);
        }

        let bg = self.spectrogram_lut[0];
        rgba.resize(width * height * 4, 0);
        let (pixels, _) = rgba.as_chunks_mut::<4>();
        for px in pixels {
            *px = bg;
        }

        if end_sample <= start_sample {
            return;
        }

        let Some(track_idx) = self.tracks.iter().position(|t| t.id == track_id) else {
            return;
        };
        let offset = self.tracks[track_idx].offset_samples(self.sample_rate);
        let gain = self.tracks[track_idx].gain;
        if gain <= 1.0e-6 {
            return;
        }
        let gain_db = 20.0 * gain.log10();

        let Some(chan_buf) = self.tracks[track_idx].channel_buffer(channel) else {
            return;
        };
        let samples = &chan_buf.samples;
        if samples.is_empty() {
            return;
        }

        let nyquist = (self.sample_rate as f32) * 0.5;
        let mel_max = (1.0 + nyquist / 700.0).ln();
        let max_bin = (target_fft / 2) as f32;
        let hz_to_bin = max_bin / nyquist.max(1.0);

        let mut row_bins: Vec<(f32, f32)> = Vec::with_capacity(height);
        for y in 0..height {
            let u_hi = 1.0 - (y as f32) / (height as f32);
            let u_lo = 1.0 - ((y + 1) as f32) / (height as f32);
            let f_hi = 700.0 * ((mel_max * u_hi).exp() - 1.0);
            let f_lo = 700.0 * ((mel_max * u_lo).exp() - 1.0);
            let b_lo = (f_lo * hz_to_bin).clamp(0.0, max_bin);
            let b_hi = (f_hi * hz_to_bin).clamp(b_lo, max_bin);
            row_bins.push((b_lo, b_hi));
        }

        let db_range = (max_db - min_db).max(1.0);
        let inv_db_range = 1.0 / db_range;
        let buf_len = samples.len() as i64;
        let half_fft = (target_fft / 2) as i64;
        let span = (end_sample - start_sample) as f64;
        let num_bins = (target_fft >> 1) + 1;

        for x in 0..width {
            let center_tl =
                start_sample + (((x as f64) + 0.5) * span / (width as f64)).round() as i64;
            let win_start = center_tl - offset - half_fft;
            if win_start + (target_fft as i64) <= 0 || win_start >= buf_len {
                continue;
            }

            self.fft_plan.compute_window_db(samples, win_start);
            let mag_db = &self.fft_plan.mag_db;

            for (y, &(b_lo, b_hi)) in row_bins.iter().enumerate() {
                let db_val = if b_hi - b_lo <= 1.0 {
                    let b_mid = 0.5 * (b_lo + b_hi);
                    let idx0 = (b_mid.floor() as usize).min(num_bins - 1);
                    let idx1 = (idx0 + 1).min(num_bins - 1);
                    let frac = b_mid - (idx0 as f32);
                    mag_db[idx0] + (mag_db[idx1] - mag_db[idx0]) * frac
                } else {
                    let idx0 = (b_lo.floor() as usize).min(num_bins - 1);
                    let idx1 = (b_hi.ceil() as usize).min(num_bins - 1);
                    let mut peak_db = mag_db[idx0];
                    for &val in &mag_db[(idx0 + 1)..=idx1] {
                        if val > peak_db {
                            peak_db = val;
                        }
                    }
                    peak_db
                } + gain_db;

                let norm = ((db_val - min_db) * inv_db_range).clamp(0.0, 1.0);
                let lut_idx = (norm * 255.0).round() as usize;
                let color = self.spectrogram_lut[lut_idx];
                let px_offset = (y * width + x) * 4;
                rgba[px_offset..px_offset + 4].copy_from_slice(&color);
            }
        }
    }

    /// Mixes all audible tracks (respecting Solo, Mute, Volume, and sample-accurate
    /// positive/negative Latency Offset) into planar `(left, right)` stereo vectors,
    /// soft-clipped and clamped to `[-1.0, 1.0]`.
    pub fn mixdown_planar(&self) -> (Vec<f32>, Vec<f32>) {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        let audible_tracks: Vec<&Track> = self
            .tracks
            .iter()
            .filter(|t| {
                let audible = if any_solo {
                    t.solo && !t.muted
                } else {
                    !t.muted
                };
                audible && t.len() > 0 && t.gain > 0.0
            })
            .collect();

        let total_frames = audible_tracks
            .iter()
            .map(|t| t.timeline_end_sample(self.sample_rate))
            .max()
            .unwrap_or_else(|| self.max_timeline_samples());

        if total_frames == 0 {
            return (Vec::new(), Vec::new());
        }

        let mut mix_l = vec![0.0f32; total_frames];
        let mut mix_r = vec![0.0f32; total_frames];

        for track in audible_tracks {
            let offset = track.offset_samples(self.sample_rate);
            let (dst_start, src_start) = if offset >= 0 {
                (offset as usize, 0usize)
            } else {
                (0usize, (-offset) as usize)
            };

            let track_len = track.len();
            if src_start >= track_len || dst_start >= total_frames {
                continue;
            }

            let count = (track_len - src_start).min(total_frames - dst_start);
            let gain = track.gain;

            if track.channels == 1 {
                let left_src = &track.left.samples[src_start..src_start + count];
                for (i, &s) in left_src.iter().enumerate() {
                    let scaled = s * gain;
                    mix_l[dst_start + i] += scaled;
                    mix_r[dst_start + i] += scaled;
                }
            } else {
                let left_src = &track.left.samples[src_start..src_start + count];
                let right_src = &track.right.samples[src_start..src_start + count];
                for i in 0..count {
                    mix_l[dst_start + i] += left_src[i] * gain;
                    mix_r[dst_start + i] += right_src[i] * gain;
                }
            }
        }

        for s in &mut mix_l {
            *s = soft_clip_sample(*s).clamp(-1.0, 1.0);
        }
        for s in &mut mix_r {
            *s = soft_clip_sample(*s).clamp(-1.0, 1.0);
        }

        (mix_l, mix_r)
    }

    pub fn mixdown_stereo_interleaved(&self) -> Vec<f32> {
        let (mix_l, mix_r) = self.mixdown_planar();
        let mut interleaved = Vec::with_capacity(mix_l.len() * 2);
        for (&l, &r) in mix_l.iter().zip(mix_r.iter()) {
            interleaved.push(l);
            interleaved.push(r);
        }
        interleaved
    }

    pub fn export_wav(&self) -> Vec<u8> {
        let mixed = self.mixdown_stereo_interleaved();
        encode_wav_stereo_16bit(&mixed, self.sample_rate)
    }

    /// Synthesizes a stereo backing stem (distinct L/R synth + drums) and a mono lead guitar stem
    /// (with +24ms simulated input latency pre-aligned to -24ms) in pure Rust.
    pub fn generate_demo_stems(&mut self) -> (u32, u32) {
        let sr = self.sample_rate as f32;
        let len = (self.sample_rate as usize) * 8;
        let beat_samples = (self.sample_rate as usize) / 2; // 120 BPM

        let chord_l = [130.81_f32, 164.81, 196.0, 246.94];
        let chord_r = [261.63_f32, 329.63, 392.0, 587.33];
        let melody = [329.63_f32, 392.0, 440.0, 493.88, 523.25, 493.88, 392.0, 329.63];

        let mut backing_l = vec![0.0f32; len];
        let mut backing_r = vec![0.0f32; len];
        let mut guitar = vec![0.0f32; len];

        for i in 0..len {
            let t = (i as f32) / sr;
            let beat_idx = i / beat_samples.max(1);
            let beat_pos = ((i % beat_samples.max(1)) as f32) / sr;

            let mut drums = 0.0f32;
            if beat_idx.is_multiple_of(2) && beat_pos < 0.18 {
                let env = (-beat_pos * 26.0).exp();
                let pitch = 52.0 + 110.0 * (-beat_pos * 45.0).exp();
                drums += 0.52 * env * (2.0 * PI * pitch * beat_pos).sin();
            } else if !beat_idx.is_multiple_of(2) && beat_pos < 0.16 {
                let env = (-beat_pos * 30.0).exp();
                let hash = ((i as f32) * 12.9898).sin() * 43_758.547;
                let white = hash.fract() - 0.5;
                drums += 0.34 * env * (white * 1.4 + 0.5 * (2.0 * PI * 195.0 * beat_pos).sin());
            }

            let arp_idx_l = ((t * 4.0) as usize) % chord_l.len();
            let arp_pos_l = (t * 4.0).fract();
            let env_l = (-arp_pos_l * 5.5).exp();
            let fl = chord_l[arp_idx_l];
            let sig_l = drums
                + 0.24
                    * env_l
                    * ((2.0 * PI * fl * t).sin() + 0.45 * (2.0 * PI * fl * 2.0 * t).sin());

            let arp_idx_r = (((t * 8.0) as usize) + 1) % chord_r.len();
            let arp_pos_r = (t * 8.0).fract();
            let env_r = (-arp_pos_r * 8.0).exp();
            let fr = chord_r[arp_idx_r];
            let hihat = if arp_pos_r < 0.04 {
                0.14 * (-arp_pos_r * 90.0).exp()
                    * (2.0 * PI * 6800.0 * t + ((i as f32) * 0.7).sin()).sin()
            } else {
                0.0
            };
            let sig_r = drums * 0.85
                + hihat
                + 0.22
                    * env_r
                    * ((2.0 * PI * fr * t).sin() + 0.35 * (2.0 * PI * fr * 3.0 * t).sin());

            backing_l[i] = sig_l.clamp(-0.95, 0.95);
            backing_r[i] = sig_r.clamp(-0.95, 0.95);

            let gt = t - 0.024;
            if gt >= 0.0 {
                let note_idx = ((gt * 2.0) as usize) % melody.len();
                let note_pos = (gt * 2.0).fract();
                let gf = melody[note_idx];
                let g_env = (note_pos * 120.0).min(1.0) * (-note_pos * 4.2).exp();
                let pluck = (2.0 * PI * gf * gt).sin()
                    + 0.55 * (2.0 * PI * gf * 2.0 * gt).sin()
                    + 0.30 * (2.0 * PI * gf * 3.0 * gt).sin()
                    + 0.15 * (2.0 * PI * gf * 4.0 * gt).sin();
                guitar[i] = (pluck * 1.6).tanh() * 0.45 * g_env;
            }
        }

        let backing_id =
            self.import_stereo_track("Backing Stem (Drums + Stereo Synth)", &backing_l, &backing_r);
        let guitar_id = self.import_mono_track("Lead Guitar Take (Aligned -24ms)", &guitar);
        self.set_track_latency_offset_ms(guitar_id, -24.0);
        (backing_id, guitar_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_peak_pyramid_matches_naive_scan() {
        let mut samples = Vec::with_capacity(20_000);
        for i in 0..20_000 {
            let t = i as f32 * 0.0137;
            samples.push((t.sin() * 0.8) + ((t * 3.7).cos() * 0.15));
        }

        let mut engine = DspEngine::new(48_000);
        let id = engine.create_track("Guitar", 1, 0);
        for chunk in samples.chunks(512) {
            engine.append_recorded_mono(id, chunk);
        }

        let peaks = engine.get_waveform_peaks(id, 0, 0, 20_000, 50);
        assert_eq!(peaks.len(), 100);

        for b in 0..50 {
            let s0 = b * 400;
            let s1 = (b + 1) * 400;
            let expected_min = samples[s0..s1]
                .iter()
                .copied()
                .fold(f32::INFINITY, f32::min);
            let expected_max = samples[s0..s1]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);
            assert!((peaks[b * 2] - expected_min).abs() < 1e-5);
            assert!((peaks[b * 2 + 1] - expected_max).abs() < 1e-5);
        }
    }

    #[test]
    fn test_radix2_fft_detects_exact_sine_bin() {
        let sr = 48_000u32;
        let fft_size = 1024usize;
        let target_bin = 32usize;
        let freq = (target_bin as f32) * (sr as f32) / (fft_size as f32);

        let signal: Vec<f32> = (0..4096)
            .map(|n| (2.0 * PI * freq * (n as f32) / (sr as f32)).sin())
            .collect();

        let mut engine = DspEngine::new(sr);
        let id = engine.import_mono_track("Sine 1500Hz", &signal);

        let bins = engine.compute_spectrogram_bins(id, 0, 1024, 3072, 4, fft_size);
        let num_bins = fft_size / 2 + 1;
        assert_eq!(bins.len(), 4 * num_bins);

        let col1 = &bins[num_bins..2 * num_bins];
        let (max_bin_idx, &max_db) = col1
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap();

        assert_eq!(max_bin_idx, target_bin);
        assert!(max_db > -1.0 && max_db < 1.0);

        let mut rgba = Vec::new();
        engine.fill_spectrogram_rgba(id, 0, 0, 4096, 64, 32, 512, -90.0, 0.0, &mut rgba);
        assert_eq!(rgba.len(), 64 * 32 * 4);
    }

    #[test]
    fn test_stereo_latency_offset_solo_and_wav_export() {
        let sr = 1000u32;
        let mut engine = DspEngine::new(sr);

        let mut back_l = vec![0.0f32; 20];
        let mut back_r = vec![0.0f32; 20];
        back_l[10] = 0.5;
        back_r[10] = 0.25;
        let backing_id = engine.import_stereo_track("Backing", &back_l, &back_r);

        let mut rec = vec![0.0f32; 20];
        rec[15] = 0.4;
        let rec_id = engine.import_mono_track("Guitar Take", &rec);
        engine.set_track_latency_offset_ms(rec_id, -5.0);

        let scratch_id = engine.import_mono_track("Scratch", &vec![1.0f32; 20]);
        engine.set_track_muted(scratch_id, true);

        let mixed = engine.mixdown_stereo_interleaved();
        assert_eq!(mixed.len(), 20 * 2);
        assert!((mixed[10 * 2] - 0.9).abs() < 1e-5);
        assert!((mixed[10 * 2 + 1] - 0.65).abs() < 1e-5);

        engine.set_track_solo(backing_id, true);
        let solo_mix = engine.mixdown_stereo_interleaved();
        assert!((solo_mix[10 * 2] - 0.5).abs() < 1e-5);
        assert!((solo_mix[10 * 2 + 1] - 0.25).abs() < 1e-5);
        engine.set_track_solo(backing_id, false);

        let wav = engine.export_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2);
        assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), sr);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
        assert_eq!(data_len, 20 * 4);
        assert_eq!(wav.len(), 44 + data_len);
    }
}
