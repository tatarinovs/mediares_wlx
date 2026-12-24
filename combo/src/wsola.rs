//! Compact pure-Rust WSOLA (Waveform Similarity Overlap-Add) time-stretcher for `f32`
//! interleaved audio. Preserves pitch while changing playback speed without external crates.

use std::f64::consts::PI;

/// Synthesis hop duration (ms); full analysis/synthesis window is twice this (40 ms).
const HALF_WIN_MS: usize = 20;
/// Search radius around the nominal input position (ms; total span is twice this).
const SEARCH_RADIUS_MS: usize = 12;
const ENERGY_EPS: f32 = 1e-12;

pub struct Wsola {
    channels: usize,
    sample_rate: u32,
    half_win: usize,
    search_radius: usize,
    /// Periodic Hann window of length `2 * half_win` (`hann[i] + hann[i + half_win] == 1.0`).
    hann: Vec<f32>,
    /// Buffered interleaved input frames.
    in_buf: Vec<f32>,
    /// Downmixed mono view of `in_buf` (1 sample per frame) for similarity search.
    in_mono: Vec<f32>,
    /// Ready interleaved output frames.
    out_buf: Vec<f32>,
    out_pos: usize,
    /// Windowed second half of the previous grain (`half_win * channels` samples).
    prev_tail: Vec<f32>,
    /// Natural continuation of the previous grain in mono (`half_win` samples).
    ref_mono: Vec<f32>,
    started: bool,
    /// Nominal input frame index for the next grain, relative to `in_buf[0]`.
    nominal_pos: f64,
    /// Timestamp (seconds) of `in_buf[0]`.
    input_head_sec: f64,
    has_time: bool,
}

impl Wsola {
    pub fn new(channels: usize, sample_rate: u32) -> Self {
        let channels = channels.max(1);
        let sample_rate = sample_rate.max(1);
        let half_win = ((sample_rate as usize * HALF_WIN_MS) / 1000).max(64);
        let window_len = half_win * 2;
        let search_radius = ((sample_rate as usize * SEARCH_RADIUS_MS) / 1000).max(16);
        let hann: Vec<f32> = (0..window_len)
            .map(|i| (0.5 * (1.0 - (2.0 * PI * i as f64 / window_len as f64).cos())) as f32)
            .collect();

        Self {
            channels,
            sample_rate,
            half_win,
            search_radius,
            hann,
            in_buf: Vec::new(),
            in_mono: Vec::new(),
            out_buf: Vec::new(),
            out_pos: 0,
            prev_tail: vec![0.0; half_win * channels],
            ref_mono: vec![0.0; half_win],
            started: false,
            nominal_pos: 0.0,
            input_head_sec: 0.0,
            has_time: false,
        }
    }

    pub fn reset(&mut self) {
        self.in_buf.clear();
        self.in_mono.clear();
        self.out_buf.clear();
        self.out_pos = 0;
        self.prev_tail.fill(0.0);
        self.ref_mono.fill(0.0);
        self.started = false;
        self.nominal_pos = 0.0;
        self.input_head_sec = 0.0;
        self.has_time = false;
    }

    pub fn is_active(&self) -> bool {
        self.started || !self.in_buf.is_empty() || self.out_pos < self.out_buf.len()
    }

    pub fn has_output(&self) -> bool {
        self.out_pos < self.out_buf.len()
    }

    pub fn push_input(&mut self, start_sec: f64, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if !self.has_time {
            self.input_head_sec = start_sec;
            self.has_time = true;
        }
        let ch = self.channels;
        let frames = samples.len() / ch;
        let usable = frames * ch;
        self.in_buf.extend_from_slice(&samples[..usable]);
        self.in_mono.reserve(frames);
        let inv_ch = 1.0 / ch as f32;
        for frame in samples[..usable].chunks_exact(ch) {
            let sum: f32 = frame.iter().copied().sum();
            self.in_mono.push(sum * inv_ch);
        }
    }

    pub fn process(&mut self, speed: f64) {
        if self.out_pos >= self.out_buf.len() {
            self.out_buf.clear();
            self.out_pos = 0;
        }
        let ch = self.channels;
        let half = self.half_win;
        let window_len = half * 2;

        loop {
            let in_frames = self.in_buf.len() / ch;
            if !self.started {
                if in_frames < window_len {
                    break;
                }
                // Copy the first half verbatim (no artificial fade-in at stream start / switch).
                self.out_buf.extend_from_slice(&self.in_buf[..half * ch]);
                for i in 0..half {
                    let w = self.hann[half + i];
                    let src = &self.in_buf[(half + i) * ch..(half + i + 1) * ch];
                    let dst = &mut self.prev_tail[i * ch..(i + 1) * ch];
                    for c in 0..ch {
                        dst[c] = src[c] * w;
                    }
                }
                self.ref_mono.copy_from_slice(&self.in_mono[half..window_len]);
                self.started = true;
                self.nominal_pos = half as f64 * speed;
            } else {
                let nominal = self.nominal_pos.round() as usize;
                if in_frames < nominal + self.search_radius + window_len {
                    break;
                }
                let lo = nominal.saturating_sub(self.search_radius);
                let hi = (nominal + self.search_radius).min(in_frames - window_len);
                let best = self.find_best_offset(nominal, lo, hi);

                let out_start = self.out_buf.len();
                self.out_buf.resize(out_start + half * ch, 0.0);
                let out_slice = &mut self.out_buf[out_start..];
                for i in 0..half {
                    let w_in = self.hann[i];
                    let w_out = self.hann[half + i];
                    let in_first = &self.in_buf[(best + i) * ch..(best + i + 1) * ch];
                    let in_second =
                        &self.in_buf[(best + half + i) * ch..(best + half + i + 1) * ch];
                    let tail = &mut self.prev_tail[i * ch..(i + 1) * ch];
                    let dst = &mut out_slice[i * ch..(i + 1) * ch];
                    for c in 0..ch {
                        dst[c] = tail[c] + in_first[c] * w_in;
                        tail[c] = in_second[c] * w_out;
                    }
                }
                self.ref_mono
                    .copy_from_slice(&self.in_mono[best + half..best + window_len]);
                self.nominal_pos += half as f64 * speed;
            }
        }

        if self.started {
            let in_frames = self.in_buf.len() / ch;
            let discard = (self.nominal_pos.floor() as usize)
                .saturating_sub(self.search_radius)
                .min(in_frames);
            if discard > 0 {
                self.in_buf.drain(..discard * ch);
                self.in_mono.drain(..discard);
                self.nominal_pos -= discard as f64;
                self.input_head_sec += discard as f64 / self.sample_rate as f64;
            }
        }
    }

    fn find_best_offset(&self, nominal: usize, lo: usize, hi: usize) -> usize {
        let ref_mono = &self.ref_mono;
        let ref_energy: f32 = ref_mono.iter().map(|&s| s * s).sum();
        if ref_energy <= ENERGY_EPS || lo >= hi {
            return nominal.clamp(lo, hi);
        }

        let half = self.half_win;
        let score = |offset: usize, stride: usize| -> f32 {
            let cand = &self.in_mono[offset..offset + half];
            let mut dot = 0.0f32;
            let mut energy_x = 0.0f32;
            let mut i = 0;
            while i < half {
                let r = ref_mono[i];
                let x = cand[i];
                dot += r * x;
                energy_x += x * x;
                i += stride;
            }
            dot / (energy_x + ENERGY_EPS).sqrt()
        };

        let mut best_coarse = lo;
        let mut best_score = f32::NEG_INFINITY;
        for offset in (lo..=hi).step_by(4) {
            let s = score(offset, 4);
            if s > best_score {
                best_score = s;
                best_coarse = offset;
            }
        }

        let fine_lo = best_coarse.saturating_sub(3).max(lo);
        let fine_hi = (best_coarse + 3).min(hi);
        let fine_stride = if half <= 256 { 1 } else { 2 };
        let mut best = best_coarse;
        best_score = f32::NEG_INFINITY;
        for offset in fine_lo..=fine_hi {
            let s = score(offset, fine_stride);
            if s > best_score {
                best_score = s;
                best = offset;
            }
        }
        best
    }

    /// Flushes remaining samples at end-of-stream.
    pub fn flush(&mut self) {
        if self.out_pos >= self.out_buf.len() {
            self.out_buf.clear();
            self.out_pos = 0;
        }
        if self.started {
            self.out_buf.extend_from_slice(&self.prev_tail);
        } else {
            self.out_buf.extend_from_slice(&self.in_buf);
        }
        self.in_buf.clear();
        self.in_mono.clear();
        self.started = false;
        self.nominal_pos = 0.0;
    }

    /// Pops one interleaved frame into `dst`, scaling by `gain`.
    pub fn pop_frame(&mut self, dst: &mut [f32], gain: f32) -> bool {
        let ch = self.channels;
        if self.out_pos + ch > self.out_buf.len() {
            return false;
        }
        for (out, &s) in dst.iter_mut().zip(&self.out_buf[self.out_pos..self.out_pos + ch]) {
            *out = s * gain;
        }
        self.out_pos += ch;
        if self.out_pos >= self.out_buf.len() {
            self.out_buf.clear();
            self.out_pos = 0;
        }
        true
    }

    pub fn current_position(&self, speed: f64) -> Option<f64> {
        if !self.has_time {
            return None;
        }
        let queued = (self.out_buf.len().saturating_sub(self.out_pos)) / self.channels;
        Some(
            (self.input_head_sec
                + (self.nominal_pos - queued as f64 * speed) / self.sample_rate as f64)
                .max(0.0),
        )
    }

    /// Transfers remaining input back for bypass (`1.0x`) playback once `out_buf` is drained.
    pub fn drain_to_bypass(&mut self) -> Option<(f64, Vec<f32>)> {
        let ch = self.channels;
        let in_frames = self.in_buf.len() / ch;
        let start_frame = (self.nominal_pos.round() as usize).min(in_frames);
        let ts = self.input_head_sec + start_frame as f64 / self.sample_rate as f64;
        let mut remaining = self.in_buf[start_frame * ch..].to_vec();
        let has_time = self.has_time;
        if self.started && !remaining.is_empty() {
            let fade_frames = (remaining.len() / ch).min(self.half_win);
            for i in 0..fade_frames {
                let w = self.hann[i];
                let tail = &self.prev_tail[i * ch..(i + 1) * ch];
                let dst = &mut remaining[i * ch..(i + 1) * ch];
                for c in 0..ch {
                    dst[c] = tail[c] + dst[c] * w;
                }
            }
        }
        self.reset();
        (has_time && !remaining.is_empty()).then_some((ts, remaining))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(rate: u32, freq: f64, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (2.0 * PI * freq * i as f64 / rate as f64).sin() as f32 * 0.5;
            out.push(s);
            out.push(s);
        }
        out
    }

    fn run_all(rate: u32, channels: usize, input: &[f32], speed: f64) -> Vec<f32> {
        let mut wsola = Wsola::new(channels, rate);
        let chunk = 1024 * channels;
        let mut out = Vec::new();
        let mut frame = vec![0.0f32; channels];
        for (idx, part) in input.chunks(chunk).enumerate() {
            let start = (idx * 1024) as f64 / rate as f64;
            wsola.push_input(start, part);
            wsola.process(speed);
            while wsola.pop_frame(&mut frame, 1.0) {
                out.extend_from_slice(&frame);
            }
        }
        wsola.flush();
        while wsola.pop_frame(&mut frame, 1.0) {
            out.extend_from_slice(&frame);
        }
        out
    }

    fn estimate_freq_left(samples: &[f32], channels: usize, rate: u32) -> f64 {
        let mut crossings = 0usize;
        let mut prev = samples[0];
        let mut i = channels;
        while i < samples.len() {
            let cur = samples[i];
            if prev <= 0.0 && cur > 0.0 {
                crossings += 1;
            }
            prev = cur;
            i += channels;
        }
        let frames = samples.len() / channels;
        crossings as f64 * rate as f64 / frames as f64
    }

    #[test]
    fn hann_window_sums_to_one() {
        let w = Wsola::new(2, 44100);
        for i in 0..w.half_win {
            let sum = w.hann[i] + w.hann[i + w.half_win];
            assert!((sum - 1.0).abs() < 1e-6, "hann[{i}] pair sum = {sum}");
        }
    }

    #[test]
    fn output_length_matches_speed_ratio() {
        let rate = 44100;
        let frames = rate as usize * 2;
        let input = sine_stereo(rate, 440.0, frames);
        for speed in [0.5, 1.0, 1.5, 2.0, 3.0] {
            let out = run_all(rate, 2, &input, speed);
            let out_frames = out.len() / 2;
            let expected = frames as f64 / speed;
            let rel_err = (out_frames as f64 - expected).abs() / expected;
            assert!(
                rel_err < 0.05,
                "speed={speed}: out_frames={out_frames}, expected={expected:.1}, rel_err={rel_err:.3}"
            );
        }
    }

    #[test]
    fn preserves_pitch_at_half_and_double_speed() {
        let rate = 44100;
        let input = sine_stereo(rate, 440.0, rate as usize * 2);
        for speed in [0.5, 2.0] {
            let out = run_all(rate, 2, &input, speed);
            let freq = estimate_freq_left(&out, 2, rate);
            assert!(
                (freq - 440.0).abs() < 15.0,
                "speed={speed}: estimated freq={freq:.2} Hz (expected ~440 Hz)"
            );
        }
    }

    #[test]
    fn silence_produces_zero_without_nans() {
        let rate = 44100;
        let input = vec![0.0f32; rate as usize * 2];
        let out = run_all(rate, 2, &input, 1.5);
        assert!(!out.is_empty());
        assert!(out.iter().all(|&s| s == 0.0 && !s.is_nan()));
    }

    #[test]
    fn short_inputs_flush_and_drain_safely() {
        let rate = 44100;
        let short = sine_stereo(rate, 440.0, 200);
        let mut w = Wsola::new(2, rate);
        w.push_input(0.0, &short);
        w.process(1.5);
        let drained = w.drain_to_bypass();
        assert!(drained.is_some());
        assert_eq!(drained.unwrap().1.len(), short.len());

        let mut w2 = Wsola::new(2, rate);
        w2.push_input(0.0, &short);
        w2.process(1.5);
        w2.flush();
        let mut out = Vec::new();
        let mut frame = [0.0f32; 2];
        while w2.pop_frame(&mut frame, 1.0) {
            out.extend_from_slice(&frame);
        }
        assert_eq!(out, short);
    }
}
