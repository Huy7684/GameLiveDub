use crate::config::AppConfig;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hound::{SampleFormat, WavSpec, WavWriter};
use reqwest::multipart::{Form, Part};
use reqwest::Client;
use serde_json::json;
use std::io::Cursor;

pub fn pcm16_to_wav_bytes(samples: &[i16], sample_rate: u32) -> Result<Vec<u8>, String> {
    let mut buf = Cursor::new(Vec::new());
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    {
        let mut writer = WavWriter::new(&mut buf, spec).map_err(|e| format!("WavWriter: {e}"))?;
        for &s in samples {
            writer
                .write_sample(s)
                .map_err(|e| format!("WavWriter sample: {e}"))?;
        }
        writer.finalize().map_err(|e| format!("Wav finalize: {e}"))?;
    }
    Ok(buf.into_inner())
}

fn pcm16_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn google_speech_lang(code: &str) -> &'static str {
    match code {
        "ja" => "ja-JP",
        "zh-CN" => "zh-CN",
        "zh-TW" => "zh-TW",
        "ko" => "ko-KR",
        "vi" => "vi-VN",
        _ => "en-US",
    }
}

fn whisper_lang(code: &str) -> Option<&'static str> {
    match code {
        "en" => Some("en"),
        "ja" => Some("ja"),
        "zh-CN" | "zh-TW" => Some("zh"),
        "ko" => Some("ko"),
        "vi" => Some("vi"),
        _ => None,
    }
}

pub async fn transcribe(client: &Client, samples: &[i16], cfg: &AppConfig) -> Result<String, String> {
    if samples.is_empty() {
        return Ok(String::new());
    }
    match cfg.stt_engine.as_str() {
        "groq_whisper" => {
            let key = if cfg.stt_api_key.trim().is_empty() {
                cfg.ai_api_key.trim()
            } else {
                cfg.stt_api_key.trim()
            };
            transcribe_whisper(
                client,
                samples,
                "https://api.groq.com/openai/v1/audio/transcriptions",
                "whisper-large-v3-turbo",
                key,
                &cfg.source_lang,
            )
            .await
        }
        "openai_whisper" => {
            let key = if cfg.stt_api_key.trim().is_empty() {
                cfg.ai_api_key.trim()
            } else {
                cfg.stt_api_key.trim()
            };
            transcribe_whisper(
                client,
                samples,
                "https://api.openai.com/v1/audio/transcriptions",
                "whisper-1",
                key,
                &cfg.source_lang,
            )
            .await
        }
        "gemini_audio" => transcribe_gemini_audio(client, samples, cfg).await,
        "google_speech" => transcribe_google_with_key(client, samples, cfg).await,
        _ => transcribe_windows_offline(samples, &cfg.source_lang).await,
    }
}

async fn transcribe_windows_offline(samples: &[i16], source_lang: &str) -> Result<String, String> {
    #[cfg(not(windows))]
    {
        let _ = (samples, source_lang);
        return Err("Windows Speech STT is only supported on Windows".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let wav = pcm16_to_wav_bytes(samples, 16_000)?;
        let lang_tag = google_speech_lang(source_lang).to_string();

        tokio::task::spawn_blocking(move || {
            let tmp_path = std::env::temp_dir().join(format!(
                "gamelivedub_stt_{}_{}.wav",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            ));
            std::fs::write(&tmp_path, &wav).map_err(|e| format!("WAV write error: {e}"))?;

            let script = format!(
                "$ErrorActionPreference='Stop'; \
                 Add-Type -AssemblyName System.Speech; \
                 $c = New-Object System.Globalization.CultureInfo('{lang}'); \
                 try {{ $r = New-Object System.Speech.Recognition.SpeechRecognitionEngine($c) }} catch {{ $r = New-Object System.Speech.Recognition.SpeechRecognitionEngine }}; \
                 $r.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); \
                 $r.SetInputToWaveFile('{path}'); \
                 $res = $r.Recognize(); \
                 $r.Dispose(); \
                 if ($res -ne $null) {{ [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Write-Output $res.Text }}",
                lang = lang_tag,
                path = tmp_path.to_string_lossy().replace('\'', "''")
            );

            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = std::fs::remove_file(&tmp_path);

            let out = out.map_err(|e| format!("Windows Speech error: {e}"))?;
            if !out.status.success() {
                return Ok(String::new());
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        })
        .await
        .map_err(|e| format!("STT join error: {e}"))?
    }
}

async fn transcribe_google_with_key(
    client: &Client,
    samples: &[i16],
    cfg: &AppConfig,
) -> Result<String, String> {
    let key = cfg.stt_api_key.trim();
    if key.is_empty() {
        return Err("Hãy nhập Google Speech API Key vào ô STT API Key (hoặc chọn Windows Speech Offline)".into());
    }
    let pcm_bytes = pcm16_to_le_bytes(samples);
    let lang = google_speech_lang(&cfg.source_lang);
    let resp = client
        .post("https://www.google.com/speech-api/v2/recognize")
        .query(&[
            ("client", "chromium"),
            ("lang", lang),
            ("key", key),
            ("pFilter", "0"),
        ])
        .header("Content-Type", "audio/l16; rate=16000")
        .body(pcm_bytes)
        .send()
        .await
        .map_err(|e| format!("Google STT error: {e}"))?;

    let body = resp
        .text()
        .await
        .map_err(|e| format!("Google STT read error: {e}"))?;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(transcript) = val["result"][0]["alternative"][0]["transcript"].as_str() {
                let t = transcript.trim();
                if !t.is_empty() {
                    return Ok(t.to_string());
                }
            }
        }
    }
    Ok(String::new())
}

async fn transcribe_whisper(
    client: &Client,
    samples: &[i16],
    url: &str,
    model: &str,
    api_key: &str,
    source_lang: &str,
) -> Result<String, String> {
    if api_key.is_empty() {
        return Err("Thiếu API Key cho Whisper STT".into());
    }
    let wav = pcm16_to_wav_bytes(samples, 16_000)?;
    let part = Part::bytes(wav)
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|e| format!("Multipart error: {e}"))?;

    let mut form = Form::new().text("model", model.to_string()).part("file", part);
    if let Some(lang) = whisper_lang(source_lang) {
        form = form.text("language", lang.to_string());
    }

    let resp = client
        .post(url)
        .bearer_auth(api_key)
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("Whisper STT request error: {e}"))?;
    let status = resp.status();
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Whisper STT parse error: {e}"))?;
    if !status.is_success() {
        return Err(format!("Whisper STT HTTP {status}: {val}"));
    }
    Ok(val["text"].as_str().unwrap_or("").trim().to_string())
}

async fn transcribe_gemini_audio(
    client: &Client,
    samples: &[i16],
    cfg: &AppConfig,
) -> Result<String, String> {
    let key = if cfg.stt_api_key.trim().is_empty() {
        cfg.ai_api_key.trim()
    } else {
        cfg.stt_api_key.trim()
    };
    if key.is_empty() {
        return Err("Thiếu Gemini API Key cho Audio STT".into());
    }
    let wav = pcm16_to_wav_bytes(samples, 16_000)?;
    let b64 = B64.encode(&wav);
    let model = if cfg.ai_model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        cfg.ai_model.trim()
    };
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={key}"
    );
    let payload = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": "Transcribe ONLY the spoken dialogue in this game audio clip accurately in its original language. If there is only background music, sound effects, or silence, reply with an empty string." },
                { "inline_data": { "mime_type": "audio/wav", "data": b64 } }
            ]
        }],
        "generationConfig": { "temperature": 0.0, "maxOutputTokens": 256 }
    });
    let resp = client
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Gemini Audio request error: {e}"))?;
    let status = resp.status();
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Gemini Audio parse error: {e}"))?;
    if !status.is_success() {
        return Err(format!("Gemini Audio HTTP {status}: {val}"));
    }
    let text = val["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_valid() {
        let wav = pcm16_to_wav_bytes(&[0i16; 1600], 16_000).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(wav.len(), 44 + 3200);
    }
}
