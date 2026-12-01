use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use rodio::{Decoder, OutputStream, Sink};
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Mutex as AsyncMutex;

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

enum PlayerCmd {
    Play {
        mp3: Vec<u8>,
        volume: f32,
        speed: f32,
        interrupt: bool,
    },
    StopAll,
}

type Mp3Cache = Arc<Mutex<(HashMap<(String, String), Vec<u8>>, VecDeque<(String, String)>)>>;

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
                        mp3,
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
                        if let Ok(source) = Decoder::new(Cursor::new(mp3)) {
                            let effective_speed = if !interrupt && !sink.empty() {
                                (speed * 1.12).clamp(0.75, 1.55)
                            } else {
                                speed.clamp(0.75, 1.65)
                            };
                            sink.set_volume(volume.clamp(0.0, 1.0));
                            sink.set_speed(effective_speed);
                            sink.append(source);
                            sink.play();
                            depth_flag.store(sink.len(), Ordering::Relaxed);
                            playing_flag.store(true, Ordering::Relaxed);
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
                || self.sink_depth.load(Ordering::Relaxed) >= 3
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
        .timeout(Duration::from_millis(2500))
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
) -> Result<(), String> {
    let chunks = split_tts_chunks(text, 110);
    if chunks.is_empty() {
        return Ok(());
    }
    let lang = if cfg.target_lang.trim().is_empty() {
        "vi"
    } else {
        cfg.target_lang.trim()
    };
    let vol = cfg.tts_volume as f32 / 100.0;
    let speed = cfg.tts_speed.clamp(0.75, 1.65);

    // Prefetch up to 3 clauses concurrently so clause 0 plays immediately and clause 1..2 have 0ms gap
    let mut handles = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let c = client.clone();
        let ch = cache.clone();
        let l = lang.to_string();
        handles.push(tauri::async_runtime::spawn(async move {
            fetch_mp3_cached(&c, &ch, &l, &chunk).await
        }));
    }

    // Serialize appending chunks of the same sentence to the sink so queued sentences never interleave
    let _guard = enqueue_lock.lock().await;

    for (idx, h) in handles.into_iter().enumerate() {
        if muted.load(Ordering::Relaxed) || speech_gen.load(Ordering::Relaxed) != my_gen {
            break;
        }
        let bytes = h
            .await
            .map_err(|e| format!("TTS prefetch join: {e}"))??;
        if bytes.is_empty()
            || muted.load(Ordering::Relaxed)
            || speech_gen.load(Ordering::Relaxed) != my_gen
        {
            break;
        }
        let _ = player_tx.send(PlayerCmd::Play {
            mp3: bytes,
            volume: vol,
            speed,
            interrupt: idx == 0 && cfg.interrupt_previous_tts,
        });
    }
    Ok(())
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
}
