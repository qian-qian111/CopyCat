//! CTC 解码与保守垃圾过滤。

pub(crate) use crate::ocr::types::is_kept_single_symbol;

/// CTC 字符级低置信度阈值（低于此值计入 low_conf_chars，用于识别长公式中的局部错字/漏字）。
const LOW_CHAR_CONF: f32 = 0.72;

#[cfg(test)]
pub(crate) fn ctc_decode(probs: &[f32], seq_len: usize, vocab: usize, chars: &[String]) -> (String, f32) {
    let (text, avg, _, _) = ctc_decode_stats(probs, seq_len, vocab, chars);
    (text, avg)
}

pub(crate) fn ctc_decode_stats(
    probs: &[f32],
    seq_len: usize,
    vocab: usize,
    chars: &[String],
) -> (String, f32, f32, usize) {
    let mut out = String::new();
    let mut last: isize = -1;
    let mut conf_sum = 0.0f32;
    let mut conf_cnt = 0usize;
    let mut min_conf = 1.0f32;
    let mut low_chars = 0usize;

    for t in 0..seq_len {
        let row = &probs[t * vocab..(t + 1) * vocab];
        let mut best_i = 0usize;
        let mut best_p = f32::NEG_INFINITY;
        for (i, &p) in row.iter().enumerate() {
            if p > best_p {
                best_p = p;
                best_i = i;
            }
        }
        let i = best_i as isize;
        if i == last {
            continue;
        }
        last = i;
        if best_i == 0 {
            continue;
        }
        if best_i < chars.len() {
            out.push_str(&chars[best_i]);
            conf_sum += best_p;
            conf_cnt += 1;
            if best_p < min_conf {
                min_conf = best_p;
            }
            if best_p < LOW_CHAR_CONF {
                low_chars += 1;
            }
        }
    }
    let avg = if conf_cnt > 0 {
        conf_sum / conf_cnt as f32
    } else {
        0.0
    };
    let eff_min = if conf_cnt > 0 { min_conf } else { 0.0 };
    (out, avg, eff_min, low_chars)
}

fn is_circled(c: char) -> bool {
    ('\u{2460}'..='\u{2473}').contains(&c)
}

/// 保守过滤装饰线、项目符号等垃圾；保留代码括号 `{}`/`[]`/`()`、省略号、破折号、问号与数学符号。
pub fn is_garbage(text: &str) -> bool {
    const SEPARATOR: &str = "=-_~─━│┃+";
    const BULLETS: &str = "●○◆◇■□▪▫◎◉▲▼▶◀★☆♥♡✓✗÷";

    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if is_kept_single_symbol(t) {
        return false;
    }
    let chars: Vec<char> = t.chars().collect();
    if !chars.iter().any(|c| c.is_alphanumeric()) {
        let compact: Vec<char> = chars.iter().copied().filter(|c| !c.is_whitespace()).collect();
        if compact.len() >= 3
            && compact.iter().all(|&c| c == compact[0])
            && SEPARATOR.contains(compact[0])
        {
            return true;
        }
        let first = chars[0];
        let all_same = chars.iter().all(|&c| c == first);
        if all_same && BULLETS.contains(first) {
            return true;
        }
        if all_same && (first == '—' || first == '…') {
            return false;
        }
        return chars.len() <= 2;
    }
    if chars.len() == 1 && "图◎◉○●◆◇■□▲▼▶◀★☆♥♡✓✗×÷".contains(chars[0]) {
        return true;
    }
    if chars.len() >= 2 {
        let first = chars[0];
        if chars.iter().all(|&c| c == first) && (is_circled(first) || "●○◆◇■□▪▫@#*·~".contains(first))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_preserves_meaningful_punctuation_and_braces() {
        assert!(!is_garbage("..."));
        assert!(!is_garbage("???"));
        assert!(!is_garbage("***"));
        assert!(!is_garbage("——"));
        assert!(!is_garbage("……"));
        assert!(!is_garbage("}"));
        assert!(!is_garbage("{"));
        assert!(!is_garbage("∫"));
        assert!(is_garbage("==="));
        assert!(is_garbage("---"));
        assert!(is_garbage("●●●"));
        assert!(is_garbage("②②"));
        assert!(is_garbage("⑩⑩"));
    }

    #[test]
    fn ctc_averages_only_non_blank_chars() {
        let chars = vec!["blank".into(), "A".into(), "B".into()];
        let probs = vec![
            0.99, 0.01, 0.0,
            0.2, 0.5, 0.3,
            0.99, 0.01, 0.0,
            0.1, 0.1, 0.8,
        ];
        let (text, conf) = ctc_decode(&probs, 4, 3, &chars);
        assert_eq!(text, "AB");
        assert!((conf - 0.65).abs() < 1e-4, "expected 0.65 got {conf}");
    }
}
