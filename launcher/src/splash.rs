//! 首次解压时的小启动画面（纯 Win32 GDI 画一个进度条 + 文字）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

static PCT: AtomicU32 = AtomicU32::new(0);
static SUBTITLE: Mutex<String> = Mutex::new(String::new());

pub struct Splash {
    hwnd: HWND,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn system_dpi() -> i32 {
    let dc = GetDC(None);
    if dc.is_invalid() {
        return 96;
    }
    let dpi = GetDeviceCaps(dc, LOGPIXELSX).max(96);
    let _ = ReleaseDC(None, dc);
    dpi
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let dpi = system_dpi() as f32 / 96.0;
    let sc = |v: i32| ((v as f32) * dpi).round() as i32;

    let bg = CreateSolidBrush(COLORREF(0xFFFFFF));
    FillRect(hdc, &rc, bg);
    let _ = DeleteObject(HGDIOBJ(bg.0));
    let _ = SetBkMode(hdc, TRANSPARENT);

    // 标题
    let f1 = CreateFontW(-sc(28), 0, 0, 0, 800, 0, 0, 0, 1, 0, 0, 0, 0, w!("Microsoft YaHei UI"));
    let old = SelectObject(hdc, HGDIOBJ(f1.0));
    let _ = SetTextColor(hdc, COLORREF(0x8a3a1b)); // #1b3a8a
    let mut t1: Vec<u16> = "CopyCat".encode_utf16().collect();
    let mut r1 = RECT { left: sc(34), top: sc(24), right: sc(300), bottom: sc(64) };
    DrawTextW(hdc, &mut t1, &mut r1, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

    // 副标题
    let f2 = CreateFontW(-sc(14), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 0, 0, w!("Microsoft YaHei UI"));
    SelectObject(hdc, HGDIOBJ(f2.0));
    let _ = SetTextColor(hdc, COLORREF(0x8b7464)); // #64748b
    let sub = SUBTITLE.lock().map(|g| g.clone()).unwrap_or_default();
    let mut t2: Vec<u16> = sub.encode_utf16().collect();
    let mut r2 = RECT { left: sc(34), top: sc(66), right: rc.right - sc(90), bottom: sc(94) };
    DrawTextW(hdc, &mut t2, &mut r2, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

    // 进度条
    let bar = RECT { left: sc(34), top: sc(110), right: rc.right - sc(34), bottom: sc(119) };
    let track = CreateSolidBrush(COLORREF(0x00F0E8E2)); // #E2E8F0
    FillRect(hdc, &bar, track);
    let _ = DeleteObject(HGDIOBJ(track.0));
    let pct = PCT.load(Ordering::Relaxed) as i32;
    let mut fill = bar;
    fill.right = bar.left + ((bar.right - bar.left) * pct / 100).max(0);
    if fill.right > fill.left {
        let prog = CreateSolidBrush(COLORREF(0x00EB6325)); // #2563EB
        FillRect(hdc, &fill, prog);
        let _ = DeleteObject(HGDIOBJ(prog.0));
    }

    // 百分比
    let mut t3: Vec<u16> = format!("{}%", pct).encode_utf16().collect();
    let mut r3 = RECT { left: rc.right - sc(92), top: sc(66), right: rc.right - sc(34), bottom: sc(94) };
    let _ = SetTextColor(hdc, COLORREF(0x8a3a1b));
    DrawTextW(hdc, &mut t3, &mut r3, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);

    let _ = SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(f1.0));
    let _ = DeleteObject(HGDIOBJ(f2.0));
    let _ = EndPaint(hwnd, &ps);
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[allow(dead_code)]
impl Splash {
    pub fn new() -> Splash {
        Splash::new_with("首次启动，正在解压运行环境（约 49 MB，只需一次）…")
    }

    pub fn new_with(subtitle: &str) -> Splash {
        if let Ok(mut g) = SUBTITLE.lock() {
            *g = subtitle.to_string();
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let cls = w!("CopyCatSplash");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: HINSTANCE(hinst.0),
                lpszClassName: cls,
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let dpi = system_dpi() as f32 / 96.0;
            let (w, h) = (((480.0 * dpi).round() as i32), ((150.0 * dpi).round() as i32));
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls,
                w!("CopyCat"),
                WS_POPUP,
                (sw - w) / 2,
                (sh - h) / 2,
                w,
                h,
                None,
                None,
                HINSTANCE(hinst.0),
                None,
            )
            .unwrap_or_default();
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = UpdateWindow(hwnd);
            }
            Splash { hwnd }
        }
    }

    pub fn set(&self, pct: u32) {
        PCT.store(pct, Ordering::Relaxed);
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = InvalidateRect(self.hwnd, None, false);
                let _ = UpdateWindow(self.hwnd);
                pump();
            }
        }
    }

    pub fn close(&self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[allow(dead_code)]
pub fn error_box(msg: &str) {
    unsafe {
        let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        let cap: Vec<u16> = "CopyCat".encode_utf16().chain(std::iter::once(0)).collect();
        MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(cap.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[allow(dead_code)]
pub fn info_box(msg: &str) {
    unsafe {
        let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        let cap: Vec<u16> = "CopyCat".encode_utf16().chain(std::iter::once(0)).collect();
        MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(cap.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}
