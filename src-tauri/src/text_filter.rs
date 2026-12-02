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
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '|' | '~' | '^' | '_' | '`' | '•'))
        .trim()
        .to_string()
}

/// Repairs frequent Windows OCR confusions on thin white game fonts (`I` -> `l` or `|`).
pub fn fix_ocr_english_glitches(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for raw in text.split_whitespace() {
        let mut w = raw.replace('|', "I");
        let lower = w.to_ascii_lowercase();
        let fixed = match lower.as_str() {
            "l" => Some("I".to_string()),
            "l'm" | "l’m" => Some("I'm".to_string()),
            "l'll" | "l’ll" => Some("I'll".to_string()),
            "l've" | "l’ve" => Some("I've".to_string()),
            "l'd" | "l’d" => Some("I'd".to_string()),
            "lt's" | "lt’s" => Some(if w.starts_with('L') { "It's" } else { "it's" }.to_string()),
            "lt" => Some("it".to_string()),
            "lsn't" | "lsn’t" => Some("isn't".to_string()),
            "lf" => Some(if w.starts_with('L') { "If" } else { "if" }.to_string()),
            "ln" => Some(if w.starts_with('L') { "In" } else { "in" }.to_string()),
            "ls" => Some(if w.starts_with('L') { "Is" } else { "is" }.to_string()),
            _ => None,
        };
        if let Some(rep) = fixed {
            w = rep;
        } else if let Some(rest) = w.strip_prefix("l'") {
            w = format!("I'{rest}");
        } else if let Some(rest) = w.strip_prefix("l’") {
            w = format!("I'{rest}");
        }
        words.push(w);
    }
    words.join(" ")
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

/// Order-insensitive word-overlap ratio so split OCR boxes reordered on the same line
/// are still caught as duplicates.
pub fn word_overlap_similarity(a: &str, b: &str) -> f32 {
    let words_of = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_ascii_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    };
    let wa = words_of(a);
    let wb = words_of(b);
    if wa.is_empty() || wb.is_empty() {
        return 0.0;
    }
    let mut matched = 0usize;
    let mut used = vec![false; wb.len()];
    for w in &wa {
        if let Some(pos) = wb
            .iter()
            .enumerate()
            .position(|(idx, bw)| !used[idx] && bw == w)
        {
            used[pos] = true;
            matched += 1;
        }
    }
    let union = wa.len() + wb.len() - matched;
    if union == 0 {
        0.0
    } else {
        matched as f32 / union as f32
    }
}

/// If a multi-line dialogue log scrolled (meaning the end of `prev` matches the start of `curr`
/// and `prev` had earlier words before the overlap), returns only the newly scrolled tail.
/// When a single sentence simply grows longer in place (`curr` starts with `prev`), returns `None`
/// so the complete sentence is translated and shown without chopping off its beginning.
fn strip_seen_overlap(prev: &str, curr: &str) -> Option<String> {
    let p_words: Vec<&str> = prev.split_whitespace().collect();
    let c_words: Vec<&str> = curr.split_whitespace().collect();
    if p_words.len() < 5 || c_words.is_empty() {
        return None;
    }

    // Only strip when `prev` had an earlier unshared prefix (>= 2 words before the overlap)
    let max_k = (p_words.len() - 2).min(c_words.len());
    for k in (3..=max_k).rev() {
        let p_tail = &p_words[p_words.len() - k..];
        let c_head = &c_words[..k];
        if p_tail
            .iter()
            .zip(c_head.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let tail = c_words[k..].join(" ");
            return Some(tail);
        }
    }
    None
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

    /// Returns `Some(text_to_translate)` with incremental/scrolled prefixes stripped,
    /// or `None` if duplicate/noise.
    pub fn accept_or_extract_delta(&mut self, text: &str) -> Option<String> {
        let cleaned = normalize_text(text);
        if !is_meaningful_text(&cleaned, 2) {
            return None;
        }
        let now = Instant::now();

        let cleaned_chars = cleaned.chars().count();
        for (prev, ts) in &self.history {
            if now.duration_since(*ts) <= self.cooldown {
                // Never drop a sentence as "duplicate" if it grew noticeably longer than the previous frame
                // (e.g. long subtitle finishing fade-in or typewriter reveal).
                let grew_longer = cleaned_chars > prev.chars().count() + 3;
                if !grew_longer
                    && (text_similarity(&cleaned, prev) >= self.threshold
                        || (cleaned.split_whitespace().count() >= 3
                            && word_overlap_similarity(&cleaned, prev) >= 0.78))
                {
                    return None;
                }
            }
        }

        // Check most recent line within 6s for typewriter/scrolling continuation
        let mut to_emit = cleaned.clone();
        if let Some((last_prev, ts)) = self.history.back() {
            if now.duration_since(*ts) <= Duration::from_secs(6) {
                if let Some(delta) = strip_seen_overlap(last_prev, &cleaned) {
                    if !is_meaningful_text(&delta, 3) {
                        return None;
                    }
                    to_emit = delta;
                }
            }
        }

        if self.history.len() >= self.max_history {
            self.history.pop_front();
        }
        // Store full `cleaned` so subsequent lines also match full scroll context cleanly
        self.history.push_back((cleaned, now));
        Some(to_emit)
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_suppresses_jitter_and_extracts_scroll_delta() {
        assert_eq!(normalize_text("  Hello \n  world! "), "Hello world!");
        assert!(!is_meaningful_text("...", 2));
        assert!(!is_meaningful_text("Thanks for watching.", 2));

        let mut d = RecentTextDeduplicator::new(0.85, 5.0, 10);
        assert_eq!(
            d.accept_or_extract_delta("Press E to open").as_deref(),
            Some("Press E to open")
        );
        assert!(d.accept_or_extract_delta("Press E to ope").is_none());
        // In-place sentence extension must emit the FULL completed sentence (not chop the head)
        assert_eq!(
            d.accept_or_extract_delta("Press E to open and step inside quietly.")
                .as_deref(),
            Some("Press E to open and step inside quietly.")
        );
        // True scrolled log overlap strips the already-read previous lines
        let mut d_scroll = RecentTextDeduplicator::new(0.85, 5.0, 10);
        let log1 = "First line finished. The door is locked";
        let log2 = "The door is locked so check the basement.";
        assert_eq!(d_scroll.accept_or_extract_delta(log1).as_deref(), Some(log1));
        assert_eq!(
            d_scroll.accept_or_extract_delta(log2).as_deref(),
            Some("so check the basement.")
        );
        // Even if similarity >= 0.85, growing a long sentence by a few trailing words must NOT be dropped
        let mut d2 = RecentTextDeduplicator::new(0.85, 12.0, 10);
        let partial = "You must go inside the dark forest before midnight falls and find the";
        let full = "You must go inside the dark forest before midnight falls and find the lost key.";
        assert_eq!(d2.accept_or_extract_delta(partial).as_deref(), Some(partial));
        assert_eq!(d2.accept_or_extract_delta(full).as_deref(), Some(full));
    }

    #[test]
    fn fixes_common_ocr_i_as_l_glitches() {
        assert_eq!(
            fix_ocr_english_glitches("l'm sure lt's fine, | know. Lt's go."),
            "I'm sure it's fine, I know. It's go."
        );
    }

    #[test]
    fn dedup_suppresses_reordered_ocr_box_spam() {
        let mut d = RecentTextDeduplicator::new(0.85, 12.0, 14);
        assert_eq!(
            d.accept_or_extract_delta("To consume medicinal plants.").as_deref(),
            Some("To consume medicinal plants.")
        );
        assert!(d.accept_or_extract_delta("To consume plants medicinal").is_none());
        assert!(d.accept_or_extract_delta("plants. To consume medicinal").is_none());
    }
}
