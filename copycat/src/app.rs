//! 应用层（薄宿主）：单实例、隐藏消息窗口、热键/托盘分发、钩子轮询线程。
//! 取字识别与后处理逻辑见 `pipeline.rs`。

use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::overlay;
use crate::core::winutil::wide;
use crate::core::{config, history, log};
use crate::input::{hook, hotkey, rawinput};
use crate::ocr::{paddle, winocr};
use crate::pipeline;
use crate::ui::{mainwin, toast, translate_overlay, tray};

const MIN_AREA: i32 = 6;

const MSG_OVERLAY_SHOW: u32 = WM_APP + 10;
const MSG_OVERLAY_HIDE: u32 = WM_APP + 11;
const MSG_OVERLAY_RECT: u32 = WM_APP + 12;
const MSG_PICK_DONE: u32 = WM_APP + 20;
/// 设置保存或配置变更后通知主窗口刷新热键与钩子参数
pub const MSG_RELOAD: u32 = WM_APP + 30;
/// 预览确认模式下通知 UI 线程弹出主界面并聚焦最新一条可编辑预览
pub const MSG_OPEN_PREVIEW: u32 = WM_APP + 31;

static RECT_X: AtomicI32 = AtomicI32::new(0);
static RECT_Y: AtomicI32 = AtomicI32::new(0);
static RECT_W: AtomicI32 = AtomicI32::new(0);
static RECT_H: AtomicI32 = AtomicI32::new(0);
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static TRANS_SOURCE: Mutex<(isize, RECT)> = Mutex::new((
    0,
    RECT { left: 0, top: 0, right: 0, bottom: 0 },
));

pub fn post_pick_done() {
    let h = MAIN_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), MSG_PICK_DONE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn post_open_preview() {
    let h = MAIN_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), MSG_OPEN_PREVIEW, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn concat_len() -> usize {
    pipeline::concat_len()
}

pub fn clear_concat() {
    pipeline::clear_concat();
}

/// 供热键及主界面「立即取字」按钮调用
pub fn start_pick() {
    let c = config::current();
    if c.paused {
        let (x, y) = hook::cursor_pos();
        toast::show("取字已暂停，托盘菜单可恢复", false, x, y, 1400);
        return;
    }
    overlay::set_pick_mode_translate(false);
    log::log("start_hotkey_pick");
    overlay::begin_interactive();
}

/// 供热键 `Alt+T` 及托盘「图内翻译（原位覆盖）」调用（不覆盖剪贴板）
pub fn start_translate_pick() {
    if translate_overlay::is_visible() {
        translate_overlay::hide();
    }
    let src = translate_overlay::capture_source_window();
    if let Ok(mut g) = TRANS_SOURCE.lock() {
        *g = src;
    }
    overlay::set_pick_mode_translate(true);
    log::log(&format!("start_translate_pick src_hwnd={}", src.0));
    overlay::begin_interactive();
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            handle_command(hwnd, (wp.0 & 0xFFFF) as usize);
            LRESULT(0)
        }
        tray::WM_TRAY => {
            let ev = lp.0 as u32;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                let c = config::current();
                if let Some(cmd) = tray::popup_menu(hwnd, c.paused, c.auto_translate) {
                    handle_command(hwnd, cmd);
                }
            } else if ev == WM_LBUTTONDBLCLK {
                handle_command(hwnd, tray::ID_MAINWIN);
            }
            LRESULT(0)
        }
        hotkey::WM_HK => {
            let id = hotkey::hotkey_id(wp);
            log::log(&format!("hotkey id={id} (raw_lp=0x{:x})", lp.0));
            match id {
                hotkey::HK_PICK => start_pick(),
                hotkey::HK_TOGGLE => handle_command(hwnd, tray::ID_TOGGLE),
                hotkey::HK_TRANSLATE => start_translate_pick(),
                _ => {}
            }
            LRESULT(0)
        }
        MSG_OVERLAY_SHOW => {
            overlay::begin();
            LRESULT(0)
        }
        MSG_OVERLAY_RECT => {
            overlay::set_rect(
                RECT_X.load(Ordering::Relaxed),
                RECT_Y.load(Ordering::Relaxed),
                RECT_W.load(Ordering::Relaxed),
                RECT_H.load(Ordering::Relaxed),
            );
            LRESULT(0)
        }
        MSG_OVERLAY_HIDE => {
            overlay::end();
            LRESULT(0)
        }
        MSG_PICK_DONE => {
            let ev = overlay::take_event();
            let for_translate = overlay::take_pick_mode_translate();
            overlay::end();
            if ev == 1 {
                let (x, y, w, h) = overlay::take_rect();
                log::log(&format!(
                    "pick done rect=({x},{y},{w},{h}) translate={for_translate}"
                ));
                if w >= MIN_AREA && h >= MIN_AREA {
                    if for_translate {
                        let (src_hwnd, src_rect) = TRANS_SOURCE
                            .lock()
                            .map(|g| *g)
                            .unwrap_or((0, RECT::default()));
                        pipeline::spawn_translate_overlay(x, y, w, h, src_hwnd, src_rect);
                    } else {
                        pipeline::spawn_ocr(x, y, w, h);
                    }
                }
            } else if ev == 2 {
                log::log("pick cancelled");
            }
            LRESULT(0)
        }
        MSG_RELOAD => {
            reload_config(hwnd);
            LRESULT(0)
        }
        MSG_OPEN_PREVIEW => {
            mainwin::open_preview_first(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            translate_overlay::hide();
            tray::remove();
            hook::uninstall_hook();
            hotkey::unregister(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        // Raw Input：必须交给 DefWindowProcW，否则系统不再送后续输入
        WM_INPUT => {
            rawinput::handle(lp);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn handle_command(hwnd: HWND, cmd: usize) {
    match cmd {
        tray::ID_PICK => start_pick(),
        tray::ID_TRANSLATE_PICK => start_translate_pick(),
        tray::ID_TRANSLATE_CLOSE => {
            translate_overlay::disarm_auto_lock("tray_close");
            translate_overlay::hide();
        }
        tray::ID_AUTO_TRANSLATE => {
            let c = config::update(|c| c.auto_translate = !c.auto_translate);
            if !c.auto_translate {
                translate_overlay::disarm_auto_lock("tray_toggle_off");
            }
            let (x, y) = hook::cursor_pos();
            toast::show(
                if c.auto_translate {
                    "↻ 自动翻译已开启（先 Alt+T 框定阅读区）"
                } else {
                    "自动翻译已关闭"
                },
                true,
                x,
                y,
                2000,
            );
            mainwin::notify_changed();
        }
        tray::ID_TOGGLE => {
            let c = config::update(|c| c.paused = !c.paused);
            hook::ENABLED.store(!c.paused, Ordering::Relaxed);
            tray::set_tooltip(if c.paused {
                "CopyCat · 已暂停"
            } else {
                "CopyCat · Alt+右键拖动取字"
            });
            let (x, y) = hook::cursor_pos();
            toast::show(
                if c.paused { "⏸ 已暂停取字" } else { "▶ 取字已开启" },
                true,
                x,
                y,
                1400,
            );
        }
        tray::ID_MAINWIN => mainwin::open(hwnd),
        tray::ID_SETTINGS => mainwin::open_settings(hwnd),
        tray::ID_RELOAD => reload_config(hwnd),
        tray::ID_CHECK_UPDATE => {
            let Some(guard) = crate::core::update::try_begin_check() else {
                let (x, y) = hook::cursor_pos();
                toast::show("正在检查更新，请稍候…", true, x, y, 1400);
                return;
            };
            std::thread::spawn(move || {
                let _guard = guard;
                let (x, y) = hook::cursor_pos();
                match crate::core::update::check_latest() {
                    Ok(info) if info.has_update => {
                        let notes = if info.notes_preview.is_empty() {
                            String::new()
                        } else {
                            format!("\n\n更新摘要：\n{}", info.notes_preview)
                        };
                        let text = format!(
                            "发现新版本：{}\n当前版本：v{}{}\n\n是否用浏览器打开官方下载页？",
                            info.latest_tag, info.current_version, notes
                        );
                        let t = wide("CopyCat 检查更新");
                        let b = wide(&text);
                        let ans = unsafe {
                            MessageBoxW(
                                None,
                                PCWSTR(b.as_ptr()),
                                PCWSTR(t.as_ptr()),
                                MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST,
                            )
                        };
                        if ans == IDYES {
                            if let Err(e) = crate::core::update::open_release_page(&info.html_url) {
                                tray::message_box("CopyCat 检查更新", &format!("打开下载页失败：{e}"));
                            }
                        }
                    }
                    Ok(info) => {
                        log::log(&format!(
                            "update check: up to date (current=v{}, latest={})",
                            info.current_version, info.latest_tag
                        ));
                        toast::show(
                            &format!("✓ 当前已是最新版本 v{}", info.current_version),
                            true,
                            x,
                            y,
                            2200,
                        );
                    }
                    Err(e) => {
                        log::log(&format!("update check failed: {e}"));
                        tray::message_box("CopyCat 检查更新", &format!("检查更新失败：{e}"));
                    }
                }
            });
        }
        tray::ID_ABOUT => {
            let langs = winocr::available_languages();
            let c = config::current();
            tray::message_box(
                "CopyCat 使用说明",
                &format!(
                    "【主要用法】\n\
                     按住 Alt 不放 → 按鼠标右键拖一个框 → 松开右键\n\
                     框里的文字自动进剪贴板，去任意地方 Ctrl+V 粘贴。\n\n\
                     普通右键（不按 Alt）完全不受影响。\n\n\
                     【备用热键】\n\
                     {} = 弹出框选遮罩，然后左键拖框\n\
                     {} = 图内翻译（原位贴纸覆盖，不碰剪贴板）\n\
                     {} = 暂停 / 恢复\n\
                     按 Esc 可取消。\n\n\
                     【取字方式】\n\
                     先读界面文本（UI Automation），拿不到再走原生 ONNX ({}) / Windows OCR；\n\
                     混合模式下遇到低质量、数学公式或手写内容时调用视觉 AI。\n\n\
                     【识别历史】主界面保留最近 {} 次结果。\n\
                     配置文件：{}\n\
                     系统 OCR 语言：{}",
                    c.hotkey_pick,
                    c.hotkey_translate,
                    c.hotkey_toggle,
                    paddle::backend_name(),
                    c.history_limit,
                    config::config_path().display(),
                    if langs.is_empty() {
                        "未检测到".to_string()
                    } else {
                        langs.join(", ")
                    }
                ),
            );
        }
        tray::ID_EXIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        _ => {}
    }
}

fn reload_config(hwnd: HWND) {
    let c = config::reload();
    hook::THRESHOLD.store(c.drag_threshold, Ordering::Relaxed);
    hook::SUPPRESS_MENU.store(c.suppress_menu, Ordering::Relaxed);
    hook::ENABLED.store(!c.paused, Ordering::Relaxed);
    hotkey::unregister(hwnd);
    let pick_spec = hotkey::register_pick_with_fallback(hwnd, &c.hotkey_pick);
    let toggle_ok = hotkey::parse_public(&c.hotkey_toggle)
        .map(|(m, v)| unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                hotkey::HK_TOGGLE,
                m,
                v,
            )
            .is_ok()
        })
        .unwrap_or(false);
    let trans_ok = hotkey::parse_public(&c.hotkey_translate)
        .map(|(m, v)| unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                hotkey::HK_TRANSLATE,
                m,
                v,
            )
            .is_ok()
        })
        .unwrap_or(false);
    log::log(&format!(
        "hotkeys re-registered: pick={pick_spec:?} toggle={toggle_ok} ({}) translate={trans_ok} ({})",
        c.hotkey_toggle, c.hotkey_translate
    ));
    mainwin::notify_changed();
    let (x, y) = hook::cursor_pos();
    toast::show("↻ 配置已重新加载", true, x, y, 1400);
}

pub fn run() {
    unsafe {
        log::log("=== CopyCat starting ===");

        let name = wide("CopyCat_SingleInstance");
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(_m) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    log::log("already running -> bring existing window to front");
                    let cls = wide("CopyCatMain");
                    if let Ok(h) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
                        let _ = PostMessageW(h, WM_COMMAND, WPARAM(tray::ID_MAINWIN), LPARAM(0));
                    }
                    return;
                }
            }
            Err(e) => log::log(&format!("CreateMutexW failed: {e}")),
        }

        config::migrate_legacy_plain_key();
        let c = config::reload();
        log::log(&format!("config: paused={}", c.paused));
        hook::THRESHOLD.store(c.drag_threshold, Ordering::Relaxed);
        hook::SUPPRESS_MENU.store(c.suppress_menu, Ordering::Relaxed);
        hook::ENABLED.store(!c.paused, Ordering::Relaxed);
        history::load(c.history_limit);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );

        let cls = wide("CopyCatMain");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let title = wide("CopyCat");
        let hwnd = match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            windows::Win32::Foundation::HINSTANCE(hinst.0),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::log(&format!("CreateWindowExW failed: {e}"));
                tray::message_box("CopyCat", "创建窗口失败");
                return;
            }
        };
        MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

        overlay::init(hinst.0 as isize);
        toast::init(hinst.0 as isize);
        translate_overlay::init(hinst.0 as isize);
        tray::add(hwnd);

        let pick_spec = match hotkey::register_pick_with_fallback(hwnd, &c.hotkey_pick) {
            Some(spec) => {
                log::log(&format!("pick hotkey = {spec}"));
                spec
            }
            None => {
                log::log("no pick hotkey available");
                String::new()
            }
        };
        if let Some((m, v)) = hotkey::parse_public(&c.hotkey_toggle) {
            let toggle_ok = windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                hotkey::HK_TOGGLE,
                m,
                v,
            )
            .is_ok();
            log::log(&format!(
                "toggle hotkey ({}) registered = {toggle_ok}",
                c.hotkey_toggle
            ));
        } else {
            log::log(&format!("toggle hotkey invalid: {}", c.hotkey_toggle));
        }
        if let Some((m, v)) = hotkey::parse_public(&c.hotkey_translate) {
            let trans_ok = windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                hotkey::HK_TRANSLATE,
                m,
                v,
            )
            .is_ok();
            log::log(&format!(
                "translate hotkey ({}) registered = {trans_ok}",
                c.hotkey_translate
            ));
        } else {
            log::log(&format!("translate hotkey invalid: {}", c.hotkey_translate));
        }

        let raw_ok = rawinput::register(hwnd);
        log::log(&format!("rawinput registered = {raw_ok}"));

        let hook_ok = hook::install_hook();
        log::log(&format!("low-level hook installed = {hook_ok}"));

        if paddle::available() {
            log::log(&format!("ocr backend = {}", paddle::backend_name()));
            std::thread::spawn(|| {
                let t0 = std::time::Instant::now();
                paddle::warmup();
                log::log(&format!(
                    "engine warmup done in {} ms",
                    t0.elapsed().as_millis()
                ));
            });
        } else {
            log::log("native ocr engine not available");
        }

        let hwnd_val = hwnd.0 as isize;
        std::thread::spawn(move || {
            log::log("polling worker started");
            let mut last_move: (i32, i32, i32, i32) = (-1, -1, -1, -1);
            let mut ticks: u32 = 0;

            loop {
                hook::tick();
                ticks = ticks.wrapping_add(1);
                if ticks % 3 == 0 {
                    translate_overlay::poll_auto_hide();
                    if let Some((ax, ay, aw, ah, asrc, arc)) =
                        translate_overlay::poll_auto_retranslate()
                    {
                        pipeline::spawn_auto_translate_overlay(ax, ay, aw, ah, asrc, arc);
                    }
                }
                match hook::take() {
                    hook::Ev::None => {}
                    hook::Ev::Start => {
                        log::log("DRAG START");
                        last_move = (-1, -1, -1, -1);
                        let _ = PostMessageW(
                            HWND(hwnd_val as *mut _),
                            MSG_OVERLAY_SHOW,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    hook::Ev::Move(x, y, w, h) => {
                        if (x, y, w, h) != last_move {
                            last_move = (x, y, w, h);
                            RECT_X.store(x, Ordering::Relaxed);
                            RECT_Y.store(y, Ordering::Relaxed);
                            RECT_W.store(w, Ordering::Relaxed);
                            RECT_H.store(h, Ordering::Relaxed);
                            let _ = PostMessageW(
                                HWND(hwnd_val as *mut _),
                                MSG_OVERLAY_RECT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    hook::Ev::Finish(x, y, w, h) => {
                        log::log(&format!("DRAG FINISH ({x},{y},{w},{h})"));
                        let _ = PostMessageW(
                            HWND(hwnd_val as *mut _),
                            MSG_OVERLAY_HIDE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                        if w >= MIN_AREA && h >= MIN_AREA {
                            pipeline::spawn_ocr(x, y, w, h);
                        }
                    }
                    hook::Ev::Cancel => {
                        log::log("DRAG CANCEL");
                        let _ = PostMessageW(
                            HWND(hwnd_val as *mut _),
                            MSG_OVERLAY_HIDE,
                            WPARAM(1),
                            LPARAM(0),
                        );
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });

        if pick_spec.is_empty() {
            log::log("pick hotkey not registered");
        }
        if !c.paused {
            let (x, y) = hook::cursor_pos();
            toast::show(
                "CopyCat 已就绪 · 按住 Alt 用右键拖框取字",
                true,
                x,
                y,
                2600,
            );
        }

        if c.auto_check_update {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(3));
                match crate::core::update::check_latest() {
                    Ok(info) if info.has_update => {
                        log::log(&format!(
                            "auto update check: new release {} (current=v{})",
                            info.latest_tag, info.current_version
                        ));
                        let (x, y) = hook::cursor_pos();
                        toast::show(
                            &format!("发现新版本 {} · 右键托盘或打开设置更新", info.latest_tag),
                            true,
                            x,
                            y,
                            3600,
                        );
                    }
                    Ok(_) => {}
                    Err(e) => log::log(&format!("auto update check skipped: {e}")),
                }
            });
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log::log("=== CopyCat exited ===");
    }
}
