//! 全屏框选遮罩。
//!
//! 两种用法：
//! 1. **Alt+右键拖动**：由 hook 驱动，这里只负责画框（begin / set_rect / end）
//! 2. **热键**：遮罩自己接管鼠标，用户在上面用左键拖框
//!
//! 遮罩本身不抢焦点（WS_EX_NOACTIVATE），所以 Alt+右键路径下不会干扰底层软件。

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, DeleteObject, EndPaint, FillRect, GdiFlush,
    GetStockObject, SetWindowRgn, BLACK_BRUSH, HBRUSH, HGDIOBJ, HRGN, PAINTSTRUCT, RGN_DIFF,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::virtual_screen;
use crate::core::winutil::wide;

const DIM_ALPHA: u8 = 100;

static mut H_PICK: isize = 0;
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// 热键模式下自己处理鼠标
static SELF_DRAG: AtomicBool = AtomicBool::new(false);
static SX: AtomicI32 = AtomicI32::new(0);
static SY: AtomicI32 = AtomicI32::new(0);

static RES_X: AtomicI32 = AtomicI32::new(0);
static RES_Y: AtomicI32 = AtomicI32::new(0);
static RES_W: AtomicI32 = AtomicI32::new(0);
static RES_H: AtomicI32 = AtomicI32::new(0);

/// 0=无 1=完成 2=取消
static EVENT: AtomicI32 = AtomicI32::new(0);
/// 0=普通取字复制 1=图内原位翻译（不写剪贴板）
static PICK_MODE: AtomicI32 = AtomicI32::new(0);

pub fn set_pick_mode_translate(on: bool) {
    PICK_MODE.store(if on { 1 } else { 0 }, Ordering::SeqCst);
}

pub fn take_pick_mode_translate() -> bool {
    PICK_MODE.swap(0, Ordering::SeqCst) == 1
}

fn norm(sx: i32, sy: i32, cx: i32, cy: i32) -> (i32, i32, i32, i32) {
    (
        sx.min(cx),
        sy.min(cy),
        (sx - cx).abs(),
        (sy - cy).abs(),
    )
}

unsafe extern "system" fn pick_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            SX.store(p.x, Ordering::SeqCst);
            SY.store(p.y, Ordering::SeqCst);
            SELF_DRAG.store(true, Ordering::SeqCst);
            SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if SELF_DRAG.load(Ordering::SeqCst) {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let (x, y, w, h) = norm(
                    SX.load(Ordering::SeqCst),
                    SY.load(Ordering::SeqCst),
                    p.x,
                    p.y,
                );
                paint_hole(hwnd, x, y, w, h);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if SELF_DRAG.load(Ordering::SeqCst) {
                SELF_DRAG.store(false, Ordering::SeqCst);
                let _ = ReleaseCapture();
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let (x, y, w, h) = norm(
                    SX.load(Ordering::SeqCst),
                    SY.load(Ordering::SeqCst),
                    p.x,
                    p.y,
                );
                RES_X.store(x, Ordering::SeqCst);
                RES_Y.store(y, Ordering::SeqCst);
                RES_W.store(w, Ordering::SeqCst);
                RES_H.store(h, Ordering::SeqCst);
                EVENT.store(1, Ordering::SeqCst);
                crate::app::post_pick_done();
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            EVENT.store(2, Ordering::SeqCst);
            crate::app::post_pick_done();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 == 0x1B {
                EVENT.store(2, Ordering::SeqCst);
                crate::app::post_pick_done();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // 热键拖框途中焦点/捕获被其他窗口抢走 -> 自动取消，避免卡在 SELF_DRAG=true
            if SELF_DRAG.swap(false, Ordering::SeqCst) {
                EVENT.store(2, Ordering::SeqCst);
                crate::app::post_pick_done();
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                FillRect(hdc, &rc, brush);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// 挖洞：窗口整体压暗，选区透出原画面
unsafe fn paint_hole(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let (vx, vy, vw, vh) = virtual_screen();
    // 窗口铺满虚拟桌面，坐标要换算成窗口坐标
    let lx = x - vx;
    let ly = y - vy;
    let full = CreateRectRgn(0, 0, vw, vh);
    let hole = CreateRectRgn(lx, ly, lx + w, ly + h);
    let _ = CombineRgn(HRGN(full.0), HRGN(full.0), HRGN(hole.0), RGN_DIFF);
    let _ = DeleteObject(HGDIOBJ(hole.0));
    if SetWindowRgn(hwnd, HRGN(full.0), BOOL(1)) == 0 {
        let _ = DeleteObject(HGDIOBJ(full.0));
    }
}

pub fn init(instance: isize) {
    unsafe {
        let hinst = HINSTANCE(instance as *mut _);
        let cls = wide("CopyCatPick");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pick_wndproc),
            hInstance: hinst,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: windows::core::PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

/// 懒创建遮罩窗口（第一次取字时才建，避免启动时影响系统）
unsafe fn ensure_window() -> bool {
    if H_PICK != 0 {
        return true;
    }
    let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
        .unwrap_or_default();
    let cls = wide("CopyCatPick");

    let (vx, vy, vw, vh) = virtual_screen();
    match CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        windows::core::PCWSTR(cls.as_ptr()),
        windows::core::PCWSTR::null(),
        WS_POPUP,
        vx,
        vy,
        vw,
        vh,
        None,
        None,
        HINSTANCE(hinst.0),
        None,
    ) {
        Ok(h) => {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), DIM_ALPHA, LWA_ALPHA);
            H_PICK = h.0 as isize;
            true
        }
        Err(_) => false,
    }
}

/// 显示遮罩（不抢焦点）
pub fn begin() {
    unsafe {
        if !ensure_window() {
            return;
        }
        let h = HWND(H_PICK as *mut _);
        let (vx, vy, vw, vh) = virtual_screen();

        EVENT.store(0, Ordering::SeqCst);
        SELF_DRAG.store(false, Ordering::SeqCst);
        ACTIVE.store(true, Ordering::SeqCst);

        let full = CreateRectRgn(0, 0, vw, vh);
        if SetWindowRgn(h, HRGN(full.0), BOOL(0)) == 0 {
            let _ = DeleteObject(HGDIOBJ(full.0));
        }

        let _ = SetWindowPos(
            h,
            HWND_TOPMOST,
            vx,
            vy,
            vw,
            vh,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
    }
}

/// 热键模式下需要抢焦点才能收到鼠标/键盘
pub fn begin_interactive() {
    begin();
    unsafe {
        if H_PICK == 0 {
            return;
        }
        let h = HWND(H_PICK as *mut _);
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(h);
        let _ = SetCursor(LoadCursorW(None, IDC_CROSS).unwrap_or_default());
    }
}

/// 由 hook 驱动的实时更新
pub fn set_rect(x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        if H_PICK == 0 {
            return;
        }
        paint_hole(HWND(H_PICK as *mut _), x, y, w, h);
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

pub fn end() {
    unsafe {
        if H_PICK == 0 {
            ACTIVE.store(false, Ordering::SeqCst);
            return;
        }
        let h = HWND(H_PICK as *mut _);
        SELF_DRAG.store(false, Ordering::SeqCst);
        let _ = ReleaseCapture();
        let _ = ShowWindow(h, SW_HIDE);
        let (_, _, vw, vh) = virtual_screen();
        let full = CreateRectRgn(0, 0, vw, vh);
        if SetWindowRgn(h, HRGN(full.0), BOOL(0)) == 0 {
            let _ = DeleteObject(HGDIOBJ(full.0));
        }
        let _ = GdiFlush();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}


pub fn take_event() -> i32 {
    EVENT.swap(0, Ordering::SeqCst)
}

pub fn take_rect() -> (i32, i32, i32, i32) {
    (
        RES_X.load(Ordering::SeqCst),
        RES_Y.load(Ordering::SeqCst),
        RES_W.load(Ordering::SeqCst),
        RES_H.load(Ordering::SeqCst),
    )
}


