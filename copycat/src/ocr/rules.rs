//! 文本质量判断：决定“要不要换引擎 / 要不要调 AI”的规则。
//!
//! 这里只做纯文本判断，不依赖任何系统 API，方便单测。

use regex::Regex;
use std::sync::OnceLock;

/// 判断这段文本像不像数学公式或编程代码。
/// Windows OCR 对这两类内容识别很差，需要切到 PaddleOCR 重跑；
/// 在混合模式下也用于控制数学/代码回退到视觉 AI，因此需要避免把 `print`/`point`/`else` 等普通英文误判。
pub fn looks_like_math_or_code(text: &str) -> bool {
    // 强代码特征（无歧义符号/组合，允许子串匹配以容忍 OCR 吞空格）
    const STRONG_CODE_HINTS: &[&str] = &[
        "for(", "if(", "while(", "->", "::", "++", "&&", "||",
        "#include", "#define", "printf", "scanf", "cout", "endl", "std::",
        "vector<", "NULL", "typedef", "malloc", "sizeof", "MAXV", "INF",
        "SELECT ", "def ", "function(",
    ];
    for h in STRONG_CODE_HINTS {
        if text.contains(h) {
            return true;
        }
    }

    // 独立代码关键字（用词边界，防止命中 print/point/internet/something else 等普通文本）
    static RE_CODE_KW: OnceLock<Regex> = OnceLock::new();
    let re_kw = RE_CODE_KW.get_or_init(|| {
        Regex::new(
            r"\b(?:int|void|return|for|while|if|else|const|var|let|function|import|class|struct|public|static|boolean|string|true|false|break|continue|SELECT)\b",
        )
        .unwrap()
    });
    if re_kw.is_match(text)
        && text.chars().any(|c| matches!(c, '(' | ')' | '{' | '}' | '[' | ']' | ';' | '=' | '<' | '>' | ':'))
    {
        return true;
    }

    // 数学符号特征（补齐 Unicode 减号 −、∀、∃、∏、·、′ 及常用上下标）
    let math_chars = [
        '=', '+', '-', '−', '*', '/', '|', '<', '>', '^', '%', '·', '′',
        '∫', '∑', '∏', '√', '±', '×', '÷', '≤', '≥', '≠', '≈',
        '∞', '∂', '∇', '∀', '∃', '∈', '∉', '⊂', '⊃', '∪', '∩', '→', '←',
        'α', 'β', 'γ', 'δ', 'ε', 'θ', 'λ', 'μ', 'ξ', 'π', 'σ', 'φ', 'ω',
        '⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹', 'ⁿ',
        '₀', '₁', '₂', '₃', '₄', '₅', '₆', '₇', '₈', '₉', 'ₙ',
    ];
    let count = text.chars().filter(|c| math_chars.contains(c)).count();
    if count >= 3 {
        return true;
    }

    // 大量花括号/方括号/逗号 —— 数组初始化、矩阵、代码块
    let brackets = text
        .chars()
        .filter(|c| matches!(c, '{' | '}' | '[' | ']' | ',' | ';'))
        .count();
    if brackets >= 6 {
        return true;
    }

    // 拉丁字母+数字占比高
    let total = text.chars().filter(|c| !c.is_whitespace()).count();
    if total > 0 {
        let latin = text.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let digits = text.chars().filter(|c| c.is_ascii_digit()).count();
        if (latin + digits) as f32 / total as f32 > 0.45 && count >= 1 {
            return true;
        }
    }
    false
}

/// Windows OCR 结果看起来像乱码时返回 true。
///
/// 专门抓"没有明显数学符号、但内容明显不对"的手写公式误识别，例如：
///   "知三矩 A 的括值為：，囝 6 明 )- 、的却 · 剌"
/// 判据（任意一条命中即认为可疑，交给本地 PaddleOCR 重跑）：
///   1. 标点/符号比例 > 0.15（正常中文一般 < 0.12）
///   2. 数字比例 > 0.25（中文正文里很少掺这么多数字）
///   3. 按空白切出的 token 里，超过一半是单字符
pub fn looks_suspicious(text: &str) -> bool {
    let nonspace: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if nonspace.is_empty() {
        return false;
    }
    let n = nonspace.len() as f32;
    let is_cjk = |c: char| ('\u{4E00}'..='\u{9FFF}').contains(&c);

    let punct = nonspace
        .iter()
        .filter(|&&c| !c.is_alphanumeric() && !is_cjk(c))
        .count() as f32;
    if punct / n > 0.15 {
        return true;
    }

    let digits = nonspace.iter().filter(|c| c.is_ascii_digit()).count() as f32;
    if digits / n > 0.25 {
        return true;
    }

    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() >= 4 {
        let short = toks.iter().filter(|w| w.chars().count() <= 1).count();
        if short * 2 >= toks.len() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspicious_catches_handwriting_garbage() {
        // 真实日志里 Windows OCR 对手写矩阵吐出的乱码
        assert!(looks_suspicious("知三矩 A 的括值為：，囝 6 明 )- 、的却 · 剌"));
    }

    #[test]
    fn suspicious_not_triggered_for_normal_text() {
        assert!(!looks_suspicious("up主什么时候更新下一集啊"));
        assert!(!looks_suspicious("已知图的邻接矩阵："));
        assert!(!looks_suspicious("小明明：说得好有道理1.2万"));
        assert!(!looks_suspicious("线性代数期末高概"));
        assert!(!looks_suspicious(""));
    }

    #[test]
    fn math_code_detection() {
        assert!(looks_like_math_or_code(
            "int A[MAXV][MAXV]={{0,1,0,1,1},{1,0,1,1,0}};"
        ));
        assert!(looks_like_math_or_code("P(AUB) = P(A) + P(B) - P(AnB)"));
        assert!(looks_like_math_or_code("∀x ∈ R, E(X²) − [E(X)]²"));
        assert!(!looks_like_math_or_code("今天天气不错"));
        assert!(!looks_like_math_or_code("Please print the key point or something else"));
    }
}
