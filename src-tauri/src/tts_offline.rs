pub const OFFLINE_VI_SAMPLE_RATE: u32 = 16000;

pub fn is_available() -> bool {
    cfg!(has_embedded_vi_tts)
}

fn vocab_id(ch: char) -> Option<i64> {
    let id = match ch {
        'ụ' => 0,
        'x' => 1,
        's' => 2,
        'è' => 3,
        'ì' => 4,
        'ặ' => 5,
        'ứ' => 6,
        'ơ' => 7,
        'u' => 8,
        'ư' => 9,
        'ằ' => 10,
        'ỳ' => 11,
        'â' => 12,
        'c' => 13,
        'v' => 14,
        'ệ' => 15,
        'ồ' => 16,
        '_' => 17,
        'ỵ' => 18,
        'ộ' => 19,
        'ẻ' => 20,
        'g' => 21,
        'ạ' => 22,
        'ĩ' => 23,
        'ả' => 24,
        'õ' => 25,
        'ỡ' => 26,
        'ẳ' => 27,
        'ô' => 28,
        'a' => 29,
        'i' => 30,
        'o' => 31,
        'ừ' => 32,
        'ỹ' => 33,
        'ổ' => 34,
        'à' => 35,
        'ờ' => 36,
        'ý' => 37,
        'ù' => 38,
        '–' => 39,
        'ề' => 40,
        'ễ' => 41,
        'ẵ' => 42,
        'ỏ' => 43,
        '\'' => 44,
        'ò' => 45,
        'ố' => 46,
        'q' => 47,
        'ọ' => 48,
        'ẩ' => 49,
        'ự' => 50,
        'ã' => 51,
        '2' => 52,
        'ị' => 53,
        'e' => 54,
        'đ' => 55,
        'ó' => 56,
        'ầ' => 57,
        'é' => 58,
        'ớ' => 59,
        'ế' => 60,
        'ủ' => 61,
        'ử' => 62,
        'd' => 63,
        'ữ' => 64,
        'ắ' => 65,
        'ẽ' => 66,
        'ẫ' => 67,
        'm' => 68,
        'ể' => 69,
        'ũ' => 70,
        'ỉ' => 71,
        'ẹ' => 72,
        'ỗ' => 73,
        'í' => 74,
        'y' => 75,
        'ú' => 76,
        'á' => 77,
        'p' => 78,
        'k' => 79,
        't' => 80,
        'ấ' => 81,
        'l' => 82,
        'ở' => 83,
        ' ' => 84,
        'h' => 85,
        'ỷ' => 86,
        'ậ' => 87,
        'b' => 88,
        'ă' => 89,
        'n' => 90,
        'ê' => 91,
        'r' => 92,
        'ợ' => 93,
        '-' => 94,
        _ => return None,
    };
    Some(id)
}

fn digit_word(d: u32) -> &'static str {
    match d {
        0 => "không",
        1 => "một",
        2 => "hai",
        3 => "ba",
        4 => "bốn",
        5 => "năm",
        6 => "sáu",
        7 => "bảy",
        8 => "tám",
        9 => "chín",
        _ => "",
    }
}

fn read_three_digits(n: u32, full: bool) -> String {
    let hundreds = n / 100;
    let tens = (n / 10) % 10;
    let ones = n % 10;
    let mut parts: Vec<&str> = Vec::new();

    if hundreds > 0 || full {
        parts.push(digit_word(hundreds));
        parts.push("trăm");
        if tens == 0 && ones > 0 {
            parts.push("lẻ");
        }
    }

    if tens > 1 {
        parts.push(digit_word(tens));
        parts.push("mươi");
        match ones {
            0 => {}
            1 => parts.push("mốt"),
            4 => parts.push("tư"),
            5 => parts.push("lăm"),
            _ => parts.push(digit_word(ones)),
        }
    } else if tens == 1 {
        parts.push("mười");
        match ones {
            0 => {}
            5 => parts.push("lăm"),
            _ => parts.push(digit_word(ones)),
        }
    } else if ones > 0 {
        parts.push(digit_word(ones));
    }

    parts.join(" ")
}

fn number_to_vietnamese(num_str: &str) -> String {
    let Ok(n) = num_str.parse::<u64>() else {
        return num_str
            .chars()
            .filter_map(|c| c.to_digit(10).map(digit_word))
            .collect::<Vec<_>>()
            .join(" ");
    };
    if n == 0 {
        return "không".into();
    }
    if n >= 1_000_000_000 {
        return num_str
            .chars()
            .filter_map(|c| c.to_digit(10).map(digit_word))
            .collect::<Vec<_>>()
            .join(" ");
    }

    let millions = (n / 1_000_000) as u32;
    let thousands = ((n / 1_000) % 1_000) as u32;
    let rest = (n % 1_000) as u32;
    let mut out: Vec<String> = Vec::new();

    if millions > 0 {
        out.push(format!("{} triệu", read_three_digits(millions, false)));
    }
    if thousands > 0 {
        out.push(format!(
            "{} nghìn",
            read_three_digits(thousands, millions > 0)
        ));
    }
    if rest > 0 {
        out.push(read_three_digits(rest, millions > 0 || thousands > 0));
    }
    out.join(" ")
}

/// Normalizes Vietnamese text (expanding numbers, separating punctuation into spaces, and
/// adapting stray English consonants `f/j/w/z`) and encodes to `Xenova/mms-tts-vie` token IDs
/// with `add_blank = true` (`0` interspersed around every character).
pub fn tokenize_vietnamese_mms(text: &str) -> Vec<i64> {
    let lower = text.to_lowercase();
    let mut expanded = String::with_capacity(lower.len() + 16);
    let mut chars = lower.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() {
            let mut num = String::new();
            num.push(ch);
            while let Some(&next_ch) = chars.peek() {
                if next_ch.is_ascii_digit() {
                    num.push(next_ch);
                    chars.next();
                } else {
                    break;
                }
            }
            if !expanded.is_empty() && !expanded.ends_with(' ') {
                expanded.push(' ');
            }
            expanded.push_str(&number_to_vietnamese(&num));
            expanded.push(' ');
        } else {
            match ch {
                '’' | '‘' => expanded.push('\''),
                '—' => expanded.push('–'),
                '.' | ',' | '!' | '?' | ';' | ':' | '…' | '/' | '\\' | '(' | ')' | '[' | ']'
                | '{' | '}' | '"' | '“' | '”' => expanded.push(' '),
                'f' => expanded.push_str("ph"),
                'j' => expanded.push_str("gi"),
                'w' => expanded.push('u'),
                'z' => expanded.push('d'),
                _ => expanded.push(ch),
            }
        }
    }

    let mut raw_ids: Vec<i64> = Vec::with_capacity(expanded.len());
    let mut prev_space = true;
    for ch in expanded.chars() {
        if let Some(id) = vocab_id(ch) {
            if id == 84 {
                if !prev_space {
                    raw_ids.push(84);
                    prev_space = true;
                }
            } else {
                raw_ids.push(id);
                prev_space = false;
            }
        }
    }
    while raw_ids.last() == Some(&84) {
        raw_ids.pop();
    }
    if raw_ids.is_empty() {
        return Vec::new();
    }

    // `add_blank = true` (`VitsTokenizer`): interleave pad token 0 around every token.
    let mut out = Vec::with_capacity(raw_ids.len() * 2 + 1);
    out.push(0);
    for id in raw_ids {
        out.push(id);
        out.push(0);
    }
    out
}

#[cfg(has_embedded_vi_tts)]
mod imp {
    use super::{tokenize_vietnamese_mms, OFFLINE_VI_SAMPLE_RATE};
    use ort::{
        session::{builder::GraphOptimizationLevel, Session},
        value::Tensor,
    };
    use parking_lot::Mutex;
    use std::sync::OnceLock;

    static MMS_VIE_ONNX: &[u8] = include_bytes!("../models/mms_tts_vie.onnx");

    struct OfflineViEngine {
        session: Session,
        needs_attention_mask: bool,
    }

    static ENGINE: OnceLock<Result<Mutex<OfflineViEngine>, String>> = OnceLock::new();

    fn init_engine() -> Result<Mutex<OfflineViEngine>, String> {
        let env = ort::init()
            .with_name("AutoDichTTS")
            .build()
            .map_err(|e| format!("ORT init error: {e}"))?;
        let threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 6))
            .unwrap_or(4);
        let session = Session::builder(&env)
            .map_err(|e| format!("ORT builder error: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(|e| format!("ORT opt error: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("ORT threads error: {e}"))?
            .commit_from_memory(MMS_VIE_ONNX)
            .map_err(|e| format!("MMS-TTS load error: {e}"))?;

        let needs_attention_mask = session
            .inputs()
            .iter()
            .any(|o| o.name() == "attention_mask");

        Ok(Mutex::new(OfflineViEngine {
            session,
            needs_attention_mask,
        }))
    }

    fn get_engine() -> Result<&'static Mutex<OfflineViEngine>, String> {
        match ENGINE.get_or_init(init_engine) {
            Ok(m) => Ok(m),
            Err(e) => Err(e.clone()),
        }
    }

    pub fn prewarm() {
        let _ = synthesize("xin chào");
    }

    pub fn synthesize(text: &str) -> Result<(Vec<f32>, u32), String> {
        let ids = tokenize_vietnamese_mms(text);
        if ids.is_empty() {
            return Ok((Vec::new(), OFFLINE_VI_SAMPLE_RATE));
        }
        let seq_len = ids.len();
        let engine_lock = get_engine()?;
        let mut engine = engine_lock.lock();

        let input_ids = Tensor::<i64>::from_array(([1_usize, seq_len], ids))
            .map_err(|e| format!("ORT input_ids error: {e}"))?;

        let outputs = if engine.needs_attention_mask {
            let mask = Tensor::<i64>::from_array(([1_usize, seq_len], vec![1_i64; seq_len]))
                .map_err(|e| format!("ORT mask error: {e}"))?;
            engine
                .session
                .run(ort::inputs![
                    "input_ids" => input_ids,
                    "attention_mask" => mask
                ])
                .map_err(|e| format!("MMS-TTS run error: {e}"))?
        } else {
            engine
                .session
                .run(ort::inputs!["input_ids" => input_ids])
                .map_err(|e| format!("MMS-TTS run error: {e}"))?
        };

        let out_val = outputs.get("waveform").unwrap_or(&outputs[0]);
        let (_shape, samples) = out_val
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("MMS-TTS extract error: {e}"))?;
        Ok((samples.to_vec(), OFFLINE_VI_SAMPLE_RATE))
    }
}

#[cfg(not(has_embedded_vi_tts))]
mod imp {
    pub fn prewarm() {}

    pub fn synthesize(_text: &str) -> Result<(Vec<f32>, u32), String> {
        Err("Offline Vietnamese AI TTS model is not embedded in this build".into())
    }
}

pub fn prewarm() {
    if cfg!(has_embedded_vi_tts) {
        imp::prewarm();
    }
}

pub fn synthesize_vietnamese(text: &str) -> Result<(Vec<f32>, u32), String> {
    imp::synthesize(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_vietnamese_with_blank_padding() {
        let ids = tokenize_vietnamese_mms("Xin chào!");
        assert_eq!(ids.first().copied(), Some(0));
        assert_eq!(ids.last().copied(), Some(0));
        // "xin chào" = 8 chars => 8 * 2 + 1 = 17 tokens
        assert_eq!(ids.len(), 17);
        assert_eq!(ids[1], 1); // 'x'
        assert_eq!(ids[3], 30); // 'i'
        assert_eq!(ids[5], 90); // 'n'
        assert_eq!(ids[7], 84); // ' '
    }

    #[test]
    fn expands_numbers_and_separates_punctuation() {
        assert_eq!(number_to_vietnamese("0"), "không");
        assert_eq!(number_to_vietnamese("15"), "mười lăm");
        assert_eq!(number_to_vietnamese("105"), "một trăm lẻ năm");
        assert_eq!(number_to_vietnamese("2026"), "hai nghìn không trăm hai mươi sáu");

        let a = tokenize_vietnamese_mms("Đi,nhanh lên 15 giây!");
        let b = tokenize_vietnamese_mms("đi nhanh lên mười lăm giây");
        assert_eq!(a, b);
    }
}
