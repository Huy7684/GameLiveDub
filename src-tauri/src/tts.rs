use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use rodio::{Decoder, OutputStream, Sink};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn split_tts_chunks(text: &str, max_len: usize) -> Vec<String> {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Vec::new();
    }
    if cleaned.chars().count() <= max_len {
        return vec![cleaned];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in cleaned.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > max_len && !current.is_empty() {
            chunks.push(current.trim().to_string());
            current.clear();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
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

pub struct TtsEngine {
    muted: Arc<AtomicBool>,
    speaking_until: Arc<Mutex<Instant>>,
    is_playing: Arc<AtomicBool>,
    player_tx: Sender<PlayerCmd>,
}

impl TtsEngine {
    pub fn new() -> Self {
        let muted = Arc::new(AtomicBool::new(false));
        let is_playing = Arc::new(AtomicBool::new(false));
        let speaking_until = Arc::new(Mutex::new(Instant::now()));
        let (tx, rx) = mpsc::channel::<PlayerCmd>();

        let playing_flag = is_playing.clone();
        let until_lock = speaking_until.clone();

        std::thread::spawn(move || {
            let Ok((_stream, handle)) = OutputStream::try_default() else {
                return;
            };
            let Ok(mut sink) = Sink::try_new(&handle) else {
                return;
            };

            loop {
                match rx.recv_timeout(Duration::from_millis(80)) {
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
                            sink.set_volume(volume.clamp(0.0, 1.0));
                            sink.set_speed(speed.clamp(0.75, 1.65));
                            sink.append(source);
                            sink.play();
                            playing_flag.store(true, Ordering::Relaxed);
                        }
                    }
                    Ok(PlayerCmd::StopAll) => {
                        sink.clear();
                        if let Ok(new_sink) = Sink::try_new(&handle) {
                            sink = new_sink;
                        }
                        if playing_flag.swap(false, Ordering::Relaxed) {
                            *until_lock.lock() = Instant::now() + Duration::from_millis(350);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if sink.empty() {
                            if playing_flag.swap(false, Ordering::Relaxed) {
                                *until_lock.lock() = Instant::now() + Duration::from_millis(350);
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
            player_tx: tx,
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        if muted {
            self.stop_current();
        }
    }

    pub fn stop_current(&self) {
        let _ = self.player_tx.send(PlayerCmd::StopAll);
    }

    pub fn is_speaking_or_cooldown(&self) -> bool {
        self.is_playing.load(Ordering::Relaxed) || Instant::now() < *self.speaking_until.lock()
    }

    pub async fn speak(&self, client: &Client, text: &str, cfg: &AppConfig) -> Result<(), String> {
        if !cfg.dubbing_enabled || self.is_muted() {
            return Ok(());
        }
        let chunks = split_tts_chunks(text, 180);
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

        for (idx, chunk) in chunks.into_iter().enumerate() {
            if self.is_muted() {
                break;
            }
            let resp = client
                .get("https://translate.google.com/translate_tts")
                .query(&[
                    ("ie", "UTF-8"),
                    ("tl", lang),
                    ("client", "tw-ob"),
                    ("ttsspeed", "1"),
                    ("q", chunk.as_str()),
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
                .map_err(|e| format!("Google TTS bytes error: {e}"))?;
            if bytes.is_empty() {
                continue;
            }
            let _ = self.player_tx.send(PlayerCmd::Play {
                mp3: bytes.to_vec(),
                volume: vol,
                speed,
                interrupt: idx == 0 && cfg.interrupt_previous_tts,
            });
        }
        Ok(())
    }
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
