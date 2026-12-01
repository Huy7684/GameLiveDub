use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HALLUCINATIONS: &[&str] = &[
    "thank you.",
    "thank you",
    "thanks for watching.",
    "thanks for watching!",
    "subscribe",
    "you",
    "bye.",
    "mbc",
    "subtitles by",
    "amara.org",
];

pub fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn is_meaningful_text(text: &str, min_chars: usize) -> bool {
    let cleaned = normalize_text(text);
    if cleaned.chars().count() < min_chars {
        return false;
    }
    if cleaned.chars().all(|c| !c.is_alphanumeric()) {
        return false;
    }
    if HALLUCINATIONS.contains(&cleaned.to_lowercase().as_str()) {
        return false;
    }
    true
}

pub fn text_similarity(a: &str, b: &str) -> f32 {
    let na: Vec<char> = normalize_text(a).to_lowercase().chars().collect();
    let nb: Vec<char> = normalize_text(b).to_lowercase().chars().collect();
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    if na == nb {
        return 1.0;
    }
    // Normalized Levenshtein similarity
    let m = na.len();
    let n = nb.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if na[i - 1] == nb[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[n] as f32;
    1.0 - dist / (m.max(n) as f32)
}

pub struct RecentTextDeduplicator {
    threshold: f32,
    cooldown: Duration,
    max_history: usize,
    history: VecDeque<(String, Instant)>,
}

impl RecentTextDeduplicator {
    pub fn new(threshold: f32, cooldown_secs: f32, max_history: usize) -> Self {
        Self {
            threshold,
            cooldown: Duration::from_secs_f32(cooldown_secs),
            max_history,
            history: VecDeque::with_capacity(max_history),
        }
    }

    pub fn should_process(&mut self, text: &str) -> bool {
        let cleaned = normalize_text(text);
        if !is_meaningful_text(&cleaned, 2) {
            return false;
        }
        let now = Instant::now();
        for (prev, ts) in &self.history {
            if now.duration_since(*ts) <= self.cooldown && text_similarity(&cleaned, prev) >= self.threshold {
                return false;
            }
        }
        if self.history.len() >= self.max_history {
            self.history.pop_front();
        }
        self.history.push_back((cleaned, now));
        true
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_suppresses_jitter() {
        assert_eq!(normalize_text("  Hello \n  world! "), "Hello world!");
        assert!(!is_meaningful_text("...", 2));
        assert!(!is_meaningful_text("Thanks for watching.", 2));

        let mut d = RecentTextDeduplicator::new(0.85, 5.0, 10);
        assert!(d.should_process("Press E to open"));
        assert!(!d.should_process("Press E to ope"));
    }
}
