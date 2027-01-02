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

/// 窗口客户区纵向滚动跟踪用条带（横向降采样、纵向尽量保持 1px 精度，含灰度+RGB 与遮挡掩码排除自身覆盖层）。
#[derive(Clone)]
pub struct StripFrame {
    pub vp: windows::Win32::Foundation::RECT,
    pub w: usize,
    pub h: usize,
    pub y_step: usize,
    pub gray: Vec<u8>,
    /// 行优先 3 通道平均 RGB（用于在版式高度重复的网页/卡片列表中打破灰度周期峰平局）
    pub rgb: Vec<u8>,
    /// 1 = 真实底层窗口像素，0 = 被 CopyCat 覆盖层/胶囊遮挡的像素（匹配时跳过）
    pub mask: Vec<u8>,
}

/// 查询主显示器当前真实刷新率（Hz）；失败时保守返回 60。
pub fn display_refresh_hz() -> u32 {
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    unsafe {
        let mut dm = DEVMODEW::default();
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
            && dm.dmDisplayFrequency > 1
        {
            return dm.dmDisplayFrequency;
        }
    }
    60
}

/// 持久化 `CreateDIBSection` 窄条带抓屏器：
/// - 复用同一 `HDC`/`HBITMAP` 与映射内存指针，零 `CreateCompatibleDC` / `DeleteObject` / `GetDIBits` / 大块 `Vec` 分配；
/// - 使用 `SRCCOPY`（去掉 `CAPTUREBLT`），DWM 自动跳过自身 `WS_EX_LAYERED` 覆盖层与胶囊，大幅降低合成开销；
/// - 单遍完成降采样与空白检测，供便利贴模式在 60/120/240 Hz 下紧贴 VSync 实时追踪。
pub struct StripCapture {
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    buf_w: i32,
    buf_h: i32,
}

impl Default for StripCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl StripCapture {
    pub fn new() -> Self {
        Self {
            mem_dc: windows::Win32::Graphics::Gdi::HDC::default(),
            bmp: windows::Win32::Graphics::Gdi::HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            buf_w: 0,
            buf_h: 0,
        }
    }

    unsafe fn release_dib(&mut self) {
        if !self.mem_dc.is_invalid() {
            SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.mem_dc);
            self.mem_dc = windows::Win32::Graphics::Gdi::HDC::default();
            self.bmp = windows::Win32::Graphics::Gdi::HBITMAP::default();
            self.old = HGDIOBJ::default();
            self.bits = std::ptr::null_mut();
            self.buf_w = 0;
            self.buf_h = 0;
        }
    }

    unsafe fn ensure_dib(
        &mut self,
        screen: windows::Win32::Graphics::Gdi::HDC,
        w: i32,
        h: i32,
    ) -> bool {
        if !self.mem_dc.is_invalid() && self.buf_w == w && self.buf_h == h && !self.bits.is_null() {
            return true;
        }
        self.release_dib();
        let mem = CreateCompatibleDC(screen);
        if mem.is_invalid() {
            return false;
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = windows::Win32::Graphics::Gdi::CreateDIBSection(
            mem,
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) else {
            let _ = DeleteDC(mem);
            return false;
        };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            return false;
        }
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        self.mem_dc = mem;
        self.bmp = bmp;
        self.old = old;
        self.bits = bits as *mut u8;
        self.buf_w = w;
        self.buf_h = h;
        true
    }

    /// 原地抓取目标客户区（或水平/垂直子带 `[band_x] × [cap_y]`）至可复用 `out`（稳定后零堆分配）。
    /// `out.vp` 始终保持完整客户区矩形，避免垂直子带裁剪导致覆盖层提前被裁掉。
    pub fn capture_band_into(
        &mut self,
        hwnd_raw: isize,
        strip_w: usize,
        band_x: Option<(i32, i32)>,
        cap_y: Option<(i32, i32)>,
        exclude_rects: &[windows::Win32::Foundation::RECT],
        out: &mut StripFrame,
    ) -> bool {
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::{ClientToScreen, GdiFlush};
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindow};

        if hwnd_raw == 0 || strip_w == 0 {
            return false;
        }
        let (vp, cap_x, cap_top, cw, ch) = unsafe {
            let hwnd = HWND(hwnd_raw as *mut _);
            if !IsWindow(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut cli_rc = RECT::default();
            if GetClientRect(hwnd, &mut cli_rc).is_err() {
                return false;
            }
            let mut pt0 = POINT { x: 0, y: 0 };
            if !ClientToScreen(hwnd, &mut pt0).as_bool() {
                return false;
            }
            let cli_w = cli_rc.right - cli_rc.left;
            let cli_h = cli_rc.bottom - cli_rc.top;
            if cli_w <= 32 || cli_h <= 64 || cli_w > 8192 || cli_h > 8192 {
                return false;
            }
            let vp = RECT {
                left: pt0.x,
                top: pt0.y,
                right: pt0.x + cli_w,
                bottom: pt0.y + cli_h,
            };
            let (bx0, bx1) = match band_x {
                Some((x0, x1)) => (
                    x0.clamp(vp.left, vp.right - 32),
                    x1.clamp(vp.left + 32, vp.right),
                ),
                None => (vp.left, vp.right),
            };
            let (by0, by1) = match cap_y {
                Some((y0, y1)) if cli_h > 128 => (
                    y0.clamp(vp.top, vp.bottom - 120),
                    y1.clamp(vp.top + 120, vp.bottom),
                ),
                _ => (vp.top, vp.bottom),
            };
            let bw = (bx1 - bx0).max(32);
            let bh = (by1 - by0).max(64);
            (vp, bx0, by0, bw, bh)
        };
        let Some(buf_len) = checked_bgra_len(cw, ch) else {
            return false;
        };

        let bgra: &[u8] = unsafe {
            let screen = GetDC(HWND(std::ptr::null_mut()));
            if screen.is_invalid() {
                return false;
            }
            if !self.ensure_dib(screen, cw, ch) {
                ReleaseDC(HWND(std::ptr::null_mut()), screen);
                return false;
            }
            // 使用纯 SRCCOPY（不带 CAPTUREBLT），让 DWM 原生跳过 CopyCat 分层覆盖层并减少同步开销
            let ok = BitBlt(self.mem_dc, 0, 0, cw, ch, screen, cap_x, cap_top, SRCCOPY).is_ok();
            let _ = GdiFlush();
            ReleaseDC(HWND(std::ptr::null_mut()), screen);
            if !ok {
                return false;
            }
            std::slice::from_raw_parts(self.bits, buf_len)
        };

        let y_step = if ch > 1200 { 2usize } else { 1usize };
        let sh = (ch as usize) / y_step;
        let cwu = cw as usize;
        let cells = strip_w * sh;
        out.vp = vp;
        out.w = strip_w;
        out.h = sh;
        out.y_step = y_step;
        out.gray.resize(cells, 0);
        out.rgb.resize(cells * 3, 0);
        out.mask.resize(cells, 1);

        // 栈上最多记录 4 个排除矩形（零堆分配）
        let mut local_ex = [(0i32, 0i32, 0i32, 0i32); 4];
        let mut ex_n = 0usize;
        for r in exclude_rects {
            if ex_n >= 4 {
                break;
            }
            if r.right > r.left && r.bottom > r.top {
                local_ex[ex_n] = (
                    r.left - cap_x - 3,
                    r.top - cap_top - 3,
                    r.right - cap_x + 3,
                    r.bottom - cap_top + 3,
                );
                ex_n += 1;
            }
        }
        let ex_slice = &local_ex[..ex_n];

        // 预计算列区间 LUT（消除内层 6 万次整数除法），固定点亮度 >> 10 替换 / 1000
        let use_lut = strip_w <= 128;
        let mut x0_lut = [0usize; 128];
        let mut x1_lut = [0usize; 128];
        let mut step_lut = [1usize; 128];
        if use_lut {
            for gx in 0..strip_w {
                let x0 = gx * cwu / strip_w;
                let x1 = ((gx + 1) * cwu / strip_w).max(x0 + 1).min(cwu);
                x0_lut[gx] = x0;
                x1_lut[gx] = x1;
                step_lut[gx] = ((x1 - x0) / 8).max(1);
            }
        }

        let mut min_l = 255u8;
        let mut max_l = 0u8;
        let mut sum_l = 0u64;
        let mut unoccl_cnt = 0u64;

        for ry in 0..sh {
            let src_y = ry * y_step;
            let sy_i = src_y as i32;
            let row_off = src_y * cwu * 4;
            let row_has_excl =
                !ex_slice.is_empty() && ex_slice.iter().any(|&(_, ey0, _, ey1)| sy_i >= ey0 && sy_i < ey1);
            let row_idx = ry * strip_w;
            for gx in 0..strip_w {
                let (x0, x1, step_x) = if use_lut {
                    (x0_lut[gx], x1_lut[gx], step_lut[gx])
                } else {
                    let a = gx * cwu / strip_w;
                    let b = ((gx + 1) * cwu / strip_w).max(a + 1).min(cwu);
                    (a, b, ((b - a) / 8).max(1))
                };
                let idx = row_idx + gx;
                if row_has_excl {
                    let x0_i = x0 as i32;
                    let x1_i = x1 as i32;
                    if ex_slice
                        .iter()
                        .any(|&(ex0, ey0, ex1, ey1)| sy_i >= ey0 && sy_i < ey1 && x1_i > ex0 && x0_i < ex1)
                    {
                        out.mask[idx] = 0;
                        continue;
                    }
                }
                out.mask[idx] = 1;
                let mut sum_r = 0u32;
                let mut sum_g = 0u32;
                let mut sum_b = 0u32;
                let mut cnt = 0u32;
                let mut x = x0;
                while x < x1 {
                    let i = row_off + x * 4;
                    sum_b += bgra[i] as u32;
                    sum_g += bgra[i + 1] as u32;
                    sum_r += bgra[i + 2] as u32;
                    cnt += 1;
                    x += step_x;
                }
                if cnt > 0 {
                    let ar = (sum_r / cnt) as u8;
                    let ag = (sum_g / cnt) as u8;
                    let ab = (sum_b / cnt) as u8;
                    // 117/1024≈0.114, 601/1024≈0.587, 306/1024≈0.299（±0.5 LSB，零除法）
                    let lum = ((ab as u32 * 117 + ag as u32 * 601 + ar as u32 * 306) >> 10) as u8;
                    out.rgb[idx * 3] = ar;
                    out.rgb[idx * 3 + 1] = ag;
                    out.rgb[idx * 3 + 2] = ab;
                    out.gray[idx] = lum;
                    if lum < min_l {
                        min_l = lum;
                    }
                    if lum > max_l {
                        max_l = lum;
                    }
                    sum_l += lum as u64;
                    unoccl_cnt += 1;
                }
            }
        }
        // 单遍空白检测：动态范围过小或几乎全黑则视作无效帧
        unoccl_cnt > 0 && max_l.saturating_sub(min_l) >= 6 && (sum_l / unoccl_cnt) >= 3
    }
}

impl Drop for StripCapture {
    fn drop(&mut self) {
        unsafe {
            self.release_dib();
        }
    }
}

/// 从首帧条带中挑选纵向纹理最丰富、受遮挡最少的窄水平子带（如网页右侧配图栏/正文栏），用于 60Hz 高速无漂移跟踪。
pub fn pick_best_tracking_band(full: &StripFrame, target_px: i32) -> Option<(i32, i32)> {
    let vp_w = full.vp.right - full.vp.left;
    if vp_w <= target_px + 64 || full.w < 16 || full.h < 32 {
        return None;
    }
    let cols = ((target_px as usize * full.w) / vp_w.max(1) as usize).clamp(8, full.w / 2);
    let mut best_score = 0f64;
    let mut best_c0 = 0usize;
    let step = (cols / 4).max(2);
    let mut c0 = 0usize;
    while c0 + cols <= full.w {
        let mut score = 0f64;
        let mut valid = 0u64;
        let mut total = 0u64;
        let mut y = 1usize;
        while y < full.h {
            for x in (c0..c0 + cols).step_by(2) {
                total += 1;
                let idx = y * full.w + x;
                let pidx = (y - 1) * full.w + x;
                if full.mask[idx] != 0 && full.mask[pidx] != 0 {
                    score += full.gray[idx].abs_diff(full.gray[pidx]) as f64;
                    valid += 1;
                }
            }
            y += 2;
        }
        if total > 0 && valid > (cols * full.h / 16) as u64 {
            // 优先选遮挡率低的列（覆盖率平方加权），避免误选大半被译文卡片遮住的列
            let unoccl = valid as f64 / total as f64;
            let weighted = score * unoccl * unoccl;
            if weighted > best_score {
                best_score = weighted;
                best_c0 = c0;
            }
        }
        c0 += step;
    }
    if best_score < 1.0 {
        return None;
    }
    let x0 = full.vp.left + (best_c0 as i32 * vp_w) / full.w as i32;
    let x1 = (x0 + target_px).min(full.vp.right);
    Some((x0, x1))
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
