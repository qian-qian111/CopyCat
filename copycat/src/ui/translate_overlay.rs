//! 图内原位翻译覆盖层（模式 A · 软边圆角贴合 + 滚动/切窗自动隐藏）。
//!
//! 特点：
//! - 纯 Win32 `UpdateLayeredWindow` 32 位预乘 Alpha DIB，零 ChromaKey 锯齿、零额外 WebView2、零剪贴板污染；
//! - 仅在真正有译文且不同于原文的段落 `TextBlock` 上绘制 SDF 抗锯齿圆角软底卡片（无生硬黑框），
//!   人名/机构/邮箱/未变化英文标题及图表背景 100% 透明透出且鼠标原生直穿；
//! - 绑定触发前的 `source_hwnd` / 窗口位置 / 滚轮序号：页面滚动、切换窗口、缩放/最小化或按 `Esc` 时毫秒级自动隐藏；
//! - 右上角圆角深色控制胶囊提供：`看原文 / 看译文`、`穿透`、`钉住`（开启后暂不随滚动/切窗隐藏）、`×`。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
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
const VK_ESCAPE: i32 = 0x1B;

/// 译文卡片默认不透明度（255 = 完全遮盖原文避免重影透出，配合 SDF 圆角柔边无黑框贴图感）
const CARD_ALPHA: u8 = 255;
/// 控制胶囊透明度
const CAPSULE_ALPHA: u8 = 238;
const CAPSULE_WIDTH_DP: i32 = 308;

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
    width: i32,
    height: i32,
    blocks: Vec<TextBlock>,
    show_orig: bool,
    passthrough: bool,
    pinned: bool,
    source_hwnd: isize,
    source_rect: RECT,
    initial_fg: isize,
    start_wheel_seq: u64,
    last_is_auto: bool,
}

static H_OVERLAY: AtomicIsize = AtomicIsize::new(0);
static H_CAPSULE: AtomicIsize = AtomicIsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<OverlayState> = Mutex::new(OverlayState {
    origin_x: 0,
    origin_y: 0,
    width: 10,
    height: 10,
    blocks: Vec::new(),
    show_orig: false,
    passthrough: false,
    pinned: false,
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

unsafe fn push_layered_window(
    hwnd: HWND,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
) {
    let pt_dst = POINT { x: ox, y: oy };
    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE { cx: w, cy: h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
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
            "translate overlay UpdateLayeredWindow failed (ox={ox}, oy={oy}, w={w}, h={h}): {e}"
        ));
    }
}

unsafe fn render_overlay(hwnd: HWND) {
    let (ox, oy, w, h, blocks, passthrough, show_orig) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.origin_x,
            g.origin_y,
            g.width.max(16),
            g.height.max(16),
            g.blocks.clone(),
            g.passthrough,
            g.show_orig,
        )
    };
    apply_passthrough(hwnd, passthrough);
    if show_orig {
        let _ = ShowWindow(hwnd, SW_HIDE);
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
    let expand = dpi_scale(hwnd, 1);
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
            left: (b.left - ox - expand).max(0),
            top: (b.top - oy - expand).max(0),
            right: (b.right - ox + expand).min(w),
            bottom: (b.bottom - oy + expand).min(h),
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

    push_layered_window(hwnd, ox, oy, w, h, dc);
    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        ox,
        oy,
        w,
        h,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );

    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc);
}

/// 控制胶囊 5 键切分边界：[看原文/看译文, 穿透, 钉住, 字号, ×]
fn capsule_splits(w: i32) -> (i32, i32, i32, i32) {
    let x1 = w * 27 / 100;
    let x2 = w * 46 / 100;
    let x3 = w * 65 / 100;
    let x4 = w * 86 / 100;
    (x1, x2, x3, x4)
}

unsafe fn render_capsule(cap: HWND, show_win: bool) {
    let (ox, oy, w, h, show_orig, passthrough, pinned) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.origin_x,
            g.origin_y,
            g.width,
            g.height,
            g.show_orig,
            g.passthrough,
            g.pinned,
        )
    };
    let cw = dpi_scale(cap, CAPSULE_WIDTH_DP);
    let ch = dpi_scale(cap, 32);
    let (vx, vy, vw, vh) = crate::capture::virtual_screen();
    let cx = (ox + w - cw).clamp(vx + 6, (vx + vw - cw - 6).max(vx + 6));
    let mut cy = oy - ch - 8;
    if cy < vy + 6 {
        cy = (oy + h + 8).min((vy + vh - ch - 6).max(vy + 6));
    }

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

    let (x1, x2, x3, x4) = capsule_splits(cw);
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
    if passthrough {
        draw_rounded_card(
            canvas,
            cw,
            ch,
            RECT { left: x1 + 1, top: pad, right: x2 - 1, bottom: ch - pad },
            inner_r,
            [5, 150, 105],
            235,
            None,
        );
    }
    if pinned {
        draw_rounded_card(
            canvas,
            cw,
            ch,
            RECT { left: x2 + 1, top: pad, right: x3 - 1, bottom: ch - pad },
            inner_r,
            [217, 119, 6],
            230,
            None,
        );
    }

    // 柔和竖分隔线
    let div_y0 = dpi_scale(cap, 8);
    let div_y1 = ch - div_y0;
    for dx in [x1, x2, x3, x4] {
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
        if passthrough { "穿透中" } else { "穿透" },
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
        RECT { left: x3, top: 0, right: x4, bottom: ch },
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
        RECT { left: x4, top: 0, right: cw - 2, bottom: ch },
        "×",
        fg,
        font_px + 2,
        true,
        flags,
    );

    push_layered_window(cap, cx, cy, cw, ch, dc);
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
    }

    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc);
}

unsafe fn apply_passthrough(hwnd: HWND, on: bool) {
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let target = if on {
        ex | WS_EX_TRANSPARENT.0
    } else {
        ex & !WS_EX_TRANSPARENT.0
    };
    if target != ex {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, target as isize);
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
        MSG_TRANS_HIDE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let cap = HWND(H_CAPSULE.load(Ordering::SeqCst) as *mut _);
            if !cap.0.is_null() {
                let _ = ShowWindow(cap, SW_HIDE);
            }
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

unsafe extern "system" fn capsule_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (x1, x2, x3, x4) = capsule_splits(rc.right - rc.left);
            if x < x1 {
                toggle_orig();
            } else if x < x2 {
                toggle_passthrough();
            } else if x < x3 {
                toggle_pin();
            } else if x < x4 {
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
    let wheel_changed = crate::input::hook::wheel_seq() != start_wheel;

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

/// 工作线程周期性调用（约每 30ms）：滚轮停止达到防抖延迟后返回待重译选区。
pub fn poll_auto_retranslate() -> Option<(i32, i32, i32, i32, isize, RECT)> {
    let c = crate::core::config::current();
    if !c.auto_translate || c.paused {
        disarm_auto_lock("disabled_or_paused");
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
        g.width = width.max(16);
        g.height = height.max(16);
        g.blocks = usable;
        g.show_orig = false;
        g.passthrough = false;
        g.pinned = false;
        g.source_hwnd = source_hwnd;
        g.source_rect = source_rect;
        g.initial_fg = initial_fg;
        g.start_wheel_seq = wheel;
        g.last_is_auto = is_auto;
    }
    VISIBLE.store(true, Ordering::SeqCst);
    unsafe {
        let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_SHOW, WPARAM(0), LPARAM(0));
    }
    (count, unchanged)
}

pub fn hide() {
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

pub fn toggle_passthrough() {
    if !is_visible() {
        return;
    }
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.passthrough = !g.passthrough;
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

pub fn toggle_pin() {
    if !is_visible() {
        return;
    }
    let wheel = crate::input::hook::wheel_seq();
    let pinned_now = {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.pinned = !g.pinned;
        if !g.pinned {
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
        g.pinned
    };
    crate::core::log::log(&format!("translate overlay pin -> {pinned_now}"));
    post_sync();
}

fn post_sync() {
    let h_ov = H_OVERLAY.load(Ordering::SeqCst);
    if h_ov != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h_ov as *mut _), MSG_TRANS_SYNC, WPARAM(0), LPARAM(0));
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
        let (x1, x2, x3, x4) = capsule_splits(CAPSULE_WIDTH_DP);
        assert!(0 < x1 && x1 < x2 && x2 < x3 && x3 < x4 && x4 < CAPSULE_WIDTH_DP);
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
}
