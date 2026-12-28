//! OCR 共享数据类型与识别质量评估（纯 Rust，无系统/引擎依赖）。

/// 统一的识别行（文本 + 图像/屏幕坐标）。
/// Windows OCR 与原生 ONNX OCR 都转换成这个类型，后续清洗/合并共用。
#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// 倾斜检测框（原图局部物理像素坐标），供覆盖层旋转绘制防叠字。
#[derive(Debug, Clone, Copy)]
pub struct LineRot {
    pub cx: f32,
    pub cy: f32,
    pub major: f32,
    pub minor: f32,
    pub angle_deg: f32,
}

/// 带置信度的识别行（原生 PP-OCR 输出）。
#[derive(Debug, Clone)]
pub struct PLine {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub conf: f32,
    pub rot: Option<LineRot>,
}

/// 单个可保留的窄高代码/数学符号（在垃圾过滤、低置信度阈值与最终清洗之间共享，避免规则漂移）。
pub fn is_kept_single_symbol(text: &str) -> bool {
    const KEEP_SINGLE: &str = "{}[]();∫∑∏∂∇∞≤≥≠≈±→←↔∧∨∀∃∈∉⊂⊃∪∩√−×÷";
    let t = text.trim();
    let mut it = t.chars().filter(|c| !c.is_whitespace());
    matches!((it.next(), it.next()), (Some(c), None) if KEEP_SINGLE.contains(c))
}

/// 原生 OCR 单次推理的原始输出（后处理前），供上层质量评估与后处理分离使用。
#[derive(Debug, Clone, Default)]
pub struct RawOcrOutput {
    pub lines: Vec<PLine>,
    /// 因置信度低于阈值被过滤掉的文本框数量（用于识别“漏字/模糊/手写太差”触发 AI 回退）
    pub dropped_low_conf: usize,
    /// 检测到的总候选框数量
    pub total_boxes: usize,
    /// 是否包含明显的竖排旋转行
    pub has_vertical: bool,
    /// 是否检测到多栏布局
    pub multi_column: bool,
    /// CTC 解码中低置信度字符（conf < 0.72）占比，防止长行平均分掩盖局部错字/漏字
    pub low_char_ratio: f32,
    /// 保留行中最低单行平均置信度（无保留行时为 0.0）
    pub min_line_conf: f32,
    /// DBNet 检测到的原始文本框（截图局部像素坐标 `[l, t, r, b]`），供低召回/韩漫场景做 SoM 视觉直译
    pub det_boxes: Vec<[f32; 4]>,
}

/// 识别质量评估结果。
#[derive(Debug, Clone)]
pub struct Quality {
    /// 0.0 ~ 1.0，越高越可信
    pub score: f32,
    /// 主要扣分原因，用于日志与提示用户
    pub reason: &'static str,
}

impl From<&PLine> for OcrLine {
    fn from(l: &PLine) -> Self {
        Self {
            text: l.text.clone(),
            left: l.left,
            top: l.top,
            right: l.right,
            bottom: l.bottom,
        }
    }
}

/// 综合评估识别质量：
/// - 结构性信号：短碎片行、孤立数学/拉丁符号行、异常中英/希腊粘连、数学括号不匹配或悬空运算符
/// - 置信度信号：平均置信度、低置信行占比、最低单行置信度与 CTC 字符级低置信占比
/// - 丢弃信号：因置信度过低被过滤的框占比（防止坏行被静默丢弃后算出“假高分”）
#[cfg(test)]
pub fn assess_with_stats(lines: &[PLine], dropped_low_conf: usize, total_boxes: usize) -> Quality {
    assess_with_detail(lines, dropped_low_conf, total_boxes, 0.0, 1.0)
}

pub fn assess_with_detail(
    lines: &[PLine],
    dropped_low_conf: usize,
    total_boxes: usize,
    low_char_ratio: f32,
    min_line_conf: f32,
) -> Quality {
    if lines.is_empty() {
        return Quality {
            score: 0.0,
            reason: if dropped_low_conf > 0 {
                "检测到文字但置信度过低（可能是手写或模糊公式）"
            } else {
                "没有识别到文字"
            },
        };
    }
    let n = lines.len() as f32;
    let avg_conf: f32 = {
        let mut wsum = 0.0f32;
        let mut wt = 0.0f32;
        for l in lines {
            let len = l.text.chars().filter(|c| !c.is_whitespace()).count().clamp(1, 24) as f32;
            wsum += l.conf * len;
            wt += len;
        }
        if wt > 0.0 { wsum / wt } else { 0.0 }
    };
    let ignore_single_sym = lines.len() >= 3;
    let effective_min_conf = lines
        .iter()
        .filter(|l| !(ignore_single_sym && is_kept_single_symbol(&l.text)))
        .map(|l| l.conf)
        .fold(min_line_conf.clamp(0.0, 1.0), f32::min);
    let low_conf_lines = lines
        .iter()
        .filter(|l| l.conf < 0.78 && !(ignore_single_sym && is_kept_single_symbol(&l.text)))
        .count() as f32;
    let low_conf_ratio = low_conf_lines / n;
    let low_char = low_char_ratio.clamp(0.0, 1.0);

    let denom = total_boxes.max(lines.len() + dropped_low_conf).max(1) as f32;
    let drop_ratio = dropped_low_conf as f32 / denom;

    // 碎片化：短行（<= 2 个非空白字符）占比
    let short = lines
        .iter()
        .filter(|l| l.text.chars().filter(|c| !c.is_whitespace()).count() <= 2)
        .count() as f32;
    let frag_ratio = short / n;

    // 孤立符号：整行只有 1 个字母/数字/希腊字母（"E"、"2"、"λ"）
    let lonely = lines
        .iter()
        .filter(|l| {
            let mut it = l.text.chars().filter(|c| !c.is_whitespace());
            match (it.next(), it.next()) {
                (Some(c), None) => c.is_ascii_alphanumeric() || is_greek(c),
                _ => false,
            }
        })
        .count() as f32;
    let lonely_ratio = lonely / n;

    // 中英粘连 + 异常数学/括号结构检测
    let mut severe_glued = 0usize;
    let mut math_glitch = 0usize;
    let all_text: String = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    let code_like = all_text.contains('{') || all_text.contains('}') || all_text.contains(';');
    for l in lines {
        let chars: Vec<char> = l.text.chars().collect();
        let mut cjk_greek = 0usize;
        let mut lonely_cjk_latin = 0usize;
        for w in chars.windows(2) {
            let (a, b) = (w[0], w[1]);
            if (is_cjk(a) && is_greek(b)) || (is_greek(a) && is_cjk(b)) {
                cjk_greek += 1;
            }
        }
        for i in 1..chars.len().saturating_sub(1) {
            if is_cjk(chars[i - 1]) && chars[i].is_ascii_alphabetic() && is_cjk(chars[i + 1]) {
                lonely_cjk_latin += 1;
            }
        }
        if cjk_greek > 0 || lonely_cjk_latin >= 2 {
            severe_glued += cjk_greek + lonely_cjk_latin;
        }
        // 非代码行的数学括号失配（如模糊公式 `EOX2)-[E(0]²`）与明显漏字残缺（`+ ·x2`）
        if !code_like {
            let paren_diff = chars.iter().filter(|&&c| c == '(' || c == '（').count() as isize
                - chars.iter().filter(|&&c| c == ')' || c == '）').count() as isize;
            let bracket_diff = chars.iter().filter(|&&c| c == '[' || c == '［').count() as isize
                - chars.iter().filter(|&&c| c == ']' || c == '］').count() as isize;
            if paren_diff.abs() >= 1 || bracket_diff.abs() >= 1 {
                // 仅当该行看起来像公式时才计异常，避免普通列表项 `1)` 误报
                if chars.iter().any(|&c| "=+-−×÷∑∫∂∇≤≥≠≈²³".contains(c)) {
                    math_glitch += 1;
                }
            }
            if l.text.contains("+ ·") || l.text.contains("· +") || l.text.contains("- ·") {
                math_glitch += 1;
            }
        }
    }
    let glued_per_line = severe_glued as f32 / n;

    // 综合得分：结构信号 0.35 + 置信度信号 0.65，再按低置信丢弃与字符级不确定度/数学残缺做乘法惩罚
    let struct_score = (1.0 - frag_ratio) * 0.40
        + (1.0 - lonely_ratio) * 0.30
        + (1.0 - (glued_per_line / 3.0).min(1.0)) * 0.30;
    let conf_score = avg_conf.clamp(0.0, 1.0) * 0.55
        + effective_min_conf * 0.25
        + (1.0 - low_conf_ratio) * 0.20;
    let drop_factor = (1.0 - drop_ratio * 0.65).clamp(0.2, 1.0);
    let char_factor = (1.0 - low_char * 0.45).clamp(0.6, 1.0);
    let glitch_factor = (1.0 - (math_glitch as f32 * 0.09).min(0.27)).clamp(0.73, 1.0);
    let score = ((struct_score * 0.35 + conf_score * 0.65)
        * drop_factor
        * char_factor
        * glitch_factor)
        .clamp(0.0, 1.0);

    let reason = if drop_ratio > 0.30 {
        "多个文字区域置信度过低被丢弃，像是潦草手写或模糊公式"
    } else if glued_per_line > 1.5 {
        "中英文/希腊符号严重粘连，像是手写公式"
    } else if math_glitch > 0 {
        "公式括号失配或符号疑似漏字"
    } else if frag_ratio > 0.55 {
        "文字被拆得很碎，像是公式或艺术字"
    } else if lonely_ratio > 0.20 {
        "大量孤立符号，像是手写公式或矩阵"
    } else if avg_conf < 0.80 || low_conf_ratio > 0.35 || low_char > 0.14 {
        "平均或局部置信度偏低，可能是手写、模糊或低分辨率"
    } else {
        ""
    };
    Quality { score, reason }
}

#[inline]
fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

#[inline]
fn is_greek(c: char) -> bool {
    "αβγδεζηθικλμνξοπρστυφχψωΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩ".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(text: &str, conf: f32) -> PLine {
        PLine {
            text: text.to_string(),
            left: 0.0,
            top: 0.0,
            right: 100.0,
            bottom: 20.0,
            conf,
            rot: None,
        }
    }

    #[test]
    fn tech_chinese_not_penalized_as_glued_garbage() {
        let lines = vec![
            mk("用Python写第1个HTTP接口", 0.96),
            mk("返回JSON状态码200即可", 0.95),
        ];
        let q = assess_with_stats(&lines, 0, 2);
        assert!(q.score > 0.88, "expected high score, got {} ({})", q.score, q.reason);
    }

    #[test]
    fn dropped_low_conf_boxes_lower_quality() {
        let lines = vec![mk("矩阵A", 0.90)];
        let q = assess_with_stats(&lines, 3, 4);
        assert!(q.score < 0.80, "expected low score when 3/4 dropped, got {}", q.score);
    }

    #[test]
    fn greek_glue_and_low_conf_flag_handwriting() {
        let lines = vec![mk("跌α阶梦A", 0.62), mk("λ", 0.58)];
        let q = assess_with_stats(&lines, 0, 2);
        assert!(q.score < 0.70, "expected handwriting flag, got {} ({})", q.score, q.reason);
    }

    #[test]
    fn math_glitch_and_low_char_ratio_lower_quality() {
        let lines = vec![
            mk("弱对比度模糊截图测试：识别性能边界", 0.90),
            mk("E(X)=∑x-p,Var(X)=EOX2)-[E(0]²", 0.78),
        ];
        let q = assess_with_detail(&lines, 0, 2, 0.16, 0.78);
        assert!(q.score < 0.85, "expected blurry broken math < 0.85, got {} ({})", q.score, q.reason);
        assert!(!q.reason.is_empty());
    }

    #[test]
    fn single_brace_does_not_tank_clean_code_quality() {
        let lines = vec![
            mk("#include <stdio.h>", 0.99),
            mk("int main() {", 0.96),
            mk("return 0;", 0.97),
            mk("}", 0.55),
        ];
        let q = assess_with_detail(&lines, 0, 4, 0.02, 0.96);
        assert!(q.score > 0.90, "expected clean code > 0.90, got {} ({})", q.score, q.reason);
    }
}
