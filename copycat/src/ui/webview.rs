//! WebView2 宿主封装：在给定父窗口里创建一个 WebView2 并加载内嵌 HTML。
//!
//! 前端页面（HTML/CSS/JS）用 include_str! 打进 exe，不依赖外部文件。
//! 通信方式：
//!   页面 → Rust： window.chrome.webview.postMessage({cmd: "..."})
//!   Rust → 页面： webview.ExecuteScript("window.__cc_xxx(...)")

use std::sync::mpsc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CoTaskMemPWSTR, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

pub struct WebView {
    pub controller: ICoreWebView2Controller,
    pub webview: ICoreWebView2,
}

fn user_data_dir() -> String {
    let dir = if crate::core::config::is_portable_mode() {
        crate::core::config::data_dir().join("WebView2")
    } else {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        std::path::PathBuf::from(base).join("CopyCat").join("WebView2")
    };
    let _ = std::fs::create_dir_all(&dir);
    dir.display().to_string()
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 在当前线程初始化 COM（WebView2 要求）。已初始化过也不报错。
pub fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// 在父窗口里创建 WebView2 并加载 HTML。必须在 UI 线程调用。
pub unsafe fn create(parent: HWND, html: &str) -> Result<WebView, String> {
    init_com();

    let ud = to_wide(&user_data_dir());
    let (tx, rx) = mpsc::channel::<(windows::core::Result<()>, Option<ICoreWebView2Environment>)>();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(ud.as_ptr()),
                None::<&ICoreWebView2EnvironmentOptions>,
                &handler,
            )
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, environment| {
            let _ = tx.send((error_code, environment));
            Ok(())
        }),
    )
    .map_err(|e| format!("WebView2 初始化失败（缺 WebView2 运行时？）: {e:?}"))?;

    let (err, env) = rx
        .try_recv()
        .map_err(|_| "WebView2 环境创建超时".to_string())?;
    err.map_err(|e| format!("WebView2 环境创建失败: {e}"))?;
    let env = env.ok_or_else(|| "WebView2 环境为空".to_string())?;

    let (tx, rx) = mpsc::channel::<(windows::core::Result<()>, Option<ICoreWebView2Controller>)>();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            env.CreateCoreWebView2Controller(parent, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, controller| {
            let _ = tx.send((error_code, controller));
            Ok(())
        }),
    )
    .map_err(|e| format!("WebView2 控制器创建失败: {e:?}"))?;

    let (err, ctrl) = rx
        .try_recv()
        .map_err(|_| "WebView2 控制器创建超时".to_string())?;
    err.map_err(|e| format!("WebView2 控制器创建失败: {e}"))?;
    let controller = ctrl.ok_or_else(|| "WebView2 控制器为空".to_string())?;

    let mut rc = RECT::default();
    let _ = GetClientRect(parent, &mut rc);
    let _ = controller.SetBounds(RECT { left: 0, top: 0, right: rc.right, bottom: rc.bottom });
    let _ = controller.SetIsVisible(true);

    let webview = controller
        .CoreWebView2()
        .map_err(|e| format!("WebView2 核心对象失败: {e}"))?;

    if let Ok(settings) = webview.Settings() {
        let _ = settings.SetAreDefaultContextMenusEnabled(false);
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetAreDevToolsEnabled(false);
        let _ = settings.SetIsZoomControlEnabled(false);
        let _ = settings.SetIsBuiltInErrorPageEnabled(false);
    }

    // 导航隔离：仅允许内嵌 NavigateToString 页面（data:text/html / about:blank），阻止外部跳转与弹窗。
    let mut nav_tok = windows::Win32::System::WinRT::EventRegistrationToken::default();
    let nav_handler = NavigationStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let mut uri = windows::core::PWSTR(std::ptr::null_mut());
            if args.Uri(&mut uri).is_ok() && !uri.0.is_null() {
                let s = CoTaskMemPWSTR::from(uri).to_string();
                let low = s.trim().to_ascii_lowercase();
                let allowed = low.is_empty()
                    || low == "about:blank"
                    || low.starts_with("data:text/html");
                if !allowed {
                    let _ = args.SetCancel(true);
                }
            }
        }
        Ok(())
    }));
    let _ = webview.add_NavigationStarting(&nav_handler, &mut nav_tok);

    let mut win_tok = windows::Win32::System::WinRT::EventRegistrationToken::default();
    let win_handler = NewWindowRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let _ = args.SetHandled(true);
        }
        Ok(())
    }));
    let _ = webview.add_NewWindowRequested(&win_handler, &mut win_tok);

    let html_w = to_wide(html);
    webview
        .NavigateToString(PCWSTR(html_w.as_ptr()))
        .map_err(|e| format!("WebView2 加载页面失败: {e}"))?;

    Ok(WebView { controller, webview })
}

/// 在页面里执行一段 JS（不关心返回值）。
pub unsafe fn eval(webview: &ICoreWebView2, script: &str) {
    let w = to_wide(script);
    let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
    let _ = webview.ExecuteScript(PCWSTR(w.as_ptr()), &handler);
}

/// 窗口尺寸变化时让 WebView 填满客户区。
pub unsafe fn resize(controller: &ICoreWebView2Controller, hwnd: HWND) {
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_ok() {
        let _ = controller.SetBounds(RECT { left: 0, top: 0, right: rc.right, bottom: rc.bottom });
    }
}

/// 注册“页面 → Rust”消息回调。回调在 UI 线程触发，消息内容是 JSON 字符串。
pub unsafe fn on_message<F>(webview: &ICoreWebView2, mut f: F) -> Result<(), String>
where
    F: FnMut(String) + 'static,
{
    let mut token = windows::Win32::System::WinRT::EventRegistrationToken::default();
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
        if let Some(args) = args {
            let mut ptr = windows::core::PWSTR(std::ptr::null_mut());
            if args.WebMessageAsJson(&mut ptr).is_ok() && !ptr.0.is_null() {
                let s = CoTaskMemPWSTR::from(ptr).to_string();
                f(s);
            }
        }
        Ok(())
    }));
    webview
        .add_WebMessageReceived(&handler, &mut token)
        .map_err(|e| format!("注册页面消息失败: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn wide_string_has_nul() {
        let w: Vec<u16> = super::to_wide("ab").to_vec();
        assert_eq!(w, vec![97, 98, 0]);
    }
}
