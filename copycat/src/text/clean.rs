//! 文本后处理：把 OCR 出来的碎行整理成"一条弹幕/一句字幕"
use crate::core::config::Config;
use crate::ocr::OcrLine;

/// 判断某行是否以句末标点结束（用来决定要不要和下一条合并）
fn ends_sentence(s: &str) -> bool {
    let t = s.trim_end();
    t.ends_with('。')
        || t.ends_with('！')
        || t.ends_with('？')
        || t.ends_with('!')
        || t.ends_with('?')
        || t.ends_with('.')
        || t.ends_with('；')
        || t.ends_with(';')
        || t.ends_with('…')
        || t.ends_with('~')
}

/// 行尾是否是"点赞数 / 回复数"这类杂字符。
/// 这个判断必须非常保守——误删比不删糟糕得多：
/// "· Terminal Bench4.1: 61.1" 里的 61.1 是分数，绝不能删。
fn looks_like_trailing_count(s: &str) -> bool {
    let t = s.trim_end();
    if t.is_empty() {
        return false;
    }
    let only_allowed = t.chars().all(|c| {
        c.is_ascii_digit()
            || c == '.'
            || c == ','
            || matches!(c, '万' | 'w' | 'W' | 'k' | 'K' | '千' | '赞')
    });
    if !only_allowed {
        return false;
    }
    // 必须有数字
    let core: String = t
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if core.is_empty() || core == "." {
        return false;
    }
    // 长度太长的不是计数
    if t.chars().count() > 8 {
        return false;
    }
    // 形如 2026 / 2024 这种多半是年份，别删
    if core.len() == 4 && (core.starts_with("19") || core.starts_with("20")) {
        return false;
    }
    // 形如 1.2 / 61.1 这种带小数点的，除非有"万/赞"单位，否则不当作计数
    let has_unit = t.chars().any(|c| matches!(c, '万' | 'w' | 'W' | 'k' | 'K' | '千' | '赞'));
    if core.contains('.') && !has_unit {
        return false;
    }
    true
}

/// 从行尾剥掉计数（只剥一次，且要求前面有空白分隔 + 剩余部分仍像正常文本）
fn strip_trailing_count_once(line: &str) -> Option<String> {
    let t = line.trim_end();
    // 从尾部往前扫出一个候选 token
    let mut cut = t.len();
    for (i, c) in t.char_indices().rev() {
        if c.is_ascii_digit()
            || matches!(c, '.' | ',' | '万' | 'w' | 'W' | 'k' | 'K' | '千' | '赞' | ' ')
        {
            cut = i;
        } else {
            break;
        }
    }
    if cut >= t.len() {
        return None;
    }
    let candidate = &t[cut..];
    let head = t[..cut].trim_end();

    // 候选必须是纯计数形态
    if !looks_like_trailing_count(candidate.trim()) {
        return None;
    }
    // 前面必须有空白分隔（否则可能是"V4.1"这种紧贴的版本号）
    let had_space = candidate.starts_with(' ') || head.len() < t[..cut].len();
    if !had_space {
        return None;
    }
    // 剩余部分必须仍像一句正常的话：至少含 2 个字母/汉字
    let alnum = head.chars().filter(|c| c.is_alphanumeric()).count();
    if alnum < 2 {
        return None;
    }
    // 剩余部分不能以冒号/等号/运算符/比较符/逗号/分号/代码关键字结尾（说明后面的数字是公式/代码数据，不是点赞数）
    if head.ends_with(|c: char| {
        matches!(
            c,
            ':' | '：'
                | '='
                | '．'
                | '.'
                | '+'
                | '-'
                | '−'
                | '*'
                | '/'
                | '×'
                | '÷'
                | '±'
                | '<'
                | '>'
                | '≤'
                | '≥'
                | '≠'
                | '≈'
                | '^'
                | ','
                | '，'
                | ';'
                | '；'
                | '('
                | '['
                | '{'
                | '→'
                | '←'
        )
    }) {
        return None;
    }
    let head_last = head.split_whitespace().last().unwrap_or("");
    if matches!(
        head_last,
        "return" | "case" | "else" | "and" | "or" | "in" | "is" | "of" | "to" | "by" | "第"
            | "int" | "var" | "let" | "const" | "for" | "if" | "while" | "def" | "·"
    ) {
        return None;
    }
    Some(head.to_string())
}

/// 去掉 "昵称：" / "昵称:" 前缀
fn strip_nickname_prefix(s: &str) -> String {
    // 中英文冒号
    for sep in [':', '：'] {
        if let Some(pos) = s.find(sep) {
            let head = &s[..pos];
            let tail = &s[pos + sep.len_utf8()..];
            let head_chars = head.chars().count();
            if head_chars == 0 || head_chars > 20 || tail.trim().is_empty() {
                continue;
            }
            // 冒号前不能已经像一句话（含句读标点）
            let punct = head
                .chars()
                .filter(|c| "。，、！？；,.!?;".contains(*c))
                .count();
            if punct > 0 {
                continue;
            }
            // 排除 URL 协议头：http://、https://、ftp://、file://、ws://
            let hl = head.to_ascii_lowercase();
            if hl.ends_with("http")
                || hl.ends_with("https")
                || hl.ends_with("ftp")
                || hl.ends_with("file")
                || hl.ends_with("ws")
                || hl.ends_with("wss")
                || hl.ends_with("mailto")
            {
                continue;
            }
            // 排除时间 "12:30"、比分 "3:1"、版本 "V4:1" 这类：
            // 冒号前后都是纯数字/字母且整体很短
            if head.chars().all(|c| c.is_ascii_digit())
                && tail
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false)
            {
                continue;
            }
            // 排除 Windows 盘符 "C:"、以及单字符前缀（多半是排版符号）
            if head_chars < 2 {
                continue;
            }
            // 排除冒号后紧跟 // 的情况（URL）
            if tail.starts_with("//") {
                continue;
            }
            // 关键判断：真正的"昵称："后面接的是一句完整的话（较长），
            // 而"这是一句话：后面还有"这种是正文里的冒号，不该剥。
            // 昵称长度通常 <= 12，且整行剩余部分才是主体。
            if head_chars > 12 {
                continue;
            }
            // 昵称不会以这些"句子开头字/虚词"起头；正文冒号前则很常见。
            const STARTERS: &[char] = &[
                '这', '那', '我', '你', '他', '她', '它', '们', '就', '还', '也', '都', '很',
                '是', '有', '在', '和', '与', '但', '而', '因', '所', '如', '虽', '由', '对',
                '关', '按', '根', '其', '该', '各', '每', '某', '几', '多', '少', '再', '又',
                '更', '最', '太', '非', '常', '不', '没', '别', '要', '会', '能', '可', '应',
                '需', '把', '被', '让', '给', '从', '向', '到', '为', '以', '于', '之', '则',
                '若', '即', '便', '才', '只', '光', '连', '除', '据', '依', '随', '比',
                '例', '解', '答', '问', '注', '图', '表',
            ];
            if let Some(first) = head.chars().next() {
                if STARTERS.contains(&first) {
                    continue;
                }
            }
            // 昵称里不该出现句读标点（已在上面检查）也不该出现"的/了/着/过"这类助词连用
            let aux = head
                .chars()
                .filter(|c| matches!(c, '的' | '了' | '着' | '过' | '吗' | '呢' | '吧' | '啊'))
                .count();
            if aux > 0 {
                continue;
            }
            // 排除包含空白或代码/数学符号的前缀（如 "for (int v : adj[u])"、"f(x) :"）
            if head.chars().any(|c| {
                c.is_whitespace()
                    || "()[]{}<>=+-*/\\|&^%$#@!~`'\"_;".contains(c)
            }) {
                continue;
            }
            // 正文/代码/教材标签特征词排除（防止误剥 "Solution:"、"左栏一："、"注意：" 等）
            let sentence_markers = [
                "时候", "如果", "因为", "所以", "但是", "而且", "然后", "什么", "怎么",
                "为什么", "已经", "还是", "就是", "不是", "可以", "应该", "需要", "问题",
                "意思", "话说", "总之", "其实", "不过", "虽然", "由于", "关于", "对于",
                "按照", "根据", "一句", "两句",
                "测试", "标题", "说明", "提示", "注意", "步骤", "输入", "输出", "答案",
                "定理", "引理", "证明", "例题", "定义", "结论", "栏目", "左栏", "右栏",
                "甲栏", "乙栏", "第一", "第二", "第三", "第四", "第五",
            ];
            let hl_trim = head.trim().to_ascii_lowercase();
            const DOC_PREFIX_EN: &[&str] = &[
                "solution", "answer", "theorem", "lemma", "proof", "note", "example",
                "input", "output", "error", "warning", "todo", "fixme", "default",
                "case", "public", "private", "static", "return", "copyright", "version",
            ];
            if DOC_PREFIX_EN.contains(&hl_trim.as_str())
                || sentence_markers.iter().any(|m| head.contains(m))
            {
                continue;
            }
            return tail.trim_start().to_string();
        }
    }
    s.to_string()
}

/// 粗判是否为独立代码行，避免折行合并把多行代码拼成一行。
fn is_code_line(s: &str) -> bool {
    let t = s.trim();
    t.ends_with('{')
        || t.ends_with('}')
        || t.ends_with(';')
        || t.ends_with('；')
        || t.starts_with('#')
        || t.starts_with("for(")
        || t.starts_with("for ")
        || t.starts_with("if(")
        || t.starts_with("if ")
        || t.starts_with("while")
        || t.starts_with("return")
        || t.starts_with("int ")
        || t.starts_with("void ")
        || t.starts_with("def ")
        || t.starts_with("class ")
        || t.starts_with('}')
        || t.starts_with('{')
}

/// 判断两行是否应该合并为一条（同一条弹幕被折行）
fn should_merge(prev: &str, next: &str, prev_line: &OcrLine, next_line: &OcrLine) -> bool {
    if prev.trim().is_empty() || next.trim().is_empty() {
        return false;
    }
    // 代码行不合并（保留原始行结构与闭合花括号）
    if is_code_line(prev) || is_code_line(next) {
        return false;
    }
    // 上一行已经以句末标点结尾 -> 不合并
    if ends_sentence(prev) {
        return false;
    }

    let h1 = (prev_line.bottom - prev_line.top).max(1.0);
    let h2 = (next_line.bottom - next_line.top).max(1.0);

    // 字号差太大 -> 是不同层级的内容，不合并
    let ratio = h1 / h2;
    if !(0.72..=1.4).contains(&ratio) {
        return false;
    }

    // 垂直间距：折行通常紧贴上一行
    let gap = next_line.top - prev_line.bottom;
    let line_h = h1.max(h2);
    if gap > line_h * 1.35 || gap < -line_h * 0.9 {
        return false;
    }

    // 水平位置：续行一般和上一行左边界接近（缩进不超过 2 个字宽）
    let indent = next_line.left - prev_line.left;
    if indent > h1 * 2.0 {
        return false;
    }

    // 下一行以标点开头 -> 多半是折行续写
    if next
        .chars()
        .next()
        .map(|c| "，。、；：！？,.;:!?）)》」".contains(c))
        .unwrap_or(false)
    {
        return true;
    }

    // 上一行以逗号/顿号/冒号结尾 -> 句子没完，合并
    let pe = prev.trim_end();
    if pe.ends_with('，')
        || pe.ends_with('、')
        || pe.ends_with(',')
        || pe.ends_with('：')
        || pe.ends_with(':')
    {
        return true;
    }

    // 其余情况：只有"上一行明显没说完"才合并。
    // 弹幕列表里每条都是独立短句，硬合并会把不同弹幕粘成一坨。
    // 判定条件收紧：上一行很长（接近换行宽度）才认为是被截断的折行。
    let prev_w = prev_line.right - prev_line.left;
    let next_w = next_line.right - next_line.left;
    if prev_w > 0.0 && next_w > 0.0 {
        let ratio_w = prev_w / next_w;
        // 上一行明显比下一行长很多 -> 说明是同一个长句被换行截断
        if ratio_w > 1.8 {
            return true;
        }
    }

    false
}

pub fn process(lines: &[OcrLine], cfg: &Config) -> String {
    if lines.is_empty() {
        return String::new();
    }

    // 1) 单行清洗
    let mut cleaned: Vec<(String, &OcrLine)> = Vec::with_capacity(lines.len());
    for l in lines {
        let mut t = l.text.replace('\u{3000}', " ").trim().to_string();
        if t.is_empty() {
            continue;
        }
        if cfg.strip_prefix {
            t = strip_nickname_prefix(&t);
        }
        if cfg.strip_trailing_count {
            // 剥一次行尾计数（很保守，见 strip_trailing_count_once）
            if let Some(rest) = strip_trailing_count_once(&t) {
                t = rest;
            }
        }
        let t = t.trim().to_string();
        if !t.is_empty() {
            cleaned.push((t, l));
        }
    }

    if cleaned.is_empty() {
        return String::new();
    }

    // 2) 同行单元格合并（表格/网页左右并行元素：纵坐标高度重叠且从左到右排列）
    // 允许 unclip 造成的轻微水平重叠（如 `return` 与紧随的 `1;` 重叠 <= 0.85*min_h），同时避免重复框吞并。
    let mut row_merged: Vec<(String, OcrLine)> = Vec::with_capacity(cleaned.len());
    for (text, line) in cleaned {
        if let Some((last_txt, last_line)) = row_merged.last_mut() {
            let lh = (last_line.bottom - last_line.top).max(1.0);
            let ch = (line.bottom - line.top).max(1.0);
            let min_h = lh.min(ch);
            let lcy = (last_line.top + last_line.bottom) * 0.5;
            let ccy = (line.top + line.bottom) * 0.5;
            let lcx = (last_line.left + last_line.right) * 0.5;
            let ccx = (line.left + line.right) * 0.5;
            let horiz_overlap = (last_line.right - line.left).max(0.0);
            let min_w = (last_line.right - last_line.left)
                .min(line.right - line.left)
                .max(1.0);
            let same_row = (ccy - lcy).abs() <= min_h * 0.55
                && ccx > lcx
                && line.right > last_line.right
                && line.left >= last_line.right - min_h * 0.85
                && horiz_overlap < min_w * 0.65;
            if same_row {
                let gap = line.left - last_line.right;
                last_txt.push_str(if gap > min_h * 0.85 { "  " } else { " " });
                last_txt.push_str(&text);
                last_line.right = last_line.right.max(line.right);
                last_line.top = last_line.top.min(line.top);
                last_line.bottom = last_line.bottom.max(line.bottom);
                continue;
            }
        }
        row_merged.push((text, line.clone()));
    }

    // 3) 按行合并（被折行的同一句话）
    let mut merged: Vec<String> = Vec::new();
    if cfg.merge_lines {
        for (idx, (text, line)) in row_merged.iter().enumerate() {
            if idx > 0 {
                let prev_line = &row_merged[idx - 1].1;
                if let Some(last) = merged.last_mut() {
                    if should_merge(last, text, prev_line, line) {
                        // 中文直接拼，英文/数字之间加空格
                        let need_space = last
                            .chars()
                            .last()
                            .map(|c| c.is_ascii_alphanumeric())
                            .unwrap_or(false)
                            && text
                                .chars()
                                .next()
                                .map(|c| c.is_ascii_alphanumeric())
                                .unwrap_or(false);
                        if need_space {
                            last.push(' ');
                        }
                        last.push_str(text);
                        continue;
                    }
                }
            }
            merged.push(text.clone());
        }
    } else {
        merged = row_merged.iter().map(|(t, _)| t.clone()).collect();
    }

    // 4) 相邻去重
    if cfg.dedupe {
        let mut deduped: Vec<String> = Vec::with_capacity(merged.len());
        for m in merged {
            if deduped.last().map(|p| p == &m).unwrap_or(false) {
                continue;
            }
            deduped.push(m);
        }
        merged = deduped;
    }

    // 5) 最终清洗：保留代码括号/数学符号、省略号/破折号/问号/星号，去掉纯分隔线与无意义单符号
    let final_lines: Vec<String> = merged
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| {
            if s.chars().any(|c| c.is_alphanumeric()) {
                return true;
            }
            let compact: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
            if compact.is_empty() {
                return false;
            }
            if crate::ocr::types::is_kept_single_symbol(s) {
                return true;
            }
            let first = compact[0];
            let all_same = compact.iter().all(|&c| c == first);
            if all_same && matches!(first, '—' | '…') {
                return true;
            }
            if compact.len() >= 3 && all_same && matches!(first, '.' | '?' | '*' | '!') {
                return true;
            }
            false
        })
        .collect();

    final_lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_nickname() {
        assert_eq!(strip_nickname_prefix("小明：哈哈哈哈"), "哈哈哈哈");
        assert_eq!(strip_nickname_prefix("http://a.b"), "http://a.b");
        assert_eq!(strip_nickname_prefix("这是一句话：后面还有"), "这是一句话：后面还有");
    }

    #[test]
    fn detects_trailing_counts() {
        assert!(looks_like_trailing_count("123"));
        assert!(looks_like_trailing_count("1.2万"));
        assert!(looks_like_trailing_count("888赞"));
        assert!(!looks_like_trailing_count("哈哈"));
        // 年份不能当计数
        assert!(!looks_like_trailing_count("2026"));
        assert!(!looks_like_trailing_count("2024"));
        // 带小数的分数不能当计数
        assert!(!looks_like_trailing_count("61.1"));
        assert!(!looks_like_trailing_count("13.1"));
    }

    #[test]
    fn strips_only_real_counts() {
        // 真实弹幕：昵称 + 内容 + 点赞数 -> 剥掉点赞数
        assert_eq!(
            strip_trailing_count_once("说得好有道理 1.2万").as_deref(),
            Some("说得好有道理")
        );
        assert_eq!(
            strip_trailing_count_once("弹幕护体 888").as_deref(),
            Some("弹幕护体")
        );
        // 分数不能剥
        assert_eq!(strip_trailing_count_once("Terminal Bench4.1: 61.1"), None);
        // 纯数字行不能剥成空
        assert_eq!(strip_trailing_count_once("888"), None);
        // 版本号紧贴不能剥
        assert_eq!(strip_trailing_count_once("V4.1"), None);
        // 正常句子不动
        assert_eq!(strip_trailing_count_once("这个视频我看了三遍还是笑"), None);
    }

    #[test]
    fn keeps_distinct_danmaku_separate() {
        // 两条独立弹幕不能被粘成一句
        let mk = |t: &str, top: f32| OcrLine {
            text: t.to_string(),
            left: 20.0,
            top,
            right: 20.0 + t.chars().count() as f32 * 20.0,
            bottom: top + 30.0,
        };
        let lines = vec![
            mk("哈哈哈这波操作太秀了", 20.0),
            mk("前面的让一让，我来解释一下", 80.0),
            mk("这个视频我看了三遍还是笑", 140.0),
        ];
        let cfg = Config::default();
        let out = process(&lines, &cfg);
        let got: Vec<&str> = out.lines().collect();
        assert_eq!(got.len(), 3, "should keep 3 separate lines, got {out:?}");
        assert_eq!(got[0], "哈哈哈这波操作太秀了");
    }

    #[test]
    fn merges_wrapped_long_sentence() {
        // 一个长句被硬折行：上一行明显更长，应合并
        let mk = |t: &str, top: f32, w: f32| OcrLine {
            text: t.to_string(),
            left: 20.0,
            top,
            right: 20.0 + w,
            bottom: top + 24.0,
        };
        let lines = vec![
            mk("这是一句很长很长的字幕第一行内容写满了整个屏幕", 20.0, 600.0),
            mk("然后换行继续说完", 50.0, 200.0),
        ];
        let cfg = Config::default();
        let out = process(&lines, &cfg);
        assert_eq!(out.lines().count(), 1, "wrapped line should merge, got {out:?}");
        assert!(out.contains("第一行内容写满了整个屏幕"));
        assert!(out.contains("然后换行继续说完"));
    }

    #[test]
    fn merges_same_row_cells_and_keeps_braces() {
        let mk = |t: &str, l: f32, r: f32, top: f32| OcrLine {
            text: t.to_string(),
            left: l,
            top,
            right: r,
            bottom: top + 22.0,
        };
        let lines = vec![
            mk("1", 10.0, 26.0, 20.0),
            mk("Alice", 90.0, 150.0, 20.0),
            mk("95", 220.0, 250.0, 20.0),
            mk("}", 10.0, 24.0, 60.0),
        ];
        let mut cfg = Config::default();
        cfg.merge_lines = false;
        let out = process(&lines, &cfg);
        assert_eq!(out, "1  Alice  95\n}");
    }

    #[test]
    fn preserves_math_and_code_prefixes_and_trailing_numbers() {
        let mk = |t: &str, top: f32| OcrLine {
            text: t.to_string(),
            left: 10.0,
            top,
            right: 400.0,
            bottom: top + 22.0,
        };
        let lines = vec![
            mk("f(x) = x² + 2x + 1", 10.0),
            mk("设 λ = 3，则 x₁ + x₂ ≥ 0", 40.0),
            mk("Solution: f(x) = 3x + 5", 70.0),
            mk("for (int v : adj[u]) {", 100.0),
            mk("return 1", 130.0),
            mk("例1：求函数极限", 160.0),
        ];
        let out = process(&lines, &Config::default());
        assert_eq!(
            out,
            "f(x) = x² + 2x + 1\n设 λ = 3，则 x₁ + x₂ ≥ 0\nSolution: f(x) = 3x + 5\nfor (int v : adj[u]) {\nreturn 1\n例1：求函数极限"
        );
    }

    #[test]
    fn same_row_merges_slight_unclip_overlap() {
        let lines = vec![
            OcrLine { text: "return".into(), left: 60.0, top: 45.0, right: 322.0, bottom: 70.0 },
            OcrLine { text: "1;".into(), left: 312.0, top: 51.0, right: 343.0, bottom: 67.0 },
        ];
        let out = process(&lines, &Config::default());
        assert_eq!(out, "return 1;");
    }
}
