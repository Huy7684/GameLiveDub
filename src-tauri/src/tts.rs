use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use rodio::buffer::SamplesBuffer;
use rodio::{Decoder, OutputStream, Sink, Source};
use serde::Serialize;
use std::f32::consts::PI;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct TtsVoiceInfo {
    pub id: String,
    pub display_name: String,
    pub language: String,
    pub gender: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProsodyPlan {
    pub pitch_semitones: f32,
    pub rate_mult: f32,
    pub volume_mult: f32,
    pub mood_label: &'static str,
}

pub fn detect_auto_scene_preset(
    window_title: &str,
    original_text: &str,
    translated_text: &str,
    cfg: &AppConfig,
) -> &'static str {
    let meta = format!(
        "{} {} {}",
        window_title, cfg.target_process, cfg.game_context
    )
    .to_ascii_lowercase();

    let horror_titles = [
        "fatal frame",
        "crimson butterfly",
        "silent hill",
        "resident evil",
        "biohazard",
        "outlast",
        "amnesia",
        "phasmophobia",
        "alan wake",
        "little nightmares",
        "dreadout",
        "visage",
        "layers of fear",
        "dead space",
        "detention",
        "devotion",
        "corpse party",
        "darkwood",
        "soma",
        "horror",
        "kinh dị",
        "fnaf",
        "poppy playtime",
    ];
    if horror_titles.iter().any(|k| meta.contains(k)) {
        return "horror";
    }

    let action_titles = [
        "elden ring",
        "sekiro",
        "dark souls",
        "bloodborne",
        "devil may cry",
        "dmc",
        "god of war",
        "cyberpunk",
        "doom",
        "valorant",
        "counter-strike",
        "cs2",
        "apex legends",
        "call of duty",
        "battlefield",
        "hades",
        "black myth",
        "wukong",
        "nioh",
        "ninja gaiden",
        "ultrakill",
        "bayonetta",
        "armored core",
        "action",
        "hành động",
    ];
    if action_titles.iter().any(|k| meta.contains(k)) {
        return "action";
    }

    let calm_titles = [
        "stardew valley",
        "animal crossing",
        "life is strange",
        "firewatch",
        "spiritfarer",
        "coffee talk",
        "journey",
        "unpacking",
        "persona",
        "visual novel",
        "thư giãn",
        "cốt truyện",
    ];
    if calm_titles.iter().any(|k| meta.contains(k)) {
        return "calm";
    }

    // Also infer atmosphere directly from the dialogue content when window title is unknown
    let dialogue = format!(
        "{} {}",
        original_text.to_ascii_lowercase(),
        translated_text.to_lowercase()
    );
    let horror_cues = [
        "ghost",
        "spirit",
        "curse",
        "nightmare",
        "blood",
        "corpse",
        "ritual",
        "haunted",
        "whisper",
        "scream",
        "shadow",
        "behind you",
        "linh hồn",
        "lời nguyền",
        "bóng tối",
        "ác mộng",
        "bị ám",
        "rùng rợn",
        "ma quái",
    ];
    if horror_cues.iter().any(|k| dialogue.contains(k)) {
        return "horror";
    }

    let action_cues = [
        "attack",
        "enemy",
        "reload",
        "shoot",
        "boss",
        "dodge",
        "tấn công",
        "kẻ địch",
        "nạp đạn",
        "bắn",
    ];
    if action_cues.iter().any(|k| dialogue.contains(k)) {
        return "action";
    }

    "auto"
}

pub fn analyze_scene_prosody(
    window_title: &str,
    original_text: &str,
    translated_text: &str,
    game_rms: f32,
    cfg: &AppConfig,
) -> ProsodyPlan {
    let effective_preset = if cfg.tts_tone_preset == "auto" {
        detect_auto_scene_preset(window_title, original_text, translated_text, cfg)
    } else {
        cfg.tts_tone_preset.as_str()
    };

    let (mut pitch, mut rate, mut vol, mut mood) = match effective_preset {
        "horror" => (-1.8f32, 0.90f32, 0.92f32, "Kinh dị"),
        "action" => (0.6f32, 1.12f32, 1.00f32, "Kịch tính"),
        "calm" => (-0.4f32, 0.96f32, 0.95f32, "Êm dịu"),
        "neutral" => (0.0f32, 1.00f32, 1.00f32, "Chuẩn"),
        _ => (0.0f32, 1.00f32, 1.00f32, "Tự nhiên"),
    };

    pitch += cfg.tts_pitch_semitones.clamp(-5.0, 5.0);

    if cfg.tts_auto_emotion && cfg.tts_tone_preset != "neutral" {
        let orig = original_text.trim();
        let trans = translated_text.trim();

        let has_exclaim = orig.contains('!') || trans.contains('!');
        let has_question = orig.contains('?') || trans.contains('?');
        let has_ellipsis = orig.contains("...")
            || orig.contains('…')
            || trans.contains("...")
            || trans.contains('…');

        // Detect all-caps shouting in original dialogue
        let alpha_chars: usize = orig.chars().filter(|c| c.is_alphabetic()).count();
        let is_shouting = alpha_chars >= 6
            && orig.chars().any(|c| c.is_uppercase())
            && !orig.chars().any(|c| c.is_lowercase());

        if (has_exclaim && has_question) || is_shouting {
            pitch += 1.3;
            rate *= 1.09;
            vol = (vol * 1.06).min(1.08);
            mood = "Hốt hoảng";
        } else if has_exclaim {
            pitch += 1.0;
            rate *= 1.08;
            vol = (vol * 1.04).min(1.06);
            mood = "Khẩn trương";
        } else if has_ellipsis {
            pitch -= 1.0;
            rate *= 0.91;
            vol *= 0.85;
            mood = "Thì thầm";
        } else if has_question {
            pitch += 0.7;
            rate *= 0.97;
            vol *= 0.96;
            mood = "Nghi vấn";
        }

        // Subtle adaptation to live WASAPI game loudness when audio capture is active
        if game_rms > 0.0005 {
            if game_rms < 0.012 {
                rate *= 0.95;
                vol *= 0.88;
                if mood == "Tự nhiên" {
                    mood = "Lắng dịu";
                }
            } else if game_rms > 0.06 {
                rate *= 1.05;
                vol = (vol * 1.06).min(1.08);
                if mood == "Tự nhiên" {
                    mood = "Sôi động";
                }
            }
        }
    }

    ProsodyPlan {
        pitch_semitones: pitch.clamp(-6.5, 6.5),
        rate_mult: rate.clamp(0.75, 1.35),
        volume_mult: vol.clamp(0.5, 1.1),
        mood_label: mood,
    }
}

/// Time-scale + pitch-shift interleaved f32 PCM independently using Hann-windowed WSOLA
/// followed by linear resampling.
pub fn process_prosody_pcm(
    pcm: Vec<f32>,
    channels: u16,
    sample_rate: u32,
    pitch_semitones: f32,
    speed: f32,
) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    let sr = sample_rate.max(8000);
    let pitch = pitch_semitones.clamp(-7.0, 7.0);
    let spd = speed.clamp(0.70, 1.75);

    if pcm.len() < ch * 512 || (pitch.abs() < 0.12 && (spd - 1.0).abs() < 0.03) {
        return pcm;
    }

    let pitch_ratio = 2.0f32.powf(pitch / 12.0);
    let stretch = (pitch_ratio / spd).clamp(0.45, 2.2);

    let stretched = if (stretch - 1.0).abs() < 0.02 {
        pcm
    } else {
        wsola_time_stretch(&pcm, ch, sr, stretch)
    };

    if (pitch_ratio - 1.0).abs() < 0.015 {
        return stretched;
    }

    resample_linear(&stretched, ch, pitch_ratio)
}

fn wsola_time_stretch(pcm: &[f32], ch: usize, sr: u32, stretch: f32) -> Vec<f32> {
    let total_frames = pcm.len() / ch;
    let mut win_len = (sr as usize * 34 / 1000).clamp(256, 2048);
    win_len &= !1; // keep even for exact 50% overlap
    if total_frames <= win_len + 64 {
        return pcm.to_vec();
    }

    let hs = win_len / 2;
    let ha_f = hs as f32 / stretch;
    let tol = (win_len / 4).max(32) as isize;

    let mut hann = Vec::with_capacity(win_len);
    for i in 0..win_len {
        let w = 0.5 * (1.0 - ((2.0 * PI * i as f32) / win_len as f32).cos());
        hann.push(w);
    }

    let max_out_frames = ((total_frames as f32 * stretch).ceil() as usize) + win_len * 2;
    let mut out = vec![0.0f32; max_out_frames * ch];

    let mut out_pos = 0usize;
    let mut expected_in = 0.0f32;
    let max_in_start = total_frames - win_len;

    while (expected_in.round() as usize) <= max_in_start && out_pos + win_len <= max_out_frames {
        let nom = (expected_in.round() as isize).clamp(0, max_in_start as isize);
        let best_in = if out_pos == 0 {
            0usize
        } else {
            let lo = (nom - tol).max(0) as usize;
            let hi = (nom + tol).min(max_in_start as isize) as usize;
            let mut best = nom as usize;
            let mut best_score = f32::NEG_INFINITY;
            // Subsample step=2 for fast similarity search on channel 0 overlap region
            for cand in (lo..=hi).step_by(2) {
                let mut dot = 0.0f32;
                let mut energy = 1e-6f32;
                let mut k = 0usize;
                while k < hs {
                    let a = out[(out_pos + k) * ch];
                    let b = pcm[(cand + k) * ch];
                    dot += a * b;
                    energy += b * b;
                    k += 4;
                }
                let score = dot / energy.sqrt();
                if score > best_score {
                    best_score = score;
                    best = cand;
                }
            }
            best
        };

        for f in 0..win_len {
            let w = hann[f];
            let in_idx = (best_in + f) * ch;
            let out_idx = (out_pos + f) * ch;
            for c in 0..ch {
                out[out_idx + c] += pcm[in_idx + c] * w;
            }
        }

        out_pos += hs;
        expected_in += ha_f;
    }

    let actual_frames = (out_pos + hs).min(max_out_frames);
    out.truncate(actual_frames * ch);
    out
}

fn resample_linear(pcm: &[f32], ch: usize, step: f32) -> Vec<f32> {
    let in_frames = pcm.len() / ch;
    if in_frames < 2 {
        return pcm.to_vec();
    }
    let out_frames = (((in_frames - 1) as f32) / step).floor().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_frames * ch);

    for i in 0..out_frames {
        let pos = i as f32 * step;
        let idx = (pos as usize).min(in_frames - 2);
        let frac = pos - idx as f32;
        let base0 = idx * ch;
        let base1 = (idx + 1) * ch;
        for c in 0..ch {
            let s = pcm[base0 + c] * (1.0 - frac) + pcm[base1 + c] * frac;
            out.push(s.clamp(-0.98, 0.98));
        }
    }
    out
}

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

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn lang_to_bcp47(lang: &str) -> &'static str {
    match lang.trim() {
        "vi" | "vi-VN" => "vi-VN",
        "en" | "en-US" => "en-US",
        "ja" | "ja-JP" => "ja-JP",
        "zh-CN" | "zh-Hans" => "zh-CN",
        "zh-TW" | "zh-Hant" => "zh-TW",
        "ko" | "ko-KR" => "ko-KR",
        _ => "vi-VN",
    }
}

#[cfg(windows)]
enum WinTtsCmd {
    ListVoices {
        reply: mpsc::Sender<Vec<TtsVoiceInfo>>,
    },
    Synthesize {
        text: String,
        lang: String,
        voice_id: String,
        pitch_semitones: f32,
        rate_mult: f32,
        reply: mpsc::Sender<Result<Vec<u8>, String>>,
    },
}

#[cfg(windows)]
fn get_win_tts_worker() -> &'static mpsc::Sender<WinTtsCmd> {
    static WORKER: OnceLock<mpsc::Sender<WinTtsCmd>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<WinTtsCmd>();
        std::thread::Builder::new()
            .name("win-tts-mta".into())
            .spawn(move || {
                use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let _ = RoInitialize(RO_INIT_MULTITHREADED);
                }
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WinTtsCmd::ListVoices { reply } => {
                            let _ = reply.send(win_list_voices_on_mta());
                        }
                        WinTtsCmd::Synthesize {
                            text,
                            lang,
                            voice_id,
                            pitch_semitones,
                            rate_mult,
                            reply,
                        } => {
                            let res = win_synthesize_wav_on_mta(
                                &text,
                                &lang,
                                &voice_id,
                                pitch_semitones,
                                rate_mult,
                            );
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .expect("spawn win-tts-mta thread");
        tx
    })
}

#[cfg(windows)]
fn win_list_voices_on_mta() -> Vec<TtsVoiceInfo> {
    use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceGender};
    let mut out = Vec::new();
    if let Ok(voices) = SpeechSynthesizer::AllVoices() {
        for v in &voices {
            let id = v.Id().map(|s| s.to_string_lossy()).unwrap_or_default();
            let display_name = v
                .DisplayName()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let language = v.Language().map(|s| s.to_string_lossy()).unwrap_or_default();
            let gender = match v.Gender() {
                Ok(VoiceGender::Female) => "Nữ",
                Ok(VoiceGender::Male) => "Nam",
                _ => "Trung tính",
            }
            .to_string();
            if !id.is_empty() && !display_name.is_empty() {
                out.push(TtsVoiceInfo {
                    id,
                    display_name,
                    language,
                    gender,
                });
            }
        }
    }
    out
}

#[cfg(windows)]
fn win_synthesize_wav_on_mta(
    text: &str,
    lang: &str,
    voice_id: &str,
    pitch_semitones: f32,
    rate_mult: f32,
) -> Result<Vec<u8>, String> {
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::Storage::Streams::DataReader;

    let synth = SpeechSynthesizer::new().map_err(|e| format!("SpeechSynthesizer::new: {e}"))?;
    let voices = SpeechSynthesizer::AllVoices().map_err(|e| format!("AllVoices: {e}"))?;

    let target_bcp = lang_to_bcp47(lang);
    let target_prefix = target_bcp.split('-').next().unwrap_or("vi");
    let mut matched_voice = None;

    if !voice_id.trim().is_empty() {
        for v in &voices {
            let vid = v.Id().map(|s| s.to_string_lossy()).unwrap_or_default();
            if vid == voice_id.trim() {
                matched_voice = Some(v);
                break;
            }
        }
    }
    if matched_voice.is_none() {
        for v in &voices {
            let vlang = v.Language().map(|s| s.to_string_lossy()).unwrap_or_default();
            if vlang.eq_ignore_ascii_case(target_bcp)
                || vlang
                    .to_ascii_lowercase()
                    .starts_with(&format!("{}-", target_prefix.to_ascii_lowercase()))
            {
                matched_voice = Some(v);
                break;
            }
        }
    }

    let voice = matched_voice.ok_or_else(|| {
        format!("Windows chưa cài gói giọng đọc offline cho ngôn ngữ {target_bcp}")
    })?;
    synth
        .SetVoice(&voice)
        .map_err(|e| format!("SetVoice: {e}"))?;

    let voice_lang = voice
        .Language()
        .map(|s| s.to_string_lossy())
        .unwrap_or_else(|_| target_bcp.to_string());
    let pitch_pct = (pitch_semitones * 5.0).round().clamp(-35.0, 35.0) as i32;
    let rate_pct = ((rate_mult - 1.0) * 100.0).round().clamp(-35.0, 65.0) as i32;
    let ssml = format!(
        r#"<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="{voice_lang}"><prosody rate="{rate_pct:+}%" pitch="{pitch_pct:+}%">{}</prosody></speak>"#,
        escape_xml(text)
    );

    let stream = synth
        .SynthesizeSsmlToStreamAsync(&HSTRING::from(ssml))
        .map_err(|e| format!("SynthesizeSsmlToStreamAsync: {e}"))?
        .get()
        .map_err(|e| format!("SynthesizeSsmlToStreamAsync.get: {e}"))?;

    let size = stream
        .Size()
        .map_err(|e| format!("Stream Size: {e}"))?
        .min(16 * 1024 * 1024) as u32;
    if size == 0 {
        return Err("Windows TTS returned empty stream".into());
    }

    let input = stream
        .GetInputStreamAt(0)
        .map_err(|e| format!("GetInputStreamAt: {e}"))?;
    let reader =
        DataReader::CreateDataReader(&input).map_err(|e| format!("CreateDataReader: {e}"))?;
    reader
        .LoadAsync(size)
        .map_err(|e| format!("DataReader::LoadAsync: {e}"))?
        .get()
        .map_err(|e| format!("DataReader::LoadAsync.get: {e}"))?;

    let mut bytes = vec![0u8; size as usize];
    reader
        .ReadBytes(&mut bytes)
        .map_err(|e| format!("ReadBytes: {e}"))?;
    Ok(bytes)
}

#[cfg(windows)]
pub fn list_installed_windows_voices() -> Vec<TtsVoiceInfo> {
    let (tx, rx) = mpsc::channel();
    if get_win_tts_worker().send(WinTtsCmd::ListVoices { reply: tx }).is_ok() {
        rx.recv().unwrap_or_default()
    } else {
        Vec::new()
    }
}

#[cfg(not(windows))]
pub fn list_installed_windows_voices() -> Vec<TtsVoiceInfo> {
    Vec::new()
}

fn decode_wav_to_pcm(wav: &[u8]) -> Result<(u16, u32, Vec<f32>), String> {
    let mut reader =
        hound::WavReader::new(Cursor::new(wav)).map_err(|e| format!("WAV decode error: {e}"))?;
    let spec = reader.spec();
    let pcm: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max_val =
                ((1i64 << (spec.bits_per_sample.saturating_sub(1).min(30))) - 1).max(1) as f32;
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max_val)
                .collect()
        }
    };
    if pcm.is_empty() {
        return Err("Empty WAV audio".into());
    }
    Ok((spec.channels, spec.sample_rate, pcm))
}

fn decode_mp3_to_pcm(mp3: Vec<u8>) -> Result<(u16, u32, Vec<f32>), String> {
    let src = Decoder::new(Cursor::new(mp3)).map_err(|e| format!("MP3 decode error: {e}"))?;
    let channels = src.channels();
    let sample_rate = src.sample_rate();
    let pcm: Vec<f32> = src.convert_samples::<f32>().collect();
    if pcm.is_empty() {
        return Err("Empty MP3 audio".into());
    }
    Ok((channels, sample_rate, pcm))
}

enum PlayerCmd {
    PlayPcm {
        samples: Vec<f32>,
        channels: u16,
        sample_rate: u32,
        volume: f32,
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
                    Ok(PlayerCmd::PlayPcm {
                        samples,
                        channels,
                        sample_rate,
                        volume,
                        interrupt,
                    }) => {
                        if interrupt {
                            sink.clear();
                            if let Ok(new_sink) = Sink::try_new(&handle) {
                                sink = new_sink;
                            }
                        }
                        let source = SamplesBuffer::new(channels, sample_rate, samples);
                        sink.set_volume(volume.clamp(0.0, 1.0));
                        sink.set_speed(1.0);
                        sink.append(source);
                        sink.play();
                        playing_flag.store(true, Ordering::Relaxed);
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
        self.speak_with_context(client, "", "", text, 0.0, cfg)
            .await
            .map(|_| ())
    }

    pub async fn speak_with_context(
        &self,
        client: &Client,
        window_title: &str,
        original_text: &str,
        translated_text: &str,
        game_rms: f32,
        cfg: &AppConfig,
    ) -> Result<&'static str, String> {
        let plan =
            analyze_scene_prosody(window_title, original_text, translated_text, game_rms, cfg);
        if !cfg.dubbing_enabled || self.is_muted() {
            return Ok(plan.mood_label);
        }

        let chunks = split_tts_chunks(translated_text, 180);
        if chunks.is_empty() {
            return Ok(plan.mood_label);
        }

        let lang = if cfg.target_lang.trim().is_empty() {
            "vi"
        } else {
            cfg.target_lang.trim()
        };
        let final_vol = ((cfg.tts_volume as f32 / 100.0) * plan.volume_mult).clamp(0.0, 1.0);
        let final_speed = (cfg.tts_speed * plan.rate_mult).clamp(0.75, 1.65);

        for (idx, chunk) in chunks.into_iter().enumerate() {
            if self.is_muted() {
                break;
            }

            let pcm_result = if cfg.tts_engine == "windows_offline" {
                match self
                    .synthesize_windows_chunk(
                        chunk.clone(),
                        lang.to_string(),
                        cfg.tts_voice.clone(),
                        plan.pitch_semitones,
                        final_speed,
                    )
                    .await
                {
                    Ok(pcm) => Ok(pcm),
                    Err(_) => {
                        // Fallback cleanly to Google TTS + WSOLA prosody if Windows language pack is missing
                        self.synthesize_google_prosody_chunk(
                            client,
                            &chunk,
                            lang,
                            plan.pitch_semitones,
                            final_speed,
                        )
                        .await
                    }
                }
            } else {
                self.synthesize_google_prosody_chunk(
                    client,
                    &chunk,
                    lang,
                    plan.pitch_semitones,
                    final_speed,
                )
                .await
            };

            let (channels, sample_rate, samples) = pcm_result?;
            let _ = self.player_tx.send(PlayerCmd::PlayPcm {
                samples,
                channels,
                sample_rate,
                volume: final_vol,
                interrupt: idx == 0 && cfg.interrupt_previous_tts,
            });
        }

        Ok(plan.mood_label)
    }

    async fn synthesize_windows_chunk(
        &self,
        text: String,
        lang: String,
        voice_id: String,
        pitch_semitones: f32,
        rate_mult: f32,
    ) -> Result<(u16, u32, Vec<f32>), String> {
        #[cfg(windows)]
        {
            let wav = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
                let (reply_tx, reply_rx) = mpsc::channel();
                get_win_tts_worker()
                    .send(WinTtsCmd::Synthesize {
                        text,
                        lang,
                        voice_id,
                        pitch_semitones,
                        rate_mult,
                        reply: reply_tx,
                    })
                    .map_err(|e| format!("WinTTS send: {e}"))?;
                reply_rx.recv().map_err(|e| format!("WinTTS recv: {e}"))?
            })
            .await
            .map_err(|e| format!("WinTTS join: {e}"))??;

            decode_wav_to_pcm(&wav)
        }
        #[cfg(not(windows))]
        {
            let _ = (text, lang, voice_id, pitch_semitones, rate_mult);
            Err("Windows TTS is only supported on Windows".into())
        }
    }

    async fn synthesize_google_prosody_chunk(
        &self,
        client: &Client,
        chunk: &str,
        lang: &str,
        pitch_semitones: f32,
        speed: f32,
    ) -> Result<(u16, u32, Vec<f32>), String> {
        let resp = client
            .get("https://translate.google.com/translate_tts")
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
            .map_err(|e| format!("Google TTS bytes error: {e}"))?;
        if bytes.is_empty() {
            return Err("Google TTS empty response".into());
        }

        tokio::task::spawn_blocking(move || -> Result<(u16, u32, Vec<f32>), String> {
            let (channels, sample_rate, pcm) = decode_mp3_to_pcm(bytes.to_vec())?;
            let shaped = process_prosody_pcm(pcm, channels, sample_rate, pitch_semitones, speed);
            Ok((channels, sample_rate, shaped))
        })
        .await
        .map_err(|e| format!("TTS DSP join error: {e}"))?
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

    #[test]
    fn prosody_auto_detects_game_and_scene() {
        let mut cfg = AppConfig::default();
        cfg.tts_tone_preset = "auto".into();
        cfg.tts_pitch_semitones = 0.0;

        let horror_auto = analyze_scene_prosody(
            "(71) FATAL FRAME 2 REMAKE - Google Chrome",
            "And people who get lost in the woods are called to the village...",
            "Và những người lạc trong rừng đều bị gọi về ngôi làng...",
            0.004,
            &cfg,
        );
        assert!(horror_auto.pitch_semitones <= -2.5);
        assert_eq!(horror_auto.mood_label, "Thì thầm");

        let horror_calm = analyze_scene_prosody(
            "FATAL FRAME II: Crimson Butterfly",
            "Follow the lantern.",
            "Đi theo ánh đèn lồng.",
            0.02,
            &cfg,
        );
        assert_eq!(horror_calm.mood_label, "Kinh dị");

        let panic = analyze_scene_prosody(
            "FATAL FRAME II",
            "BEHIND YOU?!",
            "SAU LƯNG BẠN KIA?!",
            0.08,
            &cfg,
        );
        assert!(panic.pitch_semitones > horror_auto.pitch_semitones);
        assert_eq!(panic.mood_label, "Hốt hoảng");
    }

    #[test]
    fn wsola_pitch_and_speed_preserves_length_ratio() {
        // 1 second of 240Hz sine wave at 24kHz mono
        let sr = 24000u32;
        let sine: Vec<f32> = (0..sr as usize)
            .map(|i| (2.0 * PI * 240.0 * i as f32 / sr as f32).sin() * 0.5)
            .collect();
        let deeper_same_speed = process_prosody_pcm(sine.clone(), 1, sr, -3.0, 1.0);
        // Should stay close to original 1-second length while shifting pitch
        assert!(deeper_same_speed.len() > 18_000 && deeper_same_speed.len() < 28_000);
        let faster = process_prosody_pcm(sine, 1, sr, 0.0, 1.35);
        assert!(faster.len() < 21_000);
    }
}
