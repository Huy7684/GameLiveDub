use crate::ai_models::{
    get_candidate_models, mark_model_cooldown, record_failure_and_should_retry, ModelCapability,
    ProviderKind,
};
use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

enum AiTranslateErr {
    Fatal(String),
    Fallback(String),
}

fn strip_think_tags(s: &str) -> String {
    let mut cur = s.trim().to_string();
    while let Some(start) = cur.find("<think>") {
        if let Some(end_rel) = cur[start..].find("</think>") {
            let end = start + end_rel + "</think>".len();
            cur.replace_range(start..end, "");
        } else {
            cur.truncate(start);
            break;
        }
    }
    cur.trim().to_string()
}

pub fn parse_glossary(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let (s, d) = trimmed.split_once('=')?;
            let src = s.trim();
            let dst = d.trim();
            if src.is_empty() || dst.is_empty() {
                None
            } else {
                Some((src.to_string(), dst.to_string()))
            }
        })
        .collect()
}

pub fn unescape_html_entities(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// Converts pure ALL-CAPS English game lines into sentence case so machine translation
/// does not treat ordinary words as uppercase acronyms.
pub fn normalize_ocr_casing(s: &str) -> String {
    let trimmed = s.trim();
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    let has_lower = trimmed.chars().any(|c| c.is_lowercase());
    let has_upper = trimmed.chars().any(|c| c.is_uppercase());
    if alpha_count >= 4 && has_upper && !has_lower && trimmed.is_ascii() {
        let mut out = String::with_capacity(trimmed.len());
        let mut cap_next = true;
        for ch in trimmed.chars() {
            if ch.is_ascii_alphabetic() {
                if cap_next {
                    out.push(ch.to_ascii_uppercase());
                    cap_next = false;
                } else {
                    out.push(ch.to_ascii_lowercase());
                }
            } else {
                out.push(ch);
                if matches!(ch, '.' | '!' | '?') {
                    cap_next = true;
                }
            }
        }
        return out;
    }
    trimmed.to_string()
}

pub fn polish_spoken_vietnamese(src_text: &str, vi_text: &str) -> String {
    let s_low = src_text.trim().to_ascii_lowercase();
    let v_trim = vi_text.trim();
    if s_low == "hold on!" || s_low == "hold on." || s_low == "hold on" {
        return "Chờ chút!".into();
    }
    if s_low == "hold up!" || s_low == "hold up." || s_low == "hold up" {
        return "Khoan đã!".into();
    }
    if s_low == "take it easy." || s_low == "take it easy!" || s_low == "take it easy" {
        return "Bình tĩnh nào.".into();
    }
    if s_low == "my bad." || s_low == "my bad!" || s_low == "my bad" {
        return "Lỗi của tôi.".into();
    }
    if s_low == "come on!" || s_low == "c'mon!" {
        return "Nhanh lên nào!".into();
    }
    if s_low == "watch out!" || s_low == "look out!" {
        return "Coi chừng!".into();
    }
    if s_low == "move it!" || s_low == "let's move!" {
        return "Đi mau lên!".into();
    }
    if s_low == "never mind." || s_low == "nevermind." {
        return "Thôi bỏ đi.".into();
    }
    let cleaned = v_trim
        .replace("Cái quái gì địa ngục", "Cái quái gì thế")
        .replace("cái quái gì địa ngục", "cái quái gì thế")
        .replace("Hãy làm cho nó dễ dàng", "Cứ bình tĩnh")
        .replace("hãy làm cho nó dễ dàng", "cứ bình tĩnh")
        .replace("Cái xấu của tôi", "Lỗi của tôi")
        .replace("Bạn cá cược", "Chắc chắn rồi")
        .replace("A-kẻ ", "Một kẻ ")
        .replace("A-người ", "Một người ");
    if let Some(rest) = cleaned.strip_prefix("A-") {
        if rest.chars().next().is_some_and(|c| c.is_alphabetic()) {
            return format!("Một {rest}");
        }
    }
    cleaned
}

pub fn apply_glossary(text: &str, pairs: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (src, dst) in pairs {
        if out.contains(src.as_str()) {
            out = out.replace(src.as_str(), dst.as_str());
        }
    }
    out
}

pub fn parse_clients5_json(val: &serde_json::Value) -> String {
    let Some(arr) = val.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            out.push_str(s);
        } else if let Some(pair) = item.as_array() {
            if let Some(s) = pair.first().and_then(|v| v.as_str()) {
                out.push_str(s);
            }
        }
    }
    out.trim().to_string()
}

pub struct TranslatorEngine {
    cache: Mutex<HashMap<(String, String, String, String), String>>,
    cache_order: Mutex<VecDeque<(String, String, String, String)>>,
    history: Mutex<VecDeque<(String, String)>>,
}

impl TranslatorEngine {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            cache_order: Mutex::new(VecDeque::new()),
            history: Mutex::new(VecDeque::with_capacity(6)),
        }
    }

    pub fn clear_history(&self) {
        self.history.lock().clear();
    }

    pub async fn translate(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(String::new());
        }
        let src = if cfg.source_lang.is_empty() {
            "auto"
        } else {
            cfg.source_lang.as_str()
        };
        let dst = if cfg.target_lang.is_empty() {
            "vi"
        } else {
            cfg.target_lang.as_str()
        };
        if src != "auto" && src.eq_ignore_ascii_case(dst) {
            return Ok(text.to_string());
        }

        let prepped = if (src == "en" || src == "auto") && text.is_ascii() {
            crate::text_filter::fix_ocr_english_glitches(text)
        } else {
            text.to_string()
        };
        let norm_input = normalize_ocr_casing(&prepped);
        let input = norm_input.as_str();

        let key = (
            cfg.translator_engine.clone(),
            src.to_string(),
            dst.to_string(),
            input.to_string(),
        );
        if let Some(hit) = self.cache.lock().get(&key).cloned() {
            return Ok(hit);
        }

        let (translated, used_free_fallback) = match cfg.translator_engine.as_str() {
            "gemini" => match self.translate_gemini(client, input, cfg).await {
                Ok(s) => (s, false),
                Err(AiTranslateErr::Fatal(e)) => return Err(e),
                Err(AiTranslateErr::Fallback(_)) => {
                    (self.translate_free_with_glossary(client, input, src, dst, cfg).await?, true)
                }
            },
            "openai" | "groq" => match self.translate_openai_compat(client, input, cfg).await {
                Ok(s) => (s, false),
                Err(AiTranslateErr::Fatal(e)) => return Err(e),
                Err(AiTranslateErr::Fallback(_)) => {
                    (self.translate_free_with_glossary(client, input, src, dst, cfg).await?, true)
                }
            },
            "ollama" => match self.translate_ollama(client, input, cfg).await {
                Ok(s) => (s, false),
                Err(AiTranslateErr::Fatal(e)) => return Err(e),
                Err(AiTranslateErr::Fallback(_)) => {
                    (self.translate_free_with_glossary(client, input, src, dst, cfg).await?, true)
                }
            },
            _ => (self.translate_free_with_glossary(client, input, src, dst, cfg).await?, false),
        };

        let cleaned = unescape_html_entities(translated.trim()).trim().to_string();
        let cleaned = if dst.eq_ignore_ascii_case("vi")
            && (cfg.translator_engine == "google_free" || used_free_fallback)
        {
            polish_spoken_vietnamese(input, &cleaned)
        } else {
            cleaned
        };
        if !cleaned.is_empty() {
            if !used_free_fallback {
                let mut cache = self.cache.lock();
                let mut order = self.cache_order.lock();
                if cache.len() >= 256 {
                    if let Some(old_k) = order.pop_front() {
                        cache.remove(&old_k);
                    }
                }
                cache.insert(key.clone(), cleaned.clone());
                order.push_back(key);
            }

            let mut hist = self.history.lock();
            if hist.len() >= 5 {
                hist.pop_front();
            }
            hist.push_back((text.to_string(), cleaned.clone()));
        }
        Ok(cleaned)
    }

    async fn translate_free_with_glossary(
        &self,
        client: &Client,
        input: &str,
        src: &str,
        dst: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let raw = self.translate_free_cascade(client, input, src, dst).await?;
        let pairs = parse_glossary(&cfg.glossary);
        if pairs.is_empty() {
            Ok(raw)
        } else {
            Ok(apply_glossary(&raw, &pairs))
        }
    }

    async fn translate_free_cascade(
        &self,
        client: &Client,
        text: &str,
        src: &str,
        dst: &str,
    ) -> Result<String, String> {
        let f1 = self.translate_google_clients5(client, text, src, dst);
        tokio::pin!(f1);
        match tokio::time::timeout(std::time::Duration::from_millis(55), &mut f1).await {
            Ok(Ok(res)) if !res.is_empty() => return Ok(res),
            Ok(_) => {
                if let Ok(res) = self.translate_google_gtx(client, text, src, dst).await {
                    if !res.is_empty() {
                        return Ok(res);
                    }
                }
            }
            Err(_) => {
                // Fire hedged gtx request early (55ms) and continue awaiting the other leg if one fails
                let f2 = self.translate_google_gtx(client, text, src, dst);
                tokio::pin!(f2);
                tokio::select! {
                    r1 = &mut f1 => {
                        if let Ok(res) = r1 {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                        if let Ok(res) = f2.await {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                    }
                    r2 = &mut f2 => {
                        if let Ok(res) = r2 {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                        if let Ok(res) = (&mut f1).await {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                    }
                }
            }
        }
        self.translate_mymemory(client, text, src, dst).await
    }

    async fn translate_google_clients5(
        &self,
        client: &Client,
        text: &str,
        src: &str,
        dst: &str,
    ) -> Result<String, String> {
        let resp = client
            .get("https://clients5.google.com/translate_a/t")
            .timeout(std::time::Duration::from_millis(1200))
            .query(&[
                ("client", "dict-chrome-ex"),
                ("sl", src),
                ("tl", dst),
                ("q", text),
            ])
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
            .map_err(|e| format!("Google clients5 error: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Google clients5 read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("Google clients5 HTTP {status}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Google clients5 JSON error: {e}"))?;
        Ok(parse_clients5_json(&val))
    }

    async fn translate_google_gtx(
        &self,
        client: &Client,
        text: &str,
        src: &str,
        dst: &str,
    ) -> Result<String, String> {
        let resp = client
            .get("https://translate.googleapis.com/translate_a/single")
            .timeout(std::time::Duration::from_millis(1200))
            .query(&[
                ("client", "gtx"),
                ("sl", src),
                ("tl", dst),
                ("dt", "t"),
                ("q", text),
            ])
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
            .map_err(|e| format!("Google gtx error: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Google gtx read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("Google gtx HTTP {status}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Google gtx JSON error: {e}"))?;
        let mut out = String::new();
        if let Some(segs) = val[0].as_array() {
            for seg in segs {
                if let Some(part) = seg[0].as_str() {
                    out.push_str(part);
                }
            }
        }
        Ok(out)
    }

    async fn translate_mymemory(
        &self,
        client: &Client,
        text: &str,
        src: &str,
        dst: &str,
    ) -> Result<String, String> {
        let src_lang = if src == "auto" { "en" } else { src };
        let pair = format!("{src_lang}|{dst}");
        let resp = client
            .get("https://api.mymemory.translated.net/get")
            .timeout(std::time::Duration::from_millis(750))
            .query(&[("q", text), ("langpair", pair.as_str())])
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
            .map_err(|e| format!("MyMemory request error: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("MyMemory read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("Translation HTTP {status}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("MyMemory JSON error: {e}"))?;
        Ok(val["responseData"]["translatedText"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string())
    }

    fn build_llm_prompt(&self, text: &str, cfg: &AppConfig) -> (String, String) {
        let mut sys = format!(
            "You are a live video game dialogue translator & dubbing script writer. \
            Translate from {} to {}. Input text comes from real-time game screen OCR or speech \
            recognition and may contain minor character glitches (e.g. l/I/1, 0/O, rn/m, broken \
            diacritics, or dropped letters). Silently infer the intended words from game context \
            first—do NOT translate OCR typos literally. Output ONLY the natural, concise spoken \
            translation suitable for live voice dubbing. No quotes, notes, or markdown.",
            cfg.source_lang, cfg.target_lang
        );
        if !cfg.game_context.trim().is_empty() {
            sys.push_str(&format!("\nGame context / tone: {}", cfg.game_context.trim()));
        }
        let pairs = parse_glossary(&cfg.glossary);
        if !pairs.is_empty() {
            let terms = pairs
                .iter()
                .take(25)
                .map(|(s, d)| format!("{s} -> {d}"))
                .collect::<Vec<_>>()
                .join("; ");
            sys.push_str(&format!("\nGlossary (must follow): {terms}"));
        }

        let hist_lines: Vec<String> = self
            .history
            .lock()
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|(s, t)| format!("- {s} => {t}"))
            .collect();
        let user = if hist_lines.is_empty() {
            format!("Translate this line:\n{text}")
        } else {
            format!(
                "Recent dialogue context:\n{}\n\nTranslate this line:\n{text}",
                hist_lines.join("\n")
            )
        };
        (sys, user)
    }

    async fn translate_gemini(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, AiTranslateErr> {
        let key = cfg.ai_api_key.trim();
        if key.is_empty() {
            return Err(AiTranslateErr::Fatal("Thiếu Gemini API Key".into()));
        }
        let (scope, candidates) = get_candidate_models(
            client,
            ProviderKind::Gemini,
            ModelCapability::Text,
            GEMINI_BASE_URL,
            key,
            &cfg.ai_model,
        )
        .await;
        if candidates.is_empty() {
            return Err(AiTranslateErr::Fallback(
                "Tất cả model Gemini đang hết quota tạm thời".into(),
            ));
        }

        let (sys, user) = self.build_llm_prompt(text, cfg);
        let mut last_err = String::from("Gemini Translate failed");
        for model in candidates.into_iter().take(2) {
            let url = format!("{GEMINI_BASE_URL}/models/{model}:generateContent?key={key}");
            let mut gen_cfg = json!({ "temperature": 0.2, "maxOutputTokens": 512 });
            if model.contains("2.5") && !model.contains("pro") {
                gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": 0 });
            }
            let payload = json!({
                "system_instruction": { "parts": [{ "text": sys }] },
                "contents": [{ "role": "user", "parts": [{ "text": user }] }],
                "generationConfig": gen_cfg
            });
            let resp = match client
                .post(url)
                .timeout(Duration::from_millis(2800))
                .json(&payload)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    mark_model_cooldown(&scope, &model, Duration::from_secs(30));
                    last_err = format!("Gemini Translate error: {e}");
                    continue;
                }
            };
            let status = resp.status();
            let body = match resp.text().await {
                Ok(b) => b,
                Err(e) => {
                    last_err = format!("Gemini read error: {e}");
                    continue;
                }
            };
            if !status.is_success() {
                last_err = format!("Gemini HTTP {status}: {body}");
                if !record_failure_and_should_retry(&scope, &model, status, &body) {
                    return Err(AiTranslateErr::Fatal(last_err));
                }
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
                last_err = "Gemini parse error".into();
                continue;
            };
            let out = val["candidates"][0]["content"]["parts"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            let clean = strip_think_tags(&out);
            if !clean.is_empty() {
                return Ok(clean);
            }
        }
        Err(AiTranslateErr::Fallback(last_err))
    }

    async fn translate_openai_compat(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, AiTranslateErr> {
        let key = cfg.ai_api_key.trim();
        if key.is_empty() {
            return Err(AiTranslateErr::Fatal(format!(
                "Thiếu API Key cho {}",
                cfg.translator_engine
            )));
        }
        let is_groq = cfg.translator_engine == "groq";
        let default_url = if is_groq {
            "https://api.groq.com/openai/v1"
        } else {
            "https://api.openai.com/v1"
        };
        let base_url = if cfg.ai_base_url.trim().is_empty() {
            default_url
        } else {
            cfg.ai_base_url.trim().trim_end_matches('/')
        };
        let provider = if is_groq || base_url.contains("groq.com") {
            ProviderKind::Groq
        } else {
            ProviderKind::OpenAi
        };

        let (scope, candidates) = get_candidate_models(
            client,
            provider,
            ModelCapability::Text,
            base_url,
            key,
            &cfg.ai_model,
        )
        .await;
        if candidates.is_empty() {
            return Err(AiTranslateErr::Fallback(
                "Tất cả model AI đang hết quota tạm thời".into(),
            ));
        }

        let (sys, user) = self.build_llm_prompt(text, cfg);
        let mut last_err = String::from("LLM Translate failed");
        for model in candidates.into_iter().take(2) {
            let mut payload = json!({
                "model": model,
                "temperature": 0.2,
                "max_tokens": 512,
                "messages": [
                    { "role": "system", "content": sys },
                    { "role": "user", "content": user }
                ]
            });
            if model.contains("gpt-oss") {
                payload["reasoning_effort"] = json!("low");
            }
            let resp = match client
                .post(format!("{base_url}/chat/completions"))
                .timeout(Duration::from_millis(2800))
                .bearer_auth(key)
                .json(&payload)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    mark_model_cooldown(&scope, &model, Duration::from_secs(30));
                    last_err = format!("LLM request error: {e}");
                    continue;
                }
            };
            let status = resp.status();
            let body = match resp.text().await {
                Ok(b) => b,
                Err(e) => {
                    last_err = format!("LLM read error: {e}");
                    continue;
                }
            };
            if !status.is_success() {
                last_err = format!("LLM HTTP {status}: {body}");
                if !record_failure_and_should_retry(&scope, &model, status, &body) {
                    return Err(AiTranslateErr::Fatal(last_err));
                }
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
                last_err = "LLM parse error".into();
                continue;
            };
            let out = val["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("");
            let clean = strip_think_tags(out);
            if !clean.is_empty() {
                return Ok(clean);
            }
        }
        Err(AiTranslateErr::Fallback(last_err))
    }

    async fn translate_ollama(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, AiTranslateErr> {
        let base_url = if cfg.ai_base_url.trim().is_empty() {
            "http://localhost:11434"
        } else {
            cfg.ai_base_url.trim().trim_end_matches('/')
        };
        let (scope, candidates) = get_candidate_models(
            client,
            ProviderKind::Ollama,
            ModelCapability::Text,
            base_url,
            "",
            &cfg.ai_model,
        )
        .await;
        if candidates.is_empty() {
            return Err(AiTranslateErr::Fallback("Ollama không sẵn sàng".into()));
        }
        let (sys, user) = self.build_llm_prompt(text, cfg);
        let mut last_err = String::from("Ollama error");
        for model in candidates.into_iter().take(2) {
            let payload = json!({
                "model": model,
                "stream": false,
                "messages": [
                    { "role": "system", "content": sys },
                    { "role": "user", "content": user }
                ]
            });
            let resp = match client
                .post(format!("{base_url}/api/chat"))
                .json(&payload)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    mark_model_cooldown(&scope, &model, Duration::from_secs(30));
                    last_err = format!("Ollama error: {e}");
                    continue;
                }
            };
            let status = resp.status();
            let body = match resp.text().await {
                Ok(b) => b,
                Err(e) => {
                    last_err = format!("Ollama read error: {e}");
                    continue;
                }
            };
            if !status.is_success() {
                last_err = format!("Ollama HTTP {status}: {body}");
                let _ = record_failure_and_should_retry(&scope, &model, status, &body);
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
                continue;
            };
            let out = val["message"]["content"].as_str().unwrap_or("");
            let clean = strip_think_tags(out);
            if !clean.is_empty() {
                return Ok(clean);
            }
        }
        Err(AiTranslateErr::Fallback(last_err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glossary_works() {
        let pairs = parse_glossary("Tarnished=Kẻ Bị Ruồng Bỏ\n# comment\nGrace=Ân Điển");
        assert_eq!(pairs.len(), 2);
        let out = apply_glossary("Rise, Tarnished, seek Grace.", &pairs);
        assert!(out.contains("Kẻ Bị Ruồng Bỏ"));
        assert!(out.contains("Ân Điển"));
    }

    #[test]
    fn clients5_parses_both_shapes() {
        let explicit = serde_json::json!(["Rời khỏi nhà."]);
        assert_eq!(parse_clients5_json(&explicit), "Rời khỏi nhà.");

        let auto_det = serde_json::json!([["Xin chào", "en"]]);
        assert_eq!(parse_clients5_json(&auto_det), "Xin chào");
    }

    #[test]
    fn strip_think_removes_reasoning_block() {
        let raw = "<think>analyze line</think>\nCẩn thận phía trước!";
        assert_eq!(strip_think_tags(raw), "Cẩn thận phía trước!");
    }
}
