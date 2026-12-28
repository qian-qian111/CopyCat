//! 托盘图标 + 右键菜单（纯 Win32，不依赖第三方库）
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::winutil::wide;

pub const WM_TRAY: u32 = WM_APP + 1;

pub const ID_PICK: usize = 1000;
pub const ID_TOGGLE: usize = 1001;
pub const ID_RELOAD: usize = 1003;
pub const ID_ABOUT: usize = 1004;
pub const ID_EXIT: usize = 1005;
pub const ID_SETTINGS: usize = 1008;
pub const ID_MAINWIN: usize = 1009;
pub const ID_TRANSLATE_PICK: usize = 1010;
pub const ID_TRANSLATE_CLOSE: usize = 1011;
pub const ID_AUTO_TRANSLATE: usize = 1012;
pub const ID_CHECK_UPDATE: usize = 1013;

static mut NID: Option<NOTIFYICONDATAW> = None;

unsafe fn make_icon() -> HICON {
    const S: i32 = 32;
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = S;
    bi.bmiHeader.biHeight = -S;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let dc = CreateCompatibleDC(None);
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = match CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(b) => b,
        Err(_) => {
            let _ = DeleteDC(dc);
            return HICON::default();
        }
    };
    if bits.is_null() {
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        return HICON::default();
    }
    let old = SelectObject(dc, HGDIOBJ(dib.0));

    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (S * S) as usize);
    let accent: u32 = 0xFF_2E_E0_D9; // BGRA
    for v in px.iter_mut() {
        *v = 0;
    }
    // 虚线取景框（四个角）+ 中间三条横线
    let b = 3;
    let arm = 9;
    for i in b..(S - b) {
        // 上边
        if i < b + arm || i > S - b - arm {
            px[(b * S + i) as usize] = accent;
        }
        // 下边
        if i < b + arm || i > S - b - arm {
            px[((S - b - 1) * S + i) as usize] = accent;
        }
        // 左边
        if i < b + arm || i > S - b - arm {
            px[(i * S + b) as usize] = accent;
        }
        // 右边
        if i < b + arm || i > S - b - arm {
            px[(i * S + (S - b - 1)) as usize] = accent;
        }
    }
    for yy in [11, 16, 21] {
        for x in 10..22 {
            px[(yy * S + x) as usize] = accent;
        }
    }

    SelectObject(dc, old);
    let _ = DeleteDC(dc);

    let mut ii = ICONINFO::default();
    ii.fIcon = BOOL(1);
    ii.hbmMask = dib;
    ii.hbmColor = dib;
    let icon = CreateIconIndirect(&ii).unwrap_or_default();
    let _ = DeleteObject(HGDIOBJ(dib.0));
    icon
}

pub fn add(hwnd: HWND) {
    unsafe {
        let icon = make_icon();
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = icon;
        let tip = wide("CopyCat · 按热键框选取字");
        for (i, c) in tip.iter().enumerate().take(127) {
            nid.szTip[i] = *c;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        NID = Some(nid);
    }
}

pub fn set_tooltip(text: &str) {
    unsafe {
        if let Some(ref mut nid) = NID {
            let t = wide(text);
            for c in nid.szTip.iter_mut() {
                *c = 0;
            }
            for (i, c) in t.iter().enumerate().take(127) {
                nid.szTip[i] = *c;
            }
            nid.uFlags = NIF_TIP;
            let _ = Shell_NotifyIconW(NIM_MODIFY, nid);
        }
    }
}

pub fn remove() {
    unsafe {
        if let Some(ref nid) = NID {
            let _ = Shell_NotifyIconW(NIM_DELETE, nid);
        }
        NID = None;
    }
}

pub fn popup_menu(hwnd: HWND, paused: bool, auto_translate: bool) -> Option<usize> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_PICK,
            PCWSTR(wide("✂ 立即取字（框选）").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_TRANSLATE_PICK,
            PCWSTR(wide("译 图内翻译（原位覆盖）").as_ptr()),
        );
        let auto_flags = if auto_translate {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            auto_flags,
            ID_AUTO_TRANSLATE,
            PCWSTR(wide("↻ 自动翻译（滚停防抖）").as_ptr()),
        );
        if crate::ui::translate_overlay::is_visible() {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_TRANSLATE_CLOSE,
                PCWSTR(wide("✕ 关闭译文覆盖层").as_ptr()),
            );
        }
        let toggle_label = if paused {
            "▶ 恢复取字"
        } else {
            "⏸ 暂停取字"
        };
        let _ = AppendMenuW(menu, MF_STRING, ID_TOGGLE, PCWSTR(wide(toggle_label).as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_MAINWIN,
            PCWSTR(wide("🪟 主界面 / 最近识别").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SETTINGS,
            PCWSTR(wide("⚙ 设置…").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_RELOAD,
            PCWSTR(wide("↻ 重新加载配置").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_CHECK_UPDATE,
            PCWSTR(wide("↻ 检查更新").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_ABOUT,
            PCWSTR(wide("? 使用说明").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, PCWSTR(wide("✕ 退出").as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);

        let _ = SetForegroundWindow(hwnd);
        let ret = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));

        let cmd = ret.0 as usize;
        if cmd == 0 {
            None
        } else {
            Some(cmd)
        }
    }
}

pub fn message_box(title: &str, body: &str) {
    unsafe {
        let t = wide(title);
        let b = wide(body);
        MessageBoxW(
            None,
            PCWSTR(b.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_OK | MB_ICONINFORMATION | MB_TOPMOST,
        );
    }
}
