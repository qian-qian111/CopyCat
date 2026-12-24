//! 主界面窗口生命周期与 WebView2 桥接（无 `static mut`，UI 线程独占 WebView）。
//! IPC 命令处理见 `ui/ipc.rs`。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use serde_json::json;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::config::Config;
use crate::core::winutil::wide;
use crate::core::log;
use crate::ui::{frame, ipc, settings, webview};

const MSG_UI_MSG: u32 = WM_APP + 60;
const MSG_UI_REFRESH: u32 = WM_APP + 61;
pub const MSG_TRANSLATE_RESULT: u32 = WM_APP + 62;

static H_MAINWIN: AtomicIsize = AtomicIsize::new(0);
static H_APP: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static PENDING_SETTINGS: AtomicBool = AtomicBool::new(false);
static PENDING_PREVIEW_FIRST: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WEBVIEW: RefCell<Option<webview::WebView>> = const { RefCell::new(None) };
}

pub(crate) fn take_pending_settings() -> bool {
    PENDING_SETTINGS.swap(false, Ordering::SeqCst)
}

pub(crate) fn take_pending_preview_first() -> bool {
    PENDING_PREVIEW_FIRST.swap(false, Ordering::SeqCst)
}

pub fn open_settings(app_hwnd: HWND) {
    let h_val = H_MAINWIN.load(Ordering::SeqCst);
    if h_val == 0 {
        PENDING_SETTINGS.store(true, Ordering::SeqCst);
        open(app_hwnd);
        return;
    }
    unsafe {
        let h = HWND(h_val as *mut _);
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = SetForegroundWindow(h);
        push_state();
        push_settings();
    }
}

pub fn open_preview_first(app_hwnd: HWND) {
    let h_val = H_MAINWIN.load(Ordering::SeqCst);
    if h_val == 0 {
        PENDING_PREVIEW_FIRST.store(true, Ordering::SeqCst);
        open(app_hwnd);
        return;
    }
    unsafe {
        let h = HWND(h_val as *mut _);
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = SetForegroundWindow(h);
        push_state();
        eval_js("window.__cc_focus_preview && window.__cc_focus_preview(0);");
    }
}

pub fn open(app_hwnd: HWND) {
    let h_val = H_MAINWIN.load(Ordering::SeqCst);
    if h_val != 0 {
        unsafe {
            let h = HWND(h_val as *mut _);
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
            push_state();
        }
        return;
    }
    H_APP.store(app_hwnd.0 as isize, Ordering::SeqCst);

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = wide("CopyCatMainUI");
        if !REGISTERED.swap(true, Ordering::SeqCst) {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(mainwin_wndproc),
                hInstance: HINSTANCE(hinst.0),
                lpszClassName: PCWSTR(cls.as_ptr()),
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
        }

        let dpi = GetDpiForSystem().max(96);
        let sc = move |v: i32| ((v as f32) * dpi as f32 / 96.0) as i32;
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let w = sc(920).min((sw - 24).max(640));
        let h = sc(660).min((sh - 48).max(500));
        let x = ((sw - w) / 2).max(0);
        let y = ((sh - h) / 2).max(0);

        let title = wide("CopyCat 取字");
        let hwnd = match CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            w,
            h,
            None,
            None,
            HINSTANCE(hinst.0),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::log(&format!("mainwin create failed: {e}"));
                return;
            }
        };
        H_MAINWIN.store(hwnd.0 as isize, Ordering::SeqCst);
        frame::decorate(hwnd);

        match webview::create(hwnd, include_str!(concat!(env!("OUT_DIR"), "/main_bundled.html"))) {
            Ok(wv) => {
                let target_h = hwnd.0 as isize;
                let _ = webview::on_message(&wv.webview, move |msg| {
                    let boxed = Box::into_raw(Box::new(msg));
                    if PostMessageW(
                        HWND(target_h as *mut _),
                        MSG_UI_MSG,
                        WPARAM(0),
                        LPARAM(boxed as isize),
                    )
                    .is_err()
                    {
                        drop(Box::from_raw(boxed));
                    }
                });
                WEBVIEW.with(|slot| {
                    *slot.borrow_mut() = Some(wv);
                });
            }
            Err(e) => {
                log::log(&format!("mainwin webview failed: {e}"));
                let title = wide("CopyCat");
                let body = wide(
                    "无法创建图形界面：未检测到 Microsoft Edge WebView2 运行时。\n\
                     （取字热键和托盘仍可正常使用）\n\n\
                     是否直接用记事本打开 config.txt 进行配置？",
                );
                let r = MessageBoxW(
                    None,
                    PCWSTR(body.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST,
                );
                if r == IDYES {
                    let cfg_p = crate::core::config::config_path();
                    if !cfg_p.exists() {
                        Config::default().save();
                    }
                    let _ = std::process::Command::new("notepad.exe").arg(&cfg_p).spawn();
                }
                let _ = DestroyWindow(hwnd);
                return;
            }
        }

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 历史或配置变化时刷新主界面（可在任意线程调用）。
pub fn notify_changed() {
    let h = H_MAINWIN.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), MSG_UI_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) unsafe fn eval_js(script: &str) {
    WEBVIEW.with(|slot| {
        if let Some(wv) = slot.borrow().as_ref() {
            webview::eval(&wv.webview, script);
        }
    });
}

pub(crate) unsafe fn push_state() {
    let script = format!("window.__cc_update && window.__cc_update({});", ipc::state_json());
    eval_js(&script);
}

pub(crate) unsafe fn push_log() {
    let p = log::path();
    let body = json!({
        "path": p.display().to_string(),
        "text": log::tail(400),
    })
    .to_string();
    eval_js(&format!("window.__cc_log && window.__cc_log({body});"));
}

pub(crate) unsafe fn push_settings() {
    let script = format!(
        "window.__cc_settings_open && window.__cc_settings_open({});",
        settings::config_payload()
    );
    eval_js(&script);
}

pub(crate) unsafe fn reload_app() {
    let h = H_APP.load(Ordering::SeqCst);
    if h != 0 {
        let _ = PostMessageW(HWND(h as *mut _), crate::app::MSG_RELOAD, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn mainwin_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        MSG_UI_MSG => {
            let s = *Box::from_raw(lp.0 as *mut String);
            ipc::handle_message(hwnd, &s);
            LRESULT(0)
        }
        MSG_UI_REFRESH => {
            push_state();
            LRESULT(0)
        }
        MSG_TRANSLATE_RESULT => {
            let payload = *Box::from_raw(lp.0 as *mut String);
            eval_js(&format!(
                "window.__cc_translate && window.__cc_translate({payload});"
            ));
            LRESULT(0)
        }
        settings::MSG_AI_RESULT => {
            let payload = *Box::from_raw(lp.0 as *mut String);
            eval_js(&format!(
                "window.__cc_result && window.__cc_result({payload});"
            ));
            LRESULT(0)
        }
        WM_SIZE => {
            WEBVIEW.with(|slot| {
                if let Some(wv) = slot.borrow().as_ref() {
                    webview::resize(&wv.controller, hwnd);
                }
            });
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = lp.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let dpi = GetDpiForSystem().max(96) as f32 / 96.0;
                (*info).ptMinTrackSize.x = (760.0 * dpi) as i32;
                (*info).ptMinTrackSize.y = (520.0 * dpi) as i32;
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            WEBVIEW.with(|slot| {
                *slot.borrow_mut() = None;
            });
            H_MAINWIN.store(0, Ordering::SeqCst);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
