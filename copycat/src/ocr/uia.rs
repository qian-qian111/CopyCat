//! UI Automation 文本提取：直接从界面控件 / 网页 DOM 读文字，不经过 OCR。
//!
//! 原理（参考 GitHub 上的 Textify）：
//!   - 创建 `IUIAutomation`，用 `ElementFromPoint` / 树遍历器枚举屏幕上的元素
//!   - 对与选区相交、且基本落在选区内的元素，读它的 ValuePattern / TextPattern / Name
//!   - 按屏幕位置合并成行，返回纯文本
//!
//! 适用于：浏览器页面、Win32 对话框/菜单/列表、Electron 应用等“真实控件文字”。
//! 不适用于：视频画面、Canvas 绘图、图片、游戏（这些没有可访问的文本，会返回 None，
//! 由调用方回退到 OCR）。
//!
//! 返回 None 表示“没拿到可用文本”，调用方继续走 OCR。

use windows::core::BSTR;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_HyperlinkControlTypeId, UIA_TextControlTypeId,
    UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetWindowRect, WindowFromPoint, GA_ROOT};

/// 最多访问多少个元素（防止在超大页面上卡住）
const MAX_NODES: usize = 3000;
/// 最大递归深度
const MAX_DEPTH: usize = 48;
/// 容器/普通元素至少有多少比例落在选区内才取它的文字
const MIN_INSIDE_RATIO: f32 = 0.55;
/// 叶子文本/超链接节点放宽阈值，避免选区边缘轻微切到长行时只留前面短加粗词（如仅剩 `提示`）
const MIN_INSIDE_RATIO_TEXT: f32 = 0.45;

thread_local! {
    static COM_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static UIA_CACHE: std::cell::RefCell<Option<windows::Win32::UI::Accessibility::IUIAutomation>> =
        const { std::cell::RefCell::new(None) };
}

fn ensure_com() {
    COM_READY.with(|c| {
        if !c.get() {
            unsafe {
                // 主线程可能已经初始化过（MTA/STA 都可），失败也不影响
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            c.set(true);
        }
    });
}

unsafe fn cached_uia() -> Option<windows::Win32::UI::Accessibility::IUIAutomation> {
    UIA_CACHE.with(|cell| {
        let mut g = cell.borrow_mut();
        if let Some(ref u) = *g {
            return Some(u.clone());
        }
        let u = CoCreateInstance::<_, windows::Win32::UI::Accessibility::IUIAutomation>(
            &CUIAutomation,
            None,
            CLSCTX_INPROC_SERVER,
        )
        .ok()?;
        *g = Some(u.clone());
        Some(u)
    })
}

#[derive(Clone)]
struct Piece {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    text: String,
    /// true 表示 UIA 叶子文本节点（如 `Text` / `Hyperlink`），避免多行换行文本外接框包住同行短 `<strong>` 时被误删
    is_text_leaf: bool,
}

impl Piece {
    fn area(&self) -> f32 {
        ((self.right - self.left).max(0) as f32) * ((self.bottom - self.top).max(0) as f32)
    }
    fn overlap_ratio(&self, other: &Piece) -> f32 {
        let il = self.left.max(other.left);
        let it = self.top.max(other.top);
        let ir = self.right.min(other.right);
        let ib = self.bottom.min(other.bottom);
        let inter = ((ir - il).max(0) as f32) * ((ib - it).max(0) as f32);
        let min_a = self.area().min(other.area()).max(1.0);
        inter / min_a
    }
    fn contains_rect(&self, other: &Piece) -> bool {
        other.left >= self.left - 2
            && other.top >= self.top - 2
            && other.right <= self.right + 2
            && other.bottom <= self.bottom + 2
    }
}

struct Ctx<'a> {
    walker: &'a IUIAutomationTreeWalker,
    sel: Rect,
    pieces: Vec<Piece>,
    visited: usize,
    /// 元素坐标相对某个子窗口时，需要加上的屏幕偏移
    offset: (i32, i32),
}

#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn inter_area(&self, r: &Rect) -> f32 {
        let il = self.left.max(r.left);
        let it = self.top.max(r.top);
        let ir = self.right.min(r.right);
        let ib = self.bottom.min(r.bottom);
        ((ir - il).max(0) as f32) * ((ib - it).max(0) as f32)
    }
}

fn to_rect(r: RECT) -> Rect {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

/// 从屏幕上的选区（物理像素）提取 UI 文本。没有可访问文本时返回 None。
pub fn extract_rect(x: i32, y: i32, w: i32, h: i32) -> Option<String> {
    if w <= 0 || h <= 0 {
        return None;
    }
    ensure_com();
    unsafe {
        let uia = cached_uia()?;

        // 用 ControlView 而不是 RawView：过滤掉隐藏/辅助用的元素
        let walker = uia.ControlViewWalker().ok()?;
        let sel = Rect { left: x, top: y, right: x + w, bottom: y + h };

        // 只处理选区中心点所在的最上层窗口（否则会把被遮住的下层窗口文字也带进来）
        let center = POINT { x: x + w / 2, y: y + h / 2 };
        let hit = WindowFromPoint(center);
        if hit.0.is_null() {
            return None;
        }
        let root_hwnd = GetAncestor(hit, GA_ROOT);
        let top = if root_hwnd.0.is_null() { hit } else { root_hwnd };

        // 尝试 1：从顶层窗口元素遍历（Win32 对话框 / 普通窗口：控件的矩形就是屏幕坐标）
        if let Ok(target) = uia.ElementFromHandle(top) {
            let mut ctx = Ctx { walker: &walker, sel, pieces: Vec::new(), visited: 0, offset: (0, 0) };
            visit_children(&target, 0, &mut ctx);
            crate::core::log::log(&format!(
                "uia: top hwnd={} visited={} pieces={}",
                top.0 as isize, ctx.visited, ctx.pieces.len()
            ));
            let text = build_text(&mut ctx.pieces);
            if !text.is_empty() {
                return Some(text);
            }
        }

        // 尝试 2：从光标下的子窗口遍历。
        // Chromium / Electron 的网页内容挂在 Chrome_RenderWidgetHostHWND 子窗口下，
        // 顶层窗口的 UIA 树里看不到；而且这棵树的坐标是相对该子窗口的，需要加屏幕偏移。
        if hit != top {
            if let Ok(target) = uia.ElementFromHandle(hit) {
                let offset = relative_offset(hit, &target);
                let mut ctx = Ctx { walker: &walker, sel, pieces: Vec::new(), visited: 0, offset };
                visit_children(&target, 0, &mut ctx);
                crate::core::log::log(&format!(
                    "uia: child hwnd={} offset={:?} visited={} pieces={}",
                    hit.0 as isize, offset, ctx.visited, ctx.pieces.len()
                ));
                let text = build_text(&mut ctx.pieces);
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

/// 判断从子窗口拿到的 UIA 元素坐标是不是相对该窗口的；是的话返回屏幕偏移。
unsafe fn relative_offset(hwnd: windows::Win32::Foundation::HWND, elem: &IUIAutomationElement) -> (i32, i32) {
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return (0, 0);
    }
    let wl = wr.left;
    let wt = wr.top;
    let ww = wr.right - wr.left;
    let wh = wr.bottom - wr.top;
    if wl == 0 && wt == 0 {
        return (0, 0);
    }
    if let Ok(er) = elem.CurrentBoundingRectangle() {
        let ew = er.right - er.left;
        let eh = er.bottom - er.top;
        if er.left.abs() <= 2 && er.top.abs() <= 2 && (ew - ww).abs() <= 4 && (eh - wh).abs() <= 4 {
            return (wl, wt);
        }
    }
    (0, 0)
}

unsafe fn visit_children(parent: &IUIAutomationElement, depth: usize, ctx: &mut Ctx) {
    if depth > MAX_DEPTH || ctx.visited >= MAX_NODES {
        return;
    }
    let mut child = match ctx.walker.GetFirstChildElement(parent) {
        Ok(c) => c,
        Err(_) => return,
    };
    loop {
        if ctx.visited >= MAX_NODES {
            return;
        }
        ctx.visited += 1;
        visit(&child, depth, ctx);
        child = match ctx.walker.GetNextSiblingElement(&child) {
            Ok(n) => n,
            Err(_) => break,
        };
    }
}

unsafe fn visit(elem: &IUIAutomationElement, depth: usize, ctx: &mut Ctx) {
    let rect = match elem.CurrentBoundingRectangle() {
        Ok(r) => r,
        Err(_) => {
            // 拿不到矩形不代表子树没内容，继续看子节点
            visit_children(elem, depth + 1, ctx);
            return;
        }
    };
    let mut r = to_rect(rect);
    r.left += ctx.offset.0;
    r.top += ctx.offset.1;
    r.right += ctx.offset.0;
    r.bottom += ctx.offset.1;
    // 空矩形（不可见/未渲染的容器）也要继续遍历子节点：
    // Chromium 的 Document 节点有时矩形为空，但文字都在它的子树里。
    let valid_rect = r.right > r.left && r.bottom > r.top;
    if valid_rect {
        // 与选区不相交 -> 整棵子树跳过
        if ctx.sel.inter_area(&r) <= 0.0 {
            return;
        }
        if elem.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
            return;
        }

        let area = ((r.right - r.left) as f32) * ((r.bottom - r.top) as f32);
        let ratio = ctx.sel.inter_area(&r) / area.max(1.0);
        let ctrl = elem.CurrentControlType().ok();
        let is_text_leaf = ctrl == Some(UIA_TextControlTypeId)
            || ctrl == Some(UIA_HyperlinkControlTypeId);
        let min_ratio = if is_text_leaf {
            MIN_INSIDE_RATIO_TEXT
        } else {
            MIN_INSIDE_RATIO
        };

        if ratio >= min_ratio {
            if let Some((text, complete)) = elem_text(elem, ratio, ctrl) {
                ctx.pieces.push(Piece {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                    text,
                    is_text_leaf,
                });
                if complete {
                    // 已经拿到整个元素的完整文本（多行 TextPattern / 输入框值），不用再往下走
                    return;
                }
            }
        }
    }

    visit_children(elem, depth + 1, ctx);
}

/// 取一个元素的文本。返回 (文本, 是否已完整覆盖该元素)。
/// 优先级：ValuePattern（输入框，**跳过超链接**避免吐出 `href` URL）→ TextPattern 多行文本 → Name（保留 `ListItem.Name`，配合 `split_inline_bullets` 还原换行）。
unsafe fn elem_text(
    elem: &IUIAutomationElement,
    inside_ratio: f32,
    ctrl: Option<windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID>,
) -> Option<(String, bool)> {
    let is_hyperlink = ctrl == Some(UIA_HyperlinkControlTypeId);

    // 1) 输入框的当前值（Edge/Chromium 的 <a> 超链接也实现了 ValuePattern 并返回 href URL，必须跳过）
    if !is_hyperlink {
        if let Ok(vp) = elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            if let Ok(v) = vp.CurrentValue() {
                let s = bstr_string(&v);
                if !s.trim().is_empty() {
                    return Some((s.trim().to_string(), true));
                }
            }
        }
    }
    // 2) 文本模式（Chromium 文本块 / 文档查看器）：
    //    仅在控件几乎完全落在选区内（>= 0.90）时才整段读取；若触及 4096 字符上限则说明可能被截断，
    //    不标记为 complete（回退遍历子节点以免静默丢失 4097+ 字符）。
    if inside_ratio >= 0.90 {
        if let Ok(tp) = elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
            if let Ok(range) = tp.DocumentRange() {
                const TEXT_PATTERN_CAP: usize = 4096;
                if let Ok(t) = range.GetText(TEXT_PATTERN_CAP as i32) {
                    let s = bstr_string(&t);
                    let trimmed = s.trim();
                    if !trimmed.is_empty()
                        && trimmed.contains('\n')
                        && is_text_pattern_untruncated(&s, TEXT_PATTERN_CAP)
                    {
                        return Some((trimmed.to_string(), true));
                    }
                }
            }
        }
    }
    // 3) 元素名称（过滤 GitHub/文档标题旁的 `Permalink: ...` 锚点图标链接；保留 ListItem.Name 防止普通文字丢失）
    if let Ok(name) = elem.CurrentName() {
        let s = bstr_string(&name);
        let t = s.trim();
        if !t.is_empty() && !(is_hyperlink && is_anchor_label(t)) {
            return Some((t.to_string(), false));
        }
    }
    None
}

/// Windows `TextPatternRange::GetText(maxLength)` 按 UTF-16 码元计上限（非 Rust `chars().count()`）。
fn is_text_pattern_untruncated(s: &str, cap_utf16: usize) -> bool {
    s.encode_utf16().count() < cap_utf16
}

fn is_anchor_label(t: &str) -> bool {
    let low = t.to_ascii_lowercase();
    low.starts_with("permalink:") || low.starts_with("link to ")
}

/// 若浏览器 UIA 将嵌套列表子项拍扁进同一行（如 `标题◦ 第一项◦ 第二项`），在子项圆点前补回换行。
fn split_inline_bullets(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in line.chars() {
        if matches!(ch, '◦' | '▪') && !cur.trim().is_empty() {
            let seg = cur.trim_end().to_string();
            if !seg.is_empty() {
                out.push(seg);
            }
            cur.clear();
            cur.push(ch);
            continue;
        }
        cur.push(ch);
    }
    let tail = cur.trim_end().to_string();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn bstr_string(b: &BSTR) -> String {
    b.to_string()
}

/// 去重 + 按行合并成文本
fn build_text(pieces: &mut Vec<Piece>) -> String {
    // 清理空文本
    pieces.retain(|p| !p.text.trim().is_empty());

    fn norm(s: &str) -> String {
        // 仅折叠连续空白为单个空格，避免把 `"A B"` 与 `"AB"` 误判为重复
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    // 第 1 步：父子重复去重（预计算 norm，避免 O(N^2) 重复分配）
    let mut kept: Vec<Piece> = Vec::new();
    let mut kept_norms: Vec<String> = Vec::new();
    for p in pieces.iter() {
        let n = norm(&p.text);
        if n.is_empty() {
            continue;
        }
        let mut skip = false;
        for (q, qn) in kept.iter().zip(kept_norms.iter()) {
            if qn == &n && q.overlap_ratio(p) > 0.3 {
                skip = true;
                break;
            }
            if q.contains_rect(p) && qn.contains(&n) {
                skip = true;
                break;
            }
        }
        if !skip {
            kept.push(p.clone());
            kept_norms.push(n);
        }
    }

    // 第 2 步：去掉"容器标签"（跳过 Text 叶子节点，避免 2 行折行文本外接框包住同行短 `<strong>` 时被误删）
    let m = kept.len();
    let mut drop_mask = vec![false; m];
    for i in 0..m {
        let p = &kept[i];
        if p.is_text_leaf {
            continue;
        }
        let pn = &kept_norms[i];
        for j in 0..m {
            if i == j {
                continue;
            }
            let q = &kept[j];
            if p.contains_rect(q) && p.overlap_ratio(q) > 0.8 && !pn.contains(&kept_norms[j]) {
                drop_mask[i] = true;
                break;
            }
        }
    }
    let alive: Vec<usize> = (0..m).filter(|&i| !drop_mask[i]).collect();

    // 第 3 步：去掉嵌套在另一个容器文本块内部的块（两个都是 Text 叶子时保留，防止折行重叠吞掉 `提示`）
    let mut nested_drop = vec![false; m];
    for &i in &alive {
        let p = &kept[i];
        let pn = &kept_norms[i];
        for &j in &alive {
            if i == j {
                continue;
            }
            let q = &kept[j];
            if p.is_text_leaf && q.is_text_leaf {
                continue;
            }
            if q.contains_rect(p) && q.overlap_ratio(p) > 0.8 && &kept_norms[j] != pn {
                nested_drop[i] = true;
                break;
            }
        }
    }
    let kept: Vec<Piece> = alive
        .into_iter()
        .filter(|&i| !nested_drop[i])
        .map(|i| kept[i].clone())
        .collect();

    // 按行聚类：垂直中心距离 <= 0.5 * 较小高度，或首行 top 对齐（兼容同行短加粗词 + 多行折行正文）
    struct Row {
        cy: f32,
        top: i32,
        h: f32,
        parts: Vec<Piece>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for p in kept {
        let cy = (p.top + p.bottom) as f32 / 2.0;
        let ph = (p.bottom - p.top).max(1) as f32;
        let mut placed = false;
        for row in rows.iter_mut() {
            let cy_match = (cy - row.cy).abs() <= 0.5 * ph.min(row.h);
            let same_top_wrap = p.is_text_leaf && (p.top - row.top).abs() <= 4;
            if cy_match || same_top_wrap {
                row.cy = (row.cy * row.parts.len() as f32 + cy) / (row.parts.len() as f32 + 1.0);
                row.top = row.top.min(p.top);
                row.h = row.h.min(ph);
                row.parts.push(p.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push(Row { cy, top: p.top, h: ph, parts: vec![p] });
        }
    }
    rows.sort_by(|a, b| a.cy.partial_cmp(&b.cy).unwrap_or(std::cmp::Ordering::Equal));

    let mut out: Vec<String> = Vec::new();
    for mut row in rows {
        // 同 left 时让高度较小的短前缀（如 `提示`）排在折行正文（如 `：安装包...`）前面
        row.parts.sort_by_key(|p| (p.left, p.bottom));
        let mut line = String::new();
        let mut prev_right: Option<i32> = None;
        for p in &row.parts {
            let t = p.text.trim();
            if t.is_empty() {
                continue;
            }
            if let Some(pr) = prev_right {
                // 同一行内：间隙大就加空格，紧贴则直接拼
                if p.left - pr > 2 {
                    line.push(' ');
                }
            }
            line.push_str(t);
            prev_right = Some(p.right);
        }
        let line = line.trim();
        if !line.is_empty() {
            out.extend(split_inline_bullets(line));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_and_rows() {
        let mut pieces = vec![
            Piece { left: 0, top: 0, right: 400, bottom: 40, text: "基础设置".into(), is_text_leaf: false },
            Piece { left: 0, top: 60, right: 100, bottom: 90, text: "取字热键".into(), is_text_leaf: true },
            Piece { left: 150, top: 60, right: 300, bottom: 90, text: "Alt+Q".into(), is_text_leaf: true },
            // 与第一个完全相同且重叠 -> 应被去重
            Piece { left: 0, top: 0, right: 400, bottom: 40, text: "基础设置".into(), is_text_leaf: false },
        ];
        let text = build_text(&mut pieces);
        assert_eq!(text, "基础设置\n取字热键 Alt+Q");
    }

    #[test]
    fn child_substring_dedupe() {
        let mut pieces = vec![
            Piece { left: 0, top: 0, right: 400, bottom: 40, text: "进行中 Rust 会话 归档会话".into(), is_text_leaf: false },
            Piece { left: 300, top: 0, right: 380, bottom: 40, text: "归档会话".into(), is_text_leaf: true },
        ];
        let text = build_text(&mut pieces);
        assert_eq!(text, "进行中 Rust 会话 归档会话");
    }

    #[test]
    fn splits_flattened_nested_bullets() {
        let mut pieces = vec![Piece {
            left: 0,
            top: 0,
            right: 500,
            bottom: 30,
            text: "CopyCat-Portable.exe（约 29.1 MB）◦ 双击即用。◦ 卸载：--uninstall。".into(),
            is_text_leaf: false,
        }];
        assert_eq!(
            build_text(&mut pieces),
            "CopyCat-Portable.exe（约 29.1 MB）\n◦ 双击即用。\n◦ 卸载：--uninstall。"
        );
    }

    #[test]
    fn keeps_wrapped_text_beside_short_bold_prefix_and_skips_permalink() {
        let mut pieces = vec![
            Piece {
                left: 576,
                top: 1017,
                right: 617,
                bottom: 1046,
                text: "提示".into(),
                is_text_leaf: true,
            },
            Piece {
                left: 576,
                top: 1017,
                right: 1570,
                bottom: 1076,
                text: "：安装包目前未购置代码签名证书。".into(),
                is_text_leaf: true,
            },
        ];
        assert_eq!(build_text(&mut pieces), "提示：安装包目前未购置代码签名证书。");
        assert!(is_anchor_label("Permalink: 下载与使用"));
        assert!(!is_anchor_label("Releases"));
    }

    #[test]
    fn text_pattern_cap_uses_utf16_units() {
        // 2048 个 Emoji = 2048 chars，但占 4096 UTF-16 码元（已触及上限，旧实现误判未截断）
        let exact_cap = "😀".repeat(2048);
        assert_eq!(exact_cap.chars().count(), 2048);
        assert_eq!(exact_cap.encode_utf16().count(), 4096);
        assert!(!is_text_pattern_untruncated(&exact_cap, 4096));

        let under_cap = "😀".repeat(2047);
        assert!(is_text_pattern_untruncated(&under_cap, 4096));
    }
}
