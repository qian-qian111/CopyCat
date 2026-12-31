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
    IUIAutomationValuePattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_HyperlinkControlTypeId, UIA_MenuBarControlTypeId,
    UIA_ScrollBarControlTypeId, UIA_ScrollPatternId, UIA_TextControlTypeId, UIA_TextPatternId,
    UIA_TitleBarControlTypeId, UIA_ToolBarControlTypeId, UIA_ValuePatternId,
    UIA_WindowControlTypeId,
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

/// 便利贴「钉住」模式专用 UIA DOM 滚动锚点（严格在单一 MTA 工作线程内创建与轮询）。
/// 对 Edge/Chrome/Electron/PDF/Word/Slack 等暴露 UIA 树的窗口，可实现 **0 像素累计漂移、60–80Hz 亚毫秒级跟随**
/// 与链接跳转瞬间自动隐藏。多锚点 + 文档 URL 校验可避免单个锚点滑出视口被 Chromium 裁切时误隐藏。
struct SingleAnchor {
    elem: IUIAutomationElement,
    init_top: i32,
    init_w: i32,
    init_h: i32,
    init_name: String,
}

pub struct ScrollAnchor {
    anchors: Vec<SingleAnchor>,
    doc_elem: Option<IUIAutomationElement>,
    init_doc_id: String,
    init_doc_is_url: bool,
    last_dy: i32,
    pub doc_vp: RECT,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorStatus {
    /// 元素仍存活：给出相对初始位置的精确像素偏移 `dy`（负值=内容上移/用户下滑）
    Moved(i32),
    /// 元素已销毁或页面/名称/尺寸突变（点链接跳转新页 / 标签页切换 / 页面重排）
    Gone,
}

fn is_valid_anchor_control(ct: i32) -> bool {
    ct != UIA_WindowControlTypeId.0
        && ct != UIA_DocumentControlTypeId.0
        && ct != UIA_TitleBarControlTypeId.0
        && ct != UIA_ScrollBarControlTypeId.0
        && ct != UIA_ToolBarControlTypeId.0
        && ct != UIA_MenuBarControlTypeId.0
}

fn strip_url_hash(s: &str) -> &str {
    s.split('#').next().unwrap_or(s)
}

unsafe fn read_doc_id(doc: &IUIAutomationElement, prefer_url: bool) -> (String, bool) {
    if prefer_url {
        if let Ok(vp) = doc.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            if let Ok(v) = vp.CurrentValue() {
                let s = v.to_string();
                let t = strip_url_hash(s.trim());
                if !t.is_empty() {
                    return (t.to_string(), true);
                }
            }
        }
    }
    if let Ok(b) = doc.CurrentName() {
        let t = b.to_string().trim().to_string();
        if !t.is_empty() {
            return (t, false);
        }
    }
    (String::new(), false)
}

/// 轻量级文档守卫：即使 Edge/Chromium 处于懒加载无障碍模式（`Document` 下暂时 `DESC=0`），
/// 也能通过 `FindFirst(TreeScope_Descendants, Document)` 在 <2ms 内拿到浏览器视口矩形与 `ValuePattern` URL，
/// 为窄条带 `strip` 兜底引擎提供**工具栏精确裁切**与**链接跳转/SPA 切页毫秒级自动隐藏**。
pub struct DocGuard {
    doc_elem: IUIAutomationElement,
    init_doc_id: String,
    init_doc_is_url: bool,
    pub doc_vp: RECT,
}

impl DocGuard {
    pub fn is_same_page(&self) -> bool {
        if self.init_doc_id.is_empty() {
            return true;
        }
        unsafe {
            let (cur_id, _) = read_doc_id(&self.doc_elem, self.init_doc_is_url);
            !cur_id.is_empty() && cur_id == self.init_doc_id
        }
    }

    pub fn has_url(&self) -> bool {
        !self.init_doc_id.is_empty() && self.init_doc_is_url
    }
}

unsafe fn find_document_element(
    uia: &windows::Win32::UI::Accessibility::IUIAutomation,
    hwnd_raw: isize,
) -> Option<IUIAutomationElement> {
    let hwnd = windows::Win32::Foundation::HWND(hwnd_raw as *mut _);
    let root = uia.ElementFromHandle(hwnd).ok()?;
    let cond = uia
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &windows::core::VARIANT::from(UIA_DocumentControlTypeId.0),
        )
        .ok()?;
    match root.FindFirst(TreeScope_Descendants, &cond) {
        Ok(d) => Some(d),
        Err(_) => {
            // 若顶层未查到，回退 RawViewWalker? 仅做轻量日志不阻塞
            None
        }
    }
}

pub fn try_bind_doc_guard(src_hwnd: isize) -> Option<DocGuard> {
    if src_hwnd == 0 {
        return None;
    }
    ensure_com();
    unsafe {
        let uia = cached_uia()?;
        let doc = match find_document_element(&uia, src_hwnd) {
            Some(d) => d,
            None => {
                crate::core::log::log(&format!("doc_guard: Document not found (src={src_hwnd})"));
                return None;
            }
        };
        let rc = doc.CurrentBoundingRectangle().ok()?;
        if rc.right - rc.left < 160 || rc.bottom - rc.top < 120 {
            crate::core::log::log(&format!("doc_guard: rect too small ({},{},{},{})", rc.left, rc.top, rc.right, rc.bottom));
            return None;
        }
        let (init_doc_id, init_doc_is_url) = read_doc_id(&doc, true);
        crate::core::log::log(&format!(
            "doc_guard: bound rect=({},{},{},{}) is_url={init_doc_is_url} id_len={}",
            rc.left, rc.top, rc.right, rc.bottom, init_doc_id.len()
        ));
        Some(DocGuard {
            doc_elem: doc,
            init_doc_id,
            init_doc_is_url,
            doc_vp: rc,
        })
    }
}

/// 在调用线程（自动初始化 COM）上通过 `FindFirst(Document)` + 探针裁剪树遍历，绑定 `src_hwnd` 内最多 5 个稳定 UIA 内容锚点元素。
/// 使用 `ElementFromHandle` 而非 `ElementFromPoint`，可彻底规避 Windows 11 下后者常报 `E_ACCESSDENIED (0x80070005)` 的限制，
/// 并且不受 `CopyCatTransOverlay` 覆盖层影响。
pub fn try_bind_scroll_anchor(
    src_hwnd: isize,
    probe_points: &[(i32, i32)],
    fallback_vp: RECT,
) -> Option<ScrollAnchor> {
    if src_hwnd == 0 || probe_points.is_empty() {
        return None;
    }
    ensure_com();
    unsafe {
        let uia = cached_uia()?;
        let walker = uia.ControlViewWalker().ok()?;

        // 优先用 FindFirst 直取 Chromium/Edge/Electron/PDF 的 Document 根节点（绕过 BrowserRootView 等壳节点）
        let mut start_roots: Vec<(IUIAutomationElement, isize, Option<(IUIAutomationElement, RECT, bool)>)> =
            Vec::with_capacity(3);
        let mut rej_hit = 0usize;
        if let Some(doc) = find_document_element(&uia, src_hwnd) {
            if let Ok(drc) = doc.CurrentBoundingRectangle() {
                if drc.right - drc.left >= 160 && drc.bottom - drc.top >= 120 {
                    start_roots.push((doc.clone(), src_hwnd, Some((doc, drc, true))));
                }
            }
        }
        // 同时收集子窗口与顶层窗口兜底（Win32/WPF/传统应用）
        let mut target_hwnds: Vec<isize> = Vec::with_capacity(2);
        for &(px, py) in probe_points {
            let hit = WindowFromPoint(POINT { x: px, y: py });
            if hit.0.is_null() {
                rej_hit += 1;
                continue;
            }
            let root = GetAncestor(hit, GA_ROOT);
            let top = if root.0.is_null() { hit } else { root };
            if top.0 as isize != src_hwnd {
                rej_hit += 1;
                continue;
            }
            let hr = hit.0 as isize;
            if hr != src_hwnd && !target_hwnds.contains(&hr) {
                target_hwnds.push(hr);
            }
        }
        target_hwnds.push(src_hwnd);
        for h in target_hwnds {
            if let Ok(e) = uia.ElementFromHandle(windows::Win32::Foundation::HWND(h as *mut _)) {
                start_roots.push((e, h, None));
            }
        }

        let fb_h = (fallback_vp.bottom - fallback_vp.top).max(120);
        let mut scored: Vec<(i32, SingleAnchor, RECT, Option<IUIAutomationElement>, bool)> =
            Vec::new();
        let mut seen: Vec<(i32, i32, i32, String)> = Vec::new();
        let last_err = String::new();
        let mut total_visited = 0usize;
        let mut doc_nodes = 0usize;

        struct ProbeCtx<'a> {
            walker: &'a IUIAutomationTreeWalker,
            probes: &'a [(i32, i32)],
            offset: (i32, i32),
            fb_h: i32,
            fallback_vp: RECT,
            visited: usize,
            doc_nodes: usize,
            scored: &'a mut Vec<(i32, SingleAnchor, RECT, Option<IUIAutomationElement>, bool)>,
            seen: &'a mut Vec<(i32, i32, i32, String)>,
        }

        unsafe fn walk_for_probes(
            elem: &IUIAutomationElement,
            depth: usize,
            cur_doc: Option<(IUIAutomationElement, RECT, bool)>,
            ctx: &mut ProbeCtx<'_>,
        ) {
            if depth > MAX_DEPTH || ctx.visited >= 1500 {
                return;
            }
            ctx.visited += 1;

            let sr_opt = elem.CurrentBoundingRectangle().ok().map(|r| RECT {
                left: r.left + ctx.offset.0,
                top: r.top + ctx.offset.1,
                right: r.right + ctx.offset.0,
                bottom: r.bottom + ctx.offset.1,
            });
            let valid_rect = sr_opt
                .map(|r| r.right > r.left && r.bottom > r.top)
                .unwrap_or(false);

            if let Some(sr) = sr_opt {
                if valid_rect {
                    // 子树完全不含任何探针点则整棵跳过（O(深度) 剪枝，极速）
                    let hits_any = ctx.probes.iter().any(|&(px, py)| {
                        px >= sr.left - 8
                            && px <= sr.right + 8
                            && py >= sr.top - 8
                            && py <= sr.bottom + 8
                    });
                    if !hits_any {
                        return;
                    }
                    if elem.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
                        return;
                    }
                }
            }

            let ct = elem.CurrentControlType().ok().map(|c| c.0).unwrap_or(0);
            let mut next_doc = cur_doc;
            if let Some(sr) = sr_opt {
                let sw = sr.right - sr.left;
                let sh = sr.bottom - sr.top;
                let is_doc = ct == UIA_DocumentControlTypeId.0;
                let is_scroll = !is_doc && elem.GetCurrentPattern(UIA_ScrollPatternId).is_ok();
                if valid_rect && (is_doc || is_scroll) && sw >= 160 && sh >= 120 {
                    if is_doc {
                        ctx.doc_nodes += 1;
                    }
                    next_doc = Some((elem.clone(), sr, is_doc));
                }

                if valid_rect && is_valid_anchor_control(ct) && sw >= 12 && sh >= 6 && sh <= ctx.fb_h * 7 / 10 {
                    let (doc_vp, doc_elem, doc_is_doc) = match next_doc.as_ref() {
                        Some((d, vp, is_d)) => (*vp, Some(d.clone()), *is_d),
                        None => (ctx.fallback_vp, None, false),
                    };
                    let vp_h = (doc_vp.bottom - doc_vp.top).max(120);
                    let is_text =
                        ct == UIA_TextControlTypeId.0 || ct == UIA_HyperlinkControlTypeId.0;
                    // 至少要落在滚动容器内且小于视口，避免误选顶栏/外框
                    let in_vp = sr.top >= doc_vp.top - 2 && sr.bottom <= doc_vp.bottom + 2;
                    if sh < vp_h * 3 / 4 && in_vp && (is_text || sh <= 180) {
                        let init_name = elem
                            .CurrentName()
                            .map(|b| b.to_string().trim().chars().take(40).collect::<String>())
                            .unwrap_or_default();
                        let sig = (sr.top, sw, sh, init_name.clone());
                        if !ctx.seen.iter().any(|s| s == &sig) {
                            ctx.seen.push(sig);
                            let mut score = (depth.min(20)) as i32;
                            if is_text {
                                score += 50;
                            }
                            if !init_name.is_empty() {
                                score += 30;
                            }
                            if sh >= 14 && sh <= 140 {
                                score += 20;
                            }
                            if doc_elem.is_some() {
                                score += 20;
                            }
                            if doc_is_doc {
                                score += 15;
                            }
                            ctx.scored.push((
                                score,
                                SingleAnchor {
                                    elem: elem.clone(),
                                    init_top: sr.top,
                                    init_w: sw,
                                    init_h: sh,
                                    init_name,
                                },
                                doc_vp,
                                doc_elem,
                                doc_is_doc,
                            ));
                        }
                    }
                }
            }

            let mut child = match ctx.walker.GetFirstChildElement(elem) {
                Ok(c) => c,
                Err(_) => return,
            };
            loop {
                if ctx.visited >= 1500 {
                    return;
                }
                walk_for_probes(&child, depth + 1, next_doc.clone(), ctx);
                child = match ctx.walker.GetNextSiblingElement(&child) {
                    Ok(n) => n,
                    Err(_) => break,
                };
            }
        }

        for (root_elem, h, preset_doc) in start_roots {
            let hwnd = windows::Win32::Foundation::HWND(h as *mut _);
            let offset = if preset_doc.is_some() {
                (0, 0)
            } else {
                relative_offset(hwnd, &root_elem)
            };
            let mut ctx = ProbeCtx {
                walker: &walker,
                probes: probe_points,
                offset,
                fb_h,
                fallback_vp,
                visited: 0,
                doc_nodes: 0,
                scored: &mut scored,
                seen: &mut seen,
            };
            walk_for_probes(&root_elem, 0, preset_doc, &mut ctx);
            total_visited += ctx.visited;
            doc_nodes += ctx.doc_nodes;
            if scored.iter().any(|(s, _, _, d, is_d)| *s >= 100 && d.is_some() && *is_d) {
                break;
            }
        }

        if scored.is_empty() {
            crate::core::log::log(&format!(
                "uia pin bind none: probes={} hit_rej={rej_hit} visited={total_visited} docs={doc_nodes} err={last_err}",
                probe_points.len()
            ));
            return None;
        }
        // 只保留来自 Document / 可滚动容器的锚点（否则回退 strip，防止绑到静止窗口控件）
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        let scroll_only: Vec<_> = scored
            .into_iter()
            .filter(|(_, _, _, d, _)| d.is_some())
            .collect();
        if scroll_only.is_empty() {
            crate::core::log::log(&format!(
                "uia pin bind none: no scrollable/doc ancestor (visited={total_visited} docs={doc_nodes})"
            ));
            return None;
        }
        let mut iter = scroll_only.into_iter();
        let (_, first_anchor, doc_vp, doc_elem, doc_is_doc) = iter.next()?;
        let (init_doc_id, init_doc_is_url) = match doc_elem.as_ref() {
            Some(d) => read_doc_id(d, doc_is_doc),
            None => (String::new(), false),
        };
        let mut anchors = vec![first_anchor];
        for (_, a, a_vp, _, _) in iter {
            if anchors.len() >= 5 {
                break;
            }
            if (a_vp.top - doc_vp.top).abs() <= 4 && (a_vp.bottom - doc_vp.bottom).abs() <= 4 {
                anchors.push(a);
            }
        }
        Some(ScrollAnchor {
            anchors,
            doc_elem,
            init_doc_id,
            init_doc_is_url,
            last_dy: 0,
            doc_vp,
        })
    }
}

impl ScrollAnchor {
    pub fn anchor_count(&self) -> usize {
        self.anchors.len()
    }

    pub fn poll(&mut self, check_meta: bool) -> AnchorStatus {
        unsafe {
            if check_meta && !self.init_doc_id.is_empty() {
                if let Some(ref doc) = self.doc_elem {
                    let (cur_id, _) = read_doc_id(doc, self.init_doc_is_url);
                    if cur_id.is_empty() || cur_id != self.init_doc_id {
                        return AnchorStatus::Gone;
                    }
                }
            }
            let mut valid_dys: Vec<i32> = Vec::with_capacity(self.anchors.len());
            let mut clipped_offscreen = 0usize;
            let mut dead = 0usize;
            for a in &self.anchors {
                let Ok(rc) = a.elem.CurrentBoundingRectangle() else {
                    dead += 1;
                    continue;
                };
                let w = rc.right - rc.left;
                let rect_h = rc.bottom - rc.top;
                if w > 0
                    && rect_h > 0
                    && (w - a.init_w).abs() <= 16
                    && (rect_h - a.init_h).abs() <= 16
                {
                    if check_meta && !a.init_name.is_empty() {
                        if let Ok(b) = a.elem.CurrentName() {
                            let cur: String = b.to_string().trim().chars().take(40).collect();
                            if cur != a.init_name {
                                return AnchorStatus::Gone;
                            }
                        } else {
                            return AnchorStatus::Gone;
                        }
                    }
                    valid_dys.push(rc.top - a.init_top);
                } else {
                    let off = a
                        .elem
                        .CurrentIsOffscreen()
                        .map(|b| b.as_bool())
                        .unwrap_or(false);
                    if off {
                        clipped_offscreen += 1;
                    } else {
                        dead += 1;
                    }
                }
            }
            if !valid_dys.is_empty() {
                valid_dys.sort_unstable();
                let dy = valid_dys[valid_dys.len() / 2];
                self.last_dy = dy;
                AnchorStatus::Moved(dy)
            } else if clipped_offscreen > 0 && dead < self.anchors.len() {
                // 所有锚点暂时滑出视口被 Chromium 裁切，且文档 URL 未变：保持当前偏移待滚回
                AnchorStatus::Moved(self.last_dy)
            } else {
                AnchorStatus::Gone
            }
        }
    }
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
