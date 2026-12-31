//! Microphone capture (16 kHz mono, cpal) and voice-activity trimming.
//! Audio lives in memory only; nothing here writes to disk.

use crate::config::{MAX_RECORDING_SECONDS, SAMPLE_RATE};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// VAD tuning (energy based, no extra model needed).
pub const FRAME_MS: u32 = 20;
pub const VAD_THRESHOLD_DBFS: f32 = -45.0;
pub const VAD_MARGIN_DB: f32 = 10.0;
/// Cap on how far the adaptive threshold may rise above `VAD_THRESHOLD_DBFS`.
/// Lowered from 20 dB (-25 dBFS) to 10 dB (-35 dBFS) so quiet word endings and
/// softly decaying syllables still count as speech and are not trimmed away.
pub const VAD_MAX_RAISE_DB: f32 = 10.0;
/// Audio kept before the first speech frame.
pub const LEAD_PADDING_MS: u32 = 160;
/// Audio kept after the last speech frame. 700 ms covers quiet trailing
/// syllables and gives the model the trailing silence it needs to finish a
/// sentence instead of stopping before the last word.
pub const TRAIL_PADDING_MS: u32 = 700;
pub const MIN_SPEECH_MS: u32 = 200;

/// Display-only gain added to the metered level used by the overlay waveform.
/// (The PRD formula maps -50..-10 dBFS; microphone levels vary by device and gain.)
pub const METER_GAIN_DB: f32 = 20.0;
pub const METER_WINDOW_FRAMES: usize = 3; // ~60 ms of recent 20 ms frames

pub fn rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / samples.len() as f64).sqrt();
    if rms <= 1e-12 {
        -120.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

fn percentile(levels: &[f32], q: f32) -> f32 {
    if levels.is_empty() {
        return -120.0;
    }
    let mut sorted = levels.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let pos = (sorted.len() - 1) as f32 * q;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f32;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Split audio into contiguous chunks no longer than `max_seconds`.
pub fn split_audio(audio: &[f32], sample_rate: u32, max_seconds: f32) -> Vec<&[f32]> {
    if sample_rate == 0 {
        return Vec::new();
    }
    let max_samples = ((sample_rate as f64 * max_seconds as f64).round() as usize).max(1);
    audio.chunks(max_samples).collect()
}

/// Result of `trim_silence`: the kept audio plus how much was cut from each side.
#[derive(Debug, Clone)]
pub struct TrimResult {
    pub audio: Vec<f32>,
    /// Seconds removed before the first speech frame (leading silence).
    pub trimmed_start_s: f32,
    /// Seconds removed after the last speech frame + trailing padding.
    pub trimmed_end_s: f32,
}

/// Trim leading/trailing silence; `None` when there is no speech.
///
/// Separate padding is kept on each side: `LEAD_PADDING_MS` before the first
/// speech frame and `TRAIL_PADDING_MS` (700 ms) after the last one.
pub fn trim_silence(audio: &[f32], sample_rate: u32) -> Option<TrimResult> {
    let frame_len = ((sample_rate as f64 * FRAME_MS as f64 / 1000.0) as usize).max(1);
    if audio.len() < frame_len {
        return None;
    }
    let frame_count = audio.len() / frame_len;
    let levels: Vec<f32> = (0..frame_count)
        .map(|i| rms_dbfs(&audio[i * frame_len..(i + 1) * frame_len]))
        .collect();

    let noise_floor = percentile(&levels, 0.20);
    let threshold = VAD_THRESHOLD_DBFS.max((noise_floor + VAD_MARGIN_DB).min(VAD_THRESHOLD_DBFS + VAD_MAX_RAISE_DB));
    let active: Vec<usize> = levels
        .iter()
        .enumerate()
        .filter(|(_, &l)| l > threshold)
        .map(|(i, _)| i)
        .collect();
    let min_frames = ((MIN_SPEECH_MS / FRAME_MS) as usize).max(1);
    if active.len() < min_frames {
        return None;
    }
    let first = active[0];
    let last = *active.last().unwrap_or(&first);
    let lead_frames = (LEAD_PADDING_MS / FRAME_MS) as usize;
    let trail_frames = (TRAIL_PADDING_MS / FRAME_MS) as usize;
    let start = first.saturating_sub(lead_frames) * frame_len;
    let end = ((last + 1 + trail_frames) * frame_len).min(audio.len());

    let trimmed = &audio[start..end];
    if trimmed.is_empty() {
        return None;
    }
    let mean: f64 = trimmed.iter().map(|&s| s as f64).sum::<f64>() / trimmed.len() as f64;
    Some(TrimResult {
        audio: trimmed.iter().map(|&s| (s as f64 - mean) as f32).collect(),
        trimmed_start_s: start as f32 / sample_rate as f32,
        trimmed_end_s: (audio.len() - end) as f32 / sample_rate as f32,
    })
}

/// Input devices of the default host (names as shown in Settings).
pub fn list_input_devices() -> Vec<String> {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for device in devices {
            let name = device.to_string();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Which device a recording should use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceChoice {
    /// Settings say "System default" (empty name): use the OS default input.
    Default,
    /// Index into the host's input device list (exact name match).
    Named(usize),
    /// A specific microphone was chosen but it is not connected / not listed.
    /// The app must report an error and never fall back to another device.
    Missing,
}

/// Resolve the configured microphone name against the available input device
/// names. A configured microphone is matched by exact name only; there is no
/// fallback to the default device.
pub fn choose_device(configured: &str, available_names: &[String]) -> DeviceChoice {
    if configured.trim().is_empty() {
        return DeviceChoice::Default;
    }
    match available_names.iter().position(|n| n == configured) {
        Some(index) => DeviceChoice::Named(index),
        None => DeviceChoice::Missing,
    }
}

/// Names of the microphones currently offered by the default host, plus the
/// host's default input device name (for diagnostics / `--list-devices`).
pub fn device_diagnostics() -> (Vec<String>, Option<String>) {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    let names = list_input_devices();
    let default_name = host.default_input_device().map(|d| d.to_string());
    (names, default_name)
}

// ---------------------------------------------------------------------------
// Recorder
// ---------------------------------------------------------------------------

struct Shared {
    active: bool,
    chunks: Vec<f32>,
    max_samples: usize,
    limit_reached: bool,
    meter_frames: VecDeque<f32>,
    meter_carry: Vec<f32>,
    raw: Vec<f32>,
    filtered: Vec<f32>,
    filter_len: usize,
    resample_pos: f64,
    step: f64,
}

impl Shared {
    fn new(in_rate: u32) -> Self {
        let filter_len = ((in_rate as f64 / SAMPLE_RATE as f64).round() as usize).max(1);
        let filtered_rate = in_rate as f64 / filter_len as f64;
        Self {
            active: false,
            chunks: Vec::new(),
            max_samples: (MAX_RECORDING_SECONDS * SAMPLE_RATE as f32) as usize,
            limit_reached: false,
            meter_frames: VecDeque::with_capacity(METER_WINDOW_FRAMES),
            meter_carry: Vec::new(),
            raw: Vec::new(),
            filtered: Vec::new(),
            filter_len,
            resample_pos: 0.0,
            step: filtered_rate / SAMPLE_RATE as f64,
        }
    }

    fn push_mono(&mut self, mono: &[f32]) {
        if !self.active || self.limit_reached {
            return;
        }
        self.raw.extend_from_slice(mono);
        // Box filter of `filter_len` samples acts as the anti-alias prefilter.
        let k = self.filter_len;
        if k > 1 {
            let groups = self.raw.len() / k;
            for g in 0..groups {
                let sum: f32 = self.raw[g * k..(g + 1) * k].iter().sum();
                self.filtered.push(sum / k as f32);
            }
            self.raw.drain(..groups * k);
        } else {
            self.filtered.append(&mut self.raw);
        }

        // Linear interpolation from the filtered rate to 16 kHz.
        let mut out: Vec<f32> = Vec::new();
        while self.resample_pos + 1.0 < self.filtered.len() as f64 {
            let i = self.resample_pos.floor() as usize;
            let frac = (self.resample_pos - i as f64) as f32;
            let sample = self.filtered[i] * (1.0 - frac) + self.filtered[i + 1] * frac;
            out.push(sample);
            self.resample_pos += self.step;
        }
        let drain = (self.resample_pos.floor() as usize).min(self.filtered.len());
        if drain > 0 {
            self.filtered.drain(..drain);
            self.resample_pos -= drain as f64;
        }

        let remaining = self.max_samples.saturating_sub(self.chunks.len());
        if out.len() >= remaining {
            self.chunks.extend_from_slice(&out[..remaining]);
            self.limit_reached = true;
        } else {
            self.chunks.extend_from_slice(&out);
        }

        // Waveform meter: level per 20 ms frame at 16 kHz, latest 3 frames.
        let frame_len = (SAMPLE_RATE as usize * FRAME_MS as usize) / 1000;
        let mut data = std::mem::take(&mut self.meter_carry);
        data.extend_from_slice(&out);
        let complete = data.len() / frame_len;
        for i in 0..complete {
            let level = rms_dbfs(&data[i * frame_len..(i + 1) * frame_len]);
            if self.meter_frames.len() == METER_WINDOW_FRAMES {
                self.meter_frames.pop_front();
            }
            self.meter_frames.push_back(level);
        }
        self.meter_carry = data[complete * frame_len..].to_vec();
    }

    /// Append the samples still held by the box filter and the resampler so no
    /// captured audio is lost when the stream is stopped. Call once, after the
    /// stream has been dropped and before reading `chunks`.
    fn flush(&mut self) {
        // 1. A partial box-filter group (fewer than `filter_len` raw samples) is
        //    averaged into one more filtered sample instead of being discarded.
        if !self.raw.is_empty() {
            let k = self.raw.len() as f32;
            let sum: f32 = self.raw.iter().sum();
            self.filtered.push(sum / k);
            self.raw.clear();
        }
        // 2. Drain the linear interpolator: the loop in `push_mono` waits until
        //    the next sample exists (`resample_pos + 1.0 < len`), so the final
        //    sample(s) are still pending. Clamp to the last sample for the end.
        let mut out: Vec<f32> = Vec::new();
        while self.resample_pos < self.filtered.len() as f64 {
            let i = self.resample_pos.floor() as usize;
            let frac = (self.resample_pos - i as f64) as f32;
            let a = self.filtered[i];
            let b = if i + 1 < self.filtered.len() { self.filtered[i + 1] } else { a };
            out.push(a * (1.0 - frac) + b * frac);
            self.resample_pos += self.step;
        }
        self.filtered.clear();
        self.resample_pos = 0.0;

        let remaining = self.max_samples.saturating_sub(self.chunks.len());
        if out.len() >= remaining {
            self.chunks.extend_from_slice(&out[..remaining]);
            self.limit_reached = true;
        } else {
            self.chunks.extend_from_slice(&out);
        }
    }

    fn current_dbfs(&self) -> f32 {
        if !self.active {
            return -120.0;
        }
        let recent = self
            .meter_frames
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        if !recent.is_finite() || recent <= -119.0 {
            return -120.0;
        }
        (recent + METER_GAIN_DB).clamp(-120.0, 0.0)
    }
}

pub struct Recorder {
    /// Microphone chosen in Settings ("" = system default).
    pub device_name: String,
    /// Name of the device the current/last stream was actually opened on.
    active_device: Option<String>,
    shared: Arc<Mutex<Shared>>,
    stream: Option<cpal::Stream>,
}

impl Recorder {
    pub fn new(device_name: String) -> Self {
        Self {
            device_name,
            active_device: None,
            shared: Arc::new(Mutex::new(Shared::new(SAMPLE_RATE))),
            stream: None,
        }
    }

    /// Name of the microphone actually opened for the last recording.
    pub fn active_device(&self) -> Option<&str> {
        self.active_device.as_deref()
    }

    pub fn is_recording(&self) -> bool {
        self.shared.lock().map(|s| s.active).unwrap_or(false)
    }

    pub fn current_dbfs(&self) -> f32 {
        self.shared.lock().map(|s| s.current_dbfs()).unwrap_or(-120.0)
    }

    pub fn limit_reached(&self) -> bool {
        self.shared.lock().map(|s| s.limit_reached).unwrap_or(false)
    }

    pub fn duration(&self) -> f32 {
        self.shared
            .lock()
            .map(|s| s.chunks.len() as f32 / SAMPLE_RATE as f32)
            .unwrap_or(0.0)
    }

    pub fn start(&mut self) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        use cpal::SampleFormat;

        if self.is_recording() {
            return Ok(());
        }
        let host = cpal::default_host();
        let devices: Vec<_> = host
            .input_devices()
            .map(|it| it.collect::<Vec<_>>())
            .unwrap_or_default();
        let names: Vec<String> = devices.iter().map(|d| d.to_string()).collect();
        let device = match choose_device(&self.device_name, &names) {
            DeviceChoice::Default => host
                .default_input_device()
                .ok_or_else(|| "no default input device available".to_string())?,
            DeviceChoice::Named(index) => devices
                .into_iter()
                .nth(index)
                .ok_or_else(|| format!("microphone \"{}\" is not available", self.device_name))?,
            DeviceChoice::Missing => {
                // Never silently fall back to another microphone.
                crate::log::warn(
                    "s2t.audio",
                    &format!("Selected microphone \"{}\" is not available; recording not started", self.device_name),
                );
                return Err(format!(
                    "microphone \"{}\" is not available \u{2014} choose it again in Settings",
                    self.device_name
                ));
            }
        };
        let opened_name = device.to_string();
        let supported = device
            .default_input_config()
            .map_err(|e| format!("microphone \"{opened_name}\" could not be opened: {e}"))?;
        let in_rate = supported.sample_rate();
        let channels = supported.channels() as usize;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        let (in_rate_n, channels_n, format_n) = (in_rate, channels, format);

        let shared = Arc::new(Mutex::new(Shared::new(in_rate)));
        {
            let mut s = shared.lock().map_err(|_| "audio state poisoned".to_string())?;
            s.active = true;
            s.raw.clear();
            s.filtered.clear();
            s.chunks.clear();
            s.limit_reached = false;
            s.meter_frames.clear();
            s.meter_carry.clear();
            s.resample_pos = 0.0;
        }

        let err_fn = |e: cpal::Error| {
            crate::log::warn("s2t.audio", &format!("input stream error: {e}"));
        };

        fn downmix<T: Copy>(data: &[T], channels: usize, conv: impl Fn(T) -> f32) -> Vec<f32> {
            let ch = channels.max(1);
            data.chunks(ch)
                .map(|frame| frame.iter().map(|&v| conv(v)).sum::<f32>() / ch as f32)
                .collect()
        }

        let stream_result = match format {
            SampleFormat::F32 => {
                let s = shared.clone();
                device.build_input_stream::<f32, _, _>(
                    config,
                    move |data: &[f32], _| {
                        let mono = downmix(data, channels, |v| v);
                        if let Ok(mut sh) = s.lock() {
                            sh.push_mono(&mono);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I16 => {
                let s = shared.clone();
                device.build_input_stream::<i16, _, _>(
                    config,
                    move |data: &[i16], _| {
                        let mono = downmix(data, channels, |v| v as f32 / 32768.0);
                        if let Ok(mut sh) = s.lock() {
                            sh.push_mono(&mono);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::U16 => {
                let s = shared.clone();
                device.build_input_stream::<u16, _, _>(
                    config,
                    move |data: &[u16], _| {
                        let mono = downmix(data, channels, |v| (v as f32 - 32768.0) / 32768.0);
                        if let Ok(mut sh) = s.lock() {
                            sh.push_mono(&mono);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I32 => {
                let s = shared.clone();
                device.build_input_stream::<i32, _, _>(
                    config,
                    move |data: &[i32], _| {
                        let mono = downmix(data, channels, |v| v as f32 / 2147483648.0);
                        if let Ok(mut sh) = s.lock() {
                            sh.push_mono(&mono);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            other => {
                if let Ok(mut sh) = shared.lock() {
                    sh.active = false;
                }
                return Err(format!("unsupported microphone sample format: {other:?}"));
            }
        };

        let stream = match stream_result {
            Ok(stream) => stream,
            Err(e) => {
                if let Ok(mut sh) = shared.lock() {
                    sh.active = false;
                }
                return Err(format!("microphone \"{opened_name}\" could not be opened: {e}"));
            }
        };
        if let Err(e) = stream.play() {
            if let Ok(mut sh) = shared.lock() {
                sh.active = false;
            }
            return Err(format!("microphone \"{opened_name}\" could not be started: {e}"));
        }
        self.shared = shared;
        self.stream = Some(stream);
        self.active_device = Some(opened_name.clone());
        // One line per recording: which microphone is really being captured,
        // with its native format (sample rate / channels / sample format).
        crate::log::info(
            "s2t.audio",
            &format!(
                "Recording device: \"{opened_name}\" ({} Hz, {} ch, {:?}, cpal WASAPI default host)",
                in_rate_n, channels_n, format_n
            ),
        );
        Ok(())
    }

    pub fn stop(&mut self) -> Option<Vec<f32>> {
        let was_active = self.is_recording();
        if let Some(stream) = self.stream.take() {
            drop(stream);
        }
        let mut s = self.shared.lock().ok()?;
        if was_active {
            // Flush the box filter / resampler leftovers before sealing the buffer.
            s.flush();
        }
        s.active = false;
        if !was_active {
            return None;
        }
        let audio = std::mem::take(&mut s.chunks);
        if audio.is_empty() {
            None
        } else {
            Some(audio)
        }
    }

    pub fn discard(&mut self) {
        let _ = self.stop();
    }
}

/// Read a WAV file into 16 kHz mono f32 samples (in memory).
pub fn load_wav_file(path: &std::path::Path, target_rate: u32) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| format!("could not open WAV file: {e}"))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let rate = spec.sample_rate;
    let mono: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => {
            let all: Vec<f32> = reader
                .samples::<f32>()
                .map(|s| s.map_err(|e| format!("WAV decode error: {e}")))
                .collect::<Result<_, _>>()?;
            all.chunks(channels)
                .map(|c| c.iter().sum::<f32>() / channels as f32)
                .collect()
        }
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.max(1);
            let scale = 1.0f32 / (1u32 << (bits - 1)) as f32;
            let all: Vec<f32> = reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale).map_err(|e| format!("WAV decode error: {e}")))
                .collect::<Result<_, _>>()?;
            all.chunks(channels)
                .map(|c| c.iter().sum::<f32>() / channels as f32)
                .collect()
        }
    };
    if rate == target_rate {
        return Ok(mono);
    }
    // Linear resample for non-16k files.
    let step = rate as f64 / target_rate as f64;
    let out_len = ((mono.len() as f64) / step).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    let mut pos = 0.0f64;
    while out.len() < out_len && (pos as usize) + 1 < mono.len() {
        let i = pos.floor() as usize;
        let frac = (pos - i as f64) as f32;
        out.push(mono[i] * (1.0 - frac) + mono[i + 1] * frac);
        pos += step;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32, amp: f32) -> Vec<f32> {
        let n = (seconds * SAMPLE_RATE as f32) as usize;
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SAMPLE_RATE as f32).sin())
            .collect()
    }

    fn silence(seconds: f32) -> Vec<f32> {
        vec![0.0; (seconds * SAMPLE_RATE as f32) as usize]
    }

    #[test]
    fn split_audio_chunks_never_exceed_30_seconds() {
        let audio = vec![0.0f32; SAMPLE_RATE as usize * 75];
        let chunks = split_audio(&audio, SAMPLE_RATE, 30.0);
        let lens: Vec<usize> = chunks.iter().map(|c| c.len()).collect();
        assert_eq!(lens, vec![480_000, 480_000, 240_000]);
        assert!(chunks.iter().all(|c| c.len() <= 30 * SAMPLE_RATE as usize));
    }

    #[test]
    fn split_audio_exact_boundary_has_no_empty_tail() {
        let audio = vec![0.0f32; 30 * SAMPLE_RATE as usize];
        assert_eq!(split_audio(&audio, SAMPLE_RATE, 30.0).len(), 1);
        assert!(split_audio(&[], SAMPLE_RATE, 30.0).is_empty());
    }

    /// Expected shape: 160 ms kept before the first speech frame, 700 ms after
    /// the last one (`LEAD_PADDING_MS` / `TRAIL_PADDING_MS`).
    #[test]
    fn trim_silence_removes_leading_and_trailing_silence_with_separate_padding() {
        assert_eq!(LEAD_PADDING_MS, 160);
        assert_eq!(TRAIL_PADDING_MS, 700);
        let mut audio = silence(1.0);
        audio.extend(tone(1.0, 0.25));
        audio.extend(silence(1.0));
        let trimmed = trim_silence(&audio, SAMPLE_RATE).unwrap();
        // 1 s tone + 0.16 s lead padding + 0.70 s trail padding = 1.86 s kept.
        assert!(
            (trimmed.audio.len() as i64 - (1.86 * SAMPLE_RATE as f32) as i64).abs() <= 2,
            "kept {} samples",
            trimmed.audio.len()
        );
        // 1.0 s leading silence minus 0.16 s padding = 0.84 s trimmed from the start;
        // 0.30 s trailing silence remains inside the 0.70 s padding.
        assert!((trimmed.trimmed_start_s - 0.84).abs() < 0.021, "start trimmed {}", trimmed.trimmed_start_s);
        assert!((trimmed.trimmed_end_s - 0.30).abs() < 0.021, "end trimmed {}", trimmed.trimmed_end_s);
        let mean: f32 = trimmed.audio.iter().sum::<f32>() / trimmed.audio.len() as f32;
        assert!(mean.abs() < 1e-3, "DC removed, mean={mean}");
    }

    #[test]
    fn trim_silence_keeps_quiet_tail_above_old_threshold_cap() {
        // The adaptive threshold is capped at -35 dBFS (was -25 dBFS). A quiet
        // tail around -27 dBFS must still count as speech.
        assert!((VAD_MAX_RAISE_DB - 10.0).abs() < 1e-6);
        let mut audio = silence(0.5);
        audio.extend(tone(1.0, 0.25)); // loud speech ~ -15 dBFS
        audio.extend(tone(0.3, 0.06)); // quiet tail ~ -27 dBFS
        audio.extend(silence(1.0));
        let trimmed = trim_silence(&audio, SAMPLE_RATE).unwrap();
        // Last active frame is the end of the quiet tone (frame index 89):
        // end = (90 + 35) * 320 = 40000 samples; start = (25 - 8) * 320 = 5440.
        assert_eq!(trimmed.audio.len(), 40_000 - 5_440, "quiet tail must be kept");
        assert!((trimmed.trimmed_end_s - 0.30).abs() < 0.021, "end trimmed {}", trimmed.trimmed_end_s);
    }

    #[test]
    fn trim_silence_returns_none_for_pure_silence() {
        assert!(trim_silence(&silence(2.0), SAMPLE_RATE).is_none());
    }

    #[test]
    fn trim_silence_returns_none_for_quiet_noise_floor() {
        // Deterministic pseudo-random quiet noise around -70 dBFS.
        let mut state: u32 = 12345;
        let noise: Vec<f32> = (0..SAMPLE_RATE as usize * 2)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 0.0006
            })
            .collect();
        assert!(trim_silence(&noise, SAMPLE_RATE).is_none());
    }

    #[test]
    fn trim_silence_keeps_loud_audio_whole() {
        let trimmed = trim_silence(&tone(1.5, 0.3), SAMPLE_RATE).unwrap();
        assert!(trimmed.audio.len() >= (1.4 * SAMPLE_RATE as f32) as usize);
        assert!(trimmed.trimmed_start_s.abs() < 1e-6);
        assert!(trimmed.trimmed_end_s.abs() < 1e-6);
    }

    #[test]
    fn rms_dbfs_reference_levels() {
        assert!(rms_dbfs(&[0.0; 100]) <= -120.0);
        assert!(rms_dbfs(&[1.0; 100]).abs() < 1e-6);
        assert!((rms_dbfs(&[0.5; 100]) - (-6.0206)).abs() < 0.01);
    }

    #[test]
    fn meter_rises_with_speech_level_and_applies_display_gain() {
        let quiet = Shared::new(SAMPLE_RATE);
        let mut quiet = quiet;
        quiet.active = true;
        quiet.push_mono(&tone(1.0, 0.02));

        let mut loud = Shared::new(SAMPLE_RATE);
        loud.active = true;
        loud.push_mono(&tone(1.0, 0.20));

        let q = quiet.current_dbfs();
        let l = loud.current_dbfs();
        // Raw RMS of a 0.2 sine is about -17 dBFS; the meter adds METER_GAIN_DB.
        let raw_loud = 20.0 * (0.20 / 2.0f32.sqrt()).log10();
        assert!((l - (raw_loud + METER_GAIN_DB).min(0.0)).abs() < 1.0);
        assert!(q < l);
        assert!(q > -50.0 && q < 0.0);
        assert!(l > -50.0 && l <= 0.0);
    }

    #[test]
    fn meter_follows_recent_audio_not_the_peak_forever() {
        let mut s = Shared::new(SAMPLE_RATE);
        s.active = true;
        s.push_mono(&tone(0.5, 0.2));
        let loud = s.current_dbfs();
        assert!(loud > -20.0);
        s.push_mono(&vec![0.0f32; SAMPLE_RATE as usize / 5]);
        assert!(s.current_dbfs() <= -120.0);
    }

    #[test]
    fn meter_is_zero_without_audio() {
        let s = Shared::new(SAMPLE_RATE);
        assert!(s.current_dbfs() <= -120.0);
        let mut s = Shared::new(SAMPLE_RATE);
        s.active = true;
        s.push_mono(&vec![0.0f32; SAMPLE_RATE as usize / 2]);
        assert!(s.current_dbfs() <= -120.0);
    }

    #[test]
    fn shared_resamples_48k_to_16k() {
        let mut s = Shared::new(48_000);
        s.active = true;
        let one_second_48k: Vec<f32> = (0..48_000)
            .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        s.push_mono(&one_second_48k);
        assert!((s.chunks.len() as i64 - 16_000).abs() <= 2, "got {} samples", s.chunks.len());
        assert!(s.current_dbfs() > -20.0);
    }

    #[test]
    fn choose_device_never_falls_back_for_a_missing_microphone() {
        let names: Vec<String> = vec![
            "Microphone (Logitech PRO X)".into(),
            "Microphone (USB Device)".into(),
        ];
        // Empty setting = explicit "System default".
        assert_eq!(choose_device("", &names), DeviceChoice::Default);
        assert_eq!(choose_device("   ", &names), DeviceChoice::Default);
        // Exact name match picks that device.
        assert_eq!(choose_device("Microphone (USB Device)", &names), DeviceChoice::Named(1));
        assert_eq!(choose_device("Microphone (Logitech PRO X)", &names), DeviceChoice::Named(0));
        // A configured microphone that is not connected must NOT fall back.
        assert_eq!(choose_device("Microphone (USB Device)", &[]), DeviceChoice::Missing);
        assert_eq!(
            choose_device("Microphone (USB Device)", &names[..1]),
            DeviceChoice::Missing
        );
        assert_eq!(choose_device("microphone (usb device)", &names), DeviceChoice::Missing);
    }

    #[test]
    fn flush_appends_remaining_resampler_samples() {
        let mut s = Shared::new(48_000);
        s.active = true;
        let one_second_48k: Vec<f32> = (0..48_000)
            .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        s.push_mono(&one_second_48k);
        let before = s.chunks.len();
        assert!(before < 16_000, "last sample is still pending before flush ({before})");
        s.flush();
        assert_eq!(s.chunks.len(), 16_000, "flush must deliver every sample");
        assert!(s.filtered.is_empty() && s.raw.is_empty());
    }
}


