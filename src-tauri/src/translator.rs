use crate::config::AppConfig;
use parking_lot::Mutex;
use reqwest::Client;
use serde_json::json;
use std::collections::{HashMap, VecDeque};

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
    v_trim
        .replace("Cái quái gì địa ngục", "Cái quái gì thế")
        .replace("cái quái gì địa ngục", "cái quái gì thế")
        .replace("Hãy làm cho nó dễ dàng", "Cứ bình tĩnh")
        .replace("hãy làm cho nó dễ dàng", "cứ bình tĩnh")
        .replace("Cái xấu của tôi", "Lỗi của tôi")
        .replace("Bạn cá cược", "Chắc chắn rồi")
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

        let translated = match cfg.translator_engine.as_str() {
            "gemini" => self.translate_gemini(client, input, cfg).await?,
            "openai" | "groq" => self.translate_openai_compat(client, input, cfg).await?,
            "ollama" => self.translate_ollama(client, input, cfg).await?,
            _ => {
                let raw = self.translate_free_cascade(client, input, src, dst).await?;
                let pairs = parse_glossary(&cfg.glossary);
                if pairs.is_empty() {
                    raw
                } else {
                    apply_glossary(&raw, &pairs)
                }
            }
        };

        let cleaned = unescape_html_entities(translated.trim()).trim().to_string();
        let cleaned = if dst.eq_ignore_ascii_case("vi") && cfg.translator_engine == "google_free" {
            polish_spoken_vietnamese(input, &cleaned)
        } else {
            cleaned
        };
        if !cleaned.is_empty() {
            let mut cache = self.cache.lock();
            let mut order = self.cache_order.lock();
            if cache.len() >= 256 {
                if let Some(old_k) = order.pop_front() {
                    cache.remove(&old_k);
                }
            }
            cache.insert(key.clone(), cleaned.clone());
            order.push_back(key);

            let mut hist = self.history.lock();
            if hist.len() >= 5 {
                hist.pop_front();
            }
            hist.push_back((text.to_string(), cleaned.clone()));
        }
        Ok(cleaned)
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
        match tokio::time::timeout(std::time::Duration::from_millis(350), &mut f1).await {
            Ok(Ok(res)) if !res.is_empty() => return Ok(res),
            Ok(_) => {}
            Err(_) => {
                // Hedged race after 350ms so slow routes never bottleneck live translation
                let f2 = self.translate_google_gtx(client, text, src, dst);
                tokio::select! {
                    r1 = &mut f1 => {
                        if let Ok(res) = r1 {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                    }
                    r2 = f2 => {
                        if let Ok(res) = r2 {
                            if !res.is_empty() {
                                return Ok(res);
                            }
                        }
                    }
                }
            }
        }

        if let Ok(res) = self.translate_google_gtx(client, text, src, dst).await {
            if !res.is_empty() {
                return Ok(res);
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
            .timeout(std::time::Duration::from_millis(2400))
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
            .timeout(std::time::Duration::from_millis(2400))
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
            Translate from {} to {}. Output ONLY the natural, concise spoken translation \
            suitable for live voice dubbing. No quotes, notes, or markdown.",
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
    ) -> Result<String, String> {
        let key = cfg.ai_api_key.trim();
        if key.is_empty() {
            return Err("Thiếu Gemini API Key".into());
        }
        let model = if cfg.ai_model.trim().is_empty() {
            "gemini-2.5-flash"
        } else {
            cfg.ai_model.trim()
        };
        let (sys, user) = self.build_llm_prompt(text, cfg);
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={key}"
        );
        let mut gen_cfg = json!({ "temperature": 0.2, "maxOutputTokens": 256 });
        if model.contains("2.5") {
            gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": 0 });
        }
        let payload = json!({
            "system_instruction": { "parts": [{ "text": sys }] },
            "contents": [{ "role": "user", "parts": [{ "text": user }] }],
            "generationConfig": gen_cfg
        });
        let resp = client
            .post(url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Gemini Translate error: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Gemini read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("Gemini HTTP {status}: {body}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Gemini parse error: {e}"))?;
        let out = val["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        Ok(out)
    }

    async fn translate_openai_compat(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let key = cfg.ai_api_key.trim();
        if key.is_empty() {
            return Err(format!("Thiếu API Key cho {}", cfg.translator_engine));
        }
        let (default_url, default_model) = if cfg.translator_engine == "groq" {
            ("https://api.groq.com/openai/v1", "openai/gpt-oss-20b")
        } else {
            ("https://api.openai.com/v1", "gpt-4o-mini")
        };
        let base_url = if cfg.ai_base_url.trim().is_empty() {
            default_url
        } else {
            cfg.ai_base_url.trim().trim_end_matches('/')
        };
        let model = if cfg.ai_model.trim().is_empty() {
            default_model
        } else {
            cfg.ai_model.trim()
        };

        let (sys, user) = self.build_llm_prompt(text, cfg);
        let mut payload = json!({
            "model": model,
            "temperature": 0.2,
            "max_tokens": 256,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": user }
            ]
        });
        if model.contains("gpt-oss") {
            payload["reasoning_effort"] = json!("low");
        }
        let resp = client
            .post(format!("{base_url}/chat/completions"))
            .bearer_auth(key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("LLM request error: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("LLM read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("LLM HTTP {status}: {body}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("LLM parse error: {e}"))?;
        Ok(val["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    async fn translate_ollama(
        &self,
        client: &Client,
        text: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let base_url = if cfg.ai_base_url.trim().is_empty() {
            "http://localhost:11434"
        } else {
            cfg.ai_base_url.trim().trim_end_matches('/')
        };
        let model = if cfg.ai_model.trim().is_empty() {
            "qwen2.5:7b"
        } else {
            cfg.ai_model.trim()
        };
        let (sys, user) = self.build_llm_prompt(text, cfg);
        let payload = json!({
            "model": model,
            "stream": false,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": user }
            ]
        });
        let resp = client
            .post(format!("{base_url}/api/chat"))
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Ollama error: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Ollama read error: {e}"))?;
        if !status.is_success() {
            return Err(format!("Ollama HTTP {status}: {body}"));
        }
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Ollama parse error: {e}"))?;
        Ok(val["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string())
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
}
