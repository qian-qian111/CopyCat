//! 无边框窗口的辅助：Win11 圆角 + DWM 阴影 + 从页面发起拖动。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, HTCAPTION, WM_NCLBUTTONDOWN};
use windows::Win32::Foundation::{LPARAM, WPARAM};

#[repr(C)]
struct Margins {
    l: i32,
    r: i32,
    t: i32,
    b: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmExtendFrameIntoClientArea(hwnd: HWND, margins: *const Margins) -> i32;
}

/// 给无边框窗口加上 Win11 的圆角 + DWM 阴影（Win10 上会自动退回直角，不报错）。
pub unsafe fn decorate(hwnd: HWND) {
    let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &pref as *const _ as *const core::ffi::c_void,
        std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
    );
    // 1px 的 DWM 边框扩展：让无边框窗口也带系统阴影
    let m = Margins { l: 1, r: 1, t: 1, b: 1 };
    let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
}

/// 页面里按下标题栏时调用：把窗口进入系统自带的“拖动移动”循环。
pub unsafe fn begin_drag(hwnd: HWND) {
    let _ = ReleaseCapture();
    let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
}
