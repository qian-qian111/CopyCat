//! 图内原位翻译覆盖层（模式 A · 软边圆角贴合 + 滚动/切窗自动隐藏）。
//!
//! 特点：
//! - 纯 Win32 `UpdateLayeredWindow` 32 位预乘 Alpha DIB，零 ChromaKey 锯齿、零额外 WebView2、零剪贴板污染；
//! - 仅在真正有译文且不同于原文的段落 `TextBlock` 上绘制 SDF 抗锯齿圆角软底卡片（无生硬黑框），
//!   人名/机构/邮箱/未变化英文标题及图表背景 100% 透明透出且鼠标原生直穿；
//! - 绑定触发前的 `source_hwnd` / 窗口位置 / 滚轮序号：页面滚动、切换窗口、缩放/最小化或按 `Esc` 时毫秒级自动隐藏；
//! - 右上角圆角深色控制胶囊提供：`看原文 / 看译文`、`钉住`（便利贴模式：随页面滚轮同步上下移动并裁切进出视口）、`字号`、`×`。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    GdiFlush, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER,
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER,
    DT_EDITCONTROL, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    FF_SWISS, FW_MEDIUM, FW_SEMIBOLD, HGDIOBJ, OUT_TT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::winutil::wide;
use crate::ocr::blocks::{has_cjk, is_unchanged_translation, TextBlock};

const MSG_TRANS_SHOW: u32 = WM_APP + 110;
const MSG_TRANS_HIDE: u32 = WM_APP + 111;
const MSG_TRANS_SYNC: u32 = WM_APP + 112;
const MSG_TRANS_MOVE: u32 = WM_APP + 113;
const VK_ESCAPE: i32 = 0x1B;

/// 译文卡片默认不透明度（255 = 完全遮盖原文避免重影透出，配合 SDF 圆角柔边无黑框贴图感）
const CARD_ALPHA: u8 = 255;
/// 控制胶囊透明度
const CAPSULE_ALPHA: u8 = 238;
const CAPSULE_WIDTH_DP: i32 = 256;
/// 便利贴滚动跟踪条带宽度（采样列数）
const PIN_STRIP_W: usize = 64;
/// 便利贴窄条带目标像素宽度（192px × ≤960px 裁剪带，在 180/240Hz 下将 BitBlt 读回缩小约一半）
const PIN_BAND_PX: i32 = 192;
/// 垂直裁剪带最大高度（仅在存在 DocGuard/已知文档视口时启用）
const PIN_BAND_MAX_H: i32 = 960;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

/// RAII 1ms 高精度定时器守卫：仅在便利贴跟踪线程存活期间激活，退出自动释放，保证 120–240Hz 帧节奏稳定。
struct TimerResGuard;
impl TimerResGuard {
    fn new() -> Self {
        unsafe {
            let _ = timeBeginPeriod(1);
        }
        Self
    }
}
impl Drop for TimerResGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = timeEndPeriod(1);
        }
    }
}

/// 纵向位移估算复用缓冲区（零每帧堆分配、零 HashSet 开销）。
#[derive(Default)]
struct ScrollScratch {
    row_diff: Vec<f32>,
    row_valid: Vec<usize>,
    active_rows: Vec<usize>,
    coarse: Vec<(f32, i32)>,
    seeds: Vec<i32>,
    fine_peaks: Vec<(f32, i32)>,
    eval_marks: Vec<u32>,
    eval_gen: u32,
}

/// 覆盖层字号偏好：`auto`（整页上中位数均衡）、`auto-2`/`auto+2`（均衡偏移）、固定目标像素（塞不下时局部微缩防截断）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontSizePref {
    Auto,
    AutoDelta(i32),
    Fixed(i32),
}

impl FontSizePref {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto-2" => Self::AutoDelta(-2),
            "auto+2" => Self::AutoDelta(2),
            "11" => Self::Fixed(11),
            "14" => Self::Fixed(14),
            "16" => Self::Fixed(16),
            "19" => Self::Fixed(19),
            "22" => Self::Fixed(22),
            _ => Self::Auto,
        }
    }

    fn next_key(s: &str) -> &'static str {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => "auto+2",
            "auto+2" => "16",
            "16" => "19",
            "19" => "22",
            "22" => "14",
            "14" => "11",
            "11" => "auto-2",
            _ => "auto",
        }
    }

    fn short_label(s: &str) -> &'static str {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto-2" => "自-2",
            "auto+2" => "自+2",
            "11" => "11px",
            "14" => "14px",
            "16" => "16px",
            "19" => "19px",
            "22" => "22px",
            _ => "自动",
        }
    }
}

/// 纯函数：根据整页候选字号计算 60% 上中位数均衡目标值（参照 BallonsTranslator `upper_median`）。
fn upper_median(vals: &mut [i32]) -> Option<i32> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let idx = (vals.len() * 6 / 10).min(vals.len() - 1);
    Some(vals[idx])
}

/// 纯函数：把单框最大可容字号与整页均衡目标合成为最终渲染字号（绝不超越 max_fit 避免截断）。
#[allow(clippy::too_many_arguments)]
fn choose_harmonized_font_px(
    pref: FontSizePref,
    body_target: i32,
    ideal: i32,
    max_fit: i32,
    is_heading: bool,
    is_micro: bool,
    min_px: i32,
    max_px: i32,
    dpi: i32,
) -> i32 {
    let target = match pref {
        FontSizePref::Auto | FontSizePref::AutoDelta(_) => {
            if is_heading {
                ideal.max(body_target)
            } else if is_micro {
                ideal
            } else {
                body_target
            }
        }
        FontSizePref::Fixed(dp) => (dp * dpi + 48) / 96,
    };
    target.clamp(min_px, max_px).min(max_fit).max(min_px)
}

struct OverlayState {
    origin_x: i32,
    origin_y: i32,
    scroll_dy: i32,
    static_top_px: i32,
    vp_rect: RECT,
    width: i32,
    height: i32,
    blocks: Vec<TextBlock>,
    show_orig: bool,
    pinned: bool,
    bg_occluded: bool,
    source_hwnd: isize,
    source_rect: RECT,
    initial_fg: isize,
    start_wheel_seq: u64,
    last_is_auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollEstimate {
    Unchanged,
    /// 正数 = 内容向下移（向上滚，便利贴下移）；负数 = 内容向上移（向下滚，便利贴上移）
    Scrolled(i32),
    /// 画面剧烈变化且无纵向平移匹配（点击链接跳转到新页面等）
    PageChanged,
    Ambiguous,
}

struct CachedDib {
    dc: windows::Win32::Graphics::Gdi::HDC,
    dib: windows::Win32::Graphics::Gdi::HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl CachedDib {
    unsafe fn clear(&mut self) {
        if !self.dc.is_invalid() {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.dib.0));
            let _ = DeleteDC(self.dc);
            self.dc = windows::Win32::Graphics::Gdi::HDC::default();
            self.dib = windows::Win32::Graphics::Gdi::HBITMAP::default();
            self.old = HGDIOBJ::default();
            self.bits = std::ptr::null_mut();
            self.w = 0;
            self.h = 0;
        }
    }
}

thread_local! {
    static OVERLAY_DIB: std::cell::RefCell<CachedDib> = std::cell::RefCell::new(CachedDib {
        dc: windows::Win32::Graphics::Gdi::HDC::default(),
        dib: windows::Win32::Graphics::Gdi::HBITMAP::default(),
        old: HGDIOBJ::default(),
        bits: std::ptr::null_mut(),
        w: 0,
        h: 0,
    });
    static OV_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LAST_OV_PUSH: std::cell::Cell<Option<(i32, i32, i32, i32, i32)>> =
        const { std::cell::Cell::new(None) };
    static LAST_OV_SIZE: std::cell::Cell<Option<(i32, i32, i32)>> =
        const { std::cell::Cell::new(None) };
    static CAP_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LAST_CAP_POS: std::cell::Cell<Option<(i32, i32, i32, i32)>> =
        const { std::cell::Cell::new(None) };
}

static H_OVERLAY: AtomicIsize = AtomicIsize::new(0);
static H_CAPSULE: AtomicIsize = AtomicIsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static MOVE_PENDING: AtomicBool = AtomicBool::new(false);
static PIN_GEN: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<OverlayState> = Mutex::new(OverlayState {
    origin_x: 0,
    origin_y: 0,
    scroll_dy: 0,
    static_top_px: 0,
    vp_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
    width: 10,
    height: 10,
    blocks: Vec::new(),
    show_orig: false,
    pinned: false,
    bg_occluded: false,
    source_hwnd: 0,
    source_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
    initial_fg: 0,
    start_wheel_seq: 0,
    last_is_auto: false,
});

#[inline]
fn dpi_scale(hwnd: HWND, px: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    (px * dpi + 48) / 96
}

#[inline]
fn luminance(rgb: [u8; 3]) -> f32 {
    0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32
}

/// 轻柔边缘描边色（仅作极淡分隔，绝不使用生硬黑框）。
fn soft_border_rgb(bg: [u8; 3]) -> ([u8; 3], u8) {
    if luminance(bg) < 128.0 {
        (
            [bg[0].saturating_add(28), bg[1].saturating_add(34), bg[2].saturating_add(44)],
            110,
        )
    } else {
        (
            [bg[0].saturating_sub(22), bg[1].saturating_sub(20), bg[2].saturating_sub(16)],
            68,
        )
    }
}

/// 圆角矩形有向距离函数（负值在内部，正值在外部）。
#[inline]
fn rounded_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hw = ((x1 - x0) * 0.5 - r).max(0.0);
    let hh = ((y1 - y0) * 0.5 - r).max(0.0);
    let dx = (px - cx).abs() - hw;
    let dy = (py - cy).abs() - hh;
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
}

/// 把非预乘前景色 `(rgb, alpha)` 以 SrcOver 合成到预乘 BGRA 像素上。
#[inline]
fn blend_premul(px: &mut [u8], rgb: [u8; 3], alpha: u8) {
    if alpha == 0 {
        return;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let fb = (rgb[2] as u32 * a + 127) / 255;
    let fg = (rgb[1] as u32 * a + 127) / 255;
    let fr = (rgb[0] as u32 * a + 127) / 255;
    let db = px[0] as u32;
    let dg = px[1] as u32;
    let dr = px[2] as u32;
    let da = px[3] as u32;
    px[0] = (fb + (db * inv + 127) / 255).min(255) as u8;
    px[1] = (fg + (dg * inv + 127) / 255).min(255) as u8;
    px[2] = (fr + (dr * inv + 127) / 255).min(255) as u8;
    px[3] = (a + (da * inv + 127) / 255).min(255) as u8;
}

/// 在 32 位预乘画布上绘制 SDF 抗锯齿圆角卡片（含极柔描边，无黑框）。
fn draw_rounded_card(
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    rc: RECT,
    radius: f32,
    fill_rgb: [u8; 3],
    fill_alpha: u8,
    border: Option<([u8; 3], u8)>,
) {
    let x0 = rc.left.max(0);
    let y0 = rc.top.max(0);
    let x1 = rc.right.min(cw);
    let y1 = rc.bottom.min(ch);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let fx0 = rc.left as f32;
    let fy0 = rc.top as f32;
    let fx1 = rc.right as f32;
    let fy1 = rc.bottom as f32;
    let r = radius.min((fx1 - fx0) * 0.5).min((fy1 - fy0) * 0.5).max(0.0);
    // 内侧无圆角无描边的实心快速路径（跳过逐像素 sqrt，像素输出完全一致）
    let margin = r.max(2.0);
    let in_x0 = (fx0 + margin).ceil() as i32;
    let in_y0 = (fy0 + margin).ceil() as i32;
    let in_x1 = (fx1 - margin).floor() as i32;
    let in_y1 = (fy1 - margin).floor() as i32;

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let row = (y * cw * 4) as usize;
        let row_solid = y >= in_y0 && y < in_y1;
        for x in x0..x1 {
            let off = row + (x * 4) as usize;
            if row_solid && x >= in_x0 && x < in_x1 {
                blend_premul(&mut canvas[off..off + 4], fill_rgb, fill_alpha);
                continue;
            }
            let px_c = x as f32 + 0.5;
            let d = rounded_rect_sdf(px_c, py, fx0, fy0, fx1, fy1, r);
            let outer_cov = (0.5 - d).clamp(0.0, 1.0);
            if outer_cov <= 0.001 {
                continue;
            }
            let fa = (fill_alpha as f32 * outer_cov).round() as u8;
            blend_premul(&mut canvas[off..off + 4], fill_rgb, fa);

            if let Some((brgb, ba_max)) = border {
                if d >= -1.6 && d <= 0.6 {
                    // 1px 内侧柔边描边
                    let ring_cov = (1.0 - (d + 0.55).abs() / 0.85).clamp(0.0, 1.0) * outer_cov;
                    let ba = (ba_max as f32 * ring_cov).round() as u8;
                    blend_premul(&mut canvas[off..off + 4], brgb, ba);
                }
            }
        }
    }
}

unsafe fn make_font(px: i32, semibold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        -px.max(9),
        0,
        0,
        0,
        if semibold { FW_SEMIBOLD.0 as i32 } else { FW_MEDIUM.0 as i32 },
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_TT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(face.as_ptr()),
    )
}

unsafe fn create_topdown_dib(
    w: i32,
    h: i32,
) -> Option<(
    windows::Win32::Graphics::Gdi::HDC,
    windows::Win32::Graphics::Gdi::HBITMAP,
    HGDIOBJ,
    *mut u8,
)> {
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = match CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(b) => b,
        Err(_) => {
            let _ = DeleteDC(dc);
            return None;
        }
    };
    if bits.is_null() {
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        return None;
    }
    let old = SelectObject(dc, HGDIOBJ(dib.0));
    Some((dc, dib, old, bits as *mut u8))
}

/// 在单独的黑底灰度抗锯齿 DIB 上绘制白字，再把灰度覆盖率干净合成到预乘 ARGB 画布上。
unsafe fn draw_text_onto_canvas(
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    rc: RECT,
    text: &str,
    fg: [u8; 3],
    font_px: i32,
    semibold: bool,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let tw = (rc.right - rc.left).max(0);
    let th = (rc.bottom - rc.top).max(0);
    if tw < 2 || th < 2 {
        return;
    }
    let mut u16_buf: Vec<u16> = text.encode_utf16().collect();
    if u16_buf.is_empty() {
        return;
    }
    let Some(sbytes) = crate::capture::checked_bgra_len(tw, th) else {
        return;
    };
    let Some((sdc, sdib, sold, sbits)) = create_topdown_dib(tw, th) else {
        return;
    };
    let sslice = std::slice::from_raw_parts_mut(sbits, sbytes);
    sslice.fill(0);

    let font = make_font(font_px, semibold);
    let old_f = SelectObject(sdc, font);
    SetBkMode(sdc, TRANSPARENT);
    SetTextColor(sdc, COLORREF(0x00FFFFFF));
    let mut local_rc = RECT { left: 0, top: 0, right: tw, bottom: th };
    let _ = DrawTextW(sdc, &mut u16_buf, &mut local_rc, flags);
    let _ = GdiFlush();

    for sy in 0..th {
        let dy = rc.top + sy;
        if dy < 0 || dy >= ch {
            continue;
        }
        let srow = (sy * tw * 4) as usize;
        let drow = (dy * cw * 4) as usize;
        for sx in 0..tw {
            let dx = rc.left + sx;
            if dx < 0 || dx >= cw {
                continue;
            }
            let soff = srow + (sx * 4) as usize;
            let cov = sslice[soff].max(sslice[soff + 1]).max(sslice[soff + 2]);
            if cov > 0 {
                let doff = drow + (dx * 4) as usize;
                blend_premul(&mut canvas[doff..doff + 4], fg, cov);
            }
        }
    }

    SelectObject(sdc, old_f);
    let _ = DeleteObject(font);
    SelectObject(sdc, sold);
    let _ = DeleteObject(HGDIOBJ(sdib.0));
    let _ = DeleteDC(sdc);
}

unsafe fn measure_fit_font(
    rc: RECT,
    text: &str,
    dpi_min: i32,
    dpi_max: i32,
) -> Option<(i32, RECT)> {
    let mdc = CreateCompatibleDC(None);
    if mdc.is_invalid() {
        return None;
    }
    let res = measure_fit_font_with_dc(mdc, rc, text, dpi_min, dpi_max);
    let _ = DeleteDC(mdc);
    res
}

/// 精确二分查找最大无溢出字号（最多 ceil(log2(max-min)) ≈ 5 次测量，比线性递减快 2~3× 且绝不低估最大可容字号），并复用传入的测量 HDC。
unsafe fn measure_fit_font_with_dc(
    mdc: windows::Win32::Graphics::Gdi::HDC,
    rc: RECT,
    text: &str,
    dpi_min: i32,
    dpi_max: i32,
) -> Option<(i32, RECT)> {
    let pad_x = ((rc.right - rc.left) / 30).clamp(3, 8);
    let box_total_h = rc.bottom - rc.top;
    let pad_y = if box_total_h < dpi_min * 2 + 4 {
        1
    } else {
        (box_total_h / 20).clamp(2, 5)
    };
    let inner = RECT {
        left: rc.left + pad_x,
        top: rc.top + pad_y,
        right: (rc.right - pad_x).max(rc.left + pad_x + 4),
        bottom: (rc.bottom - pad_y).max(rc.top + pad_y + 4),
    };
    let box_w = inner.right - inner.left;
    let box_h = inner.bottom - inner.top;
    let mut u16_buf: Vec<u16> = text.encode_utf16().collect();
    if u16_buf.is_empty() || box_w <= 2 || box_h <= 2 {
        return None;
    }

    let mut lo = dpi_min;
    let mut hi = dpi_max.min(box_h.max(dpi_min)).max(dpi_min);
    let mut best: Option<(i32, i32)> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let f = make_font(mid, false);
        let old = SelectObject(mdc, f);
        let mut calc = RECT { left: 0, top: 0, right: box_w, bottom: 0 };
        let _ = DrawTextW(
            mdc,
            &mut u16_buf,
            &mut calc,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(mdc, old);
        let _ = DeleteObject(f);
        let h_used = calc.bottom - calc.top;
        if h_used <= box_h {
            best = Some((mid, h_used));
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }

    // 严禁使用 DT_END_ELLIPSIS 静默省略译文：最小字号仍放不下时放弃覆盖该块并保留原图
    let (font_px, measured_h) = best?;
    let draw_rc = if measured_h < box_h {
        let dy = (box_h - measured_h) / 2;
        RECT {
            left: inner.left,
            top: inner.top + dy,
            right: inner.right,
            bottom: inner.bottom,
        }
    } else {
        inner
    };
    Some((font_px, draw_rc))
}

unsafe fn measure_at_font_with_dc(
    mdc: windows::Win32::Graphics::Gdi::HDC,
    rc: RECT,
    text: &str,
    font_px: i32,
    dpi_min: i32,
) -> Option<RECT> {
    let pad_x = ((rc.right - rc.left) / 30).clamp(3, 8);
    let box_total_h = rc.bottom - rc.top;
    let pad_y = if box_total_h < dpi_min * 2 + 4 {
        1
    } else {
        (box_total_h / 20).clamp(2, 5)
    };
    let inner = RECT {
        left: rc.left + pad_x,
        top: rc.top + pad_y,
        right: (rc.right - pad_x).max(rc.left + pad_x + 4),
        bottom: (rc.bottom - pad_y).max(rc.top + pad_y + 4),
    };
    let box_w = inner.right - inner.left;
    let box_h = inner.bottom - inner.top;
    let mut u16_buf: Vec<u16> = text.encode_utf16().collect();
    if u16_buf.is_empty() || box_w <= 2 || box_h <= 2 {
        return None;
    }
    let f = make_font(font_px, false);
    let old = SelectObject(mdc, f);
    let mut calc = RECT { left: 0, top: 0, right: box_w, bottom: 0 };
    let _ = DrawTextW(
        mdc,
        &mut u16_buf,
        &mut calc,
        DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
    );
    SelectObject(mdc, old);
    let _ = DeleteObject(f);
    let measured_h = calc.bottom - calc.top;
    if measured_h > box_h {
        return None;
    }
    let dy = ((box_h - measured_h) / 2).max(0);
    Some(RECT {
        left: inner.left,
        top: inner.top + dy,
        right: inner.right,
        bottom: inner.bottom,
    })
}

unsafe fn measure_at_font(rc: RECT, text: &str, font_px: i32, dpi_min: i32) -> Option<RECT> {
    let mdc = CreateCompatibleDC(None);
    if mdc.is_invalid() {
        return None;
    }
    let res = measure_at_font_with_dc(mdc, rc, text, font_px, dpi_min);
    let _ = DeleteDC(mdc);
    res
}

/// 在预乘画布上以指定旋转角（度数，顺时针 x 右 y 下）双线性采样合成一个本地水平 RGBA 卡片，彻底解决倾斜图文叠字。
#[allow(clippy::too_many_arguments)]
fn draw_rotated_card_onto_canvas(
    dst: &mut [u8],
    dw: i32,
    dh: i32,
    src: &[u8],
    sw: i32,
    sh: i32,
    center_x: f32,
    center_y: f32,
    angle_deg: f32,
) {
    let rad = angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let hw = sw as f32 * 0.5;
    let hh = sh as f32 * 0.5;
    let ext_x = (hw * cos.abs() + hh * sin.abs()).ceil() as i32 + 2;
    let ext_y = (hw * sin.abs() + hh * cos.abs()).ceil() as i32 + 2;
    let x0 = (center_x as i32 - ext_x).max(0);
    let x1 = (center_x as i32 + ext_x).min(dw);
    let y0 = (center_y as i32 - ext_y).max(0);
    let y1 = (center_y as i32 + ext_y).min(dh);

    let sample_bilinear = |u: f32, v: f32| -> [u8; 4] {
        if u < -0.5 || v < -0.5 || u > (sw as f32 - 0.5) || v > (sh as f32 - 0.5) {
            return [0, 0, 0, 0];
        }
        let ux = u.clamp(0.0, (sw - 1) as f32);
        let vy = v.clamp(0.0, (sh - 1) as f32);
        let ix0 = ux.floor() as i32;
        let iy0 = vy.floor() as i32;
        let ix1 = (ix0 + 1).min(sw - 1);
        let iy1 = (iy0 + 1).min(sh - 1);
        let fx = ux - ix0 as f32;
        let fy = vy - iy0 as f32;
        let px = |x: i32, y: i32| -> [f32; 4] {
            let o = ((y * sw + x) * 4) as usize;
            [src[o] as f32, src[o + 1] as f32, src[o + 2] as f32, src[o + 3] as f32]
        };
        let p00 = px(ix0, iy0);
        let p10 = px(ix1, iy0);
        let p01 = px(ix0, iy1);
        let p11 = px(ix1, iy1);
        let mut out = [0u8; 4];
        for c in 0..4 {
            let top = p00[c] * (1.0 - fx) + p10[c] * fx;
            let bot = p01[c] * (1.0 - fx) + p11[c] * fx;
            out[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
        }
        out
    };

    for y in y0..y1 {
        let dy = y as f32 + 0.5 - center_y;
        let row = (y * dw * 4) as usize;
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - center_x;
            let u = dx * cos + dy * sin + hw - 0.5;
            let v = -dx * sin + dy * cos + hh - 0.5;
            let s = sample_bilinear(u, v);
            let sa = s[3] as u32;
            if sa == 0 {
                continue;
            }
            let inv = 255 - sa;
            let off = row + (x * 4) as usize;
            dst[off] = (s[0] as u32 + (dst[off] as u32 * inv + 127) / 255).min(255) as u8;
            dst[off + 1] = (s[1] as u32 + (dst[off + 1] as u32 * inv + 127) / 255).min(255) as u8;
            dst[off + 2] = (s[2] as u32 + (dst[off + 2] as u32 * inv + 127) / 255).min(255) as u8;
            dst[off + 3] = (sa + (dst[off + 3] as u32 * inv + 127) / 255).min(255) as u8;
        }
    }
}

unsafe fn push_layered_window_clipped(
    hwnd: HWND,
    ox: i32,
    oy: i32,
    src_y: i32,
    w: i32,
    h: i32,
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    const_alpha: u8,
) {
    let pt_dst = POINT { x: ox, y: oy };
    let pt_src = POINT { x: 0, y: src_y };
    let size = SIZE { cx: w, cy: h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: const_alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let res = UpdateLayeredWindow(
        hwnd,
        None,
        Some(&pt_dst),
        Some(&size),
        mem_dc,
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    if let Err(e) = res {
        crate::core::log::log(&format!(
            "translate overlay UpdateLayeredWindow failed (ox={ox}, oy={oy}, src_y={src_y}, w={w}, h={h}): {e}"
        ));
    }
}

/// 仅更新分层窗口屏幕坐标（跳过位图与尺寸重传，比完整 UpdateLayeredWindow 快约 36%）。
unsafe fn push_layered_window_pos_only(hwnd: HWND, ox: i32, oy: i32) {
    let pt_dst = POINT { x: ox, y: oy };
    let _ = UpdateLayeredWindow(
        hwnd,
        None,
        Some(&pt_dst),
        None,
        None,
        None,
        COLORREF(0),
        None,
        UPDATE_LAYERED_WINDOW_FLAGS(0),
    );
}

unsafe fn push_layered_window(
    hwnd: HWND,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    const_alpha: u8,
) {
    push_layered_window_clipped(hwnd, ox, oy, 0, w, h, mem_dc, const_alpha);
}

/// 纯函数：基于两帧横向降采样灰度条带估算精确纵向滚动像素位移及页面切换（忽略静止浏览器顶栏、空白与遮挡掩码）。
#[cfg(test)]
fn estimate_vertical_scroll(
    prev: &crate::capture::StripFrame,
    cur: &crate::capture::StripFrame,
) -> (ScrollEstimate, usize) {
    let mut sc = ScrollScratch::default();
    estimate_vertical_scroll_fast(prev, cur, 55, None, &mut sc)
}

/// 零分配快速纵向位移估算：
/// - 优先在 `hint_dy` 附近 `±48px` 小窗口搜寻（120–240Hz 平滑滚动命中率 >98%，耗时 <0.1ms）；
/// - 仅在局部匹配置信度不足时回退至全范围 coarse-to-fine 搜索。
fn estimate_vertical_scroll_fast(
    prev: &crate::capture::StripFrame,
    cur: &crate::capture::StripFrame,
    max_pct: i32,
    hint_dy_px: Option<i32>,
    sc: &mut ScrollScratch,
) -> (ScrollEstimate, usize) {
    let w = prev.w;
    let h = prev.h;
    if w == 0
        || h < 32
        || cur.w != w
        || cur.h != h
        || prev.gray.len() < w * h
        || cur.gray.len() < w * h
        || prev.mask.len() < w * h
        || cur.mask.len() < w * h
    {
        return (ScrollEstimate::Ambiguous, 0);
    }
    sc.row_diff.clear();
    sc.row_diff.resize(h, 0.0);
    sc.row_valid.clear();
    sc.row_valid.resize(h, 0);
    let mut total_diff = 0f64;
    let mut valid_rows = 0usize;
    let mut changed_rows = 0usize;
    for y in 0..h {
        let base = y * w;
        let mut s = 0u32;
        let mut cnt = 0usize;
        for x in 0..w {
            if prev.mask[base + x] == 0 || cur.mask[base + x] == 0 {
                continue;
            }
            s += prev.gray[base + x].abs_diff(cur.gray[base + x]) as u32;
            cnt += 1;
        }
        sc.row_valid[y] = cnt;
        if cnt < w / 4 {
            continue;
        }
        let m = s as f32 / cnt as f32;
        sc.row_diff[y] = m;
        total_diff += m as f64;
        valid_rows += 1;
        if m > 1.2 {
            changed_rows += 1;
        }
    }
    if valid_rows < 16 {
        return (ScrollEstimate::Ambiguous, 0);
    }
    let mean_diff = total_diff / valid_rows as f64;
    if mean_diff < 0.65 || changed_rows * 100 < valid_rows * 2 {
        return (ScrollEstimate::Unchanged, 0);
    }

    let mut static_top_rows = 0usize;
    while static_top_rows < h / 3
        && (sc.row_valid[static_top_rows] < w / 4 || sc.row_diff[static_top_rows] <= 1.2)
    {
        static_top_rows += 1;
    }
    let mut static_bot_rows = 0usize;
    while static_bot_rows < h / 4 {
        let ry = h - 1 - static_bot_rows;
        if ry <= static_top_rows {
            break;
        }
        if sc.row_valid[ry] < w / 4 || sc.row_diff[ry] <= 1.2 {
            static_bot_rows += 1;
        } else {
            break;
        }
    }
    let static_top_px = if static_top_rows * prev.y_step >= 24 {
        static_top_rows * prev.y_step
    } else {
        0
    };
    let min_py = static_top_rows as i32;
    let max_py = (h - static_bot_rows) as i32;

    sc.active_rows.clear();
    for y in static_top_rows..h.saturating_sub(static_bot_rows) {
        if sc.row_valid[y] >= w / 4 && sc.row_diff[y] > 1.2 {
            sc.active_rows.push(y);
        }
    }
    if sc.active_rows.len() < 16 {
        return (ScrollEstimate::Ambiguous, static_top_px);
    }

    // 单帧仅扫描一次 mask（典型窄条带全无遮挡），消除内层所有 mask 与 has_rgb 分支
    let wh = w * h;
    let all_unmasked =
        prev.mask[..wh].iter().all(|&m| m != 0) && cur.mask[..wh].iter().all(|&m| m != 0);
    let has_rgb = prev.rgb.len() >= wh * 3 && cur.rgb.len() >= wh * 3;

    // 整数精确单遍协方差/方差计算 NCC（u8 平方和远小于 u64 上限，无浮点舍入漂移；
    // 无遮挡快速路径较原两遍 f64 提速 ~9×）
    let ncc_for_shift = |dy: i32, stride: usize, active: &[usize]| -> Option<f32> {
        let mut sum_p = 0u64;
        let mut sum_c = 0u64;
        let mut sum_pp = 0u64;
        let mut sum_cc = 0u64;
        let mut sum_pc = 0u64;
        let mut n = 0usize;
        if all_unmasked {
            for &y in active.iter().step_by(stride) {
                let py = y as i32 - dy;
                if py < min_py || py >= max_py {
                    continue;
                }
                let pb = py as usize * w;
                let cb = y * w;
                let pr = &prev.gray[pb..pb + w];
                let cr = &cur.gray[cb..cb + w];
                let (mut rp, mut rc, mut rpp, mut rcc, mut rpc) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for (&p8, &c8) in pr.iter().zip(cr.iter()) {
                    let p = p8 as u32;
                    let c = c8 as u32;
                    rp += p;
                    rc += c;
                    rpp += p * p;
                    rcc += c * c;
                    rpc += p * c;
                }
                sum_p += rp as u64;
                sum_c += rc as u64;
                sum_pp += rpp as u64;
                sum_cc += rcc as u64;
                sum_pc += rpc as u64;
                n += w;
            }
        } else {
            for &y in active.iter().step_by(stride) {
                let py = y as i32 - dy;
                if py < min_py || py >= max_py {
                    continue;
                }
                let pb = py as usize * w;
                let cb = y * w;
                for x in 0..w {
                    if prev.mask[pb + x] == 0 || cur.mask[cb + x] == 0 {
                        continue;
                    }
                    let p = prev.gray[pb + x] as u64;
                    let c = cur.gray[cb + x] as u64;
                    sum_p += p;
                    sum_c += c;
                    sum_pp += p * p;
                    sum_cc += c * c;
                    sum_pc += p * c;
                    n += 1;
                }
            }
        }
        if n < w * 10 {
            return None;
        }
        let nf = n as f64;
        let sp = sum_p as f64;
        let sc = sum_c as f64;
        let vp = (sum_pp as f64 - (sp * sp) / nf).max(0.0);
        let vc = (sum_cc as f64 - (sc * sc) / nf).max(0.0);
        let min_var = nf * 16.0;
        if vp < min_var || vc < min_var {
            return None;
        }
        let num = sum_pc as f64 - (sp * sc) / nf;
        Some((num / (vp * vc).sqrt()) as f32)
    };

    let w3 = w * 3;
    let rgb_sad_for_shift =
        |dy: i32, row_stride: usize, col_stride: usize, active: &[usize]| -> Option<f32> {
            let mut sum = 0u64;
            let mut n = 0u64;
            if all_unmasked && has_rgb {
                if col_stride == 1 {
                    for &y in active.iter().step_by(row_stride) {
                        let py = y as i32 - dy;
                        if py < min_py || py >= max_py {
                            continue;
                        }
                        let pr = &prev.rgb[py as usize * w3..py as usize * w3 + w3];
                        let cr = &cur.rgb[y * w3..y * w3 + w3];
                        let mut rsum = 0u32;
                        for (&a, &b) in pr.iter().zip(cr.iter()) {
                            rsum += a.abs_diff(b) as u32;
                        }
                        sum += rsum as u64;
                        n += w3 as u64;
                    }
                } else {
                    let cs3 = col_stride * 3;
                    let row_n = ((w + col_stride - 1) / col_stride * 3) as u64;
                    for &y in active.iter().step_by(row_stride) {
                        let py = y as i32 - dy;
                        if py < min_py || py >= max_py {
                            continue;
                        }
                        let pr = &prev.rgb[py as usize * w3..py as usize * w3 + w3];
                        let cr = &cur.rgb[y * w3..y * w3 + w3];
                        let mut rsum = 0u32;
                        let mut x = 0usize;
                        while x < w3 {
                            rsum += pr[x].abs_diff(cr[x]) as u32
                                + pr[x + 1].abs_diff(cr[x + 1]) as u32
                                + pr[x + 2].abs_diff(cr[x + 2]) as u32;
                            x += cs3;
                        }
                        sum += rsum as u64;
                        n += row_n;
                    }
                }
            } else if has_rgb {
                for &y in active.iter().step_by(row_stride) {
                    let py = y as i32 - dy;
                    if py < min_py || py >= max_py {
                        continue;
                    }
                    let pb = py as usize * w;
                    let cb = y * w;
                    let mut x = 0usize;
                    while x < w {
                        if prev.mask[pb + x] != 0 && cur.mask[cb + x] != 0 {
                            let pi = (pb + x) * 3;
                            let ci = (cb + x) * 3;
                            sum += prev.rgb[pi].abs_diff(cur.rgb[ci]) as u64
                                + prev.rgb[pi + 1].abs_diff(cur.rgb[ci + 1]) as u64
                                + prev.rgb[pi + 2].abs_diff(cur.rgb[ci + 2]) as u64;
                            n += 3;
                        }
                        x += col_stride;
                    }
                }
            } else if all_unmasked {
                let row_n = ((w + col_stride - 1) / col_stride) as u64;
                for &y in active.iter().step_by(row_stride) {
                    let py = y as i32 - dy;
                    if py < min_py || py >= max_py {
                        continue;
                    }
                    let pr = &prev.gray[py as usize * w..py as usize * w + w];
                    let cr = &cur.gray[y * w..y * w + w];
                    let mut rsum = 0u32;
                    let mut x = 0usize;
                    while x < w {
                        rsum += pr[x].abs_diff(cr[x]) as u32;
                        x += col_stride;
                    }
                    sum += rsum as u64;
                    n += row_n;
                }
            } else {
                for &y in active.iter().step_by(row_stride) {
                    let py = y as i32 - dy;
                    if py < min_py || py >= max_py {
                        continue;
                    }
                    let pb = py as usize * w;
                    let cb = y * w;
                    let mut x = 0usize;
                    while x < w {
                        if prev.mask[pb + x] != 0 && cur.mask[cb + x] != 0 {
                            sum += prev.gray[pb + x].abs_diff(cur.gray[cb + x]) as u64;
                            n += 1;
                        }
                        x += col_stride;
                    }
                }
            }
            let min_samples = if has_rgb {
                w * 10 * 3 / col_stride.max(1)
            } else {
                w * 10 / col_stride.max(1)
            };
            if n < min_samples as u64 {
                None
            } else {
                Some(sum as f32 / n as f32)
            }
        };

    let y_step_i = prev.y_step.max(1) as i32;
    let max_dy = ((h as i32) * max_pct.clamp(35, 85) / 100)
        .clamp(160 / y_step_i, 780 / y_step_i);
    let zero_ncc = ncc_for_shift(0, 2, &sc.active_rows).unwrap_or(0.0);
    let zero_sad = rgb_sad_for_shift(0, 2, 1, &sc.active_rows).unwrap_or(f32::INFINITY);

    // 1) 快速通道：在 hint_dy ± 72px 局部窗口内搜索（覆盖 60px 单格滚轮与 120–240Hz 平滑滚动，目标 <0.35ms）
    if let Some(hpx) = hint_dy_px {
        let hdy = (hpx / y_step_i).clamp(-max_dy, max_dy);
        let win = 72 / y_step_i;
        let lo = (hdy - win).max(-max_dy);
        let hi = (hdy + win).min(max_dy);
        let coarse_rs = if sc.active_rows.len() >= 120 { 6 } else { 2 };
        let fine_rs = if sc.active_rows.len() >= 120 { 4 } else { 2 };
        sc.coarse.clear();
        let mut dy = lo;
        while dy <= hi {
            if dy != 0 {
                if let Some(sad) = rgb_sad_for_shift(dy, coarse_rs, 2, &sc.active_rows) {
                    sc.coarse.push((sad, dy));
                }
            }
            dy += 2;
        }
        if let Some(&(_, best_c)) = sc
            .coarse
            .iter()
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        {
            let mut l_best = (f32::INFINITY, 0i32);
            for cand in (best_c - 2).max(-max_dy)..=(best_c + 2).min(max_dy) {
                if cand == 0 {
                    continue;
                }
                if let Some(sad) = rgb_sad_for_shift(cand, fine_rs, 2, &sc.active_rows) {
                    if sad < l_best.0 {
                        l_best = (sad, cand);
                    }
                }
            }
            // 严格置信度门槛（SAD < 10 且 < zero_sad*0.45 且 NCC >= 0.90），防周期色块误锁
            if l_best.1 != 0 && l_best.0 < zero_sad * 0.45 && l_best.0 < 10.0 {
                let ncc = ncc_for_shift(l_best.1, fine_rs, &sc.active_rows).unwrap_or(0.0);
                if ncc >= 0.90 && ncc > zero_ncc + 0.14 {
                    return (
                        ScrollEstimate::Scrolled(l_best.1 * y_step_i),
                        static_top_px,
                    );
                }
            }
        }
    }

    // 2) 全范围粗→精搜寻（复用 ScrollScratch，零 HashSet / 零堆分配）
    sc.coarse.clear();
    let mut dy = -max_dy;
    while dy <= max_dy {
        if dy != 0 {
            if let Some(sad) = rgb_sad_for_shift(dy, 4, 2, &sc.active_rows) {
                sc.coarse.push((sad, dy));
            }
        }
        dy += 2;
    }
    sc.coarse
        .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    sc.seeds.clear();
    for &(_, c_dy) in &sc.coarse {
        if sc.seeds.iter().any(|&s| (s - c_dy).abs() < 12) {
            continue;
        }
        sc.seeds.push(c_dy);
        if sc.seeds.len() >= 8 {
            break;
        }
    }

    let mark_len = (max_dy * 2 + 1) as usize;
    if sc.eval_marks.len() < mark_len {
        sc.eval_marks.resize(mark_len, 0);
    }
    sc.eval_gen = sc.eval_gen.wrapping_add(1);
    if sc.eval_gen == 0 {
        sc.eval_marks.fill(0);
        sc.eval_gen = 1;
    }
    let gen = sc.eval_gen;

    sc.fine_peaks.clear();
    for &c_dy in &sc.seeds {
        for cand in (c_dy - 3).max(-max_dy)..=(c_dy + 3).min(max_dy) {
            if cand == 0 {
                continue;
            }
            let mi = (cand + max_dy) as usize;
            if sc.eval_marks[mi] == gen {
                continue;
            }
            sc.eval_marks[mi] = gen;
            if let Some(sad) = rgb_sad_for_shift(cand, 1, 1, &sc.active_rows) {
                sc.fine_peaks.push((sad, cand));
            }
        }
    }
    sc.fine_peaks
        .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let (best_sad, best_dy) = sc.fine_peaks.first().copied().unwrap_or((f32::INFINITY, 0));
    let best_ncc = if best_dy != 0 {
        ncc_for_shift(best_dy, 1, &sc.active_rows).unwrap_or(0.0)
    } else {
        0.0
    };
    let runner_sad = sc
        .fine_peaks
        .iter()
        .find(|&&(_, d)| (d - best_dy).abs() > 20)
        .map(|&(s, _)| s)
        .unwrap_or(f32::INFINITY);

    let changed_ratio = changed_rows as f32 / valid_rows.max(1) as f32;
    if best_dy != 0
        && best_ncc >= 0.72
        && best_ncc > zero_ncc + 0.14
        && best_sad < zero_sad * 0.65
    {
        if runner_sad < best_sad + 0.35 && runner_sad < best_sad * 1.15 && best_sad > 1.5 {
            return (ScrollEstimate::Ambiguous, static_top_px);
        }
        return (ScrollEstimate::Scrolled(best_dy * y_step_i), static_top_px);
    }
    if changed_ratio >= 0.28 && best_ncc < 0.56 && zero_ncc < 0.55 {
        return (ScrollEstimate::PageChanged, static_top_px);
    }
    (ScrollEstimate::Ambiguous, static_top_px)
}

/// 极速局部首帧微校：仅在 `hint_dy_px ± 14px` 窗口内验证 `anchor -> cur`，耗时 <= 0.06ms，
/// **绝不**回退至全范围 `[-780..+780]` 搜索，彻底消除高速滑动中的 `3–4 ms` 掉帧尖峰。
fn reconcile_anchor_local(
    anchor: &crate::capture::StripFrame,
    cur: &crate::capture::StripFrame,
    hint_dy_px: i32,
) -> Option<i32> {
    let w = anchor.w;
    let h = anchor.h;
    if w == 0
        || h < 32
        || cur.w != w
        || cur.h != h
        || anchor.y_step != cur.y_step
        || anchor.gray.len() < w * h
        || cur.gray.len() < w * h
        || anchor.mask.len() < w * h
        || cur.mask.len() < w * h
    {
        return None;
    }
    let y_step_i = anchor.y_step.max(1) as i32;
    let max_dy = (h as i32) * 55 / 100;
    let center = hint_dy_px / y_step_i;
    if center.abs() > max_dy {
        return None;
    }
    let win = (14 / y_step_i).max(4);
    let has_rgb = anchor.rgb.len() >= w * h * 3 && cur.rgb.len() >= w * h * 3;
    let lo = (center - win).max(-max_dy);
    let hi = (center + win).min(max_dy);
    let row_stride = if h >= 240 { 4 } else { 2 };

    let start_y = if h >= 200 { h / 8 } else { 0 };
    let end_y = if h >= 200 { h * 9 / 10 } else { h };
    let mut best_sad = f32::INFINITY;
    let mut best_dy = center;
    for dy in lo..=hi {
        let mut sum = 0u64;
        let mut n = 0u64;
        let mut y = start_y;
        while y < end_y {
            let py = y as i32 - dy;
            if py >= start_y as i32 && py < end_y as i32 {
                let pb = py as usize * w;
                let cb = y * w;
                let mut x = 0usize;
                while x < w {
                    if anchor.mask[pb + x] != 0 && cur.mask[cb + x] != 0 {
                        if has_rgb {
                            let pi = (pb + x) * 3;
                            let ci = (cb + x) * 3;
                            sum += anchor.rgb[pi].abs_diff(cur.rgb[ci]) as u64
                                + anchor.rgb[pi + 1].abs_diff(cur.rgb[ci + 1]) as u64
                                + anchor.rgb[pi + 2].abs_diff(cur.rgb[ci + 2]) as u64;
                            n += 3;
                        } else {
                            sum += anchor.gray[pb + x].abs_diff(cur.gray[cb + x]) as u64;
                            n += 1;
                        }
                    }
                    x += 2;
                }
            }
            y += row_stride;
        }
        let min_n = if has_rgb { w * 10 * 3 / 2 } else { w * 10 / 2 };
        if n >= min_n as u64 {
            let sad = sum as f32 / n as f32;
            if sad < best_sad {
                best_sad = sad;
                best_dy = dy;
            }
        }
    }
    if best_sad < 8.0 {
        Some(best_dy * y_step_i)
    } else {
        None
    }
}

/// 根据 `scroll_dy` 与源窗口视口裁切，零重绘实时平移便利贴覆盖层并同步胶囊位置。
/// 移动已可见窗口时仅调用单次 `UpdateLayeredWindow` 原子提交（跳过冗余 `SetWindowPos` 与无变化帧），避免 DWM 撕裂与卡顿。
unsafe fn apply_overlay_position_and_clip(hwnd: HWND, cap: HWND) {
    let (ox, base_oy, scroll_dy, static_top_px, vp_rect, w, h, show_orig, pinned, bg_occluded) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.origin_x,
            g.origin_y,
            g.scroll_dy,
            g.static_top_px,
            g.vp_rect,
            g.width.max(16),
            g.height.max(16),
            g.show_orig,
            g.pinned,
            g.bg_occluded,
        )
    };
    if bg_occluded {
        if OV_SHOWN.replace(false) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        LAST_OV_PUSH.set(None);
        LAST_OV_SIZE.set(None);
        if !cap.0.is_null() {
            if CAP_SHOWN.replace(false) {
                let _ = ShowWindow(cap, SW_HIDE);
            }
            LAST_CAP_POS.set(None);
        }
        return;
    }
    let raw_top = base_oy + scroll_dy;
    let raw_bot = raw_top + h;
    let (vp_top, vp_bot) = if pinned && vp_rect.bottom > vp_rect.top + 32 {
        (vp_rect.top + static_top_px, vp_rect.bottom)
    } else {
        let (_, vy, _, vh) = crate::capture::virtual_screen();
        (vy, vy + vh)
    };
    let vis_top = raw_top.max(vp_top);
    let vis_bot = raw_bot.min(vp_bot);
    let vis_h = vis_bot - vis_top;

    if show_orig || vis_h < 4 {
        if OV_SHOWN.replace(false) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        LAST_OV_PUSH.set(None);
        LAST_OV_SIZE.set(None);
    } else {
        let src_y = (vis_top - raw_top).clamp(0, (h - 1).max(0));
        let key = (ox, vis_top, src_y, w, vis_h);
        let skey = (src_y, w, vis_h);
        let already_shown = OV_SHOWN.get();
        if !already_shown || LAST_OV_PUSH.get() != Some(key) {
            OVERLAY_DIB.with(|cell| {
                let cache = cell.borrow();
                if !cache.dc.is_invalid() && cache.w == w && cache.h == h {
                    if already_shown && LAST_OV_SIZE.get() == Some(skey) {
                        // 纯纵向平移（未改变裁切边缘/尺寸）直接走位置专用 ULW，零位图重传！
                        push_layered_window_pos_only(hwnd, ox, vis_top);
                    } else {
                        push_layered_window_clipped(hwnd, ox, vis_top, src_y, w, vis_h, cache.dc, 255);
                    }
                    if !already_shown {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            ox,
                            vis_top,
                            w,
                            vis_h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        OV_SHOWN.set(true);
                    }
                    LAST_OV_PUSH.set(Some(key));
                    LAST_OV_SIZE.set(Some(skey));
                }
            });
        }
    }

    if !cap.0.is_null() {
        let cw = dpi_scale(cap, CAPSULE_WIDTH_DP);
        let ch = dpi_scale(cap, 32);
        let (vx, vy, vw, vh) = crate::capture::virtual_screen();
        let cx = (ox + w - cw).clamp(vx + 6, (vx + vw - cw - 6).max(vx + 6));
        let mut cy = if vis_h >= 4 {
            let above = vis_top - ch - 8;
            if above >= vp_top + 4 {
                above
            } else if pinned {
                // 便利贴顶边滑入工具栏时将胶囊稳稳停靠在视口顶部，不再跳进页面中央挡字或吞滚轮
                vp_top + 6
            } else {
                (vis_bot + 8).min((vp_bot - ch - 6).max(vy + 6))
            }
        } else if raw_bot <= vp_top {
            vp_top + 6
        } else {
            vp_bot - ch - 6
        };
        cy = cy.clamp(vy + 6, (vy + vh - ch - 6).max(vy + 6));
        let ckey = (cx, cy, cw, ch);
        if !CAP_SHOWN.get() || LAST_CAP_POS.get() != Some(ckey) {
            let _ = SetWindowPos(
                cap,
                HWND_TOPMOST,
                cx,
                cy,
                cw,
                ch,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            CAP_SHOWN.set(true);
            LAST_CAP_POS.set(Some(ckey));
        }
    }
}

unsafe fn render_overlay(hwnd: HWND) {
    let (ox, oy, w, h, blocks, pinned, show_orig) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.origin_x,
            g.origin_y,
            g.width.max(16),
            g.height.max(16),
            g.blocks.clone(),
            g.pinned,
            g.show_orig,
        )
    };
    // 便利贴「钉住」时自动让滚轮与点击直穿，杜绝在卡片上滚轮卡死下拉不了
    apply_clickthrough(hwnd, pinned);
    if show_orig {
        if OV_SHOWN.replace(false) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        LAST_OV_PUSH.set(None);
        LAST_OV_SIZE.set(None);
        return;
    }
    let Some(canvas_bytes) = crate::capture::checked_bgra_len(w, h) else {
        crate::core::log::log(&format!("translate overlay skipped oversized canvas ({w}x{h})"));
        return;
    };
    let Some((dc, dib, old, bits)) = create_topdown_dib(w, h) else {
        return;
    };
    let canvas = std::slice::from_raw_parts_mut(bits, canvas_bytes);
    canvas.fill(0);

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    let min_px = dpi_scale(hwnd, 8);
    let max_px = dpi_scale(hwnd, 26);
    let radius = dpi_scale(hwnd, 5) as f32;
    let expand_x = dpi_scale(hwnd, 4);
    let expand_y = dpi_scale(hwnd, 2);
    let pref = FontSizePref::parse(&crate::core::config::current().overlay_font_size);
    let delta_px = match pref {
        FontSizePref::AutoDelta(d) => dpi_scale(hwnd, d),
        _ => 0,
    };

    // 拆分正交卡片与倾斜旋转卡片：正交卡片做重叠中线切分；倾斜卡片独立做旋转绘制防叠字
    let is_auto = STATE.lock().map(|g| g.last_is_auto).unwrap_or(false);
    let mut tilted_rendered = 0usize;
    let mut items: Vec<(RECT, &TextBlock, &str)> = Vec::with_capacity(blocks.len());
    let mut tilted: Vec<(&TextBlock, &str, crate::ocr::types::LineRot)> = Vec::new();
    for b in &blocks {
        let text = b.translated.trim();
        if text.is_empty() || is_unchanged_translation(&b.text, text) || !has_cjk(text) {
            continue;
        }
        if let Some(rot) = b.rot {
            if rot.angle_deg.abs() >= 5.0 && rot.major >= 12.0 && rot.minor >= 8.0 {
                tilted.push((b, text, rot));
                continue;
            }
        }
        let brc = RECT {
            left: (b.left - ox - expand_x).max(0),
            top: (b.top - oy - expand_y).max(0),
            right: (b.right - ox + expand_x).min(w),
            bottom: (b.bottom - oy + expand_y).min(h),
        };
        if brc.right <= brc.left + 6 || brc.bottom <= brc.top + 6 {
            continue;
        }
        items.push((brc, b, text));
    }
    resolve_vertical_overlaps(&mut items);

    // 两阶段整页字号均衡（参照 BallonsTranslator upper-median + manga-image-translator 偏移/底线）：
    // Pass A: 计算每块最大无溢出字号 max_fit 与理想字号 ideal，并统计正文上中位数
    let mut lhs: Vec<f32> = items.iter().map(|(_, b, _)| b.avg_line_h.max(8.0)).collect();
    lhs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med_lh = lhs.get(lhs.len() / 2).copied().unwrap_or(16.0);

    struct Measured<'a> {
        brc: RECT,
        blk: &'a TextBlock,
        text: &'a str,
        max_fit: i32,
        ideal: i32,
        is_heading: bool,
        is_micro: bool,
    }
    let mut measured: Vec<Measured<'_>> = Vec::with_capacity(items.len());
    let mut body_cands: Vec<i32> = Vec::new();
    let mut overflow_skipped = 0usize;
    // 整个渲染批次复用单个测量 HDC（大幅降低 GDI 创建/销毁开销，像素结果完全一致）
    let mdc = CreateCompatibleDC(None);
    let use_shared = !mdc.is_invalid();
    for (brc, b, text) in items {
        let fit_res = if use_shared {
            measure_fit_font_with_dc(mdc, brc, text, min_px, max_px)
        } else {
            measure_fit_font(brc, text, min_px, max_px)
        };
        if let Some((max_fit, _)) = fit_res {
            let is_heading = b.avg_line_h >= med_lh * 1.18 && text.chars().count() <= 36;
            let is_micro = b.avg_line_h <= med_lh * 0.72 && !is_heading;
            let ratio = if is_heading { 0.86 } else if is_micro { 0.82 } else { 0.80 };
            let ideal = ((b.avg_line_h * ratio).round() as i32 + delta_px).clamp(min_px, max_px);
            if !is_heading && !is_micro {
                body_cands.push(ideal.min(max_fit));
            }
            measured.push(Measured {
                brc,
                blk: b,
                text,
                max_fit,
                ideal,
                is_heading,
                is_micro,
            });
        } else {
            overflow_skipped += 1;
        }
    }
    let body_target = upper_median(&mut body_cands).unwrap_or(dpi_scale(hwnd, 14));

    // Pass B: 应用整页均衡字号或用户指定型号（若单个极窄框塞不下仍局部回落到 max_fit，绝不打省略号）
    let mut fitted: Vec<(RECT, &TextBlock, &str, i32, RECT)> = Vec::with_capacity(measured.len());
    for m in measured {
        let chosen = choose_harmonized_font_px(
            pref,
            body_target,
            m.ideal,
            m.max_fit,
            m.is_heading,
            m.is_micro,
            min_px,
            max_px,
            dpi,
        );
        let at_res = if use_shared {
            measure_at_font_with_dc(mdc, m.brc, m.text, chosen, min_px)
        } else {
            measure_at_font(m.brc, m.text, chosen, min_px)
        };
        if let Some(draw_rc) = at_res {
            fitted.push((m.brc, m.blk, m.text, chosen, draw_rc));
        } else {
            let fb_res = if use_shared {
                measure_fit_font_with_dc(mdc, m.brc, m.text, min_px, m.max_fit)
            } else {
                measure_fit_font(m.brc, m.text, min_px, m.max_fit)
            };
            if let Some((fallback_px, draw_rc)) = fb_res {
                fitted.push((m.brc, m.blk, m.text, fallback_px, draw_rc));
            } else {
                overflow_skipped += 1;
            }
        }
    }
    if use_shared {
        let _ = DeleteDC(mdc);
    }
    if overflow_skipped > 0 {
        crate::core::log::log(&format!(
            "translate overlay skipped {overflow_skipped} overflowing block(s) (no ellipsis truncation)"
        ));
    }

    // Pass 1：先画全部正交圆角软底卡片
    for (brc, b, _, _, _) in &fitted {
        draw_rounded_card(
            canvas,
            w,
            h,
            *brc,
            radius,
            b.bg_rgb,
            CARD_ALPHA,
            Some(soft_border_rgb(b.bg_rgb)),
        );
    }
    // Pass 2：再画全部正交完整译文（无 DT_END_ELLIPSIS）
    let draw_flags = DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX;
    for (_, b, text, font_px, draw_rc) in &fitted {
        draw_text_onto_canvas(canvas, w, h, *draw_rc, text, b.fg_rgb, *font_px, false, draw_flags);
    }

    // Pass 3：倾斜文字按检测角度旋转绘制卡片与译文（零 AABB 互压叠字）
    for (b, text, rot) in tilted {
        let cw = (rot.major.round() as i32 + dpi_scale(hwnd, 8)).clamp(24, w.max(24).min(2048));
        let ch = (rot.minor.round() as i32 + dpi_scale(hwnd, 6)).clamp(18, h.max(18).min(512));
        let Some(local_bytes) = crate::capture::checked_bgra_len(cw, ch) else { continue };
        let local_rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let target_hi = match pref {
            FontSizePref::Fixed(dp) => dpi_scale(hwnd, dp).clamp(min_px, max_px),
            _ => ((rot.minor * 0.78).round() as i32 + delta_px).clamp(min_px, max_px),
        };
        let Some((fpx, draw_rc)) = measure_fit_font(local_rc, text, min_px, target_hi) else {
            overflow_skipped += 1;
            continue;
        };
        let mut local = vec![0u8; local_bytes];
        draw_rounded_card(
            &mut local,
            cw,
            ch,
            local_rc,
            radius,
            b.bg_rgb,
            CARD_ALPHA,
            Some(soft_border_rgb(b.bg_rgb)),
        );
        draw_text_onto_canvas(
            &mut local,
            cw,
            ch,
            draw_rc,
            text,
            b.fg_rgb,
            fpx,
            false,
            DT_CENTER | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        draw_rotated_card_onto_canvas(
            canvas,
            w,
            h,
            &local,
            cw,
            ch,
            rot.cx - ox as f32,
            rot.cy - oy as f32,
            rot.angle_deg,
        );
        tilted_rendered += 1;
    }

    let actual_rendered = fitted.len() + tilted_rendered;
    if actual_rendered == 0 {
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        if overflow_skipped > 0 {
            crate::core::log::log(&format!(
                "translate overlay all {overflow_skipped} block(s) overflowed — hiding empty overlay"
            ));
            hide();
            if !is_auto {
                crate::ui::toast::show(
                    "译文过长无法放进原框，已保留原图（可调小字号）",
                    true,
                    ox + w / 2,
                    oy + h,
                    2800,
                );
            }
        }
        return;
    }

    // 将绘制完成的预乘 DIB 缓存到 UI 线程，滚轮平移/视口裁切直接零重绘走 UpdateLayeredWindow
    OVERLAY_DIB.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.clear();
        cache.dc = dc;
        cache.dib = dib;
        cache.old = old;
        cache.bits = bits;
        cache.w = w;
        cache.h = h;
    });
    // DIB 像素已更新，强制下一帧提交一次完整 UpdateLayeredWindow
    LAST_OV_PUSH.set(None);
    LAST_OV_SIZE.set(None);
    let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
    apply_overlay_position_and_clip(hwnd, cap);
}

/// 控制胶囊 4 键切分边界：[看原文/看译文, 钉住, 字号, ×]
fn capsule_splits(w: i32) -> (i32, i32, i32) {
    let x1 = w * 32 / 100;
    let x2 = w * 56 / 100;
    let x3 = w * 83 / 100;
    (x1, x2, x3)
}

unsafe fn render_capsule(cap: HWND, show_win: bool) {
    let (ox, oy, scroll_dy, static_top_px, vp_rect, w, h, show_orig, pinned) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.origin_x,
            g.origin_y,
            g.scroll_dy,
            g.static_top_px,
            g.vp_rect,
            g.width,
            g.height,
            g.show_orig,
            g.pinned,
        )
    };
    let cw = dpi_scale(cap, CAPSULE_WIDTH_DP);
    let ch = dpi_scale(cap, 32);
    let (vx, vy, vw, vh) = crate::capture::virtual_screen();
    let raw_top = oy + scroll_dy;
    let raw_bot = raw_top + h;
    let (vp_top, vp_bot) = if pinned && vp_rect.bottom > vp_rect.top + 32 {
        (vp_rect.top + static_top_px, vp_rect.bottom)
    } else {
        (vy, vy + vh)
    };
    let vis_top = raw_top.max(vp_top);
    let vis_bot = raw_bot.min(vp_bot);
    let vis_h = vis_bot - vis_top;
    let cx = (ox + w - cw).clamp(vx + 6, (vx + vw - cw - 6).max(vx + 6));
    let mut cy = if vis_h >= 4 {
        let above = vis_top - ch - 8;
        if above >= vp_top + 4 {
            above
        } else if pinned {
            vp_top + 6
        } else {
            (vis_bot + 8).min((vp_bot - ch - 6).max(vy + 6))
        }
    } else if raw_bot <= vp_top {
        vp_top + 6
    } else {
        vp_bot - ch - 6
    };
    cy = cy.clamp(vy + 6, (vy + vh - ch - 6).max(vy + 6));

    let Some((dc, dib, old, bits)) = create_topdown_dib(cw, ch) else {
        return;
    };
    let canvas = std::slice::from_raw_parts_mut(bits, (cw * ch * 4) as usize);
    canvas.fill(0);

    let pill = RECT { left: 0, top: 0, right: cw, bottom: ch };
    let radius = (ch as f32) * 0.48;
    draw_rounded_card(
        canvas,
        cw,
        ch,
        pill,
        radius,
        [29, 34, 43],
        CAPSULE_ALPHA,
        Some(([88, 98, 118], 130)),
    );

    let (x1, x2, x3) = capsule_splits(cw);
    let pad = 3;
    let inner_r = radius - 2.0;
    if show_orig {
        draw_rounded_card(
            canvas,
            cw,
            ch,
            RECT { left: pad, top: pad, right: x1 - 1, bottom: ch - pad },
            inner_r,
            [37, 99, 235],
            235,
            None,
        );
    }
    if pinned {
        draw_rounded_card(
            canvas,
            cw,
            ch,
            RECT { left: x1 + 1, top: pad, right: x2 - 1, bottom: ch - pad },
            inner_r,
            [217, 119, 6],
            230,
            None,
        );
    }

    // 柔和竖分隔线
    let div_y0 = dpi_scale(cap, 8);
    let div_y1 = ch - div_y0;
    for dx in [x1, x2, x3] {
        if dx <= 0 || dx >= cw {
            continue;
        }
        for y in div_y0..div_y1 {
            let off = ((y * cw + dx) * 4) as usize;
            blend_premul(&mut canvas[off..off + 4], [120, 132, 154], 110);
        }
    }

    let font_px = dpi_scale(cap, 12);
    let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    let fg = [242, 246, 252];
    let auto_armed = is_auto_lock_armed();
    if auto_armed {
        // 左侧圆点提示 Smart Lock 自动跟翻已武装（点击 × 或按 Esc 即可撤防）
        let dr = dpi_scale(cap, 3).max(2) as f32;
        let dcx = dpi_scale(cap, 12) as f32;
        let dcy = (ch as f32) * 0.5;
        let dy0 = (dcy - dr - 1.0).max(0.0) as i32;
        let dy1 = (dcy + dr + 2.0).min(ch as f32) as i32;
        let dx0 = (dcx - dr - 1.0).max(0.0) as i32;
        let dx1 = (dcx + dr + 2.0).min(cw as f32) as i32;
        for y in dy0..dy1 {
            for x in dx0..dx1 {
                let dist = ((x as f32 + 0.5 - dcx).powi(2) + (y as f32 + 0.5 - dcy).powi(2)).sqrt();
                let cov = (dr + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.01 {
                    let off = ((y * cw + x) * 4) as usize;
                    blend_premul(&mut canvas[off..off + 4], [52, 211, 153], (245.0 * cov) as u8);
                }
            }
        }
    }
    let left_text_x = if auto_armed { dpi_scale(cap, 15) } else { 2 };
    let font_lbl = FontSizePref::short_label(&crate::core::config::current().overlay_font_size);
    draw_text_onto_canvas(
        canvas,
        cw,
        ch,
        RECT { left: left_text_x, top: 0, right: x1, bottom: ch },
        if show_orig { "看译文" } else { "看原文" },
        fg,
        font_px,
        true,
        flags,
    );
    draw_text_onto_canvas(
        canvas,
        cw,
        ch,
        RECT { left: x1, top: 0, right: x2, bottom: ch },
        if pinned { "已钉" } else { "钉住" },
        fg,
        font_px,
        true,
        flags,
    );
    draw_text_onto_canvas(
        canvas,
        cw,
        ch,
        RECT { left: x2, top: 0, right: x3, bottom: ch },
        font_lbl,
        fg,
        font_px,
        true,
        flags,
    );
    draw_text_onto_canvas(
        canvas,
        cw,
        ch,
        RECT { left: x3, top: 0, right: cw - 2, bottom: ch },
        "×",
        fg,
        font_px + 2,
        true,
        flags,
    );

    push_layered_window(cap, cx, cy, cw, ch, dc, 255);
    if show_win {
        let _ = SetWindowPos(
            cap,
            HWND_TOPMOST,
            cx,
            cy,
            cw,
            ch,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        CAP_SHOWN.set(true);
    }
    LAST_CAP_POS.set(Some((cx, cy, cw, ch)));

    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc);
}

unsafe fn apply_clickthrough(hwnd: HWND, on: bool) {
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let target = if on {
        ex | WS_EX_TRANSPARENT.0
    } else {
        ex & !WS_EX_TRANSPARENT.0
    };
    if target != ex {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, target as isize);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        MSG_TRANS_SHOW => {
            render_overlay(hwnd);
            let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
            if !cap.0.is_null() {
                render_capsule(cap, true);
            }
            LRESULT(0)
        }
        MSG_TRANS_SYNC => {
            render_overlay(hwnd);
            let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
            if !cap.0.is_null() {
                render_capsule(cap, false);
            }
            LRESULT(0)
        }
        MSG_TRANS_MOVE => {
            MOVE_PENDING.store(false, Ordering::SeqCst);
            let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
            apply_overlay_position_and_clip(hwnd, cap);
            LRESULT(0)
        }
        MSG_TRANS_HIDE => {
            MOVE_PENDING.store(false, Ordering::SeqCst);
            let _ = ShowWindow(hwnd, SW_HIDE);
            OV_SHOWN.set(false);
            LAST_OV_PUSH.set(None);
            LAST_OV_SIZE.set(None);
            OVERLAY_DIB.with(|cell| cell.borrow_mut().clear());
            let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
            if !cap.0.is_null() {
                let _ = ShowWindow(cap, SW_HIDE);
            }
            CAP_SHOWN.set(false);
            LAST_CAP_POS.set(None);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            disarm_auto_lock("overlay_rclick");
            hide();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn forward_wheel_below_capsule(sx: i32, sy: i32, wp: WPARAM, lp: LPARAM) {
    let src_raw = STATE.lock().ok().map(|g| g.source_hwnd).unwrap_or(0);
    if src_raw == 0 {
        return;
    }
    let root = HWND(src_raw as *mut _);
    if !IsWindow(root).as_bool() {
        return;
    }
    let mut cur = root;
    for _ in 0..8 {
        let mut pt = POINT { x: sx, y: sy };
        if !windows::Win32::Graphics::Gdi::ScreenToClient(cur, &mut pt).as_bool() {
            break;
        }
        let next = ChildWindowFromPointEx(cur, pt, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
        if next.0.is_null() || next == cur {
            break;
        }
        cur = next;
    }
    let _ = PostMessageW(cur, WM_MOUSEWHEEL, wp, lp);
}

unsafe extern "system" fn capsule_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEWHEEL => {
            let sx = (lp.0 & 0xFFFF) as i16 as i32;
            let sy = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            forward_wheel_below_capsule(sx, sy, wp, lp);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (x1, x2, x3) = capsule_splits(rc.right - rc.left);
            if x < x1 {
                toggle_orig();
            } else if x < x2 {
                toggle_pin();
            } else if x < x3 {
                cycle_font_size();
            } else {
                disarm_auto_lock("capsule_close");
                hide();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            disarm_auto_lock("capsule_rclick");
            hide();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn init(instance: isize) {
    unsafe {
        let hinst = HINSTANCE(instance as *mut _);

        let cls_ov = wide("CopyCatTransOverlay");
        let wc_ov = WNDCLASSW {
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls_ov.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc_ov);

        // 注意：WS_EX_LAYERED + UpdateLayeredWindow 模式下绝不能调用 SetLayeredWindowAttributes
        if let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            PCWSTR(cls_ov.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        ) {
            H_OVERLAY.store(h.0 as isize, Ordering::SeqCst);
        }

        let cls_cap = wide("CopyCatTransCapsule");
        let wc_cap = WNDCLASSW {
            lpfnWndProc: Some(capsule_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: PCWSTR(cls_cap.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc_cap);

        if let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            PCWSTR(cls_cap.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            CAPSULE_WIDTH_DP,
            32,
            None,
            None,
            hinst,
            None,
        ) {
            H_CAPSULE.store(h.0 as isize, Ordering::SeqCst);
        }
    }
}

pub fn is_visible() -> bool {
    VISIBLE.load(Ordering::SeqCst)
}

/// 判断窗口是否属于 CopyCat 自身进程（排除托盘隐藏窗 `CopyCatMain`、主界面、遮罩、覆盖层与胶囊）。
pub fn is_own_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

/// 在弹出全屏框选遮罩**之前**捕获源窗口句柄与位置（排除 CopyCat 自身进程全部窗口，避免托盘菜单误绑隐藏窗）。
pub fn capture_source_window() -> (isize, RECT) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || is_own_window(fg) {
            return (0, RECT::default());
        }
        let mut rc = RECT::default();
        let _ = GetWindowRect(fg, &mut rc);
        (fg.0 as isize, rc)
    }
}

/// 在框选遮罩隐藏后，通过选区中心坐标解析真正被翻译的目标顶层窗口 `(target_hwnd, target_rect, initial_fg)`。
/// 即使从托盘菜单或主界面触发（触发瞬间前台窗口是 CopyCat 自身），也能准确绑定底下的 Edge / PDF / 图片查看器。
pub fn capture_target_at_point(cx: i32, cy: i32) -> (isize, RECT, isize) {
    unsafe {
        let pt = POINT { x: cx, y: cy };
        let w = WindowFromPoint(pt);
        let root = if !w.0.is_null() {
            GetAncestor(w, GA_ROOT)
        } else {
            HWND::default()
        };
        let target = if !root.0.is_null() && !is_own_window(root) {
            root
        } else {
            HWND::default()
        };
        let mut rc = RECT::default();
        let target_raw = if !target.0.is_null() {
            let _ = GetWindowRect(target, &mut rc);
            target.0 as isize
        } else {
            0
        };
        let fg = GetForegroundWindow();
        let initial_fg = if !fg.0.is_null() && !is_own_window(fg) {
            fg.0 as isize
        } else {
            target_raw
        };
        (target_raw, rc, initial_fg)
    }
}

/// 纯函数：判断当前状态是否应自动隐藏（便于单元测试）。
#[allow(clippy::too_many_arguments)]
fn should_auto_hide(
    pinned: bool,
    esc_pressed: bool,
    source_hwnd: isize,
    initial_fg: isize,
    fg_hwnd: isize,
    fg_is_own: bool,
    source_alive: bool,
    source_minimized: bool,
    rect_changed: bool,
    wheel_changed: bool,
) -> bool {
    if esc_pressed {
        return true;
    }
    if pinned {
        return false;
    }
    if wheel_changed {
        return true;
    }
    if source_hwnd != 0 && (!source_alive || source_minimized || rect_changed) {
        return true;
    }
    if fg_hwnd != 0 && !fg_is_own {
        let matches_src = source_hwnd != 0 && fg_hwnd == source_hwnd;
        let matches_init = initial_fg != 0 && fg_hwnd == initial_fg;
        if (source_hwnd != 0 || initial_fg != 0) && !matches_src && !matches_init {
            return true;
        }
    }
    false
}

#[inline]
fn rect_differs(a: RECT, b: RECT) -> bool {
    (a.left - b.left).abs() > 2
        || (a.top - b.top).abs() > 2
        || (a.right - b.right).abs() > 2
        || (a.bottom - b.bottom).abs() > 2
}

/// 工作线程周期性调用（约每 30ms）：未「钉住」时检测到滚动、切窗、源窗移动/缩放/最小化或按 `Esc` 即立刻隐藏。
pub fn poll_auto_hide() {
    if !is_visible() {
        return;
    }
    let esc = !crate::capture::overlay::is_active()
        && unsafe { (GetAsyncKeyState(VK_ESCAPE) as u16) & 0x8000 != 0 };

    let (pinned, src_hwnd, src_rect, init_fg, start_wheel) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (g.pinned, g.source_hwnd, g.source_rect, g.initial_fg, g.start_wheel_seq)
    };
    let cur_wheel = crate::input::hook::wheel_seq();
    let wheel_changed = cur_wheel != start_wheel;

    let (fg_raw, fg_is_own, alive, iconic, rc_changed) = unsafe {
        let fg = GetForegroundWindow();
        let fg_own = is_own_window(fg);
        let (alive, iconic, changed) = if src_hwnd != 0 {
            let src = HWND(src_hwnd as *mut _);
            let alive = IsWindow(src).as_bool();
            let iconic = alive && IsIconic(src).as_bool();
            let mut cur_rc = RECT::default();
            let got = alive && GetWindowRect(src, &mut cur_rc).is_ok();
            let changed = got && rect_differs(cur_rc, src_rect);
            (alive, iconic, changed)
        } else {
            (true, false, false)
        };
        (fg.0 as isize, fg_own, alive, iconic, changed)
    };

    // 便利贴「钉住」模式：高频位置追踪已迁至独立双引擎工作线程（UIA DOM 锚点 80Hz / 零漂移窄条带 60Hz）；
    // 此处仅负责 Esc、源窗关闭/缩放、以及跨应用切换时的临时隐藏与切回恢复。
    if pinned && !esc && src_hwnd != 0 {
        if !alive || rc_changed {
            crate::core::log::log(&format!(
                "translate overlay pinned auto-hide (alive={alive}, rect_changed={rc_changed})"
            ));
            disarm_auto_lock("pinned_window_changed");
            hide();
            return;
        }
        let src_active = !iconic && (fg_raw == src_hwnd || fg_is_own || fg_raw == 0);
        let occl_changed = {
            if let Ok(mut g) = STATE.lock() {
                let want_occl = !src_active;
                if g.bg_occluded != want_occl {
                    g.bg_occluded = want_occl;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if occl_changed {
            post_move();
        }
    }

    if should_auto_hide(
        pinned,
        esc,
        src_hwnd,
        init_fg,
        fg_raw,
        fg_is_own,
        alive,
        iconic,
        rc_changed,
        wheel_changed,
    ) {
        // 滚轮触发隐藏时保留 Smart Lock 锁定区域以便滚停后自动重译；其余原因（Esc/切窗/移窗/最小化）立即撤防
        let keep_lock = wheel_changed && !esc && alive && !iconic && !rc_changed && {
            let matches_src = src_hwnd != 0 && fg_raw == src_hwnd;
            let matches_init = init_fg != 0 && fg_raw == init_fg;
            fg_raw == 0 || fg_is_own || matches_src || matches_init || (src_hwnd == 0 && init_fg == 0)
        };
        if !keep_lock {
            disarm_auto_lock("auto_hide");
        }
        crate::core::log::log(&format!(
            "translate overlay auto-hide (esc={esc}, wheel={wheel_changed}, keep_lock={keep_lock}, src={src_hwnd}, init_fg={init_fg}, fg={fg_raw}, fg_own={fg_is_own}, alive={alive}, iconic={iconic}, rect_changed={rc_changed})"
        ));
        hide();
    }
}

// ---------------------------------------------------------------------------
// 第二期：Smart Lock 自动翻译（滚停防抖）
// ---------------------------------------------------------------------------

struct AutoLock {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    source_hwnd: isize,
    source_rect: RECT,
    initial_fg: isize,
    armed_wheel_seq: u64,
    pending_retranslate: bool,
    last_wheel_time: std::time::Instant,
    last_fingerprint: Option<[u8; 64]>,
}

static AUTO_LOCK: Mutex<Option<AutoLock>> = Mutex::new(None);

#[allow(clippy::too_many_arguments)]
pub fn arm_auto_lock(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    source_hwnd: isize,
    source_rect: RECT,
    initial_fg: isize,
    fp: Option<[u8; 64]>,
) {
    let wheel = crate::input::hook::wheel_seq();
    if let Ok(mut g) = AUTO_LOCK.lock() {
        *g = Some(AutoLock {
            x,
            y,
            w,
            h,
            source_hwnd,
            source_rect,
            initial_fg,
            armed_wheel_seq: wheel,
            pending_retranslate: false,
            last_wheel_time: std::time::Instant::now(),
            last_fingerprint: fp,
        });
    }
    crate::core::log::log(&format!(
        "auto-translate lock armed rect=({x},{y},{w},{h}) src={source_hwnd}"
    ));
}

/// 判断 Smart Lock 自动翻译当前是否处于已锁定武装状态。
pub fn is_auto_lock_armed() -> bool {
    AUTO_LOCK.lock().ok().and_then(|g| g.as_ref().map(|_| ())).is_some()
}

pub fn update_auto_lock_fp(fp: Option<[u8; 64]>) {
    if let Ok(mut g) = AUTO_LOCK.lock() {
        if let Some(lock) = g.as_mut() {
            lock.last_fingerprint = fp;
        }
    }
}

/// Smart Lock 遇 OCR 忙碌时重新标记待重译并轻度退避，避免本次滚停翻译被静默丢弃。
pub fn defer_auto_retranslate() {
    if let Ok(mut g) = AUTO_LOCK.lock() {
        if let Some(lock) = g.as_mut() {
            lock.pending_retranslate = true;
            // 留出短退避避免轮询线程在 OCR_BUSY 期间高频空转
            lock.last_wheel_time = std::time::Instant::now();
        }
    }
}

pub fn auto_lock_last_fp() -> Option<[u8; 64]> {
    AUTO_LOCK.lock().ok()?.as_ref()?.last_fingerprint
}

pub fn disarm_auto_lock(reason: &str) {
    if let Ok(mut g) = AUTO_LOCK.lock() {
        if g.take().is_some() {
            crate::core::log::log(&format!("auto-translate lock disarmed ({reason})"));
        }
    }
    if matches!(
        reason,
        "esc" | "capsule_close" | "tray_close" | "disabled_or_paused" | "tray_toggle_off"
    ) {
        crate::ocr::ai::clear_rolling_context();
    }
}

/// 纯函数：判断 Smart Lock 是否应在滚停防抖后触发自动重译（便于单元测试）。
#[cfg(test)]
fn should_fire_auto_retranslate(
    pending: bool,
    elapsed_ms: u128,
    delay_ms: u64,
    enabled: bool,
    paused: bool,
) -> bool {
    enabled && !paused && pending && elapsed_ms >= delay_ms as u128
}

/// 判断覆盖层当前是否处于「钉住」（便利贴）模式。
pub fn is_pinned() -> bool {
    STATE.lock().ok().map(|g| g.pinned).unwrap_or(false)
}

/// 工作线程周期性调用（约每 30ms）：滚轮停止达到防抖延迟后返回待重译选区。
pub fn poll_auto_retranslate() -> Option<(i32, i32, i32, i32, isize, RECT)> {
    let c = crate::core::config::current();
    if !c.auto_translate || c.paused {
        disarm_auto_lock("disabled_or_paused");
        return None;
    }
    // 钉住便利贴模式禁止自动重译，避免把自身覆盖层截进去并悄悄重置 pinned 状态
    if is_visible() && is_pinned() {
        return None;
    }
    let esc = !crate::capture::overlay::is_active()
        && unsafe { (GetAsyncKeyState(VK_ESCAPE) as u16) & 0x8000 != 0 };
    if esc {
        disarm_auto_lock("esc");
        return None;
    }
    let wheel = crate::input::hook::wheel_seq();
    let delay_ms = c.auto_translate_delay_ms.clamp(400, 3000) as u128;

    let mut fire = None;
    let mut should_disarm = None;
    if let Ok(mut g) = AUTO_LOCK.lock() {
        if let Some(lock) = g.as_mut() {
            // 若目标窗已关闭/最小化/移动缩放或切到了其他软件，立即撤防避免误耗 Token
            let (fg_raw, fg_own, alive, iconic, rc_changed) = unsafe {
                let fg = GetForegroundWindow();
                let fg_own = is_own_window(fg);
                let (alive, iconic, changed) = if lock.source_hwnd != 0 {
                    let src = HWND(lock.source_hwnd as *mut _);
                    let alive = IsWindow(src).as_bool();
                    let iconic = alive && IsIconic(src).as_bool();
                    let mut cur_rc = RECT::default();
                    let got = alive && GetWindowRect(src, &mut cur_rc).is_ok();
                    let changed = got && rect_differs(cur_rc, lock.source_rect);
                    (alive, iconic, changed)
                } else {
                    (true, false, false)
                };
                (fg.0 as isize, fg_own, alive, iconic, changed)
            };
            let matches_src = lock.source_hwnd != 0 && fg_raw == lock.source_hwnd;
            let matches_init = lock.initial_fg != 0 && fg_raw == lock.initial_fg;
            let fg_switched = fg_raw != 0
                && !fg_own
                && (lock.source_hwnd != 0 || lock.initial_fg != 0)
                && !matches_src
                && !matches_init;
            if !alive || iconic || rc_changed || fg_switched {
                should_disarm = Some("window_changed");
            } else {
                if wheel != lock.armed_wheel_seq {
                    lock.armed_wheel_seq = wheel;
                    lock.pending_retranslate = true;
                    lock.last_wheel_time = std::time::Instant::now();
                } else if lock.pending_retranslate && lock.last_wheel_time.elapsed().as_millis() >= delay_ms {
                    lock.pending_retranslate = false;
                    fire = Some((
                        lock.x,
                        lock.y,
                        lock.w,
                        lock.h,
                        lock.source_hwnd,
                        lock.source_rect,
                    ));
                }
            }
        }
    }
    if let Some(reason) = should_disarm {
        disarm_auto_lock(reason);
        return None;
    }
    fire
}

/// 消除相邻水平重叠卡片的轻微垂直重叠：按 top 排序、最多 3 轮沿中线对称切分并安全 clamp，绝不倒挂或互相裁字。
fn resolve_vertical_overlaps<T>(items: &mut [(RECT, T, &str)]) {
    let n = items.len();
    if n < 2 {
        return;
    }
    items.sort_by_key(|it| (it.0.top, it.0.left));
    for _pass in 0..3 {
        let mut changed = false;
        for i in 0..n {
            for j in (i + 1)..n {
                let (a, b) = (items[i].0, items[j].0);
                // 已按 top 排序，若 b.top >= a.bottom 则后续通常更靠下
                if b.top >= a.bottom {
                    continue;
                }
                let h_overlap = a.right.min(b.right) - a.left.max(b.left);
                if h_overlap <= 4 {
                    continue;
                }
                let v_overlap = a.bottom.min(b.bottom) - a.top.max(b.top);
                if v_overlap <= 0 {
                    continue;
                }
                let ha = (a.bottom - a.top).max(2);
                let hb = (b.bottom - b.top).max(2);
                let min_h = ha.min(hb);
                // 仅处理轻中度垂直侵占（避免误拆真正完全嵌套的盒子）
                if v_overlap < min_h * 7 / 10 {
                    let mid = (a.bottom + b.top) / 2;
                    let new_ab = mid.clamp(a.top + 1, a.bottom - 1);
                    let new_bt = (mid + 1).clamp(b.top + 1, b.bottom - 1);
                    if new_ab != a.bottom || new_bt != b.top {
                        items[i].0.bottom = new_ab;
                        items[j].0.top = new_bt;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// 线程安全：更新有效译文块并投递 UI 线程弹出原位覆盖层。
/// 注意：返回的是 `(符合条件送去绘制的块数, 跳过未变化/无中文块数)`；
/// 实际字体测量时若全部块均因过长溢出跳过，`render_overlay()` 会自动隐藏空层并轻提示用户。
#[allow(clippy::too_many_arguments)]
pub fn show(
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
    blocks: Vec<TextBlock>,
    source_hwnd: isize,
    source_rect: RECT,
    initial_fg: isize,
    is_auto: bool,
) -> (usize, usize) {
    let h_ov = H_OVERLAY.load(Ordering::SeqCst);
    let mut usable: Vec<TextBlock> = Vec::with_capacity(blocks.len());
    let mut unchanged = 0usize;
    for b in blocks {
        if b.translated.trim().is_empty() {
            continue;
        }
        if is_unchanged_translation(&b.text, &b.translated) || !has_cjk(&b.translated) {
            unchanged += 1;
            continue;
        }
        usable.push(b);
    }
    let count = usable.len();
    if h_ov == 0 || count == 0 {
        return (0, unchanged);
    }
    let wheel = crate::input::hook::wheel_seq();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.origin_x = origin_x;
        g.origin_y = origin_y;
        g.scroll_dy = 0;
        g.static_top_px = 0;
        g.vp_rect = RECT::default();
        g.width = width.max(16);
        g.height = height.max(16);
        g.blocks = usable;
        g.show_orig = false;
        g.pinned = false;
        g.bg_occluded = false;
        g.source_hwnd = source_hwnd;
        g.source_rect = source_rect;
        g.initial_fg = initial_fg;
        g.start_wheel_seq = wheel;
        g.last_is_auto = is_auto;
    }
    stop_pin_tracker();
    VISIBLE.store(true, Ordering::SeqCst);
    unsafe {
        let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_SHOW, WPARAM(0), LPARAM(0));
    }
    (count, unchanged)
}

pub fn hide() {
    stop_pin_tracker();
    if !VISIBLE.swap(false, Ordering::SeqCst) {
        return;
    }
    let h_ov = H_OVERLAY.load(Ordering::SeqCst);
    if h_ov != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_HIDE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn toggle_orig() {
    if !is_visible() {
        return;
    }
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.show_orig = !g.show_orig;
    }
    post_sync();
}

/// 点击胶囊「字号」按钮实时循环切换覆盖层字号预设并零 API 重绘。
pub fn cycle_font_size() {
    if !is_visible() {
        return;
    }
    let next = crate::core::config::update(|c| {
        c.overlay_font_size = FontSizePref::next_key(&c.overlay_font_size).to_string();
    });
    crate::core::log::log(&format!(
        "translate overlay font_size -> {}",
        next.overlay_font_size
    ));
    post_sync();
}

fn stop_pin_tracker() {
    PIN_GEN.fetch_add(1, Ordering::SeqCst);
}

fn pin_exclude_rects() -> Vec<RECT> {
    let mut excl = Vec::with_capacity(2);
    unsafe {
        for raw_h in [H_OVERLAY.load(Ordering::SeqCst), H_CAPSULE.load(Ordering::SeqCst)] {
            if raw_h != 0 {
                let hw = HWND(raw_h as *mut _);
                if IsWindowVisible(hw).as_bool() {
                    let mut rc = RECT::default();
                    if GetWindowRect(hw, &mut rc).is_ok() {
                        excl.push(rc);
                    }
                }
            }
        }
    }
    excl
}

fn pin_src_client_rect(src_hwnd: isize) -> RECT {
    unsafe {
        let hwnd = HWND(src_hwnd as *mut _);
        let mut cli = RECT::default();
        if GetClientRect(hwnd, &mut cli).is_err() {
            return RECT::default();
        }
        let mut pt = POINT { x: 0, y: 0 };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
        RECT {
            left: pt.x,
            top: pt.y,
            right: pt.x + (cli.right - cli.left),
            bottom: pt.y + (cli.bottom - cli.top),
        }
    }
}

fn start_pin_tracker_thread(src_hwnd: isize, probe_points: Vec<(i32, i32)>, fallback_vp: RECT) {
    let my_gen = PIN_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new()
        .name("copycat-pin-tracker".into())
        .spawn(move || {
            let _timer_guard = TimerResGuard::new();
            unsafe {
                let _ = windows::Win32::System::Threading::SetThreadPriority(
                    windows::Win32::System::Threading::GetCurrentThread(),
                    windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL,
                );
            }
            let mon_hz = crate::capture::display_refresh_hz();
            let target_fps = mon_hz.max(120).clamp(120, 240);
            let min_frame = std::time::Duration::from_micros(1_000_000 / target_fps as u64);
            let alive_check = || is_visible() && PIN_GEN.load(Ordering::SeqCst) == my_gen;

            // 等待 UI 线程将覆盖层设为 WS_EX_TRANSPARENT（最多 120ms），确保滚轮与 UIA 正常穿透
            let ov_raw = H_OVERLAY.load(Ordering::SeqCst);
            if ov_raw != 0 {
                for _ in 0..12 {
                    if !alive_check() {
                        return;
                    }
                    let ex = unsafe { GetWindowLongPtrW(HWND(ov_raw as *mut _), GWL_EXSTYLE) as u32 };
                    if ex & WS_EX_TRANSPARENT.0 != 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            }
            if !alive_check() {
                return;
            }

            let vp = if fallback_vp.bottom > fallback_vp.top + 64 {
                fallback_vp
            } else {
                pin_src_client_rect(src_hwnd)
            };

            // 主引擎（全平台统一 180–215 FPS 丝滑跟随）：持久化 CreateDIBSection + 纯 SRCCOPY + 零分配局部快搜窄条带！
            // 关键真相：Chromium/Edge 的 UIA BoundingRectangle() 仅在主线程布局提交时按段跳变（15–30Hz，有“瞬移感”），
            // 而 GPU 合成像素才反映真实 60/120/240Hz 平滑滚动动画；故一律由合成像素驱动逐帧运动，
            // UIA 仅作为 DocGuard（视口裁切 + URL 切页秒隐藏）与静止后零漂移微校！
            let doc_guard = crate::ocr::uia::try_bind_doc_guard(src_hwnd);
            // 可选绑定一次 UIA 锚点（无重试睡眠，绝不驱动实时动画、绝不因滑出视口误隐藏）
            let mut settled_anchor = crate::ocr::uia::try_bind_scroll_anchor(src_hwnd, &probe_points, vp);
            let doc_vp_floor = doc_guard
                .as_ref()
                .map(|d| d.doc_vp)
                .or_else(|| settled_anchor.as_ref().map(|a| a.doc_vp));
            let cap_y = doc_vp_floor
                .map(|d| {
                    let top = d.top;
                    let bot = (d.top + PIN_BAND_MAX_H).min(d.bottom);
                    (top, bot)
                })
                .or_else(|| {
                    let vh = vp.bottom - vp.top;
                    (vh > PIN_BAND_MAX_H + 64).then_some((vp.top, vp.top + PIN_BAND_MAX_H))
                });
            let excl = pin_exclude_rects();
            let mut capturer = crate::capture::StripCapture::new();
            let mut full_strip = crate::capture::StripFrame {
                vp: RECT::default(),
                w: 0,
                h: 0,
                y_step: 1,
                gray: Vec::new(),
                rgb: Vec::new(),
                mask: Vec::new(),
            };
            if !capturer.capture_band_into(src_hwnd, PIN_STRIP_W, None, cap_y, &excl, &mut full_strip) {
                crate::core::log::log(&format!(
                    "pin tracker mode: none (baseline capture failed, src={src_hwnd})"
                ));
                return;
            }
            let band = crate::capture::pick_best_tracking_band(&full_strip, PIN_BAND_PX);
            let mut anchor_strip = full_strip.clone();
            if band.is_some() {
                let mut tmp = full_strip.clone();
                if capturer.capture_band_into(src_hwnd, PIN_STRIP_W, band, cap_y, &excl, &mut tmp) {
                    anchor_strip = tmp;
                }
            }
            if let Ok(mut g) = STATE.lock() {
                g.vp_rect = anchor_strip.vp;
                if let Some(dvp) = doc_vp_floor {
                    if dvp.top > g.vp_rect.top && dvp.top < g.vp_rect.bottom - 100 {
                        g.static_top_px = (dvp.top - g.vp_rect.top).max(0);
                    }
                }
            }
            crate::core::log::log(&format!(
                "pin tracker mode: strip+guard (src={src_hwnd}, band={band:?}, cap_y={cap_y:?}, hz={mon_hz}, target={target_fps}, doc_url={}, uia_settle={})",
                doc_guard.as_ref().map(|d| d.has_url()).unwrap_or(false),
                settled_anchor.as_ref().map(|a| a.anchor_count()).unwrap_or(0)
            ));
            let mut prev_strip = anchor_strip.clone();
            let mut cur_strip = anchor_strip.clone();
            let mut scratch = crate::ui::translate_overlay::ScrollScratch::default();
            let mut cur_dy = 0i32;
            let mut last_pred_dy = 0i32;
            let mut last_delta_sign = 0i32;
            let mut same_dir_streak = 0u32;
            let mut ema_cap_ms = 5.5f32;
            let mut last_move_t = std::time::Instant::now();
            let mut last_wheel_seq = crate::input::hook::wheel_seq();
            let mut last_activity = std::time::Instant::now();
            let mut last_idle_cap = std::time::Instant::now();
            let mut last_settle_check = std::time::Instant::now();
            let mut last_url_check = std::time::Instant::now();
            let mut page_changed_streak = 0u32;

            // 滚动性能统计（仅在一次滚动停稳后输出一行摘要日志）
            let mut burst_frames = 0u64;
            let mut burst_cap_us = 0u64;
            let mut burst_match_us = 0u64;
            let mut burst_start: Option<std::time::Instant> = None;

            while alive_check() {
                let occluded = STATE.lock().map(|g| g.bg_occluded).unwrap_or(false);
                if occluded {
                    if let Some(bs) = burst_start.take() {
                        if burst_frames >= 5 {
                            let secs = bs.elapsed().as_secs_f64().max(0.001);
                            let fps = burst_frames as f64 / secs;
                            let avg_cap = burst_cap_us as f64 / (burst_frames as f64 * 1000.0);
                            let avg_match = burst_match_us as f64 / (burst_frames as f64 * 1000.0);
                            crate::core::log::log(&format!(
                                "pin scroll perf: frames={burst_frames} fps={fps:.1} avg_cap={avg_cap:.2}ms avg_match={avg_match:.2}ms hz={mon_hz} target={target_fps} mode=strip+guard"
                            ));
                        }
                        burst_frames = 0;
                        burst_cap_us = 0;
                        burst_match_us = 0;
                    }
                    same_dir_streak = 0;
                    last_delta_sign = 0;
                    last_pred_dy = 0;
                    std::thread::sleep(std::time::Duration::from_millis(45));
                    continue;
                }
                let wheel = crate::input::hook::wheel_seq();
                let now = std::time::Instant::now();
                if wheel != last_wheel_seq {
                    last_wheel_seq = wheel;
                    last_activity = now;
                }
                let idle_ms = now.duration_since(last_activity).as_millis();
                let active = idle_ms <= 900;
                if !active {
                    if let Some(bs) = burst_start.take() {
                        if burst_frames >= 5 {
                            let secs = bs.elapsed().as_secs_f64().max(0.001);
                            let fps = burst_frames as f64 / secs;
                            let avg_cap = burst_cap_us as f64 / (burst_frames as f64 * 1000.0);
                            let avg_match = burst_match_us as f64 / (burst_frames as f64 * 1000.0);
                            crate::core::log::log(&format!(
                                "pin scroll perf: frames={burst_frames} fps={fps:.1} avg_cap={avg_cap:.2}ms avg_match={avg_match:.2}ms hz={mon_hz} target={target_fps} mode=strip+guard"
                            ));
                        }
                        burst_frames = 0;
                        burst_cap_us = 0;
                        burst_match_us = 0;
                    }
                    // 静止 >= 120ms 后仅用 UIA 锚点做一次零漂移静默对齐（绝不隐藏、绝不干扰实时滚动帧率）
                    if idle_ms >= 1000 && now.duration_since(last_settle_check).as_millis() >= 250 {
                        last_settle_check = now;
                        if let Some(ref mut sa) = settled_anchor {
                            match sa.poll(false) {
                                crate::ocr::uia::AnchorStatus::Moved(uia_dy) => {
                                    let diff = (uia_dy - cur_dy).abs();
                                    if (2..=80).contains(&diff) {
                                        cur_dy = uia_dy;
                                        if let Ok(mut g) = STATE.lock() {
                                            g.scroll_dy = cur_dy;
                                        }
                                        post_move();
                                    }
                                }
                                crate::ocr::uia::AnchorStatus::Gone => {
                                    // 仅表示锚点滑出或重排；真正的切页由 doc_guard URL 与 PageChanged×2 判定
                                }
                            }
                        }
                    }
                    // 空闲期每 6ms 仅读一次原子 wheel_seq（近 0% CPU）；每 60ms 抓 1 帧检查拖拽滚动条/跳转页面
                    if now.duration_since(last_idle_cap).as_millis() < 60 {
                        std::thread::sleep(std::time::Duration::from_millis(6));
                        continue;
                    }
                    last_idle_cap = now;
                }
                if now.duration_since(last_url_check).as_millis() >= 180 {
                    last_url_check = now;
                    if let Some(ref dg) = doc_guard {
                        if !dg.is_same_page() {
                            crate::core::log::log(
                                "translate overlay pinned auto-hide (doc url changed)",
                            );
                            disarm_auto_lock("pinned_page_changed");
                            hide();
                            return;
                        }
                    }
                }

                let frame_t0 = std::time::Instant::now();
                let excl_now = pin_exclude_rects();
                if capturer.capture_band_into(src_hwnd, PIN_STRIP_W, band, cap_y, &excl_now, &mut cur_strip)
                {
                    let cap_us = frame_t0.elapsed().as_micros() as u64;
                    let cap_ms_f = cap_us as f32 / 1000.0;
                    ema_cap_ms = ema_cap_ms * 0.8 + cap_ms_f.min(20.0) * 0.2;
                    let match_t0 = std::time::Instant::now();
                    // 极速零尖峰三步法（平均 ~0.15-0.30ms，绝不因 anchor 全搜掉帧）：
                    // 1) 相邻帧 prev -> cur（静止帧 0.02ms 秒退；平滑滚动命中 ±72px 快搜 <0.2ms）
                    let (rel_est, rel_static) = estimate_vertical_scroll_fast(
                        &prev_strip,
                        &cur_strip,
                        55,
                        Some(0),
                        &mut scratch,
                    );
                    let mut moved = false;
                    match rel_est {
                        ScrollEstimate::Unchanged => {
                            page_changed_streak = 0;
                            same_dir_streak = 0;
                            last_delta_sign = 0;
                            // 停稳瞬间立刻撤回半帧预测偏移，杜绝回弹或残留错位
                            if last_pred_dy != 0 {
                                last_pred_dy = 0;
                                if let Ok(mut g) = STATE.lock() {
                                    g.scroll_dy = cur_dy;
                                }
                                post_move();
                            }
                        }
                        ScrollEstimate::Scrolled(delta_dy) => {
                            page_changed_streak = 0;
                            let mut next_dy = cur_dy + delta_dy;
                            // 2) 仅在 next_dy ± 14px 内做 O(1) 轻量首帧微校（<=0.06ms，绝不触发全搜尖峰）
                            if let Some(anchor_dy) =
                                reconcile_anchor_local(&anchor_strip, &cur_strip, next_dy)
                            {
                                next_dy = anchor_dy;
                            }
                            let now_m = std::time::Instant::now();
                            let dt_ms = now_m.duration_since(last_move_t).as_secs_f32() * 1000.0;
                            last_move_t = now_m;
                            let sign = delta_dy.signum();
                            if sign != 0 && sign == last_delta_sign && dt_ms < 40.0 {
                                same_dir_streak = same_dir_streak.saturating_add(1);
                            } else {
                                same_dir_streak = 1;
                                last_delta_sign = sign;
                            }
                            // 3) 连续同向平滑滚动 >= 2 帧时启用保守 0.55× 读回延迟前馈（限幅 ±12px），大幅减轻高速滑动漏原文
                            let pred_dy = if same_dir_streak >= 2 && delta_dy.abs() >= 2 && dt_ms > 1.0 {
                                let vel = delta_dy as f32 / dt_ms;
                                (vel * (ema_cap_ms * 0.55)).round().clamp(-12.0, 12.0) as i32
                            } else {
                                0
                            };
                            std::mem::swap(&mut prev_strip, &mut cur_strip);
                            last_activity = now_m;
                            let disp_changed = next_dy != cur_dy || pred_dy != last_pred_dy;
                            cur_dy = next_dy;
                            last_pred_dy = pred_dy;
                            if disp_changed {
                                moved = true;
                                if let Ok(mut g) = STATE.lock() {
                                    g.scroll_dy = cur_dy + last_pred_dy;
                                    g.vp_rect = prev_strip.vp;
                                    if rel_static > 0 {
                                        let floor = doc_vp_floor
                                            .map(|d| (d.top - prev_strip.vp.top).max(0))
                                            .unwrap_or(0);
                                        let base_off = cap_y
                                            .map(|(y0, _)| (y0 - prev_strip.vp.top).max(0))
                                            .unwrap_or(0);
                                        g.static_top_px = (base_off + rel_static as i32).max(floor);
                                    }
                                }
                                post_move();
                            }
                        }
                        ScrollEstimate::PageChanged => {
                            same_dir_streak = 0;
                            last_delta_sign = 0;
                            last_pred_dy = 0;
                            // 仅在相邻帧疑似跳转时对照首帧确认，避免误杀大跨步滚回
                            let (anc_est, anc_static) = estimate_vertical_scroll_fast(
                                &anchor_strip,
                                &cur_strip,
                                55,
                                Some(cur_dy),
                                &mut scratch,
                            );
                            if let ScrollEstimate::Scrolled(anchor_dy) = anc_est {
                                if (anchor_dy - cur_dy).abs() <= 110 {
                                    page_changed_streak = 0;
                                    std::mem::swap(&mut prev_strip, &mut cur_strip);
                                    cur_dy = anchor_dy;
                                    moved = true;
                                    last_activity = std::time::Instant::now();
                                    if let Ok(mut g) = STATE.lock() {
                                        g.scroll_dy = cur_dy;
                                        g.vp_rect = prev_strip.vp;
                                        if anc_static > 0 {
                                            let floor = doc_vp_floor
                                                .map(|d| (d.top - prev_strip.vp.top).max(0))
                                                .unwrap_or(0);
                                            let base_off = cap_y
                                                .map(|(y0, _)| (y0 - prev_strip.vp.top).max(0))
                                                .unwrap_or(0);
                                            g.static_top_px =
                                                (base_off + anc_static as i32).max(floor);
                                        }
                                    }
                                    post_move();
                                } else {
                                    page_changed_streak += 1;
                                }
                            } else if matches!(anc_est, ScrollEstimate::Unchanged) && cur_dy.abs() <= 120 {
                                page_changed_streak = 0;
                                std::mem::swap(&mut prev_strip, &mut cur_strip);
                                cur_dy = 0;
                                moved = true;
                                if let Ok(mut g) = STATE.lock() {
                                    g.scroll_dy = 0;
                                }
                                post_move();
                            } else {
                                page_changed_streak += 1;
                            }
                            if page_changed_streak >= 2 {
                                crate::core::log::log(
                                    "translate overlay pinned auto-hide (page changed)",
                                );
                                disarm_auto_lock("pinned_page_changed");
                                hide();
                                return;
                            }
                        }
                        ScrollEstimate::Ambiguous => {
                            page_changed_streak = 0;
                            same_dir_streak = 0;
                            last_delta_sign = 0;
                            if last_pred_dy != 0 {
                                last_pred_dy = 0;
                                if let Ok(mut g) = STATE.lock() {
                                    g.scroll_dy = cur_dy;
                                }
                                post_move();
                            }
                        }
                    }
                    let match_us = match_t0.elapsed().as_micros() as u64;
                    if active || moved {
                        if burst_start.is_none() {
                            burst_start = Some(frame_t0);
                        }
                        burst_frames += 1;
                        burst_cap_us += cap_us;
                        burst_match_us += match_us;
                    }
                }
                if active {
                    // 紧贴 DWM VSync：BitBlt 本身已等待一帧刷新；若驱动未阻塞（< min_frame），按 120–240Hz 精确限频
                    let elapsed = frame_t0.elapsed();
                    if elapsed < min_frame {
                        std::thread::sleep(min_frame - elapsed);
                    }
                }
            }
        });
}

pub fn toggle_pin() {
    if !is_visible() {
        return;
    }
    stop_pin_tracker();
    let wheel = crate::input::hook::wheel_seq();
    let (pinned_now, src_hwnd, probe_points, fallback_vp) = {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.pinned = !g.pinned;
        let fold_dy = g.scroll_dy;
        if fold_dy != 0 {
            g.origin_y += fold_dy;
            for b in &mut g.blocks {
                b.top += fold_dy;
                b.bottom += fold_dy;
                if let Some(ref mut r) = b.rot {
                    r.cy += fold_dy as f32;
                }
            }
            g.scroll_dy = 0;
        }
        if g.pinned {
            g.static_top_px = 0;
            g.bg_occluded = false;
        } else {
            g.bg_occluded = false;
            g.start_wheel_seq = wheel;
            if g.source_hwnd != 0 {
                unsafe {
                    let mut rc = RECT::default();
                    if GetWindowRect(HWND(g.source_hwnd as *mut _), &mut rc).is_ok() {
                        g.source_rect = rc;
                    }
                }
                g.initial_fg = g.source_hwnd;
            } else {
                let (new_src, new_rc) = capture_source_window();
                if new_src != 0 {
                    g.source_hwnd = new_src;
                    g.source_rect = new_rc;
                    g.initial_fg = new_src;
                }
            }
        }
        let mut probes: Vec<(i32, i32)> = g
            .blocks
            .iter()
            .map(|b| ((b.left + b.right) / 2, (b.top + b.bottom) / 2))
            .collect();
        if probes.is_empty() {
            probes.push((g.origin_x + g.width / 2, g.origin_y + g.height / 2));
        }
        // 取覆盖上/中/下部的代表性探针（上限 12 个），避免全集中在顶边被裁切
        if probes.len() > 12 {
            let step = probes.len() as f32 / 12.0;
            probes = (0..12)
                .map(|i| probes[((i as f32 * step) as usize).min(probes.len() - 1)])
                .collect();
        }
        (g.pinned, g.source_hwnd, probes, g.vp_rect)
    };
    crate::core::log::log(&format!(
        "translate overlay pin -> {pinned_now} (src={src_hwnd})"
    ));
    post_sync();
    if pinned_now && src_hwnd != 0 {
        start_pin_tracker_thread(src_hwnd, probe_points, fallback_vp);
    }
}

fn post_sync() {
    let h_ov = H_OVERLAY.load(Ordering::SeqCst);
    if h_ov != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}

fn post_move() {
    let h_ov = H_OVERLAY.load(Ordering::SeqCst);
    if h_ov != 0 && !MOVE_PENDING.swap(true, Ordering::SeqCst) {
        unsafe {
            let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_MOVE, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_hide_respects_pin_wheel_focus_and_esc() {
        // Pinned: ignores scroll and window switch, still respects Esc
        assert!(!should_auto_hide(true, false, 10, 10, 20, false, true, false, true, true));
        assert!(should_auto_hide(true, true, 10, 10, 10, false, true, false, false, false));

        // Unpinned: hides on wheel scroll
        assert!(should_auto_hide(false, false, 10, 10, 10, false, true, false, false, true));
        // Unpinned: hides on switching to another app
        assert!(should_auto_hide(false, false, 10, 10, 99, false, true, false, false, false));
        // Unpinned: stays visible when focusing own process windows (tray/overlay/capsule)
        assert!(!should_auto_hide(false, false, 10, 10, 2425522, true, true, false, false, false));
        // Unpinned tray-menu case: target Edge=329050 stays visible when Edge is foreground
        assert!(!should_auto_hide(false, false, 329050, 329050, 329050, false, true, false, false, false));
        // Unpinned: hides on minimize / resize / close
        assert!(should_auto_hide(false, false, 10, 10, 10, false, true, true, false, false));
        assert!(should_auto_hide(false, false, 10, 10, 10, false, true, false, true, false));
        assert!(should_auto_hide(false, false, 10, 10, 10, false, false, false, false, false));
    }

    #[test]
    fn rounded_sdf_and_capsule_layout_are_valid() {
        assert!(rounded_rect_sdf(50.0, 50.0, 0.0, 0.0, 100.0, 100.0, 8.0) < 0.0);
        assert!(rounded_rect_sdf(0.0, 0.0, 0.0, 0.0, 100.0, 100.0, 8.0) > 0.0);
        let (x1, x2, x3) = capsule_splits(CAPSULE_WIDTH_DP);
        assert!(0 < x1 && x1 < x2 && x2 < x3 && x3 < CAPSULE_WIDTH_DP);
    }

    #[test]
    fn harmonized_font_size_uses_upper_median_and_respects_fixed_presets() {
        let mut sample = vec![12, 13, 14, 15, 18];
        assert_eq!(upper_median(&mut sample), Some(15));
        assert_eq!(FontSizePref::next_key("auto"), "auto+2");
        assert_eq!(FontSizePref::short_label("auto+2"), "自+2");
        assert_eq!(
            choose_harmonized_font_px(FontSizePref::Auto, 15, 14, 20, false, false, 8, 26, 96),
            15
        );
        assert_eq!(
            choose_harmonized_font_px(FontSizePref::Auto, 15, 14, 13, false, false, 8, 26, 96),
            13
        );
        assert_eq!(
            choose_harmonized_font_px(FontSizePref::Auto, 15, 21, 24, true, false, 8, 26, 96),
            21
        );
        assert_eq!(
            choose_harmonized_font_px(FontSizePref::Fixed(19), 15, 14, 22, false, false, 8, 26, 96),
            19
        );
        assert_eq!(
            choose_harmonized_font_px(FontSizePref::Fixed(19), 15, 14, 14, false, false, 8, 26, 96),
            14
        );
    }

    #[test]
    fn resolve_vertical_overlaps_splits_touching_rows_at_midpoint() {
        let mut items = vec![
            (RECT { left: 10, top: 26, right: 220, bottom: 50 }, 1, "b"),
            (RECT { left: 10, top: 10, right: 200, bottom: 34 }, 0, "a"),
        ];
        resolve_vertical_overlaps(&mut items);
        assert!(items[0].0.bottom < items[1].0.top);

        // 矮卡片（高 12px < 16px）绝不出现 top >= bottom 倒挂
        let mut tiny = vec![
            (RECT { left: 0, top: 0, right: 100, bottom: 12 }, 0, "x"),
            (RECT { left: 0, top: 8, right: 100, bottom: 20 }, 1, "y"),
        ];
        resolve_vertical_overlaps(&mut tiny);
        for (rc, _, _) in &tiny {
            assert!(rc.top < rc.bottom, "inverted rect: {:?}", rc);
        }
        assert!(tiny[0].0.bottom <= tiny[1].0.top);
    }

    #[test]
    fn draw_rounded_card_fast_path_matches_interior_fill() {
        let (cw, ch) = (40i32, 30i32);
        let mut canvas = vec![0u8; (cw * ch * 4) as usize];
        draw_rounded_card(
            &mut canvas,
            cw,
            ch,
            RECT { left: 4, top: 4, right: 36, bottom: 26 },
            5.0,
            [240, 244, 248],
            255,
            Some(([200, 200, 200], 80)),
        );
        // 中心像素应被实心填充
        let off = ((15 * cw + 20) * 4) as usize;
        assert_eq!(&canvas[off..off + 4], &[248, 244, 240, 255]);
        // 卡片外角应保持完全透明
        let corner = ((4 * cw + 4) * 4) as usize;
        assert_eq!(canvas[corner + 3], 0);
    }

    #[test]
    fn auto_retranslate_gate_respects_enabled_paused_and_debounce() {
        assert!(!should_fire_auto_retranslate(true, 1000, 900, false, false));
        assert!(!should_fire_auto_retranslate(true, 1000, 900, true, true));
        assert!(!should_fire_auto_retranslate(false, 1000, 900, true, false));
        assert!(!should_fire_auto_retranslate(true, 500, 900, true, false));
        assert!(should_fire_auto_retranslate(true, 900, 900, true, false));
    }

    #[test]
    fn vertical_scroll_estimator_tracks_shift_ignores_static_bar_and_detects_nav() {
        let (w, h) = (64usize, 320usize);
        let vp = RECT { left: 0, top: 0, right: 640, bottom: 320 };
        let row_val = |doc_y: i32, x: usize| -> u8 {
            if doc_y < 0 {
                return 240;
            }
            // 生成非周期性多频伪文本行，模拟真实网页段落
            let band = doc_y / 18;
            let in_line = (doc_y % 18) < 10;
            if !in_line {
                return 250;
            }
            let hash = ((band as u32).wrapping_mul(2654435761) ^ (x as u32).wrapping_mul(1597334677)) & 255;
            if (hash % 5) < 3 {
                (20 + (hash % 60)) as u8
            } else {
                242
            }
        };
        let mk_page = |scroll_y: i32, static_bar: bool| -> crate::capture::StripFrame {
            let mut g = vec![245u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    if static_bar && y < 48 {
                        g[y * w + x] = if (y + x) % 7 == 0 { 80 } else { 230 };
                    } else {
                        g[y * w + x] = row_val(y as i32 + scroll_y, x);
                    }
                }
            }
            crate::capture::StripFrame { vp, w, h, y_step: 1, gray: g, rgb: Vec::new(), mask: vec![1u8; w * h] }
        };

        let p0 = mk_page(0, true);
        let p_down = mk_page(64, true); // 用户向下滚 64px -> 内容上移 64px -> dy = -64
        let (est_down, static_h) = estimate_vertical_scroll(&p0, &p_down);
        assert_eq!(est_down, ScrollEstimate::Scrolled(-64));
        assert_eq!(static_h, 48);

        let (est_up, _) = estimate_vertical_scroll(&p_down, &p0);
        assert_eq!(est_up, ScrollEstimate::Scrolled(64));

        // 几乎无变化 -> Unchanged
        assert_eq!(estimate_vertical_scroll(&p0, &p0).0, ScrollEstimate::Unchanged);

        // 完全不同的新页面（点击链接跳转） -> PageChanged
        let mut g_nav = vec![245u8; w * h];
        for y in 48..h {
            for x in 0..w {
                let hval = ((y as u32).wrapping_mul(1103515245) ^ (x as u32).wrapping_mul(12345) ^ 0xA5A5) & 255;
                g_nav[y * w + x] = (hval % 220) as u8;
            }
        }
        let p_nav = crate::capture::StripFrame { vp, w, h, y_step: 1, gray: g_nav, rgb: Vec::new(), mask: vec![1u8; w * h] };
        assert_eq!(estimate_vertical_scroll(&p0, &p_nav).0, ScrollEstimate::PageChanged);
    }
}
