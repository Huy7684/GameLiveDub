use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use rodio::{buffer::SamplesBuffer, Decoder, OutputStream, Sink, Source};
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Mutex as AsyncMutex;

pub fn split_tts_chunks_fast_first(text: &str, first_max: usize, rest_max: usize) -> Vec<String> {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Vec::new();
    }
    if cleaned.chars().count() <= first_max {
        return vec![cleaned];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in cleaned.split_whitespace() {
        let limit = if chunks.is_empty() { first_max } else { rest_max };
        let next_len = current.chars().count() + word.chars().count() + 1;
        if next_len > limit && !current.is_empty() {
            chunks.push(current.trim().to_string());
            current.clear();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);

        let ends_clause = word.ends_with([',', '.', '!', '?', ';', '…']);
        let min_clause = if chunks.is_empty() { 18 } else { 32 };
        if ends_clause && current.chars().count() >= min_clause {
            chunks.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }
    chunks
}

pub fn split_tts_chunks(text: &str, max_len: usize) -> Vec<String> {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Vec::new();
    }
    if cleaned.chars().count() <= max_len {
        return vec![cleaned];
    }

    // Prefer splitting at natural clause boundaries first so chunk 0 speaks as quickly as possible
    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in cleaned.split_whitespace() {
        let next_len = current.chars().count() + word.chars().count() + 1;
        if next_len > max_len && !current.is_empty() {
            chunks.push(current.trim().to_string());
            current.clear();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);

        let ends_clause = word.ends_with([',', '.', '!', '?', ';', '…']);
        if ends_clause && current.chars().count() >= 32 {
            chunks.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }
    chunks
}

enum AudioPayload {
    Mp3(Vec<u8>),
    Pcm {
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
    },
}

enum PlayerCmd {
    Play {
        payload: AudioPayload,
        volume: f32,
        speed: f32,
        interrupt: bool,
    },
    StopAll,
}

type Mp3Cache = Arc<Mutex<(HashMap<(String, String), Vec<u8>>, VecDeque<(String, String)>)>>;
type PcmCache = Arc<Mutex<(HashMap<String, (Vec<f32>, u32)>, VecDeque<String>)>>;

pub struct TtsEngine {
    muted: Arc<AtomicBool>,
    speaking_until: Arc<Mutex<Instant>>,
    is_playing: Arc<AtomicBool>,
    speech_gen: Arc<AtomicU64>,
    enqueue_lock: Arc<AsyncMutex<()>>,
    pending_sentences: Arc<AtomicUsize>,
    sink_depth: Arc<AtomicUsize>,
    player_tx: Sender<PlayerCmd>,
    cache: Mp3Cache,
    pcm_cache: PcmCache,
}

impl TtsEngine {
    pub fn new() -> Self {
        let muted = Arc::new(AtomicBool::new(false));
        let is_playing = Arc::new(AtomicBool::new(false));
        let speaking_until = Arc::new(Mutex::new(Instant::now()));
        let speech_gen = Arc::new(AtomicU64::new(0));
        let enqueue_lock = Arc::new(AsyncMutex::new(()));
        let pending_sentences = Arc::new(AtomicUsize::new(0));
        let sink_depth = Arc::new(AtomicUsize::new(0));
        let cache = Arc::new(Mutex::new((HashMap::new(), VecDeque::with_capacity(128))));
        let pcm_cache = Arc::new(Mutex::new((HashMap::new(), VecDeque::with_capacity(128))));
        let (tx, rx) = mpsc::channel::<PlayerCmd>();

        let playing_flag = is_playing.clone();
        let until_lock = speaking_until.clone();
        let depth_flag = sink_depth.clone();

        std::thread::spawn(move || {
            let Ok((_stream, handle)) = OutputStream::try_default() else {
                return;
            };
            let Ok(mut sink) = Sink::try_new(&handle) else {
                return;
            };

            loop {
                match rx.recv_timeout(Duration::from_millis(60)) {
                    Ok(PlayerCmd::Play {
                        payload,
                        volume,
                        speed,
                        interrupt,
                    }) => {
                        if interrupt {
                            sink.clear();
                            if let Ok(new_sink) = Sink::try_new(&handle) {
                                sink = new_sink;
                            }
                        }
                        let queued = sink.len();
                        let effective_speed = if !interrupt && queued >= 2 {
                            (speed * 1.15).clamp(0.75, 2.35)
                        } else if !interrupt && queued == 1 {
                            (speed * 1.07).clamp(0.75, 2.30)
                        } else {
                            speed.clamp(0.75, 2.20)
                        };
                        sink.set_volume(volume.clamp(0.0, 1.0));
                        match payload {
                            AudioPayload::Mp3(mp3) => {
                                if let Some(voiced) = build_voiced_tts_source(&mp3, effective_speed) {
                                    sink.set_speed(1.0);
                                    sink.append(voiced);
                                    sink.play();
                                    depth_flag.store(sink.len(), Ordering::Relaxed);
                                    playing_flag.store(true, Ordering::Relaxed);
                                } else if let Ok(source) = Decoder::new(Cursor::new(mp3)) {
                                    sink.set_speed(effective_speed.clamp(0.75, 1.65));
                                    sink.append(source);
                                    sink.play();
                                    depth_flag.store(sink.len(), Ordering::Relaxed);
                                    playing_flag.store(true, Ordering::Relaxed);
                                }
                            }
                            AudioPayload::Pcm {
                                samples,
                                sample_rate,
                                channels,
                            } => {
                                if let Some(voiced) =
                                    build_voiced_pcm_source(&samples, channels, sample_rate, effective_speed)
                                {
                                    sink.set_speed(1.0);
                                    sink.append(voiced);
                                    sink.play();
                                    depth_flag.store(sink.len(), Ordering::Relaxed);
                                    playing_flag.store(true, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    Ok(PlayerCmd::StopAll) => {
                        sink.clear();
                        if let Ok(new_sink) = Sink::try_new(&handle) {
                            sink = new_sink;
                        }
                        depth_flag.store(0, Ordering::Relaxed);
                        if playing_flag.swap(false, Ordering::Relaxed) {
                            *until_lock.lock() = Instant::now() + Duration::from_millis(320);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let len = sink.len();
                        depth_flag.store(len, Ordering::Relaxed);
                        if len == 0 {
                            if playing_flag.swap(false, Ordering::Relaxed) {
                                *until_lock.lock() = Instant::now() + Duration::from_millis(320);
                            }
                        } else {
                            playing_flag.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Self {
            muted,
            speaking_until,
            is_playing,
            speech_gen,
            enqueue_lock,
            pending_sentences,
            sink_depth,
            player_tx: tx,
            cache,
            pcm_cache,
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        if muted {
            self.speech_gen.fetch_add(1, Ordering::SeqCst);
            self.stop_current();
        }
    }

    pub fn stop_current(&self) {
        self.speech_gen.fetch_add(1, Ordering::SeqCst);
        let _ = self.player_tx.send(PlayerCmd::StopAll);
    }

    pub fn is_speaking_or_cooldown(&self) -> bool {
        self.is_playing.load(Ordering::Relaxed) || Instant::now() < *self.speaking_until.lock()
    }

    /// Fire-and-forget ultra-low-latency dubbing:
    /// - If `interrupt_previous_tts` is enabled, cancels older speech immediately.
    /// - Otherwise finishes speaking the current sentence cleanly and caps queue depth so fast games don't fall behind.
    pub fn speak_detached(&self, app: AppHandle, client: Client, text: String, cfg: AppConfig) {
        if !cfg.dubbing_enabled || self.is_muted() {
            return;
        }
        let my_gen = if cfg.interrupt_previous_tts {
            let g = self.speech_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.player_tx.send(PlayerCmd::StopAll);
            self.pending_sentences.store(0, Ordering::SeqCst);
            g
        } else {
            if self.pending_sentences.load(Ordering::Relaxed) >= 2
                || self.sink_depth.load(Ordering::Relaxed) >= 4
            {
                return;
            }
            self.speech_gen.load(Ordering::SeqCst)
        };

        self.pending_sentences.fetch_add(1, Ordering::SeqCst);
        let muted = self.muted.clone();
        let speech_gen = self.speech_gen.clone();
        let enqueue_lock = self.enqueue_lock.clone();
        let pending_sentences = self.pending_sentences.clone();
        let player_tx = self.player_tx.clone();
        let cache = self.cache.clone();
        let pcm_cache = self.pcm_cache.clone();

        tauri::async_runtime::spawn(async move {
            let res = speak_with_shared(
                &client,
                &text,
                &cfg,
                my_gen,
                &muted,
                &speech_gen,
                &enqueue_lock,
                &player_tx,
                &cache,
                &pcm_cache,
            )
            .await;
            pending_sentences.fetch_sub(1, Ordering::SeqCst);
            if let Err(err) = res {
                let _ = app.emit("pipeline-error", format!("TTS error: {err}"));
            }
        });
    }

    pub async fn speak(&self, client: &Client, text: &str, cfg: &AppConfig) -> Result<(), String> {
        if !cfg.dubbing_enabled || self.is_muted() {
            return Ok(());
        }
        let my_gen = if cfg.interrupt_previous_tts {
            let g = self.speech_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.player_tx.send(PlayerCmd::StopAll);
            g
        } else {
            self.speech_gen.load(Ordering::SeqCst)
        };
        speak_with_shared(
            client,
            text,
            cfg,
            my_gen,
            &self.muted,
            &self.speech_gen,
            &self.enqueue_lock,
            &self.player_tx,
            &self.cache,
            &self.pcm_cache,
        )
        .await
    }
}

async fn fetch_mp3_cached(
    client: &Client,
    cache: &Mp3Cache,
    lang: &str,
    chunk: &str,
) -> Result<Vec<u8>, String> {
    let key = (lang.to_string(), chunk.to_string());
    if let Some(hit) = cache.lock().0.get(&key).cloned() {
        return Ok(hit);
    }

    let resp = client
        .get("https://translate.google.com/translate_tts")
        .timeout(Duration::from_millis(1500))
        .query(&[
            ("ie", "UTF-8"),
            ("tl", lang),
            ("client", "tw-ob"),
            ("ttsspeed", "1"),
            ("q", chunk),
        ])
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .map_err(|e| format!("Google TTS error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Google TTS HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Google TTS bytes error: {e}"))?
        .to_vec();
    if !bytes.is_empty() {
        let mut guard = cache.lock();
        if guard.0.len() >= 128 {
            if let Some(old) = guard.1.pop_front() {
                guard.0.remove(&old);
            }
        }
        guard.0.insert(key.clone(), bytes.clone());
        guard.1.push_back(key);
    }
    Ok(bytes)
}

async fn synthesize_vi_pcm_cached(
    pcm_cache: &PcmCache,
    chunk: &str,
) -> Result<(Vec<f32>, u32), String> {
    if let Some(hit) = pcm_cache.lock().0.get(chunk).cloned() {
        return Ok(hit);
    }
    let chunk_owned = chunk.to_string();
    let (samples, sr) =
        tokio::task::spawn_blocking(move || crate::tts_offline::synthesize_vietnamese(&chunk_owned))
            .await
            .map_err(|e| format!("Offline TTS join error: {e}"))??;
    if !samples.is_empty() {
        let mut guard = pcm_cache.lock();
        if guard.0.len() >= 128 {
            if let Some(old) = guard.1.pop_front() {
                guard.0.remove(&old);
            }
        }
        guard
            .0
            .insert(chunk.to_string(), (samples.clone(), sr));
        guard.1.push_back(chunk.to_string());
    }
    Ok((samples, sr))
}

#[allow(clippy::too_many_arguments)]
async fn speak_with_shared(
    client: &Client,
    text: &str,
    cfg: &AppConfig,
    my_gen: u64,
    muted: &Arc<AtomicBool>,
    speech_gen: &Arc<AtomicU64>,
    enqueue_lock: &Arc<AsyncMutex<()>>,
    player_tx: &Sender<PlayerCmd>,
    cache: &Mp3Cache,
    pcm_cache: &PcmCache,
) -> Result<(), String> {
    let chunks = split_tts_chunks_fast_first(text, 56, 135);
    if chunks.is_empty() {
        return Ok(());
    }
    let lang = if cfg.target_lang.trim().is_empty() {
        "vi"
    } else {
        cfg.target_lang.trim()
    };
    let vol = cfg.tts_volume as f32 / 100.0;
    let speed = cfg.tts_speed.clamp(0.75, 2.20);

    let prefer_offline_vi = lang.eq_ignore_ascii_case("vi")
        && crate::tts_offline::is_available()
        && cfg.tts_engine != "google_tts";

    if prefer_offline_vi {
        if chunks.len() == 1 {
            if let Ok((samples, sr)) = synthesize_vi_pcm_cached(pcm_cache, &chunks[0]).await {
                if muted.load(Ordering::Relaxed) || speech_gen.load(Ordering::Relaxed) != my_gen {
                    return Ok(());
                }
                if !samples.is_empty() {
                    let _guard = enqueue_lock.lock().await;
                    let _ = player_tx.send(PlayerCmd::Play {
                        payload: AudioPayload::Pcm {
                            samples,
                            sample_rate: sr,
                            channels: 1,
                        },
                        volume: vol,
                        speed,
                        interrupt: cfg.interrupt_previous_tts,
                    });
                }
                return Ok(());
            }
        } else {
            let _guard = enqueue_lock.lock().await;
            let mut offline_ok = true;
            for (idx, chunk) in chunks.iter().enumerate() {
                if muted.load(Ordering::Relaxed) || speech_gen.load(Ordering::Relaxed) != my_gen {
                    return Ok(());
                }
                match synthesize_vi_pcm_cached(pcm_cache, chunk).await {
                    Ok((samples, sr)) => {
                        if muted.load(Ordering::Relaxed)
                            || speech_gen.load(Ordering::Relaxed) != my_gen
                        {
                            return Ok(());
                        }
                        if !samples.is_empty() {
                            let _ = player_tx.send(PlayerCmd::Play {
                                payload: AudioPayload::Pcm {
                                    samples,
                                    sample_rate: sr,
                                    channels: 1,
                                },
                                volume: vol,
                                speed,
                                interrupt: idx == 0 && cfg.interrupt_previous_tts,
                            });
                        }
                    }
                    Err(_) if idx == 0 => {
                        offline_ok = false;
                        break;
                    }
                    Err(_) => break,
                }
            }
            if offline_ok {
                return Ok(());
            }
        }
    }

    // Prefetch up to 3 clauses concurrently BEFORE acquiring the enqueue lock so slow HTTP
    // never stalls subsequent sentences.
    let mut handles = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let c = client.clone();
        let ch = cache.clone();
        let l = lang.to_string();
        handles.push(tauri::async_runtime::spawn(async move {
            fetch_mp3_cached(&c, &ch, &l, &chunk).await
        }));
    }

    let mut fetched_chunks = Vec::with_capacity(handles.len());
    for h in handles {
        if muted.load(Ordering::Relaxed) || speech_gen.load(Ordering::Relaxed) != my_gen {
            return Ok(());
        }
        let bytes = h
            .await
            .map_err(|e| format!("TTS prefetch join: {e}"))??;
        if bytes.is_empty()
            || muted.load(Ordering::Relaxed)
            || speech_gen.load(Ordering::Relaxed) != my_gen
        {
            return Ok(());
        }
        fetched_chunks.push(bytes);
    }

    // Hold enqueue_lock only for instant channel sends so chunks of one sentence never interleave
    let _guard = enqueue_lock.lock().await;
    for (idx, bytes) in fetched_chunks.into_iter().enumerate() {
        if muted.load(Ordering::Relaxed) || speech_gen.load(Ordering::Relaxed) != my_gen {
            break;
        }
        let _ = player_tx.send(PlayerCmd::Play {
            payload: AudioPayload::Mp3(bytes),
            volume: vol,
            speed,
            interrupt: idx == 0 && cfg.interrupt_previous_tts,
        });
    }
    Ok(())
}

const WARM_PITCH_FACTOR: f32 = 0.94;

/// Strips dead leading/trailing MP3 silence and applies tiny anti-click edge fades.
fn trim_silence_frames(samples: &[f32], channels: usize, sample_rate: u32) -> Vec<f32> {
    let ch = channels.max(1);
    let total_frames = samples.len() / ch;
    let min_frames = (sample_rate as usize) / 10;
    if total_frames <= min_frames {
        return samples.to_vec();
    }

    let mut first_active = total_frames;
    let mut last_active = 0usize;
    for f in 0..total_frames {
        let base = f * ch;
        let peak = samples[base..base + ch]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        if peak >= 0.010 {
            if first_active == total_frames {
                first_active = f;
            }
            last_active = f;
        }
    }

    if first_active >= last_active {
        return samples.to_vec();
    }

    let pad_start = (sample_rate as usize) / 100;
    let pad_end = (sample_rate as usize) / 55;
    let start_f = first_active.saturating_sub(pad_start);
    let end_f = (last_active + 1 + pad_end).min(total_frames);
    if end_f.saturating_sub(start_f) <= min_frames {
        return samples.to_vec();
    }

    let mut out = samples[start_f * ch..end_f * ch].to_vec();
    let out_frames = out.len() / ch;
    let fade_in = ((sample_rate as usize) / 200).min(out_frames / 4);
    let fade_out = ((sample_rate as usize) / 125).min(out_frames / 4);
    for i in 0..fade_in {
        let g = i as f32 / fade_in.max(1) as f32;
        for c in 0..ch {
            out[i * ch + c] *= g;
        }
    }
    for i in 0..fade_out {
        let g = i as f32 / fade_out.max(1) as f32;
        let f = out_frames - 1 - i;
        for c in 0..ch {
            out[f * ch + c] *= g;
        }
    }
    out
}

/// Time-scales speech via WSOLA (50% Hann overlap-add with NCC phase alignment)
/// so playback speeds up cleanly without turning the voice into a high-pitched chipmunk.
fn wsola_stretch_frames(
    samples: &[f32],
    channels: usize,
    sample_rate: u32,
    tempo: f32,
) -> Vec<f32> {
    let ch = channels.max(1);
    let tempo = tempo.clamp(0.70, 2.60);
    if (tempo - 1.0).abs() < 0.02 {
        return samples.to_vec();
    }

    let in_frames = samples.len() / ch;
    // 26ms crisp window keeps Vietnamese syllables distinct even at 1.70x–2.20x speed
    let win_len = (((sample_rate as f32) * 0.026).round() as usize).max(64) & !1;
    let syn_hop = win_len / 2;
    if in_frames < win_len * 2 {
        return samples.to_vec();
    }

    let hann: Vec<f32> = (0..win_len)
        .map(|i| 0.5 * (1.0 - ((2.0 * std::f32::consts::PI * (i as f32)) / (win_len as f32)).cos()))
        .collect();

    let mut mono = Vec::with_capacity(in_frames);
    let inv_ch = 1.0 / ch as f32;
    for f in 0..in_frames {
        let base = f * ch;
        let sum: f32 = samples[base..base + ch].iter().sum();
        mono.push(sum * inv_ch);
    }

    let est_out_frames = ((in_frames as f32 / tempo).ceil() as usize) + win_len * 2;
    let mut out = vec![0.0f32; est_out_frames * ch];

    // Block 0
    for i in 0..win_len {
        let w = hann[i];
        for c in 0..ch {
            out[i * ch + c] += samples[i * ch + c] * w;
        }
    }

    let search_rad = ((sample_rate as f32) * 0.010).round() as usize;
    let ana_hop_f = (syn_hop as f32) * tempo;
    let max_start = in_frames - win_len;

    let mut nat_pos = syn_hop;
    let mut out_pos = syn_hop;
    let mut k = 1usize;

    loop {
        let nom_pos = (k as f32 * ana_hop_f).round() as usize;
        if nom_pos > max_start || nat_pos + syn_hop > in_frames {
            break;
        }

        let search_lo = nom_pos.saturating_sub(search_rad);
        let search_hi = (nom_pos + search_rad).min(max_start);

        let ref_e: f32 = (0..syn_hop)
            .step_by(2)
            .map(|i| {
                let v = mono[nat_pos + i];
                v * v
            })
            .sum();

        let best_pos = if ref_e <= 1e-6 {
            nom_pos
        } else {
            let mut best_idx = nom_pos;
            let mut best_score = f32::NEG_INFINITY;
            for cand in search_lo..=search_hi {
                let mut dot = 0.0f32;
                let mut cand_e = 0.0f32;
                for i in (0..syn_hop).step_by(2) {
                    let r = mono[nat_pos + i];
                    let x = mono[cand + i];
                    dot += r * x;
                    cand_e += x * x;
                }
                let denom = (ref_e * cand_e).sqrt() + 1e-6;
                let score = dot / denom;
                if score > best_score {
                    best_score = score;
                    best_idx = cand;
                }
            }
            best_idx
        };

        let needed = (out_pos + win_len) * ch;
        if out.len() < needed {
            out.resize(needed, 0.0);
        }
        for i in 0..win_len {
            let w = hann[i];
            for c in 0..ch {
                out[(out_pos + i) * ch + c] += samples[(best_pos + i) * ch + c] * w;
            }
        }

        nat_pos = best_pos + syn_hop;
        out_pos += syn_hop;
        k += 1;
    }

    out.truncate((out_pos + syn_hop).min(out.len() / ch) * ch);
    out
}

/// Applies calm high-shelf de-harshness (~-1.8 dB above 3.6 kHz) + consonant-clear
/// RMS leveling so 1.70x+ dubbing stays natural, intelligible, and easy to listen to.
fn shape_voice_tone(samples: &mut [f32], channels: usize, sample_rate: u32) {
    let ch = channels.max(1);
    if samples.is_empty() {
        return;
    }

    let lp_alpha =
        1.0 - (-2.0 * std::f32::consts::PI * 3600.0 / (sample_rate.max(8000) as f32)).exp();
    let mut lp_state = vec![0.0f32; ch];
    let mut sum_sq = 0.0f64;

    for frame in samples.chunks_exact_mut(ch) {
        for (c, s) in frame.iter_mut().enumerate() {
            lp_state[c] += lp_alpha * (*s - lp_state[c]);
            let warm = 0.82 * *s + 0.18 * lp_state[c];
            *s = warm;
            sum_sq += (warm as f64) * (warm as f64);
        }
    }

    let rms = (sum_sq / (samples.len() as f64)).sqrt() as f32;
    let gain = if rms > 0.01 {
        (0.18 / rms).clamp(0.85, 1.65)
    } else {
        1.0
    };

    for s in samples.iter_mut() {
        let mut x = *s * gain;
        if x.abs() > 0.90 {
            x = x.signum() * (0.90 + 0.08 * ((x.abs() - 0.90) / 0.08).tanh());
        }
        *s = x.clamp(-0.98, 0.98);
    }
}

fn build_voiced_pcm_source(
    raw: &[f32],
    channels: u16,
    sample_rate: u32,
    target_speed: f32,
) -> Option<SamplesBuffer<f32>> {
    if raw.is_empty() {
        return None;
    }
    let ch = channels.max(1);
    let sr = sample_rate.max(8000);
    let trimmed = trim_silence_frames(raw, ch as usize, sr);
    let wsola_tempo = (target_speed / WARM_PITCH_FACTOR).clamp(0.70, 2.60);
    let mut stretched = wsola_stretch_frames(&trimmed, ch as usize, sr, wsola_tempo);
    shape_voice_tone(&mut stretched, ch as usize, sr);
    let warm_rate = ((sr as f32) * WARM_PITCH_FACTOR)
        .round()
        .clamp(8000.0, 96000.0) as u32;
    Some(SamplesBuffer::new(ch, warm_rate, stretched))
}

fn build_voiced_tts_source(mp3: &[u8], target_speed: f32) -> Option<SamplesBuffer<f32>> {
    let cursor = Cursor::new(mp3.to_vec());
    let decoder = Decoder::new(cursor).ok()?;
    let channels = decoder.channels().max(1);
    let sample_rate = decoder.sample_rate().max(8000);
    let raw: Vec<f32> = decoder.map(|s| (s as f32) / 32768.0).collect();
    build_voiced_pcm_source(&raw, channels, sample_rate, target_speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_long_sentence() {
        let long = "Hello ".repeat(50);
        let chunks = split_tts_chunks(&long, 120);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 120));
    }

    #[test]
    fn wsola_stretch_170_preserves_duration_and_amplitude() {
        let sr = 24000u32;
        let len = sr as usize;
        let input: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.4 * (2.0 * std::f32::consts::PI * 190.0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 380.0 * t).sin()
            })
            .collect();
        let tempo = 1.70 / WARM_PITCH_FACTOR;
        let mut out = wsola_stretch_frames(&input, 1, sr, tempo);
        shape_voice_tone(&mut out, 1, sr);

        let expected = (len as f32) / tempo;
        assert!((out.len() as f32 - expected).abs() < expected * 0.08);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        let max_peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(max_peak > 0.15);
    }

    #[test]
    fn silence_trim_strips_dead_padding_around_speech() {
        let sr = 24000u32;
        let mut buf = vec![0.0f32; sr as usize];
        for i in (sr as usize / 4)..(3 * sr as usize / 4) {
            buf[i] = 0.25 * ((i as f32) * 0.05).sin();
        }
        let trimmed = trim_silence_frames(&buf, 1, sr);
        assert!(trimmed.len() < buf.len() * 2 / 3);
        assert!(trimmed.len() > sr as usize / 3);
    }
}
