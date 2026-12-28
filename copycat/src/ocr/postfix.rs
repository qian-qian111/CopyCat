//! OCR 后处理管道（Rust 原生版，兼容旧版归档 `legacy/python_engine/copycat_ocr/postfix/` 规则）。
//!
//! 场景模式（mode）：
//!   general      通用（默认，保守）：只做全角数字/全角方括号规整（不碰 θ、箭头、∧ 等教材专属规则）
//!   oj_code      OJ / 代码：安全修正 + 代码/数学符号修正 + 行号剔除
//!   math_matrix  教材 / C 邻接矩阵：安全修正 + 数学符号修正 + 数组结构重建
//!   all          完整清洗（旧行为）：以上全部

use crate::ocr::types::PLine;
use regex::Regex;
use std::sync::OnceLock;

pub const DEFAULT_MODE: &str = "general";

pub fn normalize_mode(mode: &str) -> &'static str {
    match mode {
        "general" => "general",
        "oj_code" => "oj_code",
        "math_matrix" => "math_matrix",
        "all" => "all",
        _ => DEFAULT_MODE,
    }
}

pub fn run(mut lines: Vec<PLine>, mode: &str) -> Vec<PLine> {
    if lines.is_empty() {
        return lines;
    }
    let m = normalize_mode(mode);

    if m == "general" {
        for l in &mut lines {
            l.text = fix_symbols_safe(&l.text);
        }
    } else {
        if m == "math_matrix" || m == "all" {
            lines = fix_arrays_lines(lines);
        }
        for l in &mut lines {
            let t = textfix(&l.text);
            l.text = fix_symbols(&t);
        }
        if m == "oj_code" || m == "all" {
            lines = strip_line_numbers_lines(lines);
        }
    }

    lines
        .into_iter()
        .filter(|l| !l.text.trim().is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// 1. layoutfix: 全角数字/方括号 + 教材符号 + OJ 行号剔除
// ---------------------------------------------------------------------------

pub fn fix_symbols_safe(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32('0' as u32 + (c as u32 - '０' as u32)).unwrap_or(c),
            '［' => '[',
            '］' => ']',
            other => other,
        })
        .collect()
}

pub fn fix_symbols(text: &str) -> String {
    static RE_ADJ_ARROW: OnceLock<Regex> = OnceLock::new();
    static RE_NULL_A_END: OnceLock<Regex> = OnceLock::new();
    static RE_NULL_A: OnceLock<Regex> = OnceLock::new();
    static RE_NULL_GT: OnceLock<Regex> = OnceLock::new();

    let mut t = fix_symbols_safe(text);

    // 邻接表里 θ[ 视作顶点 0[（手动检查前一字符）
    t = replace_theta_bracket(&t);

    let re_arrow = RE_ADJ_ARROW.get_or_init(|| Regex::new(r"(?m)^(\s*\d+\[\d+\])\s*>").unwrap());
    t = re_arrow.replace_all(&t, "${1}→").into_owned();

    let re_a_end = RE_NULL_A_END.get_or_init(|| Regex::new(r"(?m)→\s*A\s*$").unwrap());
    t = re_a_end.replace_all(&t, "→∧").into_owned();

    let re_a = RE_NULL_A.get_or_init(|| Regex::new(r"→\s*A(\s|$)").unwrap());
    t = re_a.replace_all(&t, "→∧$1").into_owned();

    let re_gt = RE_NULL_GT.get_or_init(|| Regex::new(r"→\s*>(\s|$)").unwrap());
    t = re_gt.replace_all(&t, "→∧$1").into_owned();

    t
}

fn replace_theta_bracket(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c == 'θ'
            && chars.get(i + 1) == Some(&'[')
            && (i == 0 || !is_word_char(chars[i - 1]))
        {
            out.push('0');
        } else {
            out.push(c);
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 按行结构保留原始坐标执行连续行号剔除，避免删除纯行号行后坐标错位。
fn strip_line_numbers_lines(lines: Vec<PLine>) -> Vec<PLine> {
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    let (new_lines, kept_idx) = strip_line_numbers_impl(&texts);
    new_lines
        .into_iter()
        .zip(kept_idx)
        .map(|(text, idx)| {
            let mut l = lines[idx].clone();
            l.text = text;
            l
        })
        .collect()
}

fn strip_line_numbers_impl(lines: &[&str]) -> (Vec<String>, Vec<usize>) {
    static RE_ONLY_NUM: OnceLock<Regex> = OnceLock::new();
    static RE_TAIL_NUM: OnceLock<Regex> = OnceLock::new();

    let re_only = RE_ONLY_NUM.get_or_init(|| Regex::new(r"^\s*\d{1,4}\s*$").unwrap());
    let re_tail = RE_TAIL_NUM.get_or_init(|| Regex::new(r"[\s：:;](\d{1,4})\s*$").unwrap());

    // (line_idx, byte_start, byte_len)
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let stripped = line.trim_end();
        if stripped.is_empty() {
            continue;
        }
        if re_only.is_match(line) {
            candidates.push((i, 0, stripped.len()));
            continue;
        }
        if let Some(cap) = re_tail.captures(stripped) {
            if let Some(m) = cap.get(1) {
                // 保守排除：若数字紧跟在赋值/运算/代码关键字后（如 `int a = 1`、`return 2`），绝不是行号
                let before = stripped[..m.start()].trim_end();
                let is_expr_rhs = before.ends_with(|c: char| {
                    matches!(c, '=' | '+' | '-' | '*' | '/' | '<' | '>' | ',' | '(' | '[' | '{' | '→' | '←')
                }) || matches!(
                    before.split_whitespace().last().unwrap_or(""),
                    "return" | "case" | "const" | "let" | "var" | "int" | "long" | "double" | "float"
                );
                if !is_expr_rhs {
                    candidates.push((i, m.start(), m.len()));
                }
            }
        }
    }

    let passthrough = || {
        (
            lines.iter().map(|s| (*s).to_string()).collect(),
            (0..lines.len()).collect(),
        )
    };

    if candidates.len() < 2 {
        return passthrough();
    }

    let mut nums = Vec::with_capacity(candidates.len());
    for &(i, start, len) in &candidates {
        match lines[i][start..start + len].trim().parse::<i64>() {
            Ok(n) => nums.push(n),
            Err(_) => return passthrough(),
        }
    }

    if !nums.windows(2).any(|w| w[1] == w[0] + 1) {
        return passthrough();
    }

    let mut to_remove = std::collections::HashSet::new();
    for idx in 0..nums.len() - 1 {
        if nums[idx + 1] == nums[idx] + 1 {
            to_remove.insert(idx);
            to_remove.insert(idx + 1);
        }
    }

    let mut cuts = std::collections::HashMap::new();
    for ci in to_remove {
        cuts.insert(candidates[ci].0, (candidates[ci].1, candidates[ci].2));
    }

    let mut new_lines: Vec<(String, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(&(start, len)) = cuts.get(&i) {
            let trimmed_len = line.trim_end().len();
            if start == 0 && len >= trimmed_len {
                continue;
            }
            new_lines.push((line[..start].trim_end().to_string(), i));
        } else {
            new_lines.push(((*line).to_string(), i));
        }
    }

    let mut result_text: Vec<String> = Vec::new();
    let mut result_idx: Vec<usize> = Vec::new();
    for (l, idx) in new_lines {
        if l.trim().is_empty()
            && result_text.last().map(|p| p.trim().is_empty()).unwrap_or(false)
        {
            continue;
        }
        result_text.push(l);
        result_idx.push(idx);
    }
    (result_text, result_idx)
}

// ---------------------------------------------------------------------------
// 2. textfix: 代码 / 数学符号修正（仅在非 general 场景启用）
// ---------------------------------------------------------------------------

const MATH_HINTS: &str = "=+-×÷/|()[]{}<>∑∫√∂∇≤≥≠≈∞∈∉⊂⊃∪∩→←↔±";
const STRONG_MATH: &str = "=+-×÷<>∑∫√∂∇≤≥≠≈∞∈∉⊂⊃∪∩→←↔±";

const CODE_HINTS: &[&str] = &[
    "#include", "#define", "std::", "->", "::", "++", "&&", "||",
    "printf", "scanf", "cout", "endl", "vector<", "NULL", "typedef", "sizeof",
    "int main",
];

fn code_words_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:int|long|char|double|float|void|return|for|while|if|else|def|import|class|struct|const|var|function|switch|case|break|continue|MAXV|INF|SELECT)\b",
        )
        .unwrap()
    })
}

pub fn looks_like_code(text: &str) -> bool {
    if CODE_HINTS.iter().any(|h| text.contains(h)) {
        return true;
    }
    if text.chars().any(|c| matches!(c, '{' | '}' | ';')) {
        return code_words_re().is_match(text);
    }
    false
}

pub fn looks_like_math(text: &str) -> bool {
    let n = text.chars().filter(|c| MATH_HINTS.contains(*c)).count();
    if n < 2 {
        return false;
    }
    if text.chars().any(|c| STRONG_MATH.contains(c)) {
        return true;
    }
    n >= 4
}

pub fn textfix(text: &str) -> String {
    if looks_like_code(text) {
        fix_code(text)
    } else if looks_like_math(text) {
        fix_math(text)
    } else {
        text.to_string()
    }
}

fn fix_code(s: &str) -> String {
    static RE_INT1: OnceLock<Regex> = OnceLock::new();
    static RE_INT2: OnceLock<Regex> = OnceLock::new();
    static RE_MAXV: OnceLock<Regex> = OnceLock::new();
    static RE_INC: OnceLock<Regex> = OnceLock::new();
    static RE_INFINF: OnceLock<Regex> = OnceLock::new();
    static RE_BRACE1: OnceLock<Regex> = OnceLock::new();
    static RE_ROW_NO_RBRACE: OnceLock<Regex> = OnceLock::new();

    let mut t = s
        .replace('（', "(")
        .replace('）', ")")
        .replace('，', ",")
        .replace('；', ";")
        .replace('：', ":")
        .replace('【', "[")
        .replace('】', "]")
        .replace('“', "\"")
        .replace('”', "\"")
        .replace('‘', "'")
        .replace('’', "'");

    t = RE_INT1
        .get_or_init(|| Regex::new(r"\bInt\b").unwrap())
        .replace_all(&t, "int")
        .into_owned();
    t = RE_INT2
        .get_or_init(|| Regex::new(r"\bINT\b").unwrap())
        .replace_all(&t, "int")
        .into_owned();
    t = RE_MAXV
        .get_or_init(|| Regex::new(r"(?i)\bmaxv\b").unwrap())
        .replace_all(&t, "MAXV")
        .into_owned();
    t = RE_INC
        .get_or_init(|| Regex::new(r"#+\s*include").unwrap())
        .replace_all(&t, "#include")
        .into_owned();

    if t.contains("INF") || t.contains('{') {
        t = RE_INFINF
            .get_or_init(|| Regex::new(r"\bINF\s*INF\b").unwrap())
            .replace_all(&t, "INF,INF")
            .into_owned();
        t = RE_BRACE1
            .get_or_init(|| Regex::new(r"\}1(\s*;)\s*$").unwrap())
            .replace_all(&t, "}$1")
            .into_owned();
    }

    if t.contains('{') && !t.contains('}') && t.matches(',').count() >= 2 {
        let re = RE_ROW_NO_RBRACE
            .get_or_init(|| Regex::new(r"^\s*\{(?:\s|,|\d|INF)+;?\s*$").unwrap());
        if re.is_match(&t) {
            let trimmed = t.trim_end();
            if let Some(prefix) = trimmed.strip_suffix(';') {
                t = format!("{prefix}}};");
            } else {
                t = format!("{trimmed}}}");
            }
        }
    }

    t
}

fn fix_math(s: &str) -> String {
    static RE_SEP: OnceLock<Regex> = OnceLock::new();
    static RE_LEAD_SYM: OnceLock<Regex> = OnceLock::new();
    static RE_LEAD_NOISE: OnceLock<Regex> = OnceLock::new();
    static RE_ARROW: OnceLock<Regex> = OnceLock::new();
    static RE_HEX: OnceLock<Regex> = OnceLock::new();
    static RE_SPACES: OnceLock<Regex> = OnceLock::new();

    let core: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if core.chars().count() >= 3
        && RE_SEP
            .get_or_init(|| Regex::new(r"^[=\-_~·*#+─━│┃.…]+$").unwrap())
            .is_match(&core)
    {
        return String::new();
    }

    let mut t = RE_LEAD_SYM
        .get_or_init(|| Regex::new(r"^[\s\u{2460}-\u{2473}▲▼●○◆◇■□▪▫*·◎◉]+").unwrap())
        .replace_all(s, "")
        .into_owned();

    // 单个噪声汉字 + 空格 + 字母/公式
    let re_noise = RE_LEAD_NOISE.get_or_init(|| Regex::new(r"^\s*(?:目|图|◎|◉|●|○)\s+([A-Za-z\(\[|∫∑√])").unwrap());
    t = re_noise.replace(&t, "$1").into_owned();

    t = t.replace('（', "(").replace('）', ")");
    t = RE_ARROW
        .get_or_init(|| Regex::new(r"\s*->\s*").unwrap())
        .replace_all(&t, " → ")
        .into_owned();

    t = replace_cmp_ops(&t);
    t = replace_mul_x(&t);
    t = RE_HEX
        .get_or_init(|| Regex::new(r"0×([0-9A-Fa-f]+)").unwrap())
        .replace_all(&t, "0x$1")
        .into_owned();

    RE_SPACES
        .get_or_init(|| Regex::new(r"\s+").unwrap())
        .replace_all(t.trim(), " ")
        .into_owned()
}

fn replace_cmp_ops(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len() && (chars[i] == '<' || chars[i] == '>') && chars[i + 1] == '=' {
            let prev_bad = i > 0 && matches!(chars[i - 1], '<' | '>' | '=' | '!');
            let next_bad = chars.get(i + 2) == Some(&'=');
            if !prev_bad && !next_bad {
                out.push(if chars[i] == '<' { '≤' } else { '≥' });
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn replace_mul_x(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c == 'x' && i > 0 && i + 1 < chars.len() {
            let p = chars[i - 1];
            let n = chars[i + 1];
            let p_ok = p.is_ascii_digit() || p == ')' || p == ']';
            let n_ok = n.is_ascii_digit() || n == '(' || n == '[';
            if p_ok && n_ok {
                out.push('×');
                continue;
            }
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// 3. arrayfix: C 数组 / 邻接矩阵结构重建（带保守约束，不损坏带权/负数/小数矩阵）
// ---------------------------------------------------------------------------

/// 重建所有数组/矩阵块，并保留块级联合外接框（按输出行数等分垂直区间），避免后续行间距判断错位。
fn fix_arrays_lines(lines: Vec<PLine>) -> Vec<PLine> {
    let mut out = Vec::with_capacity(lines.len());
    let mut pos = 0usize;
    while pos < lines.len() {
        let Some(rel_start) = lines[pos..].iter().position(|l| l.text.contains('=') && l.text.contains('{')) else {
            out.extend_from_slice(&lines[pos..]);
            break;
        };
        let start = pos + rel_start;
        out.extend_from_slice(&lines[pos..start]);

        let mut end = start;
        for (i, l) in lines.iter().enumerate().skip(start) {
            end = i;
            if l.text.contains(';') {
                break;
            }
        }
        if end <= start {
            out.push(lines[start].clone());
            pos = start + 1;
            continue;
        }
        let span = &lines[start..=end];
        let block = span
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let fixed = fix_array_block(&block);
        if fixed == block {
            out.extend_from_slice(span);
        } else {
            let fixed_lines: Vec<&str> = fixed.split('\n').collect();
            let min_l = span.iter().map(|l| l.left).fold(f32::INFINITY, f32::min);
            let min_t = span.iter().map(|l| l.top).fold(f32::INFINITY, f32::min);
            let max_r = span.iter().map(|l| l.right).fold(f32::NEG_INFINITY, f32::max);
            let max_b = span.iter().map(|l| l.bottom).fold(f32::NEG_INFINITY, f32::max);
            let avg_conf = span.iter().map(|l| l.conf).sum::<f32>() / span.len().max(1) as f32;
            let total_h = (max_b - min_t).max(1.0);
            let m = fixed_lines.len().max(1) as f32;
            for (i, text) in fixed_lines.into_iter().enumerate() {
                let top = min_t + total_h * (i as f32 / m);
                let bottom = min_t + total_h * ((i + 1) as f32 / m);
                out.push(PLine {
                    text: text.to_string(),
                    left: min_l,
                    top,
                    right: max_r,
                    bottom,
                    conf: avg_conf,
                    rot: None,
                });
            }
        }
        pos = end + 1;
    }
    out
}

fn normalize_inf(text: &str) -> String {
    static RE_INF: OnceLock<Regex> = OnceLock::new();
    let re = RE_INF.get_or_init(|| Regex::new(r"(?i)\b(?:infinity|inf)\b").unwrap());
    re.replace_all(&text.replace('∞', "INF"), "INF").into_owned()
}

pub fn fix_array_block(input: &str) -> String {
    static RE_EQ_BRACE: OnceLock<Regex> = OnceLock::new();
    static RE_DECL: OnceLock<Regex> = OnceLock::new();
    static RE_TOK: OnceLock<Regex> = OnceLock::new();

    if !input.contains('{') {
        return input.to_string();
    }
    let lines: Vec<&str> = input.split('\n').collect();
    let re_eq = RE_EQ_BRACE.get_or_init(|| Regex::new(r"=\s*\S{0,2}\{").unwrap());
    let Some(start) = lines.iter().position(|l| re_eq.is_match(l)) else {
        return input.to_string();
    };
    let mut end = start;
    for (i, l) in lines.iter().enumerate().skip(start) {
        end = i;
        if l.contains(';') {
            break;
        }
    }
    let raw_block = lines[start..=end].join("\n");
    let block = normalize_inf(&raw_block);
    let re_decl = RE_DECL.get_or_init(|| Regex::new(r"(?s)(.*?=\s*)(.*)").unwrap());
    let Some(cap) = re_decl.captures(&block) else {
        return input.to_string();
    };
    let decl = cap.get(1).unwrap().as_str();
    let body = cap.get(2).unwrap().as_str();

    // 保守原则：含负号 / 小数点 / 正号时不重建
    if body.chars().any(|c| matches!(c, '-' | '.' | '+')) {
        return input.to_string();
    }

    let re_tok = RE_TOK.get_or_init(|| Regex::new(r"INF|[+-]?\d+(?:\.\d+)?").unwrap());
    let tokenize = |frag: &str| -> Vec<String> {
        re_tok.find_iter(frag).map(|m| m.as_str().to_string()).collect()
    };

    let mut parsed: Vec<Vec<String>> = body
        .split('{')
        .skip(1)
        .map(tokenize)
        .filter(|v| !v.is_empty())
        .collect();
    if parsed.is_empty() {
        return input.to_string();
    }

    let mut n = parsed.len();
    if parsed.iter().all(|p| p.len() == n) {
        let split: Vec<Vec<String>> = parsed
            .iter()
            .map(|p| p.iter().map(|t| split_glued(t)).collect())
            .collect();
        let flat_refs: Vec<&str> = split.iter().flat_map(|p| p.iter().map(|s| s.as_str())).collect();
        if split.iter().all(|p| p.len() == n) && all_binary(&flat_refs) {
            parsed = split;
        }
    } else {
        let flat: Vec<String> = parsed
            .iter()
            .flat_map(|p| p.iter().map(|t| split_glued(t)))
            .collect();
        let total = flat.len();
        let root = (total as f64).sqrt().round() as usize;
        let flat_refs: Vec<&str> = flat.iter().map(|s| s.as_str()).collect();
        if root >= 2 && root * root == total && all_binary(&flat_refs) {
            n = root;
            parsed = flat.chunks(n).map(|c| c.to_vec()).collect();
        } else {
            return input.to_string();
        }
    }

    if !parsed
        .iter()
        .all(|p| p.iter().all(|t| t == "INF" || t.chars().all(|c| c.is_ascii_digit())))
    {
        return input.to_string();
    }

    let parts: Vec<String> = parsed
        .iter()
        .map(|p| format!("{{{}}}", p.join(",")))
        .collect();
    let counts = lines_per_row(&lines, start, end, n);
    let mut body_lines: Vec<String> = Vec::with_capacity(counts.len());
    let mut idx = 0usize;
    for (li, &cnt) in counts.iter().enumerate() {
        let end_i = (idx + cnt).min(parts.len());
        let mut ln = parts[idx..end_i].join(",");
        idx = end_i;
        if li + 1 < counts.len() {
            ln.push(',');
        }
        body_lines.push(ln);
    }
    if idx < parts.len() {
        if let Some(last) = body_lines.last_mut() {
            last.push(',');
            last.push_str(&parts[idx..].join(","));
        }
    }
    if body_lines.is_empty() {
        return input.to_string();
    }
    body_lines[0] = format!("{{{}", body_lines[0]);
    if let Some(last) = body_lines.last_mut() {
        last.push_str("};");
    }

    let mut result = Vec::with_capacity(body_lines.len());
    result.push(format!("{decl}{}", body_lines[0]));
    result.extend(body_lines.into_iter().skip(1));

    let mut out = Vec::new();
    out.extend(lines[..start].iter().map(|s| (*s).to_string()));
    out.extend(result);
    out.extend(lines[end + 1..].iter().map(|s| (*s).to_string()));
    out.join("\n")
}

fn all_binary(vals: &[&str]) -> bool {
    vals.iter().any(|&t| t == "0") && vals.iter().all(|&t| matches!(t, "0" | "1" | "INF"))
}

fn split_glued(t: &str) -> String {
    let bytes = t.as_bytes();
    if bytes.len() > 1
        && (bytes[0] == b'0' || bytes[0] == b'1')
        && bytes[1..].iter().all(|&b| b == b'1')
    {
        return (bytes[0] as char).to_string();
    }
    t.to_string()
}

fn lines_per_row(lines: &[&str], start: usize, end: usize, n: usize) -> Vec<usize> {
    let mut counts: Vec<usize> = lines[start..=end]
        .iter()
        .map(|l| {
            l.split('{')
                .skip(1)
                .filter(|g| !g.trim_matches(|c| matches!(c, ' ' | '\t' | ',')).is_empty())
                .count()
        })
        .collect();
    if counts.is_empty() {
        return vec![n];
    }
    let sum: usize = counts.iter().sum();
    if sum > n {
        let mut diff = sum - n;
        for c in counts.iter_mut().rev() {
            let take = (*c).min(diff);
            *c -= take;
            diff -= take;
            if diff == 0 {
                break;
            }
        }
    } else if sum < n {
        if let Some(last) = counts.last_mut() {
            *last += n - sum;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(t: &str) -> PLine {
        PLine {
            text: t.to_string(),
            left: 0.0,
            top: 0.0,
            right: 100.0,
            bottom: 20.0,
            conf: 0.99,
            rot: None,
        }
    }

    #[test]
    fn general_mode_is_conservative() {
        let out = run(vec![mk("θ[0] = 1"), mk("状态 → A 组"), mk("１２３［４］")], "general");
        assert_eq!(out[0].text, "θ[0] = 1");
        assert_eq!(out[1].text, "状态 → A 组");
        assert_eq!(out[2].text, "123[4]");
    }

    #[test]
    fn unknown_mode_falls_back_to_general() {
        let out = run(vec![mk("θ[0]")], "bogus");
        assert_eq!(out[0].text, "θ[0]");
    }

    #[test]
    fn math_matrix_mode_fixes_adj_list_and_preserves_weighted_11() {
        let out = run(vec![mk("θ[1]>A 3")], "math_matrix");
        assert_eq!(out[0].text, "0[1]→∧ 3");

        let weighted = "int a[2][2] = {{11,2},{3,4}};";
        assert_eq!(fix_array_block(weighted), weighted);

        let weighted_10 = "int a[2][2] = {{10,12},{15,16}};";
        assert_eq!(fix_array_block(weighted_10), weighted_10);

        let neg = "int a[2][2] = {{-1,2},{3,-4}};";
        assert_eq!(fix_array_block(neg), neg);
    }

    #[test]
    fn arrayfix_reconstructs_broken_binary_matrix() {
        let broken = "int A[3][3] = {\n{0,1,01,\n{1,0,1,\n{0,1,011;";
        let fixed = fix_array_block(broken);
        assert!(fixed.contains("{0,1,0}"), "got: {fixed}");
        assert!(fixed.contains("{1,0,1}"), "got: {fixed}");
    }

    #[test]
    fn textfix_avoids_false_positives() {
        assert_eq!(textfix("图 A (说明)"), "图 A (说明)");
        assert_eq!(textfix("PLEASE SELECT ONE，谢谢"), "PLEASE SELECT ONE，谢谢");
        assert_eq!(textfix("for example，测试"), "for example，测试");
        assert_eq!(textfix("10/2"), "10/2");
        assert_eq!(textfix("1-2"), "1-2");
        assert_eq!(textfix("|0|"), "|0|");
        assert_eq!(textfix("0x1F"), "0x1F");
        assert_eq!(textfix("a <= b and 2x3"), "a ≤ b and 2×3");
    }

    #[test]
    fn oj_code_strips_consecutive_line_numbers() {
        let out = run(vec![mk("θ[0] = 1 1"), mk("→ A 2")], "oj_code");
        assert_eq!(out[0].text, "0[0] = 1");
        assert_eq!(out[1].text, "→∧");

        // 紧贴分号的连续行号（OCR 吞空格）也应剔除，同时保留分号与代码赋值右值
        let tight = run(
            vec![mk("int a = 1; 10"), mk("int b = 2;11"), mk("return a + b; 12")],
            "oj_code",
        );
        assert_eq!(tight[0].text, "int a = 1;");
        assert_eq!(tight[1].text, "int b = 2;");
        assert_eq!(tight[2].text, "return a + b;");

        let rhs = run(vec![mk("int a = 1"), mk("int b = 2"), mk("int c = 3")], "oj_code");
        assert_eq!(rhs[0].text, "int a = 1");
        assert_eq!(rhs[1].text, "int b = 2");
        assert_eq!(rhs[2].text, "int c = 3");
    }

    #[test]
    fn fix_array_block_does_not_corrupt_info_and_handles_multiple_blocks() {
        assert_eq!(fix_array_block("show info and infinity"), "show info and infinity");
        let lines = vec![
            mk("int A[2][2] = {"),
            mk("{0,11,"),
            mk("{1,0};"),
            mk("int B[2][2] = {"),
            mk("{0,0,"),
            mk("{1,01};"),
        ];
        let out = fix_arrays_lines(lines);
        let joined: Vec<&str> = out.iter().map(|l| l.text.as_str()).collect();
        let all = joined.join("\n");
        assert!(all.contains("{0,1}") && all.contains("{1,0}"), "first block: {all}");
        assert!(all.contains("{0,0}") && all.contains("{1,0}"), "second block: {all}");
    }
}
