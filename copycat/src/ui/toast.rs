//! 轻量提示气泡：复制成功后显示 "✓ 已复制 42 字"
//!
//! 线程安全设计：所有状态保存在 `Mutex<ToastState>` 中，显示与定时隐藏统一
//! 通过 `PostMessageW` 投递到 UI 线程，使用 `SetTimer` / `KillTimer` 驱动隐藏，
//! 零额外线程、零竞态、新提示自动重置倒计时。

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, SelectObject, SetBkMode, SetTextColor, UpdateWindow, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_SEMIBOLD,
    OUT_TT_PRECIS, PAINTSTRUCT, PROOF_QUALITY, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const MSG_TOAST_SHOW: u32 = WM_APP + 90;
const MSG_TOAST_HIDE: u32 = WM_APP + 91;
const TIMER_HIDE: usize = 1;

struct ToastState {
    msg: Vec<u16>,
    ok: bool,
    anchor_x: i32,
    anchor_y: i32,
    hold_ms: u32,
}

use crate::core::winutil::wide;

static H_TOAST: AtomicIsize = AtomicIsize::new(0);
static STATE: Mutex<ToastState> = Mutex::new(ToastState {
    msg: Vec::new(),
    ok: true,
    anchor_x: 0,
    anchor_y: 0,
    hold_ms: 1400,
});

unsafe extern "system" fn toast_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        MSG_TOAST_SHOW => {
            let (chars, anchor_x, anchor_y, hold_ms) = {
                let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
                let chars = String::from_utf16_lossy(&g.msg).chars().count() as i32;
                (chars, g.anchor_x, g.anchor_y, g.hold_ms.max(200))
            };
            let wpx = (chars * 16 + 48).clamp(140, 560);
            let hpx = 38;

            let (vx, vy, vw, vh) = crate::capture::virtual_screen();
            let mut x = anchor_x - wpx / 2;
            let mut y = anchor_y + 18;
            x = x.clamp(vx + 8, (vx + vw - wpx - 8).max(vx + 8));
            if y + hpx > vy + vh - 8 {
                y = anchor_y - hpx - 18;
            }
            y = y.clamp(vy + 8, (vy + vh - hpx - 8).max(vy + 8));

            let _ = KillTimer(hwnd, TIMER_HIDE);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                wpx,
                hpx,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(hwnd, None, BOOL(1));
            let _ = UpdateWindow(hwnd);
            let _ = SetTimer(hwnd, TIMER_HIDE, hold_ms, None);
            LRESULT(0)
        }
        MSG_TOAST_HIDE => {
            let _ = KillTimer(hwnd, TIMER_HIDE);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_HIDE {
                let _ = KillTimer(hwnd, TIMER_HIDE);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);

                let (mut text, ok) = {
                    let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
                    (g.msg.clone(), g.ok)
                };

                // COLORREF = 0x00BBGGRR
                let bg = if ok {
                    CreateSolidBrush(COLORREF(0x002B3824)) // 深墨绿灰
                } else {
                    CreateSolidBrush(COLORREF(0x0026264A)) // 深暗红棕
                };
                FillRect(hdc, &rc, bg);
                let _ = DeleteObject(bg);

                let face = wide("Microsoft YaHei UI");
                let font = CreateFontW(
                    15,
                    0,
                    0,
                    0,
                    FW_SEMIBOLD.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_TT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    PROOF_QUALITY.0 as u32,
                    (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                    PCWSTR(face.as_ptr()),
                );
                let old = SelectObject(hdc, font);
                SetBkMode(hdc, TRANSPARENT);
                let col = if ok {
                    COLORREF(0x00DDFCE7)
                } else {
                    COLORREF(0x00E2E2FF)
                };
                SetTextColor(hdc, col);

                let mut r = rc;
                DrawTextW(
                    hdc,
                    &mut text,
                    &mut r,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(hdc, old);
                let _ = DeleteObject(font);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn init(instance: isize) {
    unsafe {
        let hinst = HINSTANCE(instance as *mut _);
        let cls = wide("CopyCatToast");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_wndproc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        if let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            PCWSTR(cls.as_ptr()),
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
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 242, LWA_ALPHA);
            H_TOAST.store(h.0 as isize, Ordering::SeqCst);
        }
    }
}

/// 可在任意线程安全调用：更新提示内容并投递给 UI 线程显示/重置定时隐藏。
pub fn show(msg: &str, ok: bool, anchor_x: i32, anchor_y: i32, hold_ms: u32) {
    let h_val = H_TOAST.load(Ordering::SeqCst);
    if h_val == 0 {
        return;
    }
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.msg = msg.encode_utf16().collect();
        g.ok = ok;
        g.anchor_x = anchor_x;
        g.anchor_y = anchor_y;
        g.hold_ms = hold_ms;
    }
    unsafe {
        let _ = PostMessageW(HWND(h_val as *mut _), MSG_TOAST_SHOW, WPARAM(0), LPARAM(0));
    }
}

/// 立即隐藏提示气泡（线程安全）。
pub fn hide() {
    let h_val = H_TOAST.load(Ordering::SeqCst);
    if h_val != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h_val as *mut _), MSG_TOAST_HIDE, WPARAM(0), LPARAM(0));
        }
    }
}
