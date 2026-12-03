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

/// Repairs frequent OCR confusions on thin white game fonts (`I` -> `l` or `|`, `0` -> `O`, etc.),
/// including tokens with surrounding quotes or trailing punctuation.
pub fn fix_ocr_english_glitches(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for raw in text.split_whitespace() {
        let mut w = raw.replace('|', "I");
        let lead_len = w
            .char_indices()
            .find(|(_, c)| !matches!(c, '"' | '\'' | '‘' | '“' | '(' | '['))
            .map(|(i, _)| i)
            .unwrap_or(w.len());
        let trail_start = w
            .char_indices()
            .rev()
            .find(|(_, c)| !matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '’' | '”' | ')' | ']'))
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(lead_len);

        if lead_len < trail_start {
            let lead = &w[..lead_len];
            let core = &w[lead_len..trail_start];
            let trail = &w[trail_start..];
            let lower = core.to_ascii_lowercase();
            let fixed = match lower.as_str() {
                "l" => Some("I".to_string()),
                "l'm" | "l’m" | "1'm" | "1’m" => Some("I'm".to_string()),
                "l'll" | "l’ll" | "1'll" | "1’ll" => Some("I'll".to_string()),
                "l've" | "l’ve" | "1've" | "1’ve" => Some("I've".to_string()),
                "l'd" | "l’d" | "1'd" | "1’d" => Some("I'd".to_string()),
                "lt's" | "lt’s" | "1t's" | "1t’s" => {
                    Some(if core.starts_with('L') { "It's" } else { "it's" }.to_string())
                }
                "lt'd" | "lt’d" => {
                    Some(if core.starts_with('L') { "It'd" } else { "it'd" }.to_string())
                }
                "lt'll" | "lt’ll" => {
                    Some(if core.starts_with('L') { "It'll" } else { "it'll" }.to_string())
                }
                "lt" => Some(if core.starts_with('L') { "It" } else { "it" }.to_string()),
                "lsn't" | "lsn’t" => Some("isn't".to_string()),
                "lf" => Some(if core.starts_with('L') { "If" } else { "if" }.to_string()),
                "ln" => Some(if core.starts_with('L') { "In" } else { "in" }.to_string()),
                "lnto" => Some(if core.starts_with('L') { "Into" } else { "into" }.to_string()),
                "ls" => Some(if core.starts_with('L') { "Is" } else { "is" }.to_string()),
                "thls" => Some(if core.starts_with('T') { "This" } else { "this" }.to_string()),
                "wlth" => Some(if core.starts_with('W') { "With" } else { "with" }.to_string()),
                "tne" => Some(if core.starts_with('T') { "The" } else { "the" }.to_string()),
                "y0u" => Some(if core.starts_with('Y') { "You" } else { "you" }.to_string()),
                "d0n't" | "d0n’t" => {
                    Some(if core.starts_with('D') { "Don't" } else { "don't" }.to_string())
                }
                "n0t" => Some("not".to_string()),
                "kn0w" => Some("know".to_string()),
                "w1ll" => Some("will".to_string()),
                "st1ll" => Some("still".to_string()),
                _ => None,
            };
            if let Some(rep) = fixed {
                w = format!("{lead}{rep}{trail}");
            } else if let Some(rest) = core.strip_prefix("l'") {
                w = format!("{lead}I'{rest}{trail}");
            } else if let Some(rest) = core.strip_prefix("l’") {
                w = format!("{lead}I'{rest}{trail}");
            }
        }
        words.push(w);
    }
    words.join(" ")
}

/// Detects non-dialogue license plates, vehicle badges, and random alphanumeric prop codes
/// read while driving (e.g. "46EEK572", "SA 29BKP", "LSPD", "SAN ANDREAS", "VAPID").
pub fn is_non_dialogue_plate_or_prop(trimmed: &str) -> bool {
    let alpha_cnt = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_cnt == 0 {
        return true;
    }
    if !trimmed.is_ascii() {
        return false;
    }
    let digit_cnt = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
    let lower_cnt = trimmed.chars().filter(|c| c.is_ascii_lowercase()).count();
    let char_cnt = trimmed.chars().count();
    let has_sentence_punct = trimmed.chars().any(|c| matches!(c, '.' | ',' | '!' | '?' | ';'));

    if digit_cnt > 0 && alpha_cnt <= 5 && char_cnt <= 10 {
        return true;
    }

    // All-caps alphanumeric plate / unit code ("SA 46EEK572", "84TNR219", "LSPD 402", "67K-902B")
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if digit_cnt > 0 && lower_cnt == 0 && words.len() <= 4 && char_cnt <= 24 {
        let has_mixed_token = words.iter().any(|w| {
            let has_d = w.chars().any(|c| c.is_ascii_digit());
            let has_a = w.chars().any(|c| c.is_ascii_alphabetic());
            has_d && has_a
        });
        if has_mixed_token || (digit_cnt >= 2 && !has_sentence_punct) {
            return true;
        }
    }

    // Vowel-less ALL-CAPS code ("LSPD", "KGB", "BCTR", "XRT") — preserve common interjections
    if lower_cnt == 0 && !has_sentence_punct && alpha_cnt <= 10 {
        let upper = trimmed.to_ascii_uppercase();
        let has_vowel = upper
            .chars()
            .any(|c| matches!(c, 'A' | 'E' | 'I' | 'O' | 'U' | 'Y'));
        if !has_vowel
            && !matches!(
                upper.trim_matches(|c: char| !c.is_ascii_alphabetic()),
                "HMM" | "SHH" | "PSST" | "MHM" | "BRR" | "ZZZ"
            )
        {
            return true;
        }

        // Common standalone GTA/in-world plate headers, vehicle makes, and street brands (no lowercase/punct)
        if matches!(
            upper.trim(),
            "SAN ANDREAS"
                | "LOS SANTOS"
                | "BLAINE COUNTY"
                | "PALETO BAY"
                | "AMMU-NATION"
                | "AMMU NATION"
                | "VAPID"
                | "BRAVADO"
                | "DECLASSE"
                | "KARIN"
                | "MAIBATSU"
                | "PFISTER"
                | "PEGASSI"
                | "ALBANY"
                | "EMPEROR"
                | "ANNIS"
                | "BENEFACTOR"
                | "GROTTI"
                | "PROGEN"
                | "DEWBAUCHEE"
                | "TRUFFADE"
                | "DINKA"
                | "SHITZU"
                | "NAGASAKI"
                | "OVERFLOD"
                | "CANIS"
                | "WILLARD"
                | "VULCAR"
                | "LAMPADATI"
                | "WEENY"
                | "POLICE"
                | "SHERIFF"
                | "EMERGENCY"
                | "TAXI"
                | "SPRUNK"
                | "ECOLA"
                | "ONE WAY"
        ) {
            return true;
        }
    }

    // Catch random mixed-digit/letter OCR hallucinations regardless of case (e.g. "0iishf9ds", "a8fkl2", "h4g2k1m")
    // when they appear standalone or without a surrounding normal multi-word sentence.
    let clean_alpha_words = words
        .iter()
        .filter(|raw| {
            let t = raw.trim_matches(|c: char| !c.is_alphanumeric());
            t.chars().count() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic())
        })
        .count();
    let has_garbled_mixed_token = words.iter().any(|raw| {
        let t = raw.trim_matches(|c: char| !c.is_alphanumeric());
        let d_cnt = t.chars().filter(|c| c.is_ascii_digit()).count();
        let a_cnt = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if d_cnt == 0 || a_cnt == 0 {
            return false;
        }
        let low = t.to_ascii_lowercase();
        let is_ordinal = low.ends_with("st")
            || low.ends_with("nd")
            || low.ends_with("rd")
            || low.ends_with("th");
        if is_ordinal && t.chars().take(t.len().saturating_sub(2)).all(|c| c.is_ascii_digit()) {
            return false;
        }
        let mut transitions = 0usize;
        let mut prev_is_digit: Option<bool> = None;
        for ch in t.chars().filter(|c| c.is_ascii_alphanumeric()) {
            let is_d = ch.is_ascii_digit();
            if let Some(p) = prev_is_digit {
                if p != is_d {
                    transitions += 1;
                }
            }
            prev_is_digit = Some(is_d);
        }
        // e.g. "0iishf9ds" (transitions=3, d_cnt=2, a_cnt=8) or any long non-word >=6 mixing >=2 digits + letters
        transitions >= 2 || (d_cnt >= 2 && a_cnt >= 2) || (t.chars().count() >= 6 && clean_alpha_words < 2)
    });
    if has_garbled_mixed_token && clean_alpha_words < 2 {
        return true;
    }

    // Catch standalone blurry-texture gibberish without digits ("bcdfghj", "sssss", "llili")
    if words.len() <= 2 && !has_sentence_punct {
        for raw in &words {
            let t = raw.trim_matches(|c: char| !c.is_ascii_alphabetic());
            let mut max_consec_cons = 0usize;
            let mut cur_cons = 0usize;
            let mut max_repeat = 0usize;
            let mut cur_repeat = 0usize;
            let mut prev_ch: Option<char> = None;
            for ch in t.to_ascii_lowercase().chars() {
                if prev_ch == Some(ch) {
                    cur_repeat += 1;
                } else {
                    cur_repeat = 1;
                    prev_ch = Some(ch);
                }
                max_repeat = max_repeat.max(cur_repeat);

                if matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u' | 'y') {
                    cur_cons = 0;
                } else {
                    cur_cons += 1;
                    max_consec_cons = max_consec_cons.max(cur_cons);
                }
            }
            if max_consec_cons >= 6 || max_repeat >= 5 {
                return true;
            }
        }
    }

    false
}

pub fn is_meaningful_text(text: &str, min_chars: usize) -> bool {
    let cleaned = normalize_text(text);
    if cleaned.chars().count() < min_chars {
        return false;
    }
    if cleaned.chars().all(|c| !c.is_alphanumeric()) {
        return false;
    }
    if is_non_dialogue_plate_or_prop(&cleaned) {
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

/// Detects when a shorter OCR fragment is actually a clipped/degraded re-read of a longer
/// active subtitle (e.g. `"operate you under the influen"` right after `"You should not be operating this vehicle while under the influence."`).
fn is_degraded_subset_of(short: &str, long: &str) -> bool {
    let tokenize = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_ascii_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    };
    let ws = tokenize(short);
    let wl = tokenize(long);
    if ws.len() < 2 || wl.len() <= ws.len() {
        return false;
    }

    let mut matched = 0usize;
    let mut strong_matched = 0usize;
    let mut used = vec![false; wl.len()];
    for sw in &ws {
        let found = wl.iter().enumerate().position(|(idx, lw)| {
            if used[idx] {
                return false;
            }
            if lw == sw {
                return true;
            }
            // Match truncated word stems like "influen" vs "influence" or "whi" vs "while"
            let s_chars = sw.chars().count();
            let l_chars = lw.chars().count();
            if s_chars >= 3 && l_chars >= 4 && (lw.starts_with(sw.as_str()) || sw.starts_with(lw.as_str())) {
                return true;
            }
            false
        });
        if let Some(idx) = found {
            used[idx] = true;
            matched += 1;
            if sw.chars().count() >= 4 {
                strong_matched += 1;
            }
        }
    }

    matched >= 2 && strong_matched >= 1 && (matched * 2 >= ws.len())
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
    history: VecDeque<(String, Instant, i32)>,
    first_empty_at: Option<Instant>,
    consecutive_empty: u32,
}

impl RecentTextDeduplicator {
    pub fn new(threshold: f32, cooldown_secs: f32, max_history: usize) -> Self {
        Self {
            threshold,
            cooldown: Duration::from_secs_f32(cooldown_secs),
            max_history,
            history: VecDeque::with_capacity(max_history),
            first_empty_at: None,
            consecutive_empty: 0,
        }
    }

    /// Marks that an OCR scan saw no subtitle on screen. Only clears active-line history after
    /// >= 3 consecutive empty scans spanning >= 1.8s so momentary OCR blinks never repeat the same line.
    pub fn note_empty_frame(&mut self) {
        self.consecutive_empty = self.consecutive_empty.saturating_add(1);
        if self.first_empty_at.is_none() {
            self.first_empty_at = Some(Instant::now());
        }
    }

    /// Returns `Some(text_to_translate)` with incremental/scrolled prefixes stripped,
    /// or `None` if duplicate/noise.
    pub fn accept_or_extract_delta(&mut self, text: &str) -> Option<String> {
        self.accept_or_extract_delta_with_quality(text, 0)
    }

    /// Same as `accept_or_extract_delta`, but also allows emitting an updated frame when OCR
    /// readability improves noticeably (fixing an earlier garbled read of the same subtitle).
    pub fn accept_or_extract_delta_with_quality(
        &mut self,
        text: &str,
        quality: i32,
    ) -> Option<String> {
        let cleaned = normalize_text(text);
        if !is_meaningful_text(&cleaned, 2) {
            return None;
        }
        let now = Instant::now();
        let should_clear = self.consecutive_empty >= 3
            && self
                .first_empty_at
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(1800));
        self.first_empty_at = None;
        self.consecutive_empty = 0;
        if should_clear {
            self.history.clear();
        }

        let cleaned_chars = cleaned.chars().count();
        let cleaned_words = cleaned.split_whitespace().count();
        for (prev, ts, prev_q) in &self.history {
            if now.duration_since(*ts) <= self.cooldown {
                // Only re-emit an already-active line if >= 2 new words appeared, it grew noticeably
                // longer with new wording, or a genuinely garbled read improved by >= 15 points.
                let prev_chars = prev.chars().count();
                let prev_words = prev.split_whitespace().count();
                let grew_longer = cleaned_words >= prev_words + 2
                    || (cleaned_chars > prev_chars + 8 && text_similarity(&cleaned, prev) < 0.88);
                let cleaner_upgrade = quality >= *prev_q + 15 && cleaned_chars + 2 >= prev_chars;
                let degraded_subset = now.duration_since(*ts) <= Duration::from_secs(4)
                    && cleaned_chars + 4 < prev_chars
                    && quality <= *prev_q + 2
                    && is_degraded_subset_of(&cleaned, prev);
                if degraded_subset {
                    return None;
                }
                if !grew_longer
                    && !cleaner_upgrade
                    && (text_similarity(&cleaned, prev) >= self.threshold
                        || (cleaned_words >= 3 && word_overlap_similarity(&cleaned, prev) >= 0.78))
                {
                    return None;
                }
            }
        }

        // Check most recent line within 6s for typewriter/scrolling continuation
        let mut to_emit = cleaned.clone();
        if let Some((last_prev, ts, _)) = self.history.back() {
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
        self.history.push_back((cleaned, now, quality));
        Some(to_emit)
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.first_empty_at = None;
        self.consecutive_empty = 0;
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
        assert_eq!(
            fix_ocr_english_glitches("\"l'm ready,\" tne guard said, \"lf y0u are.\""),
            "\"I'm ready,\" the guard said, \"if you are.\""
        );
    }

    #[test]
    fn dedup_allows_cleaner_ocr_upgrade_and_suppresses_reordered_spam() {
        let mut d = RecentTextDeduplicator::new(0.85, 12.0, 14);
        assert_eq!(
            d.accept_or_extract_delta_with_quality("T0 consume med|cinal plants.", 40)
                .as_deref(),
            Some("T0 consume med|cinal plants.")
        );
        assert_eq!(
            d.accept_or_extract_delta_with_quality("To consume medicinal plants.", 72)
                .as_deref(),
            Some("To consume medicinal plants.")
        );
        assert!(d.accept_or_extract_delta_with_quality("To consume plants medicinal", 70).is_none());
        assert!(d.accept_or_extract_delta_with_quality("plants. To consume medicinal", 70).is_none());
    }

    #[test]
    fn dedup_blocks_chopped_partial_overwrites_of_complete_line() {
        let mut d = RecentTextDeduplicator::new(0.85, 6.0, 14);
        let full = "You should not be operating this vehicle while under the influence.";
        assert_eq!(
            d.accept_or_extract_delta_with_quality(full, 65).as_deref(),
            Some(full)
        );
        // Degraded partial subset read right after must be suppressed
        assert!(d
            .accept_or_extract_delta_with_quality("operate you under the influen", 40)
            .is_none());
        assert!(d
            .accept_or_extract_delta_with_quality("sh vehicle while under", 35)
            .is_none());
        // Genuine distinct next short sentence must still pass through immediately
        assert_eq!(
            d.accept_or_extract_delta_with_quality("Watch out!", 50)
                .as_deref(),
            Some("Watch out!")
        );
    }

    #[test]
    fn dedup_ignores_brief_empty_blinks_and_minor_punctuation_jitter() {
        let mut d = RecentTextDeduplicator::new(0.85, 6.0, 14);
        assert_eq!(
            d.accept_or_extract_delta_with_quality("Yeah, yeah, yeah, more or less", 60)
                .as_deref(),
            Some("Yeah, yeah, yeah, more or less")
        );
        // 1-2 empty OCR blinks must NOT clear active history and cause repeats
        d.note_empty_frame();
        d.note_empty_frame();
        assert!(d
            .accept_or_extract_delta_with_quality("Yeah yeah yeah, more or less!", 66)
            .is_none());
        assert!(d
            .accept_or_extract_delta_with_quality("Yeah, yeah, yeah, more or less...", 62)
            .is_none());
    }

    #[test]
    fn meaningful_text_blocks_gta_plates_and_prop_codes_but_keeps_dialogue() {
        assert!(!is_meaningful_text("46EEK572", 2));
        assert!(!is_meaningful_text("SA 46EEK572", 2));
        assert!(!is_meaningful_text("SAN ANDREAS", 2));
        assert!(!is_meaningful_text("VAPID", 2));
        assert!(!is_meaningful_text("LSPD 402", 2));
        assert!(!is_meaningful_text("0iishf9ds", 2));
        assert!(!is_meaningful_text("a8fkl2x", 2));
        assert!(!is_meaningful_text("bcdfghj", 2));
        assert!(!is_meaningful_text("sssss", 2));
        // Real dialogue mentioning places, ordinals, or numbers still passes
        assert!(is_meaningful_text("Welcome back to Los Santos.", 2));
        assert!(is_meaningful_text("Meet me at Route 68.", 2));
        assert!(is_meaningful_text("On the 1st and 2nd floor.", 2));
        assert!(is_meaningful_text("Watch out!", 2));
        assert!(is_meaningful_text("Hmm...", 2));
    }
}
