use crate::config::AppConfig;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

pub const TARGET_SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, Serialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

pub fn list_output_devices() -> Vec<AudioDeviceInfo> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|d| d.name().ok())
        .unwrap_or_default();

    let mut out = Vec::new();
    if let Ok(devices) = host.output_devices() {
        for dev in devices {
            if let Ok(name) = dev.name() {
                let is_default = !default_name.is_empty() && name == default_name;
                out.push(AudioDeviceInfo { name, is_default });
            }
        }
    }
    out
}

pub fn resample_mono_to_16k_pcm16(mono: &[f32], orig_rate: usize) -> Vec<i16> {
    if mono.is_empty() || orig_rate == 0 {
        return Vec::new();
    }
    if orig_rate == TARGET_SAMPLE_RATE {
        return mono
            .iter()
            .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
            .collect();
    }
    let target_len = ((mono.len() as f64) * (TARGET_SAMPLE_RATE as f64) / (orig_rate as f64))
        .round()
        .max(1.0) as usize;
    let mut out = Vec::with_capacity(target_len);
    let ratio = orig_rate as f64 / TARGET_SAMPLE_RATE as f64;
    for i in 0..target_len {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(mono.len() - 1);
        let next = (idx + 1).min(mono.len() - 1);
        let frac = (pos - idx as f64) as f32;
        let sample = mono[idx] + (mono[next] - mono[idx]) * frac;
        out.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    out
}

struct VadState {
    preroll: VecDeque<f32>,
    speech_buf: Vec<f32>,
    in_speech: bool,
    speech_start: Instant,
    last_voice: Instant,
    last_level_emit: Instant,
}

impl VadState {
    fn new(orig_rate: usize) -> Self {
        let preroll_cap = (orig_rate as f32 * 0.35) as usize;
        Self {
            preroll: VecDeque::with_capacity(preroll_cap.max(1024)),
            speech_buf: Vec::new(),
            in_speech: false,
            speech_start: Instant::now(),
            last_voice: Instant::now(),
            last_level_emit: Instant::now(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_mono(
        &mut self,
        mono: &[f32],
        orig_rate: usize,
        cfg: &AppConfig,
        echo_gated: bool,
        on_chunk: &UnboundedSender<Vec<i16>>,
        on_level: &dyn Fn(f32),
    ) {
        if mono.is_empty() {
            return;
        }
        let rms = (mono.iter().map(|&s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
        let now = Instant::now();
        if now.duration_since(self.last_level_emit) >= Duration::from_millis(55) {
            self.last_level_emit = now;
            on_level(rms);
        }

        if cfg.echo_gate_enabled && echo_gated {
            if self.in_speech && !self.speech_buf.is_empty() {
                self.flush(orig_rate, cfg.vad_min_speech_ms, on_chunk);
            }
            self.in_speech = false;
            self.speech_buf.clear();
            self.preroll.clear();
            return;
        }

        let preroll_max = ((orig_rate as f32 * 0.35) as usize).max(512);
        if rms >= cfg.vad_energy_threshold {
            if !self.in_speech {
                self.in_speech = true;
                self.speech_start = now;
                self.speech_buf.extend(self.preroll.iter().copied());
            }
            self.speech_buf.extend_from_slice(mono);
            self.last_voice = now;
        } else if self.in_speech {
            self.speech_buf.extend_from_slice(mono);
            let silence_ms = now.duration_since(self.last_voice).as_millis() as u64;
            let phrase_ms = now.duration_since(self.speech_start).as_millis() as u64;
            if silence_ms >= cfg.vad_silence_ms || phrase_ms >= cfg.vad_max_phrase_ms {
                self.flush(orig_rate, cfg.vad_min_speech_ms, on_chunk);
                self.in_speech = false;
                self.speech_buf.clear();
                self.preroll.clear();
            }
        } else {
            for &s in mono {
                if self.preroll.len() >= preroll_max {
                    self.preroll.pop_front();
                }
                self.preroll.push_back(s);
            }
        }

        if self.in_speech && (now.duration_since(self.speech_start).as_millis() as u64) >= cfg.vad_max_phrase_ms {
            self.flush(orig_rate, cfg.vad_min_speech_ms, on_chunk);
            self.in_speech = false;
            self.speech_buf.clear();
            self.preroll.clear();
        }
    }

    fn flush(&mut self, orig_rate: usize, min_speech_ms: u64, on_chunk: &UnboundedSender<Vec<i16>>) {
        let dur_ms = (self.speech_buf.len() as f64 / orig_rate as f64 * 1000.0) as u64;
        if dur_ms < min_speech_ms {
            return;
        }
        let pcm16 = resample_mono_to_16k_pcm16(&self.speech_buf, orig_rate);
        if !pcm16.is_empty() {
            let _ = on_chunk.send(pcm16);
        }
    }
}

pub fn spawn_loopback_capture<F, G, E>(
    stop_flag: Arc<AtomicBool>,
    cfg_lock: Arc<RwLock<AppConfig>>,
    chunk_tx: UnboundedSender<Vec<i16>>,
    is_echo_gated: G,
    on_level: F,
    on_error: E,
) -> std::thread::JoinHandle<()>
where
    F: Fn(f32) + Send + Sync + 'static,
    G: Fn() -> bool + Send + Sync + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let wanted = cfg_lock.read().audio_device_name.clone();

        let device = if !wanted.is_empty() {
            host.output_devices()
                .ok()
                .and_then(|mut ds| ds.find(|d| d.name().ok().as_deref() == Some(wanted.as_str())))
                .or_else(|| host.default_output_device())
        } else {
            host.default_output_device()
        };

        let Some(device) = device else {
            on_error("Không tìm thấy thiết bị âm thanh phát ra để thu WASAPI Loopback.".into());
            return;
        };

        let supported = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                on_error(format!("Không thể lấy cấu hình âm thanh loopback: {e}"));
                return;
            }
        };

        let sample_format = supported.sample_format();
        let config = supported.config();
        let channels = config.channels.max(1) as usize;
        let orig_rate = config.sample_rate.0.max(8000) as usize;

        let vad = Arc::new(parking_lot::Mutex::new(VadState::new(orig_rate)));
        let on_level = Arc::new(on_level);
        let is_echo_gated = Arc::new(is_echo_gated);
        let on_error_cb = Arc::new(on_error);

        let err_cb_ref = on_error_cb.clone();
        let err_fn = move |err| {
            err_cb_ref(format!("WASAPI loopback stream error: {err}"));
        };

        let stream_res = match sample_format {
            SampleFormat::F32 => {
                let vad = vad.clone();
                let cfg_lock = cfg_lock.clone();
                let chunk_tx = chunk_tx.clone();
                let on_level = on_level.clone();
                let is_echo_gated = is_echo_gated.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        let mono = downmix_f32(data, channels);
                        let cfg = cfg_lock.read().clone();
                        vad.lock().push_mono(
                            &mono,
                            orig_rate,
                            &cfg,
                            is_echo_gated(),
                            &chunk_tx,
                            &*on_level,
                        );
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I16 => {
                let vad = vad.clone();
                let cfg_lock = cfg_lock.clone();
                let chunk_tx = chunk_tx.clone();
                let on_level = on_level.clone();
                let is_echo_gated = is_echo_gated.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[i16], _| {
                        let mono = downmix_i16(data, channels);
                        let cfg = cfg_lock.read().clone();
                        vad.lock().push_mono(
                            &mono,
                            orig_rate,
                            &cfg,
                            is_echo_gated(),
                            &chunk_tx,
                            &*on_level,
                        );
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::U16 => {
                let vad = vad.clone();
                let cfg_lock = cfg_lock.clone();
                let chunk_tx = chunk_tx.clone();
                let on_level = on_level.clone();
                let is_echo_gated = is_echo_gated.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[u16], _| {
                        let mono = downmix_u16(data, channels);
                        let cfg = cfg_lock.read().clone();
                        vad.lock().push_mono(
                            &mono,
                            orig_rate,
                            &cfg,
                            is_echo_gated(),
                            &chunk_tx,
                            &*on_level,
                        );
                    },
                    err_fn,
                    None,
                )
            }
            other => {
                on_error_cb(format!("Unsupported loopback format: {other:?}"));
                return;
            }
        };

        let stream = match stream_res {
            Ok(s) => s,
            Err(e) => {
                on_error_cb(format!("Không thể mở WASAPI loopback stream: {e}"));
                return;
            }
        };

        if let Err(e) = stream.play() {
            on_error_cb(format!("Stream play error: {e}"));
            return;
        }

        while !stop_flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(stream);
        on_level(0.0);
    })
}

fn downmix_f32(data: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return data.to_vec();
    }
    data.chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

fn downmix_i16(data: &[i16], channels: usize) -> Vec<f32> {
    data.chunks_exact(channels)
        .map(|frame| frame.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / channels as f32)
        .collect()
}

fn downmix_u16(data: &[u16], channels: usize) -> Vec<f32> {
    data.chunks_exact(channels)
        .map(|frame| {
            frame
                .iter()
                .map(|&s| (s as f32 - 32768.0) / 32768.0)
                .sum::<f32>()
                / channels as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_48k_to_16k_length() {
        let input = vec![0.25f32; 4800]; // 0.1s at 48kHz
        let out = resample_mono_to_16k_pcm16(&input, 48_000);
        assert_eq!(out.len(), 1600);
    }
}
