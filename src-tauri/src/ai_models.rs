use parking_lot::Mutex;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelCapability {
    Text,
    Vision,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Gemini,
    Groq,
    OpenAi,
    Ollama,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Gemini => "gemini",
            ProviderKind::Groq => "groq",
            ProviderKind::OpenAi => "openai",
            ProviderKind::Ollama => "ollama",
        }
    }
}

#[derive(Debug, Clone)]
struct DiscoveryCacheEntry {
    fetched_at: Instant,
    models: Vec<String>,
}

const DISCOVERY_TTL: Duration = Duration::from_secs(15 * 60);
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(75);
const TRANSIENT_COOLDOWN: Duration = Duration::from_secs(30);
const UNSUPPORTED_COOLDOWN: Duration = Duration::from_secs(30 * 60);

static DISCOVERY_CACHE: LazyLock<Mutex<HashMap<String, DiscoveryCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static MODEL_COOLDOWNS: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_scope(provider: ProviderKind, base_url: &str, api_key: &str) -> String {
    let key_suffix = api_key
        .chars()
        .rev()
        .take(6)
        .collect::<String>();
    format!("{}:{}:{}", provider.as_str(), base_url.trim_end_matches('/'), key_suffix)
}

fn cooldown_key(scope: &str, model: &str) -> String {
    format!("{scope}::{model}")
}

pub fn is_model_on_cooldown(scope: &str, model: &str) -> bool {
    let now = Instant::now();
    let mut map = MODEL_COOLDOWNS.lock();
    if let Some(&until) = map.get(&cooldown_key(scope, model)) {
        if until > now {
            return true;
        }
        map.remove(&cooldown_key(scope, model));
    }
    false
}

pub fn mark_model_cooldown(scope: &str, model: &str, duration: Duration) {
    MODEL_COOLDOWNS
        .lock()
        .insert(cooldown_key(scope, model), Instant::now() + duration);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    AuthFatal,
    ModelUnsupported,
    RateLimited,
    Transient,
}

pub fn classify_http_failure(status: StatusCode, body: &str) -> FailureKind {
    let low = body.to_ascii_lowercase();
    if status == StatusCode::UNAUTHORIZED {
        return FailureKind::AuthFatal;
    }
    if status == StatusCode::FORBIDDEN
        && (low.contains("api_key")
            || low.contains("api key")
            || low.contains("invalid_api_key")
            || low.contains("service_disabled"))
    {
        return FailureKind::AuthFatal;
    }
    if status == StatusCode::BAD_REQUEST
        && (low.contains("api_key_invalid")
            || low.contains("api key not valid")
            || low.contains("invalid_api_key")
            || low.contains("incorrect api key"))
    {
        return FailureKind::AuthFatal;
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || low.contains("resource_exhausted")
        || low.contains("rate_limit")
        || low.contains("rate limit")
        || low.contains("quota")
    {
        return FailureKind::RateLimited;
    }
    if status == StatusCode::NOT_FOUND
        || (status == StatusCode::BAD_REQUEST
            && (low.contains("model")
                || low.contains("not found")
                || low.contains("not supported")
                || low.contains("deprecated")
                || low.contains("decommissioned")
                || low.contains("thinking")
                || low.contains("audio")
                || low.contains("image")
                || low.contains("modality")))
        || low.contains("model_not_found")
        || low.contains("model_decommissioned")
    {
        return FailureKind::ModelUnsupported;
    }
    FailureKind::Transient
}

pub fn record_failure_and_should_retry(
    scope: &str,
    model: &str,
    status: StatusCode,
    body: &str,
) -> bool {
    match classify_http_failure(status, body) {
        FailureKind::AuthFatal => false,
        FailureKind::ModelUnsupported => {
            mark_model_cooldown(scope, model, UNSUPPORTED_COOLDOWN);
            true
        }
        FailureKind::RateLimited => {
            mark_model_cooldown(scope, model, RATE_LIMIT_COOLDOWN);
            true
        }
        FailureKind::Transient => {
            mark_model_cooldown(scope, model, TRANSIENT_COOLDOWN);
            true
        }
    }
}

pub fn seed_models(provider: ProviderKind, cap: ModelCapability) -> &'static [&'static str] {
    match (provider, cap) {
        (ProviderKind::Gemini, ModelCapability::Text) => &[
            "gemini-2.5-flash-lite",
            "gemini-2.0-flash-lite",
            "gemini-2.5-flash",
            "gemini-2.0-flash",
            "gemini-1.5-flash-8b",
            "gemini-1.5-flash",
        ],
        (ProviderKind::Gemini, ModelCapability::Vision | ModelCapability::Audio) => &[
            "gemini-2.5-flash-lite",
            "gemini-2.5-flash",
            "gemini-2.0-flash-lite",
            "gemini-2.0-flash",
            "gemini-1.5-flash",
        ],
        (ProviderKind::Groq, ModelCapability::Text) => &[
            "llama-3.1-8b-instant",
            "openai/gpt-oss-20b",
            "qwen/qwen3-32b",
            "llama-3.3-70b-versatile",
        ],
        (ProviderKind::Groq, ModelCapability::Vision) => &[
            "meta-llama/llama-4-scout-17b-16e-instruct",
            "meta-llama/llama-4-maverick-17b-128e-instruct",
        ],
        (ProviderKind::OpenAi, ModelCapability::Text | ModelCapability::Vision) => &[
            "gpt-4.1-nano",
            "gpt-4o-mini",
            "gpt-4.1-mini",
        ],
        (ProviderKind::Ollama, _) => &["qwen2.5:7b"],
        _ => &[],
    }
}

fn is_gemini_model_suitable(id: &str, cap: ModelCapability) -> bool {
    let low = id.to_ascii_lowercase();
    if !low.starts_with("gemini-") {
        return false;
    }
    let bad = [
        "embedding",
        "aqa",
        "imagen",
        "veo",
        "lyria",
        "-tts",
        "native-audio",
        "-live",
        "live-",
        "robotics",
        "computer-use",
        "deep-research",
        "nano-banana",
        "gemini-1.0",
    ];
    if bad.iter().any(|b| low.contains(b)) {
        return false;
    }
    if low.contains("-image") || low.contains("image-") {
        return false;
    }
    match cap {
        ModelCapability::Text => true,
        ModelCapability::Vision => !low.contains("gemini-1.0-pro"),
        ModelCapability::Audio => {
            !low.contains("1.5-flash-8b") && !low.contains("gemini-1.0")
        }
    }
}

fn is_groq_model_suitable(id: &str, cap: ModelCapability) -> bool {
    let low = id.to_ascii_lowercase();
    let bad = [
        "whisper",
        "guard",
        "safeguard",
        "tts",
        "playai",
        "orpheus",
        "embed",
        "allam",
    ];
    if bad.iter().any(|b| low.contains(b)) {
        return false;
    }
    match cap {
        ModelCapability::Vision => {
            low.contains("vision") || low.contains("scout") || low.contains("maverick") || low.contains("vl")
        }
        ModelCapability::Text => true,
        ModelCapability::Audio => false,
    }
}

fn is_openai_model_suitable(id: &str, cap: ModelCapability) -> bool {
    let low = id.to_ascii_lowercase();
    let bad = [
        "whisper",
        "tts",
        "dall-e",
        "gpt-image",
        "embedding",
        "moderation",
        "realtime",
        "audio",
        "transcribe",
        "search",
        "babbage",
        "davinci",
        "codex",
    ];
    if bad.iter().any(|b| low.contains(b)) {
        return false;
    }
    match cap {
        ModelCapability::Text => {
            low.contains("gpt-") || low.starts_with("o1") || low.starts_with("o3") || low.starts_with("o4") || low.contains("nano") || low.contains("mini")
        }
        ModelCapability::Vision => {
            low.contains("4o") || low.contains("4.1") || low.contains("gpt-5") || low.contains("vision")
        }
        ModelCapability::Audio => false,
    }
}

fn extract_param_billions(low: &str) -> Option<u32> {
    let bytes = low.as_bytes();
    let mut best: Option<u32> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'b' {
                let prev_ok = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
                let next_ok = i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_alphanumeric();
                if prev_ok && next_ok {
                    if let Ok(num) = low[start..i].parse::<u32>() {
                        best = Some(best.map_or(num, |cur| cur.min(num)));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    best
}

fn gemini_version_penalty(low: &str) -> i32 {
    if low.contains("2.5") {
        0
    } else if low.contains("2.0") {
        2
    } else if low.contains("3.") || low.contains("3-") {
        3
    } else if low.contains("1.5") {
        5
    } else {
        8
    }
}

/// Lower score = lighter / faster / higher quota priority.
pub fn model_lightness_score(provider: ProviderKind, model: &str) -> i32 {
    let low = model.to_ascii_lowercase();
    match provider {
        ProviderKind::Gemini => {
            let mut score = if low.contains("flash-lite") {
                100
            } else if low.contains("8b") {
                120
            } else if low.contains("flash") {
                200
            } else if low.contains("pro") {
                800
            } else {
                500
            };
            score += gemini_version_penalty(&low) * 5;
            if low.contains("preview") {
                score += 6;
            }
            if low.contains("exp") {
                score += 12;
            }
            if low.contains("latest") {
                score += 3;
            }
            if low.matches('-').count() >= 3 && low.chars().filter(|c| c.is_ascii_digit()).count() >= 5 {
                score += 4;
            }
            score
        }
        ProviderKind::Groq | ProviderKind::OpenAi | ProviderKind::Ollama => {
            let mut score = if low.contains("nano") {
                50
            } else if low.contains("flash-lite") {
                60
            } else if let Some(b) = extract_param_billions(&low) {
                (b as i32) * 10
            } else if low.contains("mini") {
                150
            } else if low.contains("flash") {
                200
            } else {
                500
            };
            if low.contains("instant") || low.contains("lite") {
                score -= 10;
            }
            if low.contains("reasoning") || low.contains("r1") || low.contains("qwq") {
                score += 120;
            }
            if low.contains("preview") || low.contains("exp") {
                score += 15;
            }
            score
        }
    }
}

pub fn rank_candidates(
    provider: ProviderKind,
    cap: ModelCapability,
    explicit_model: &str,
    discovered: &[String],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut auto_pool: Vec<String> = Vec::new();

    for m in discovered {
        let trimmed = m.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ok = match provider {
            ProviderKind::Gemini => is_gemini_model_suitable(trimmed, cap),
            ProviderKind::Groq => is_groq_model_suitable(trimmed, cap),
            ProviderKind::OpenAi => is_openai_model_suitable(trimmed, cap),
            ProviderKind::Ollama => true,
        };
        if ok && seen.insert(trimmed.to_string()) {
            auto_pool.push(trimmed.to_string());
        }
    }

    if auto_pool.is_empty() {
        for &seed in seed_models(provider, cap) {
            if seen.insert(seed.to_string()) {
                auto_pool.push(seed.to_string());
            }
        }
    }

    auto_pool.sort_by(|a, b| {
        model_lightness_score(provider, a)
            .cmp(&model_lightness_score(provider, b))
            .then_with(|| a.cmp(b))
    });

    let exp = explicit_model.trim();
    if exp.is_empty() {
        auto_pool
    } else {
        let mut out = Vec::with_capacity(auto_pool.len() + 1);
        out.push(exp.to_string());
        for m in auto_pool {
            if m != exp {
                out.push(m);
            }
        }
        out
    }
}

async fn fetch_live_models(
    client: &Client,
    provider: ProviderKind,
    base_url: &str,
    api_key: &str,
) -> Option<Vec<String>> {
    let base = base_url.trim_end_matches('/');
    match provider {
        ProviderKind::Gemini => {
            let url = format!("{base}/models?key={api_key}&pageSize=100");
            let resp = client
                .get(url)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let val: Value = resp.json().await.ok()?;
            let arr = val["models"].as_array()?;
            let mut out = Vec::new();
            for item in arr {
                let Some(name) = item["name"].as_str() else {
                    continue;
                };
                let supports_gen = item["supportedGenerationMethods"]
                    .as_array()
                    .map(|ms| ms.iter().any(|v| v.as_str() == Some("generateContent")))
                    .unwrap_or(true);
                if supports_gen {
                    out.push(name.strip_prefix("models/").unwrap_or(name).to_string());
                }
            }
            Some(out)
        }
        ProviderKind::Groq | ProviderKind::OpenAi => {
            let url = format!("{base}/models");
            let resp = client
                .get(url)
                .bearer_auth(api_key)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let val: Value = resp.json().await.ok()?;
            let arr = val["data"].as_array()?;
            let mut out = Vec::new();
            for item in arr {
                if item["active"].as_bool() == Some(false) {
                    continue;
                }
                if let Some(id) = item["id"].as_str() {
                    out.push(id.to_string());
                }
            }
            Some(out)
        }
        ProviderKind::Ollama => {
            let url = format!("{base}/api/tags");
            let resp = client
                .get(url)
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let val: Value = resp.json().await.ok()?;
            let arr = val["models"].as_array()?;
            let out = arr
                .iter()
                .filter_map(|m| m["name"].as_str().map(ToString::to_string))
                .collect();
            Some(out)
        }
    }
}

/// Returns ordered candidate models (lightest available first) and the cooldown scope key.
pub async fn get_candidate_models(
    client: &Client,
    provider: ProviderKind,
    cap: ModelCapability,
    base_url: &str,
    api_key: &str,
    explicit_model: &str,
) -> (String, Vec<String>) {
    let scope = cache_scope(provider, base_url, api_key);

    let cached = {
        let guard = DISCOVERY_CACHE.lock();
        guard
            .get(&scope)
            .filter(|e| e.fetched_at.elapsed() < DISCOVERY_TTL)
            .map(|e| e.models.clone())
    };

    let discovered = match cached {
        Some(list) => list,
        None => {
            let fetched = fetch_live_models(client, provider, base_url, api_key)
                .await
                .unwrap_or_default();
            if !fetched.is_empty() {
                DISCOVERY_CACHE.lock().insert(
                    scope.clone(),
                    DiscoveryCacheEntry {
                        fetched_at: Instant::now(),
                        models: fetched.clone(),
                    },
                );
            }
            fetched
        }
    };

    let ranked = rank_candidates(provider, cap, explicit_model, &discovered);
    let mut ready = Vec::with_capacity(ranked.len());
    for m in &ranked {
        if !is_model_on_cooldown(&scope, m) {
            ready.push(m.clone());
        }
    }
    // If every candidate is currently cooling down, keep the full ranked list empty?
    // Returning empty lets callers skip pointless duplicate 429s and fail fast to fallback.
    (scope, ready)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_prefers_lightest_flash_lite_first() {
        let discovered = vec![
            "gemini-2.5-pro".to_string(),
            "gemini-2.5-flash".to_string(),
            "gemini-2.5-flash-lite".to_string(),
            "gemini-2.0-flash-lite".to_string(),
            "gemini-embedding-001".to_string(),
        ];
        let ranked = rank_candidates(ProviderKind::Gemini, ModelCapability::Text, "", &discovered);
        assert_eq!(ranked.first().map(String::as_str), Some("gemini-2.5-flash-lite"));
        assert!(!ranked.iter().any(|m| m.contains("embedding")));
        let lite_idx = ranked.iter().position(|m| m == "gemini-2.5-flash-lite").unwrap();
        let flash_idx = ranked.iter().position(|m| m == "gemini-2.5-flash").unwrap();
        let pro_idx = ranked.iter().position(|m| m == "gemini-2.5-pro").unwrap();
        assert!(lite_idx < flash_idx);
        assert!(flash_idx < pro_idx);
    }

    #[test]
    fn groq_prefers_smallest_parameter_model_first() {
        let discovered = vec![
            "llama-3.3-70b-versatile".to_string(),
            "openai/gpt-oss-120b".to_string(),
            "openai/gpt-oss-20b".to_string(),
            "llama-3.1-8b-instant".to_string(),
            "whisper-large-v3-turbo".to_string(),
        ];
        let ranked = rank_candidates(ProviderKind::Groq, ModelCapability::Text, "", &discovered);
        assert_eq!(ranked.first().map(String::as_str), Some("llama-3.1-8b-instant"));
        assert!(!ranked.iter().any(|m| m.contains("whisper")));
        let m8 = ranked.iter().position(|m| m == "llama-3.1-8b-instant").unwrap();
        let m20 = ranked.iter().position(|m| m == "openai/gpt-oss-20b").unwrap();
        let m70 = ranked.iter().position(|m| m == "llama-3.3-70b-versatile").unwrap();
        let m120 = ranked.iter().position(|m| m == "openai/gpt-oss-120b").unwrap();
        assert!(m8 < m20 && m20 < m70 && m70 < m120);
    }

    #[test]
    fn explicit_model_runs_first_while_keeping_fallbacks() {
        let ranked = rank_candidates(
            ProviderKind::Gemini,
            ModelCapability::Text,
            "gemini-2.5-flash",
            &[],
        );
        assert_eq!(ranked[0], "gemini-2.5-flash");
        assert!(ranked.contains(&"gemini-2.5-flash-lite".to_string()));
    }

    #[test]
    fn cooldown_skips_rate_limited_model() {
        let scope = "gemini:test:xyz";
        assert!(!is_model_on_cooldown(scope, "gemini-2.5-flash-lite"));
        assert!(record_failure_and_should_retry(
            scope,
            "gemini-2.5-flash-lite",
            StatusCode::TOO_MANY_REQUESTS,
            "RESOURCE_EXHAUSTED"
        ));
        assert!(is_model_on_cooldown(scope, "gemini-2.5-flash-lite"));
        assert!(!record_failure_and_should_retry(
            scope,
            "gemini-2.5-flash-lite",
            StatusCode::UNAUTHORIZED,
            "invalid api key"
        ));
    }
}
