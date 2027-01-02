//! 段落框合并与底色采样（供原位图内翻译覆盖层使用）。
//!
//! 思路参考 `manga-image-translator` 与 `OverTranslate`：
//! 保留 OCR 行的精确图像坐标，按 XY-Cut 阅读顺序将同栏相邻折行聚合成段落 `TextBlock`，
//! 并采样每个段落框外缘中位背景色与自适应前景色，实现无 GPU 的原位贴纸覆写。

use crate::capture::Frame;
use crate::ocr::types::{LineRot, PLine};

#[derive(Clone, Debug)]
pub struct TextBlock {
    /// 屏幕物理像素坐标
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// 原始识别段落文本
    pub text: String,
    /// 译文（翻译完成后填充）
    pub translated: String,
    /// 采样自原图框缘的中位背景色 RGB
    pub bg_rgb: [u8; 3],
    /// 自适应高对比度前景色 RGB
    pub fg_rgb: [u8; 3],
    /// 块内原始 OCR 行的平均高度（物理像素，用于约束译文字号不超过原文排版）
    pub avg_line_h: f32,
    /// 倾斜行旋转参数（屏幕物理像素坐标；仅 `|angle_deg| >= 5°` 时存在）
    pub rot: Option<LineRot>,
}

/// 占位符保护结果：把公式/引用编号/行内代码/URL 替换为惰性 `⟦k⟧`，防止翻译模型误改。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedText {
    pub masked: String,
    pub tokens: Vec<String>,
}

fn looks_like_inline_math(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() || t.len() > 80 || t.contains('\n') {
        return false;
    }
    // 排除纯金额（如 `$5`、`$3.50`、`$1,200`）
    if t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ')) {
        return false;
    }
    let has_math_op = t
        .chars()
        .any(|c| matches!(c, '\\' | '^' | '_' | '=' | '+' | '*' | '/' | '<' | '>' | '∑' | '∫' | 'α'..='ω' | 'Α'..='Ω'));
    let is_single_var = t.len() == 1 && t.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    let is_short_call = t.contains('(') && t.contains(')') && t.len() <= 24;
    has_math_op || is_single_var || is_short_call
}

/// 将段落中不可翻译的公式、行内代码、URL 与数字引用编号（如 `[12, 13]`）替换为 `⟦0⟧`..`⟦n⟧`。
pub fn protect_tokens(text: &str) -> ProtectedText {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"\$\$[\s\S]+?\$\$|`[^`\n]{1,120}`|https?://[^\s,;)>\]]+|\[[0-9]{1,3}(?:\s*[,;\-–]\s*[0-9]{1,3})*\]|\$[^$\n]{1,80}\$",
        )
        .expect("valid protect regex")
    });

    let mut out = String::with_capacity(text.len());
    let mut tokens: Vec<String> = Vec::new();
    let mut last = 0usize;
    for m in re.find_iter(text) {
        let seg = m.as_str();
        // 对单个 $...$ 额外排除货币金额
        if seg.starts_with('$') && !seg.starts_with("$$") {
            let inner = &seg[1..seg.len().saturating_sub(1)];
            if !looks_like_inline_math(inner) {
                continue;
            }
        }
        out.push_str(&text[last..m.start()]);
        let id = tokens.len();
        tokens.push(seg.to_string());
        out.push_str(&format!("⟦{id}⟧"));
        last = m.end();
    }
    out.push_str(&text[last..]);
    ProtectedText { masked: out, tokens }
}

/// 无正则快速替换带可选空白的 `⟦ i ⟧` 占位符（避免循环内重复编译 Regex）。
fn replace_spaced_token(input: &str, idx: usize, tok: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut hit = false;
    while let Some(pos) = rest.find('⟦') {
        out.push_str(&rest[..pos]);
        let after_open = &rest[pos + '⟦'.len_utf8()..];
        if let Some(close) = after_open.find('⟧') {
            let inner = after_open[..close].trim();
            if !inner.is_empty()
                && inner.bytes().all(|b| b.is_ascii_digit())
                && inner.parse::<usize>().ok() == Some(idx)
            {
                out.push_str(tok);
                rest = &after_open[close + '⟧'.len_utf8()..];
                hit = true;
                continue;
            }
        }
        out.push('⟦');
        rest = after_open;
    }
    out.push_str(rest);
    (out, hit)
}

/// 还原 `⟦k⟧` 占位符，兼容模型偶尔添加的空格（`⟦ 0 ⟧`）。
/// 返回 `(还原后文本, 仍缺失的占位符数量)`。
pub fn restore_tokens(translated: &str, tokens: &[String]) -> (String, usize) {
    if tokens.is_empty() {
        return (translated.to_string(), 0);
    }
    let mut out = translated.to_string();
    let mut missing = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        let exact = format!("⟦{i}⟧");
        if out.contains(&exact) {
            out = out.replace(&exact, tok);
            continue;
        }
        let (replaced, hit) = replace_spaced_token(&out, i, tok);
        if hit {
            out = replaced;
            continue;
        }
        // 若模型已原样输出真实 token（如 `[12]` 或 URL），视作未丢失
        if out.contains(tok) {
            continue;
        }
        missing += 1;
    }
    (out, missing)
}

/// 文本是否包含日文平假名或片假名。
pub fn has_kana(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c)
    })
}

/// 文本是否包含韩文音节或字母（Hangul）。
pub fn has_hangul(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{AC00}'..='\u{D7AF}').contains(&c)
            || ('\u{1100}'..='\u{11FF}').contains(&c)
            || ('\u{3130}'..='\u{318F}').contains(&c)
    })
}

/// 判断行是否像章节/图表标题（如 `Abstract`、`1. Method Overview`、`Figure 1: ...`），避免与下文正文粘连。
fn is_heading_line(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 52 {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "abstract" | "introduction" | "conclusion" | "conclusions" | "references" | "appendix" | "limitations" | "results" | "method" | "methods"
    ) {
        return true;
    }
    if low.starts_with("figure ")
        || low.starts_with("fig. ")
        || low.starts_with("fig ")
        || low.starts_with("table ")
    {
        return true;
    }
    // 编号章节头（如 `1. Method Overview`、`2.3 Experiments`），不以句号结尾
    let bytes = t.as_bytes();
    if !t.ends_with('.') && bytes.first().is_some_and(|b| b.is_ascii_digit()) {
        if let Some(sp) = t.find(' ') {
            let prefix = &t[..sp];
            if prefix.len() <= 6
                && prefix.chars().all(|c| c.is_ascii_digit() || c == '.')
                && t.chars().count() <= 42
            {
                return true;
            }
        }
    }
    false
}

#[inline]
fn is_vertical_line(l: &PLine) -> bool {
    let w = (l.right - l.left).max(1.0);
    let h = (l.bottom - l.top).max(1.0);
    h > w * 1.45 && h >= 24.0 && w <= 72.0
}

/// 将 `det_boxes`（DBNet 原始像素框 `[l, t, r, b]`）合并为适合 Set-of-Mark 视觉直译的段落/气泡 `TextBlock`。
/// 当本地 OCR 因词表不支持（如韩漫）导致大量丢框时使用，`text` 留空由视觉大模型直接识读并翻译。
pub fn build_blocks_from_det_boxes(
    det_boxes: &[[f32; 4]],
    frame: &Frame,
    origin_x: i32,
    origin_y: i32,
) -> Vec<TextBlock> {
    if det_boxes.is_empty() || frame.width <= 0 || frame.height <= 0 {
        return Vec::new();
    }
    let pseudo: Vec<PLine> = det_boxes
        .iter()
        .filter(|b| b[2] > b[0] + 2.0 && b[3] > b[1] + 2.0)
        .map(|b| PLine {
            text: "\u{25A1}".to_string(),
            left: b[0],
            top: b[1],
            right: b[2],
            bottom: b[3],
            conf: 1.0,
            rot: None,
        })
        .collect();
    let mut blks = build_blocks(&pseudo, frame, origin_x, origin_y);
    for b in &mut blks {
        b.text.clear();
    }
    blks.truncate(24);
    blks
}

/// 文本是否包含中日韩汉字（简体/繁体/扩展 A）。
pub fn has_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

/// 判断行是否像表格元数据行或版本/URL 行（如 arXiv 的 `Comments:` / `Subjects:` / `Cite as:` / `[Submitted...]`），避免跨行合并。
fn is_metadata_row(s: &str) -> bool {
    let t = s.trim();
    let low = t.to_ascii_lowercase();
    [
        "comments:",
        "subjects:",
        "cite as:",
        "journal reference:",
        "doi:",
        "from:",
        "[submi",
        "arxiv:",
        "arxiv.",
        "arx(iv",
        "related doi:",
        "https:/",
        "http:/",
    ]
    .iter()
    .any(|p| low.starts_with(p))
        || (low.starts_with("[v") && low.contains(']'))
        || (t.len() <= 24 && t.ends_with(':'))
}

/// 单条邮箱或 URL 行（绝不应与邻近的作者姓名/机构名合并为同一个段落块）。
fn is_contact_or_url_line(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return false;
    }
    if t.contains('@') {
        return true;
    }
    let low = t.to_ascii_lowercase();
    low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("www.")
        || (low.contains('.')
            && [".com", ".edu", ".org", ".net", ".io", ".cn", ".gov", ".arxiv"]
                .iter()
                .any(|ext| low.ends_with(ext)))
}

fn is_kana_only(s: &str) -> bool {
    let mut kana = 0usize;
    for c in s.chars() {
        if c.is_whitespace() || "・･ー〜～（）()「」『』、。，．.…".contains(c) {
            continue;
        }
        if ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c) {
            kana += 1;
        } else {
            return false;
        }
    }
    kana >= 1
}

fn has_cjk_han(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// 判断第 `idx` 行是否为附着在显著更大的汉字主行上方（横排）或右侧（竖排）的振假名注音。
fn is_furigana_line(idx: usize, lines: &[PLine]) -> bool {
    let f = &lines[idx];
    if !is_kana_only(&f.text) {
        return false;
    }
    let fw = (f.right - f.left).max(1.0);
    let fh = (f.bottom - f.top).max(1.0);
    for (j, m) in lines.iter().enumerate() {
        if j == idx || !has_cjk_han(&m.text) {
            continue;
        }
        let mw = (m.right - m.left).max(1.0);
        let mh = (m.bottom - m.top).max(1.0);
        // 1) 横排振假名：位于主行紧上方，高度 <= 主行 0.76 倍（兼容 DBNet unclip 膨胀），水平重叠 >= 60% 且短于主行
        let h_overlap = f.right.min(m.right) - f.left.max(m.left);
        let v_gap = m.top - f.bottom;
        if fh <= mh * 0.76
            && fw <= mw * 0.85
            && h_overlap >= fw * 0.60
            && v_gap >= -mh * 0.20
            && v_gap <= mh * 0.45
        {
            return true;
        }
        // 2) 竖排振假名：位于竖排主行紧右侧，宽度 <= 主列 0.76 倍，垂直重叠 >= 60% 且短于主列
        if is_vertical_line(m) {
            let v_overlap = f.bottom.min(m.bottom) - f.top.max(m.top);
            let h_gap = f.left - m.right;
            if fw <= mw * 0.76
                && fh <= mh * 0.85
                && v_overlap >= fh * 0.60
                && h_gap >= -mw * 0.20
                && h_gap <= mw * 0.45
            {
                return true;
            }
        }
    }
    false
}

/// 将 `recognize_raw` 输出的 `PLine`（图像局部坐标）聚合成段落级 `TextBlock`（屏幕物理像素坐标）。
/// - 竖排漫画列（`h > w * 1.45`）：按气泡相邻性聚合，并按日漫规范**从右向左**拼接文本、以列宽估算字号；
/// - 横排正文（学术双栏 / 网页）：对同类正文放宽行距至 `0.68 * line_h`，同时保持元数据/标题/邮箱/URL 独立分块。
pub fn build_blocks(lines: &[PLine], frame: &Frame, origin_x: i32, origin_y: i32) -> Vec<TextBlock> {
    if lines.is_empty() || frame.width <= 0 || frame.height <= 0 {
        return Vec::new();
    }

    struct Group {
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        last_left: f32,
        last_bottom: f32,
        last_h: f32,
        line_h_sum: f32,
        line_count: usize,
        text: String,
    }

    let mut vert_lines: Vec<&PLine> = Vec::new();
    let mut horiz_lines: Vec<&PLine> = Vec::new();
    let mut tilted_lines: Vec<&PLine> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if l.text.trim().is_empty() {
            continue;
        }
        // 过滤紧贴日文汉字主行上方/右侧的小号纯假名振假名（避免图内翻译生成重复小气泡）
        if is_furigana_line(i, lines) {
            continue;
        }
        if l.rot.is_some_and(|r| r.angle_deg.abs() >= 5.0) {
            tilted_lines.push(l);
        } else if is_vertical_line(l) {
            vert_lines.push(l);
        } else {
            horiz_lines.push(l);
        }
    }

    // 1) 竖排日漫气泡聚类：水平间距 <= 2.2 * col_w 且垂直明显重叠的列并为一个气泡（从右向左阅读）
    let mut groups: Vec<Group> = Vec::new();
    if !vert_lines.is_empty() {
        vert_lines.sort_by(|a, b| b.right.partial_cmp(&a.right).unwrap_or(std::cmp::Ordering::Equal));
        let mut used = vec![false; vert_lines.len()];
        for i in 0..vert_lines.len() {
            if used[i] {
                continue;
            }
            used[i] = true;
            let mut cluster: Vec<&PLine> = vec![vert_lines[i]];
            let mut changed = true;
            while changed {
                changed = false;
                for j in 0..vert_lines.len() {
                    if used[j] {
                        continue;
                    }
                    let b = vert_lines[j];
                    let near = cluster.iter().any(|a| {
                        let wa = (a.right - a.left).max(1.0);
                        let wb = (b.right - b.left).max(1.0);
                        let cw = wa.max(wb);
                        let ha = (a.bottom - a.top).max(1.0);
                        let hb = (b.bottom - b.top).max(1.0);
                        let h_gap = (a.left - b.right).max(b.left - a.right);
                        let v_overlap = a.bottom.min(b.bottom) - a.top.max(b.top);
                        let top_close = (a.top - b.top).abs() <= ha.max(hb) * 0.65;
                        h_gap >= -cw * 0.4 && h_gap <= cw * 2.2 && (v_overlap >= ha.min(hb) * 0.35 || top_close)
                    });
                    if near {
                        used[j] = true;
                        cluster.push(b);
                        changed = true;
                    }
                }
            }
            cluster.sort_by(|a, b| {
                let ca = (a.left + a.right) * 0.5;
                let cb = (b.left + b.right) * 0.5;
                cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
            });
            let lx = cluster.iter().map(|l| l.left).fold(f32::MAX, f32::min);
            let ty = cluster.iter().map(|l| l.top).fold(f32::MAX, f32::min);
            let rx = cluster.iter().map(|l| l.right).fold(f32::MIN, f32::max);
            let by = cluster.iter().map(|l| l.bottom).fold(f32::MIN, f32::max);
            let col_w_sum: f32 = cluster.iter().map(|l| (l.right - l.left).max(1.0)).sum();
            let text = cluster.iter().map(|l| l.text.trim()).collect::<String>();
            groups.push(Group {
                left: lx,
                top: ty,
                right: rx,
                bottom: by,
                last_left: lx,
                last_bottom: by,
                last_h: (col_w_sum / cluster.len() as f32).max(12.0),
                line_h_sum: col_w_sum,
                line_count: cluster.len(),
                text,
            });
        }
    }

    // 2) 横排正文/标题/元数据聚类
    let mut hgroups: Vec<Group> = Vec::new();
    for l in horiz_lines {
        let t = l.text.trim();
        let lh = (l.bottom - l.top).max(1.0);
        let is_contact = is_contact_or_url_line(t);
        let is_heading = is_heading_line(t);
        let merge = if let Some(g) = hgroups.last() {
            let line_h = g.last_h.max(lh);
            let h_ratio = g.last_h / lh;
            let v_gap = l.top - g.last_bottom;
            let left_delta = (l.left - g.last_left).abs();
            let prev_is_contact = is_contact_or_url_line(&g.text);
            let prev_is_heading = is_heading_line(&g.text);
            let is_det_placeholder = t == "\u{25A1}" && g.text == "\u{25A1}";
            let prev_ends_heading = g.text.trim_end().ends_with(|c: char| matches!(c, '。' | '！' | '？' | '!' | '?'))
                || (g.text.trim_end().ends_with('.') && v_gap > line_h * 0.45);
            let looks_standalone_title = {
                let s = g.text.trim();
                (s.starts_with("Fig") || s.starts_with("Figure") || s.starts_with("Table") || s.starts_with("图 ") || s.starts_with("表 "))
                    && s.chars().count() <= 48
                    && v_gap > line_h * 0.30
            };
            let is_prose = !is_heading
                && !prev_is_heading
                && !is_metadata_row(t)
                && !is_metadata_row(&g.text)
                && !is_contact
                && !prev_is_contact;
            let max_v_gap = if is_prose && (0.85..=1.18).contains(&h_ratio) && !is_det_placeholder {
                line_h * 0.68
            } else if is_det_placeholder {
                // DBNet 气泡框行间通常留有明显空白，适度放宽以并入同一韩漫气泡
                line_h * 0.72
            } else {
                line_h * 0.42
            };
            let max_left_delta = if is_det_placeholder { line_h * 2.2 } else { line_h * 1.15 };
            !is_contact
                && !prev_is_contact
                && !is_heading
                && !prev_is_heading
                && !is_metadata_row(t)
                && !is_metadata_row(&g.text)
                && (0.80..=1.25).contains(&h_ratio)
                && v_gap >= -line_h * 0.65
                && v_gap <= max_v_gap
                && left_delta <= max_left_delta
                && !prev_ends_heading
                && !looks_standalone_title
        } else {
            false
        };

        if merge {
            let g = hgroups.last_mut().unwrap();
            let need_space = g
                .text
                .chars()
                .last()
                .map(|c| c.is_ascii_alphanumeric() || ",.;:!?)]}".contains(c))
                .unwrap_or(false)
                && t.chars()
                    .next()
                    .map(|c| c.is_ascii_alphanumeric() || "([{\"'".contains(c))
                    .unwrap_or(false);
            if need_space {
                g.text.push(' ');
            }
            if t != "\u{25A1}" {
                g.text.push_str(t);
            }
            g.left = g.left.min(l.left);
            g.top = g.top.min(l.top);
            g.right = g.right.max(l.right);
            g.bottom = g.bottom.max(l.bottom);
            g.last_left = l.left;
            g.last_bottom = l.bottom;
            g.last_h = lh;
            g.line_h_sum += lh;
            g.line_count += 1;
        } else {
            hgroups.push(Group {
                left: l.left,
                top: l.top,
                right: l.right,
                bottom: l.bottom,
                last_left: l.left,
                last_bottom: l.bottom,
                last_h: lh,
                line_h_sum: lh,
                line_count: 1,
                text: t.to_string(),
            });
        }
    }
    groups.extend(hgroups);

    let fw = frame.width as f32;
    let fh = frame.height as f32;
    let mut out: Vec<TextBlock> = groups
        .into_iter()
        .map(|g| {
            let lx = (g.left - 2.0).clamp(0.0, fw - 1.0);
            let ty = (g.top - 2.0).clamp(0.0, fh - 1.0);
            let rx = (g.right + 2.0).clamp(lx + 1.0, fw);
            let by = (g.bottom + 2.0).clamp(ty + 1.0, fh);
            let bg_rgb = sample_ring_median_bg(
                frame,
                lx as i32,
                ty as i32,
                rx as i32,
                by as i32,
            );
            let fg_rgb = contrast_fg(bg_rgb);
            let avg_line_h = g.line_h_sum / (g.line_count.max(1) as f32);
            TextBlock {
                left: origin_x + lx.round() as i32,
                top: origin_y + ty.round() as i32,
                right: origin_x + rx.round() as i32,
                bottom: origin_y + by.round() as i32,
                text: g.text,
                translated: String::new(),
                bg_rgb,
                fg_rgb,
                avg_line_h,
                rot: None,
            }
        })
        .collect();

    // 倾斜行独立成块，保留旋转几何参数供覆盖层做旋转渲染（彻底消除 AABB 互压叠字）
    for l in tilted_lines {
        let Some(mut r) = l.rot else { continue };
        let lx = (l.left - 2.0).clamp(0.0, fw - 1.0);
        let ty = (l.top - 2.0).clamp(0.0, fh - 1.0);
        let rx = (l.right + 2.0).clamp(lx + 1.0, fw);
        let by = (l.bottom + 2.0).clamp(ty + 1.0, fh);
        let bg_rgb = sample_ring_median_bg(frame, lx as i32, ty as i32, rx as i32, by as i32);
        let fg_rgb = contrast_fg(bg_rgb);
        r.cx += origin_x as f32;
        r.cy += origin_y as f32;
        out.push(TextBlock {
            left: origin_x + lx.round() as i32,
            top: origin_y + ty.round() as i32,
            right: origin_x + rx.round() as i32,
            bottom: origin_y + by.round() as i32,
            text: l.text.trim().to_string(),
            translated: String::new(),
            bg_rgb,
            fg_rgb,
            avg_line_h: r.minor.max(10.0),
            rot: Some(r),
        });
    }
    out
}

/// 判断段落是否值得送去翻译（跳过纯邮箱、URL、数字/符号、单字母及已是目标语言的块）。
pub fn is_translatable_block(text: &str, target: &str) -> bool {
    let t = text.trim();
    if t.chars().count() < 2 {
        return false;
    }
    let has_ws = t.chars().any(char::is_whitespace);
    // 单条邮箱（含 @ 且不含空格，例如 vaswani@google.com）
    if !has_ws && t.contains('@') {
        return false;
    }
    // 单条 URL / 域名
    if !has_ws {
        let low = t.to_ascii_lowercase();
        if low.starts_with("http://")
            || low.starts_with("https://")
            || low.starts_with("www.")
            || (low.contains('.')
                && [".com", ".edu", ".org", ".net", ".io", ".cn", ".gov", ".arxiv"]
                    .iter()
                    .any(|ext| low.ends_with(ext)))
        {
            return false;
        }
    }
    // 剔除只含数字/符号/引用编号/脚注符号的块
    let mut ascii_letters = 0usize;
    let mut max_alpha_run = 0usize;
    let mut cur_run = 0usize;
    let mut cjk = 0usize;
    for ch in t.chars() {
        if ch.is_ascii_alphabetic() {
            ascii_letters += 1;
            cur_run += 1;
            max_alpha_run = max_alpha_run.max(cur_run);
        } else {
            cur_run = 0;
            if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
                cjk += 1;
            }
        }
    }
    if target == "en" {
        return cjk >= 1 || has_kana(t) || has_hangul(t);
    }
    // target == "zh": 含日文假名或韩文音节直接判定为可译外文（不被汉字比例误杀）
    if has_kana(t) || has_hangul(t) {
        return true;
    }
    // 纯拉丁文本需要至少 2 个英文字母且有至少一个 >=2 字母单词；若已是中文为主则跳过
    if ascii_letters < 2 || max_alpha_run < 2 {
        return false;
    }
    if cjk >= 2 && cjk * 2 >= ascii_letters {
        return false;
    }
    true
}

/// 忽略大小写、空白与常见标点差异后比较原文与译文是否实质相同（相同则不贴白框覆盖，透出原图）。
pub fn is_unchanged_translation(orig: &str, translated: &str) -> bool {
    let tr = translated.trim();
    if tr.is_empty() {
        return true;
    }
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    };
    let n1 = norm(orig);
    let n2 = norm(tr);
    !n1.is_empty() && n1 == n2
}

/// 根据背景亮度自动选择高对比度文字前景色。
pub fn contrast_fg(bg: [u8; 3]) -> [u8; 3] {
    let lum = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if lum < 128.0 {
        [242, 246, 252]
    } else {
        [24, 28, 36]
    }
}

/// 采样框四周边缘一圈的中位 RGB 背景色（避开框内文字笔画，同时回避 color-key 品红）。
fn sample_ring_median_bg(frame: &Frame, x1: i32, y1: i32, x2: i32, y2: i32) -> [u8; 3] {
    let w = frame.width;
    let h = frame.height;
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let mut push_px = |px: i32, py: i32| {
        let sx = px.clamp(0, w - 1) as usize;
        let sy = py.clamp(0, h - 1) as usize;
        let i = (sy * w as usize + sx) * 4;
        if i + 2 < frame.bgra.len() {
            bs.push(frame.bgra[i]);
            gs.push(frame.bgra[i + 1]);
            rs.push(frame.bgra[i + 2]);
        }
    };
    let step_x = ((x2 - x1) / 24).max(1);
    let step_y = ((y2 - y1) / 16).max(1);
    // 优先在框外 2px 环带采样，避免紧贴文本框边缘的笔画干扰底色中位数
    let ox1 = (x1 - 2).max(0);
    let oy1 = (y1 - 2).max(0);
    let ox2 = (x2 + 2).min(w);
    let oy2 = (y2 + 2).min(h);
    let mut x = ox1;
    while x < ox2 {
        push_px(x, oy1);
        push_px(x, oy2 - 1);
        x += step_x;
    }
    let mut y = oy1;
    while y < oy2 {
        push_px(ox1, y);
        push_px(ox2 - 1, y);
        y += step_y;
    }
    if rs.is_empty() {
        return [250, 250, 248];
    }
    // O(n) 线性选择中位数（替代 3 次完整排序）
    let m = rs.len() / 2;
    let (_, mr, _) = rs.select_nth_unstable(m);
    let (_, mg, _) = gs.select_nth_unstable(m);
    let (_, mb, _) = bs.select_nth_unstable(m);
    let mut rgb = [*mr, *mg, *mb];
    // 避开悬浮层透明色键 RGB(255, 0, 254)
    if rgb == [255, 0, 254] {
        rgb[2] = 253;
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_frame(w: i32, h: i32, rgb: [u8; 3]) -> Frame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = rgb[2];
            px[1] = rgb[1];
            px[2] = rgb[0];
            px[3] = 255;
        }
        Frame { width: w, height: h, bgra }
    }

    fn mk_line(text: &str, l: f32, t: f32, r: f32, b: f32) -> PLine {
        PLine { text: text.into(), left: l, top: t, right: r, bottom: b, conf: 0.96, rot: None }
    }

    #[test]
    fn merges_same_paragraph_keeps_separate_column_and_samples_dark_bg() {
        let frame = mk_frame(500, 200, [24, 30, 42]);
        let lines = vec![
            mk_line("Adaptive margin trimming removes", 10.0, 10.0, 220.0, 28.0),
            mk_line("horizontal table rules cleanly.", 10.0, 34.0, 210.0, 52.0),
            // Right column (far horizontal offset -> must NOT merge!)
            mk_line("Hybrid gating keeps zero cost.", 280.0, 10.0, 470.0, 28.0),
        ];
        let blocks = build_blocks(&lines, &frame, 100, 200);
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0].text,
            "Adaptive margin trimming removes horizontal table rules cleanly."
        );
        assert_eq!(blocks[0].left, 108);
        assert_eq!(blocks[0].top, 208);
        assert_eq!(blocks[0].bg_rgb, [24, 30, 42]);
        assert_eq!(blocks[0].fg_rgb, [242, 246, 252]);
        assert_eq!(blocks[1].text, "Hybrid gating keeps zero cost.");
    }

    #[test]
    fn filters_emails_urls_symbols_and_unchanged_translations() {
        assert!(!is_translatable_block("vaswani@google.com", "zh"));
        assert!(!is_translatable_block("https://arxiv.org/abs/1706.03762", "zh"));
        assert!(!is_translatable_block("[12] 3.5", "zh"));
        assert!(!is_translatable_block("*" , "zh"));
        assert!(!is_translatable_block("这是一段中文说明", "zh"));
        assert!(is_translatable_block("Attention Is All You Need", "zh"));
        assert!(is_translatable_block("Google Brain", "zh"));
        assert!(is_translatable_block("We propose a new simple network architecture.", "zh"));

        assert!(is_unchanged_translation("Ashish Vaswani\"", "Ashish Vaswani*"));
        assert!(is_unchanged_translation("Google Brain", "Google Brain"));
        assert!(is_unchanged_translation("Attention Is All You Need", "attention is all you need."));
        assert!(!is_unchanged_translation("Equal contribution.", "同等贡献。"));
        assert!(is_unchanged_translation("Equal contribution.", "   "));
    }

    #[test]
    fn keeps_email_and_author_height_change_separate() {
        let frame = mk_frame(400, 160, [251, 251, 250]);
        let lines = vec![
            mk_line("Ashish Vaswani", 120.0, 10.0, 280.0, 32.0), // h=22
            mk_line("Google Brain", 130.0, 38.0, 260.0, 54.0),   // h=16 (ratio 1.375 -> separate!)
            mk_line("vaswani@google.com", 125.0, 60.0, 275.0, 76.0), // email -> separate!
        ];
        let blocks = build_blocks(&lines, &frame, 0, 0);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "Ashish Vaswani");
        assert_eq!(blocks[1].text, "Google Brain");
        assert_eq!(blocks[2].text, "vaswani@google.com");
    }

    #[test]
    fn keeps_arxiv_metadata_rows_separate_and_tracks_avg_line_h() {
        let frame = mk_frame(600, 160, [255, 255, 255]);
        let lines = vec![
            mk_line("Comments: 15 pages, 5 figures", 10.0, 10.0, 260.0, 26.0),
            mk_line("Subjects: Computation and Language (cs.CL)", 10.0, 30.0, 340.0, 46.0),
            mk_line("Cite as: arXiv:1706.03762 [cs.CL]", 10.0, 50.0, 280.0, 66.0),
        ];
        let blocks = build_blocks(&lines, &frame, 0, 0);
        assert_eq!(blocks.len(), 3);
        assert!((blocks[0].avg_line_h - 16.0).abs() < 0.1);
        assert!(has_cjk("评论：15页"));
        assert!(!has_cjk("Attention Is All You Need"));
    }

    #[test]
    fn protect_and_restore_tokens_preserves_math_code_urls_citations_and_skips_currency() {
        let src = "Price is $5 and $3.50, while $E(X)=x^2$ with `foo_bar()` at https://arxiv.org/abs/1706.03762 [1, 2].";
        let pt = protect_tokens(src);
        assert!(pt.masked.contains("$5") && pt.masked.contains("$3.50"), "currency must stay plain: {}", pt.masked);
        assert!(pt.masked.contains("⟦0⟧") && pt.masked.contains("⟦1⟧") && pt.masked.contains("⟦2⟧") && pt.masked.contains("⟦3⟧"));
        assert_eq!(pt.tokens.len(), 4);

        // 模拟译文（含 1 处多余空格 `⟦ 1 ⟧`）
        let tr = "价格为 $5 与 $3.50，其中 ⟦0⟧ 配合 ⟦ 1 ⟧ 位于 ⟦2⟧ ⟦3⟧。";
        let (restored, missed) = restore_tokens(tr, &pt.tokens);
        assert_eq!(missed, 0);
        assert!(restored.contains("$E(X)=x^2$"));
        assert!(restored.contains("`foo_bar()`"));
        assert!(restored.contains("https://arxiv.org/abs/1706.03762"));
        assert!(restored.contains("[1, 2]"));

        // 模拟模型丢失占位符：应诚实计入 missed
        let (_, missed2) = restore_tokens("价格为 $5 与 $3.50。", &pt.tokens);
        assert_eq!(missed2, 4);
    }

    #[test]
    fn allows_japanese_and_korean_and_merges_vertical_manga_rtl_and_prose_paragraphs() {
        // 日文（含假名+汉字）与韩文均放行；纯中文与中英混排短句继续跳过
        assert!(is_translatable_block("待ってよ！俺はまだ諦めていないんだ！", "zh"));
        assert!(is_translatable_block("ドキドキ！", "zh"));
        assert!(is_translatable_block("잠깐만! 거기 멈춰!", "zh"));
        assert!(!is_translatable_block("这个提示框不应被覆盖。", "zh"));
        assert!(!is_translatable_block("Mixed CN/EN: 这个提示框不应被覆盖。", "zh"));

        // 竖排日漫气泡按从右向左合并成单一宽气泡块
        let frame = mk_frame(400, 320, [255, 255, 255]);
        let vlines = vec![
            mk_line("待ってよ！", 260.0, 40.0, 290.0, 180.0),
            mk_line("俺はまだ", 220.0, 45.0, 250.0, 165.0),
            mk_line("諦めていない", 180.0, 40.0, 210.0, 210.0),
        ];
        let vblks = build_blocks(&vlines, &frame, 0, 0);
        assert_eq!(vblks.len(), 1);
        assert_eq!(vblks[0].text, "待ってよ！俺はまだ諦めていない");

        // 双栏 Times 15px 紧行距正文（v_gap=8, lh=18 -> 0.44x）正常合并，同时标题独立
        let paper = vec![
            mk_line("1. Method Overview", 40.0, 20.0, 200.0, 38.0),
            mk_line("Each layer invokes sparse routing", 40.0, 46.0, 300.0, 64.0),
            mk_line("over fixed blocks of length B=128", 40.0, 72.0, 300.0, 90.0),
        ];
        let pblks = build_blocks(&paper, &frame, 0, 0);
        assert_eq!(pblks.len(), 2);
        assert_eq!(pblks[0].text, "1. Method Overview");
        assert!(pblks[1].text.contains("sparse routing over fixed blocks"));
    }

    #[test]
    fn suppresses_horizontal_and_vertical_furigana_but_keeps_main_kana() {
        let frame = mk_frame(640, 320, [255, 255, 255]);
        let lines = vec![
            mk_line("とうきょう", 110.0, 42.0, 178.0, 56.0),
            mk_line("えき", 214.0, 42.0, 246.0, 56.0),
            mk_line("今日は東京の駅へ行きます。", 60.0, 60.0, 460.0, 96.0),
            mk_line("ドキドキ！", 60.0, 140.0, 220.0, 176.0), // 独立假名对白应保留
            mk_line("しんぞう", 522.0, 70.0, 536.0, 128.0), // 竖排主列右侧振假名
            mk_line("心臓が鳴る", 488.0, 50.0, 518.0, 210.0),
        ];
        let blks = build_blocks(&lines, &frame, 0, 0);
        let texts: Vec<&str> = blks.iter().map(|b| b.text.as_str()).collect();
        assert!(texts.contains(&"今日は東京の駅へ行きます。"), "got {texts:?}");
        assert!(texts.contains(&"ドキドキ！"), "got {texts:?}");
        assert!(texts.contains(&"心臓が鳴る"), "got {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("とうきょう") || t.contains("えき") || t.contains("しんぞう")), "furigana leaked: {texts:?}");
    }
}
