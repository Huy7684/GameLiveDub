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
        "vi" => "vi-VN",
        "ja" => "ja-JP",
        "zh-CN" => "zh-CN",
        "zh-TW" => "zh-TW",
        "ko" => "ko-KR",
        "fr" => "fr-FR",
        "de" => "de-DE",
        "es" => "es-ES",
        "pt" => "pt-BR",
        "ru" => "ru-RU",
        "it" => "it-IT",
        "th" => "th-TH",
        "id" => "id-ID",
        "pl" => "pl-PL",
        "tr" => "tr-TR",
        "uk" => "uk-UA",
        "ar" => "ar-SA",
        "hi" => "hi-IN",
        "nl" => "nl-NL",
        _ => "en-US",
    }
}

fn whisper_lang(code: &str) -> Option<&'static str> {
    match code {
        "en" | "vi" | "ja" | "ko" | "fr" | "de" | "es" | "pt" | "ru" | "it" | "th" | "id"
        | "pl" | "tr" | "uk" | "ar" | "hi" | "nl" => Some(match code {
            "en" => "en",
            "vi" => "vi",
            "ja" => "ja",
            "ko" => "ko",
            "fr" => "fr",
            "de" => "de",
            "es" => "es",
            "pt" => "pt",
            "ru" => "ru",
            "it" => "it",
            "th" => "th",
            "id" => "id",
            "pl" => "pl",
            "tr" => "tr",
            "uk" => "uk",
            "ar" => "ar",
            "hi" => "hi",
            "nl" => "nl",
            _ => "en",
        }),
        "zh-CN" | "zh-TW" => Some("zh"),
        _ => None,
    }
}

pub async fn transcribe(client: &Client, samples: &[i16], cfg: &AppConfig) -> Result<String, String> {
    if samples.is_empty() {
        return Ok(String::new());
    }
    let key = if cfg.stt_api_key.trim().is_empty() {
        cfg.ai_api_key.trim()
    } else {
        cfg.stt_api_key.trim()
    };

    // In "both" mode, silently skip Audio STT if no API key is configured yet so Screen OCR runs cleanly
    if key.is_empty() && cfg.capture_mode == "both" {
        return Ok(String::new());
    }

    match cfg.stt_engine.as_str() {
        "openai_whisper" => {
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
        _ => {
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
    }
}

async fn transcribe_google_with_key(
    client: &Client,
    samples: &[i16],
    cfg: &AppConfig,
) -> Result<String, String> {
    let key = cfg.stt_api_key.trim();
    if key.is_empty() {
        return Err("Chế độ Âm thanh cần nhập STT API Key (khuyên dùng Groq Whisper miễn phí)".into());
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
        return Err("Chế độ Âm thanh cần nhập API Key (Groq miễn phí tại console.groq.com hoặc OpenAI)".into());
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
    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let (scope, candidates) = crate::ai_models::get_candidate_models(
        client,
        crate::ai_models::ProviderKind::Gemini,
        crate::ai_models::ModelCapability::Audio,
        base_url,
        key,
        &cfg.ai_model,
    )
    .await;
    if candidates.is_empty() {
        return Err("Tất cả model Gemini Audio đang hết quota tạm thời".into());
    }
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

    let mut last_err = String::from("Gemini Audio failed");
    for model in candidates.into_iter().take(4) {
        let url = format!("{base_url}/models/{model}:generateContent?key={key}");
        let resp = match client.post(url).json(&payload).send().await {
            Ok(r) => r,
            Err(e) => {
                crate::ai_models::mark_model_cooldown(
                    &scope,
                    &model,
                    std::time::Duration::from_secs(30),
                );
                last_err = format!("Gemini Audio request error: {e}");
                continue;
            }
        };
        let status = resp.status();
        let body = match resp.text().await {
            Ok(b) => b,
            Err(e) => {
                last_err = format!("Gemini Audio read error: {e}");
                continue;
            }
        };
        if !status.is_success() {
            last_err = format!("Gemini Audio HTTP {status}: {body}");
            if !crate::ai_models::record_failure_and_should_retry(&scope, &model, status, &body) {
                return Err(last_err);
            }
            continue;
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Gemini Audio parse error: {e}"))?;
        let text = val["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        return Ok(text.trim().to_string());
    }
    Err(last_err)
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
