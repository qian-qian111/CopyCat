//! 屏幕抓取：BitBlt 到 DIB，输出 BGRA8 像素。
//! 子模块 `overlay` 负责框选遮罩。

pub mod overlay;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
    GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
    DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};

const MAX_CAPTURE_PIXELS: u64 = 40_000_000;

/// 校验宽高并安全计算 BGRA 字节长度（防 `w * h * 4` 溢出及超大分配）。
pub fn checked_bgra_len(w: i32, h: i32) -> Option<usize> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let pixels = (w as u64).checked_mul(h as u64)?;
    if pixels > MAX_CAPTURE_PIXELS {
        return None;
    }
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
}

#[derive(Clone)]
pub struct Frame {
    pub width: i32,
    pub height: i32,
    /// BGRA8，行优先，自上而下
    pub bgra: Vec<u8>,
}

impl Frame {
    /// 双线性放大（用于提高小字号 OCR 命中率）
    pub fn upscale(&self, factor: f32) -> Frame {
        if (factor - 1.0).abs() < 0.01 {
            return self.clone();
        }
        let nw = ((self.width as f32) * factor).round() as i32;
        let nh = ((self.height as f32) * factor).round() as i32;
        let nw = nw.clamp(1, 8192);
        let nh = nh.clamp(1, 8192);
        let Some(out_len) = checked_bgra_len(nw, nh) else {
            return self.clone();
        };
        let mut out = vec![0u8; out_len];
        let sw = self.width as usize;
        let sh = self.height as usize;

        for y in 0..nh as usize {
            let sy = (y as f32 + 0.5) / factor - 0.5;
            let y0 = sy.floor().max(0.0) as usize;
            let y1 = (y0 + 1).min(sh - 1);
            let fy = (sy - y0 as f32).clamp(0.0, 1.0);
            for x in 0..nw as usize {
                let sx = (x as f32 + 0.5) / factor - 0.5;
                let x0 = sx.floor().max(0.0) as usize;
                let x1 = (x0 + 1).min(sw - 1);
                let fx = (sx - x0 as f32).clamp(0.0, 1.0);

                let p00 = (y0 * sw + x0) * 4;
                let p10 = (y0 * sw + x1) * 4;
                let p01 = (y1 * sw + x0) * 4;
                let p11 = (y1 * sw + x1) * 4;
                let dst = (y * nw as usize + x) * 4;

                for c in 0..3 {
                    let a = self.bgra[p00 + c] as f32 * (1.0 - fx) + self.bgra[p10 + c] as f32 * fx;
                    let b = self.bgra[p01 + c] as f32 * (1.0 - fx) + self.bgra[p11 + c] as f32 * fx;
                    out[dst + c] = (a * (1.0 - fy) + b * fy).round().clamp(0.0, 255.0) as u8;
                }
                out[dst + 3] = 255;
            }
        }
        Frame {
            width: nw,
            height: nh,
            bgra: out,
        }
    }
}

/// 抓取屏幕指定矩形。坐标为物理像素（虚拟桌面坐标）。
///
/// 两级策略：
/// 1. 先试 `BitBlt(SRCCOPY | CAPTUREBLT)` —— 能抓大部分窗口（含硬件加速）
/// 2. 如果结果"看起来是空的"（全黑/全单色），换 `PrintWindow(PW_RENDERFULLCONTENT)`
///    逐个窗口抓，把内容拼出来。这能抓到 BitBlt 抓不到的 DirectComposition 窗口。
pub fn capture_rect(x: i32, y: i32, w: i32, h: i32) -> Option<Frame> {
    checked_bgra_len(w, h)?;
    let f = capture_bitblt(x, y, w, h)?;
    // 检查画面是不是"空"的（几乎全黑 / 几乎纯色）
    if !looks_blank(&f) {
        return Some(f);
    }
    // 空的话尝试 PrintWindow 逐窗口抓
    if let Some(pf) = capture_by_printwindow(x, y, w, h) {
        if !looks_blank(&pf) {
            return Some(pf);
        }
    }
    Some(f)
}

/// 画面是不是几乎纯色（全黑 / 全白 / 单一颜色）？
/// 按步长采样最多约 8192 个像素，避免 4K 截图全量扫描拖慢抓取路径。
fn looks_blank(f: &Frame) -> bool {
    let total_px = f.bgra.len() / 4;
    if total_px == 0 {
        return true;
    }
    let step = (total_px / 8192).max(1);
    let mut sum_r = 0f64;
    let mut sum_g = 0f64;
    let mut sum_b = 0f64;
    let mut n = 0f64;
    let mut min_l = 255f64;
    let mut max_l = 0f64;
    for i in (0..total_px).step_by(step) {
        let base = i * 4;
        let b = f.bgra[base] as f64;
        let g = f.bgra[base + 1] as f64;
        let r = f.bgra[base + 2] as f64;
        let l = 0.299 * r + 0.587 * g + 0.114 * b;
        if l < min_l {
            min_l = l;
        }
        if l > max_l {
            max_l = l;
        }
        sum_r += r;
        sum_g += g;
        sum_b += b;
        n += 1.0;
    }
    if n == 0.0 {
        return true;
    }
    // 动态范围太小 = 纯色画面
    if max_l - min_l < 6.0 {
        return true;
    }
    // 或者几乎全黑
    let mean = (sum_r + sum_g + sum_b) / (3.0 * n);
    mean < 3.0
}

/// BitBlt 抓屏
fn capture_bitblt(x: i32, y: i32, w: i32, h: i32) -> Option<Frame> {
    unsafe {
        let screen = GetDC(HWND(std::ptr::null_mut()));
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(screen);
        if mem.is_invalid() {
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            return None;
        }
        let bmp = CreateCompatibleBitmap(screen, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            return None;
        }
        let old = SelectObject(mem, HGDIOBJ(bmp.0));

        let ok = BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT).is_ok();

        let mut result = None;
        if ok {
            result = read_dib(mem, bmp, w, h);
        }

        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(HWND(std::ptr::null_mut()), screen);
        result
    }
}

/// 从内存 DC 读回像素
unsafe fn read_dib(mem: windows::Win32::Graphics::Gdi::HDC, bmp: windows::Win32::Graphics::Gdi::HBITMAP, w: i32, h: i32) -> Option<Frame> {
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // 负数 = 自上而下
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let buf_len = checked_bgra_len(w, h)?;
    let mut buf = vec![0u8; buf_len];
    let lines = GetDIBits(
        mem,
        bmp,
        0,
        h as u32,
        Some(buf.as_mut_ptr() as *mut _),
        &mut bi,
        DIB_RGB_COLORS,
    );
    if lines == 0 {
        return None;
    }
    for px in buf.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Some(Frame {
        width: w,
        height: h,
        bgra: buf,
    })
}

/// 用 PrintWindow 逐窗口抓取，拼出选区内容。
/// 对 BitBlt 抓不到的 DirectComposition 窗口（比如某些 Electron/游戏加速器 UI）有效。
fn capture_by_printwindow(x: i32, y: i32, w: i32, h: i32) -> Option<Frame> {
    use windows::Win32::Storage::Xps::PrintWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, IsWindowVisible,
    };
    unsafe {
        let mut hwnds: Vec<isize> = Vec::new();
        let target_rect = (x, y, x + w, y + h);

        unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> windows::Win32::Foundation::BOOL {
            let list = &mut *(lp.0 as *mut Vec<isize>);
            if IsWindowVisible(hwnd).as_bool() {
                let mut rc = windows::Win32::Foundation::RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    // 只收和选区有交集的窗口
                    if rc.right > 0 && rc.bottom > 0 {
                        list.push(hwnd.0 as isize);
                    }
                }
            }
            windows::Win32::Foundation::BOOL(1)
        }
        let list_ptr: *mut Vec<isize> = &mut hwnds;
        let _ = EnumWindows(Some(enum_cb), LPARAM(list_ptr as isize));

        // 按 z-order 倒序（EnumWindows 从顶层到底层）
        let screen = GetDC(HWND(std::ptr::null_mut()));
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        if mem.is_invalid() || bmp.is_invalid() {
            if !bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
            if !mem.is_invalid() {
                let _ = DeleteDC(mem);
            }
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            return None;
        }
        let old = SelectObject(mem, HGDIOBJ(bmp.0));

        // 先清成黑色
        let black = windows::Win32::Graphics::Gdi::CreateSolidBrush(windows::Win32::Foundation::COLORREF(0));
        let fill = windows::Win32::Foundation::RECT { left: 0, top: 0, right: w, bottom: h };
        windows::Win32::Graphics::Gdi::FillRect(mem, &fill, black);
        let _ = windows::Win32::Graphics::Gdi::DeleteObject(black);

        // 从最底层往最顶层画（list 是顶层在前，所以倒序）
        for hwnd_val in hwnds.iter().rev() {
            let hwnd = HWND(*hwnd_val as *mut _);
            let mut rc = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_err() {
                continue;
            }
            // 窗口和选区的交集
            let ix1 = rc.left.max(x);
            let iy1 = rc.top.max(y);
            let ix2 = rc.right.min(x + w);
            let iy2 = rc.bottom.min(y + h);
            if ix2 <= ix1 || iy2 <= iy1 {
                continue;
            }
            let ww = rc.right - rc.left;
            let wh = rc.bottom - rc.top;
            if ww <= 0 || wh <= 0 || ww > 8192 || wh > 8192 {
                continue;
            }
            // 给这个窗口建一个临时位图
            let wmem = CreateCompatibleDC(screen);
            let wbmp = CreateCompatibleBitmap(screen, ww, wh);
            if wmem.is_invalid() || wbmp.is_invalid() {
                if !wbmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(wbmp.0));
                }
                if !wmem.is_invalid() {
                    let _ = DeleteDC(wmem);
                }
                continue;
            }
            let wold = SelectObject(wmem, HGDIOBJ(wbmp.0));
            let ok = PrintWindow(hwnd, wmem, windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(2));
            if ok.as_bool() {
                // 把交集部分贴到总画布上
                let dx = ix1 - x;
                let dy = iy1 - y;
                let sx = ix1 - rc.left;
                let sy = iy1 - rc.top;
                let cw = ix2 - ix1;
                let ch = iy2 - iy1;
                let _ = BitBlt(mem, dx, dy, cw, ch, wmem, sx, sy, SRCCOPY);
            }
            SelectObject(wmem, wold);
            let _ = DeleteObject(HGDIOBJ(wbmp.0));
            let _ = DeleteDC(wmem);
        }

        let out = read_dib(mem, bmp, w, h);

        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(HWND(std::ptr::null_mut()), screen);

        let _ = target_rect;
        out
    }
}

/// 把 BGRA 像素编码成 PNG 字节（内存里用，体积远小于 BMP）
pub fn encode_png(f: &Frame) -> Result<Vec<u8>, String> {
    if f.width <= 0 || f.height <= 0 {
        return Err("空图像".into());
    }
    let w = f.width as u32;
    let h = f.height as u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in f.bgra.chunks_exact(4).take((w * h) as usize) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("PNG 编码失败: {e}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| format!("PNG 写入失败: {e}"))?;
    }
    Ok(buf)
}

/// 把 Frame 编码成 32 位 BMP 字节（内存里用，不落盘）
pub fn encode_bmp(f: &Frame) -> Vec<u8> {
    let row_bytes = f.width * 4;
    let img_size = row_bytes * f.height;
    let file_size = 54 + img_size;
    let mut out: Vec<u8> = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&f.width.to_le_bytes());
    out.extend_from_slice(&(-f.height).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(img_size as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&f.bgra);
    out
}

/// 把抓到的画面存成 BMP 文件（last_capture.bmp，排查用；默认不开启）
pub fn dump_bmp(f: &Frame, path: &str) -> std::io::Result<()> {
    use std::io::Write;
    let out = encode_bmp(f);
    let mut file = std::fs::File::create(path)?;
    file.write_all(&out)?;
    Ok(())
}

/// 虚拟桌面尺寸（多显示器合并）
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// 计算 8×8 灰度均值指纹（供自动翻译防抖判断画面是否真正滚动变化，耗时 < 0.1ms）。
pub fn frame_fingerprint(f: &Frame) -> Option<[u8; 64]> {
    let expected = checked_bgra_len(f.width, f.height)?;
    if f.bgra.len() < expected {
        return None;
    }
    let w = f.width as usize;
    let h = f.height as usize;
    let mut fp = [0u8; 64];
    for gy in 0..8 {
        let y0 = gy * h / 8;
        let y1 = ((gy + 1) * h / 8).max(y0 + 1).min(h);
        let sy_step = ((y1 - y0) / 4).max(1);
        for gx in 0..8 {
            let x0 = gx * w / 8;
            let x1 = ((gx + 1) * w / 8).max(x0 + 1).min(w);
            let sx_step = ((x1 - x0) / 4).max(1);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let i = (y * w + x) * 4;
                    let lum = (f.bgra[i + 2] as u32 * 299
                        + f.bgra[i + 1] as u32 * 587
                        + f.bgra[i] as u32 * 114)
                        / 1000;
                    sum += lum;
                    cnt += 1;
                    x += sx_step;
                }
                y += sy_step;
            }
            fp[gy * 8 + gx] = if cnt > 0 { (sum / cnt) as u8 } else { 0 };
        }
    }
    Some(fp)
}

/// 统计两幅 8×8 指纹间差异显著的格子数（单格亮度差 ≥ 6）。
/// 返回值 ≥ 4 可视作内容真正发生变化（忽略光标闪烁与亚像素抗锯齿抖动）。
pub fn fingerprint_changed_cells(a: &[u8; 64], b: &[u8; 64]) -> usize {
    a.iter()
        .zip(b.iter())
        .filter(|(&x, &y)| x.abs_diff(y) >= 6)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_bgra_len_guards_bounds_and_overflow() {
        assert_eq!(checked_bgra_len(0, 10), None);
        assert_eq!(checked_bgra_len(-1, 10), None);
        assert_eq!(checked_bgra_len(i32::MAX, 2), None);
        assert_eq!(checked_bgra_len(8000, 6000), None);
        assert_eq!(checked_bgra_len(1920, 1080), Some(1920 * 1080 * 4));
    }

    #[test]
    fn frame_fingerprint_detects_real_scroll_and_ignores_tiny_jitter() {
        let mk = |fill: u8, mark_rows: std::ops::Range<usize>| {
            let (w, h) = (160i32, 160i32);
            let mut bgra = vec![fill; (w * h * 4) as usize];
            for y in mark_rows {
                for x in 0..w as usize {
                    let i = (y * w as usize + x) * 4;
                    bgra[i] = 20;
                    bgra[i + 1] = 20;
                    bgra[i + 2] = 20;
                    bgra[i + 3] = 255;
                }
            }
            Frame { width: w, height: h, bgra }
        };
        let f1 = mk(245, 10..40);
        let f2_jitter = mk(243, 10..40);
        let f3_scrolled = mk(245, 90..120);
        let fp1 = frame_fingerprint(&f1).unwrap();
        let fp2 = frame_fingerprint(&f2_jitter).unwrap();
        let fp3 = frame_fingerprint(&f3_scrolled).unwrap();
        assert!(fingerprint_changed_cells(&fp1, &fp2) < 4);
        assert!(fingerprint_changed_cells(&fp1, &fp3) >= 4);
    }
}
