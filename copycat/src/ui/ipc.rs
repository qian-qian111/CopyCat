//! 主界面 WebView2 IPC 协议路由与状态 JSON 组装。

use serde_json::{json, Value};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, PostMessageW, ShowWindow, SW_MINIMIZE};

use crate::core::winutil::reveal_in_explorer;
use crate::core::{clipboard, config, diag, history, log};
use crate::input::hook;
use crate::ocr::{ai, paddle};
use crate::ui::{frame, mainwin, settings, toast};

pub fn state_json() -> String {
    let c = config::current();
    let items = history::list();
    let arr: Vec<Value> = items
        .iter()
        .map(|it| {
            json!({
                "engine": it.engine,
                "engine_label": history::engine_label(&it.engine),
                "time": history::fmt_time(it.time),
                "text": it.text,
            })
        })
        .collect();
    json!({
        "mode": c.ocr_mode,
        "hybrid": {
            "low_quality": c.ai_on_low_quality,
            "score": ((c.ai_fallback_score as f64) * 100.0).round() / 100.0,
            "math": c.ai_on_math_code,
            "suspicious": c.ai_on_suspicious,
        },
        "history": arr,
        "history_limit": c.history_limit,
        "paused": c.paused,
        "uia_first": c.uia_first,
        "engine": c.engine,
        "ocr_backend": paddle::backend_name(),
        "post_mode": c.post_mode,
        "preview_before_copy": c.preview_before_copy,
        "theme": c.theme,
        "portable": config::is_portable_mode(),
        "hotkey_pick": c.hotkey_pick,
        "hotkey_translate": c.hotkey_translate,
        "ai_configured": !c.ai_api_key.trim().is_empty(),
        "concat_mode": c.concat_mode,
        "concat_len": crate::app::concat_len(),
        "autostart": c.autostart,
    })
    .to_string()
}

pub unsafe fn handle_message(hwnd: HWND, msg: &str) {
    let Ok(v) = serde_json::from_str::<Value>(msg) else {
        return;
    };
    let cmd = v.get("cmd").and_then(|x| x.as_str()).unwrap_or("");
    match cmd {
        "ready" => {
            mainwin::push_state();
            if mainwin::take_pending_settings() {
                mainwin::push_settings();
            } else if mainwin::take_pending_preview_first() {
                mainwin::eval_js("window.__cc_focus_preview && window.__cc_focus_preview(0);");
            }
        }
        "set_post_mode" => {
            let pm = v.get("post_mode").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(pm, "general" | "oj_code" | "math_matrix" | "all") {
                config::update(|c| c.post_mode = pm.to_string());
                mainwin::reload_app();
                mainwin::push_state();
            }
        }
        "set_theme" => {
            let th = v.get("theme").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(th, "light" | "dark" | "system") {
                config::update(|c| c.theme = th.to_string());
                mainwin::push_state();
            }
        }
        "clear_log" => {
            log::clear();
            mainwin::push_log();
            let (x, y) = hook::cursor_pos();
            toast::show("✓ 日志已清空", true, x, y, 1400);
        }
        "update_history_copy" => {
            let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
            if !text.is_empty() {
                history::update_text(idx, text);
                match clipboard::set_text(text) {
                    Ok(()) => {
                        mainwin::push_state();
                        let (x, y) = hook::cursor_pos();
                        toast::show(
                            &format!("✓ 已复制（{} 字）", text.chars().count()),
                            true,
                            x,
                            y,
                            1500,
                        );
                    }
                    Err(e) => {
                        let (x, y) = hook::cursor_pos();
                        toast::show(&format!("✕ {e}"), false, x, y, 2000);
                    }
                }
            }
        }
        "set_mode" => {
            let mode = v.get("mode").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(mode, "local" | "hybrid" | "ai") {
                config::update(|c| c.ocr_mode = mode.to_string());
                mainwin::reload_app();
                mainwin::push_state();
            }
        }
        "set_hybrid" => {
            config::update(|c| {
                if let Some(b) = v.get("low_quality").and_then(|x| x.as_bool()) {
                    c.ai_on_low_quality = b;
                }
                if let Some(f) = v.get("score").and_then(|x| x.as_f64()) {
                    c.ai_fallback_score = (f as f32).clamp(0.0, 1.0);
                }
                if let Some(b) = v.get("math").and_then(|x| x.as_bool()) {
                    c.ai_on_math_code = b;
                }
                if let Some(b) = v.get("suspicious").and_then(|x| x.as_bool()) {
                    c.ai_on_suspicious = b;
                }
            });
            mainwin::reload_app();
            mainwin::push_state();
        }
        "pick" => crate::app::start_pick(),
        "drag" => frame::begin_drag(hwnd),
        "minimize" => {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        "load_settings" => mainwin::push_settings(),
        "save" => {
            if let Some(cfg) = v.get("cfg") {
                let c = settings::save_from_cfg(cfg);
                log::log(&format!(
                    "settings saved via UI (engine={}, uia_first={})",
                    c.engine, c.uia_first
                ));
            }
            mainwin::reload_app();
            mainwin::push_state();
            mainwin::eval_js("window.__cc_saved && window.__cc_saved();");
        }
        "fetch_models" => {
            let base_url = v.get("base_url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let api_key = v.get("api_key").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let allow_http = v
                .get("allow_insecure_http")
                .and_then(|x| x.as_bool())
                .unwrap_or_else(|| config::current().allow_insecure_http);
            settings::fetch_models(hwnd, base_url, api_key, allow_http);
        }
        "test_ai" => {
            let base_url = v.get("base_url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let api_key = v.get("api_key").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let model = v.get("model").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let allow_http = v
                .get("allow_insecure_http")
                .and_then(|x| x.as_bool())
                .unwrap_or_else(|| config::current().allow_insecure_http);
            settings::test_ai(hwnd, base_url, api_key, model, allow_http);
        }
        "refresh" => mainwin::push_state(),
        "set_concat" => {
            let on = v.get("on").and_then(|x| x.as_bool()).unwrap_or(false);
            config::update(|c| c.concat_mode = on);
            if !on {
                crate::app::clear_concat();
            }
            mainwin::reload_app();
            mainwin::push_state();
        }
        "clear_concat" => {
            crate::app::clear_concat();
            mainwin::push_state();
        }
        "translate" => {
            let lang = v.get("lang").and_then(|x| x.as_str()).unwrap_or("zh").to_string();
            let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            let inline_text = v
                .get("text")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty());
            let source_text = inline_text.or_else(|| {
                history::list()
                    .get(idx)
                    .map(|it| it.text.clone())
                    .filter(|s| !s.trim().is_empty())
            });
            match source_text {
                Some(text) => {
                    let h_val = hwnd.0 as isize;
                    let lang2 = lang.clone();
                    std::thread::spawn(move || {
                        let cfg = config::current();
                        let payload = match ai::translate_text(&cfg, &text, &lang2) {
                            Ok(t) => json!({"ok": true, "text": t, "lang": lang2, "index": idx}).to_string(),
                            Err(e) => json!({"ok": false, "error": e, "lang": lang2, "index": idx}).to_string(),
                        };
                        let boxed = Box::into_raw(Box::new(payload));
                        if PostMessageW(
                            HWND(h_val as *mut _),
                            mainwin::MSG_TRANSLATE_RESULT,
                            WPARAM(0),
                            LPARAM(boxed as isize),
                        )
                        .is_err()
                        {
                            drop(Box::from_raw(boxed));
                        }
                    });
                }
                None => {
                    let payload = json!({"ok": false, "error": "没有可翻译的文字", "lang": lang, "index": idx}).to_string();
                    mainwin::eval_js(&format!("window.__cc_translate && window.__cc_translate({payload});"));
                }
            }
        }
        "copy_text" => {
            let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
            if !text.is_empty() && clipboard::set_text(text).is_ok() {
                let (x, y) = hook::cursor_pos();
                toast::show("✓ 已复制", true, x, y, 1400);
            }
        }
        "export_history" => {
            let count = history::list().len();
            let payload = match history::export_to_file() {
                Ok(p) => {
                    log::log(&format!("history exported to {}", p.display()));
                    let (x, y) = hook::cursor_pos();
                    toast::show(&format!("✓ 已导出 {count} 条历史 → exports 文件夹"), true, x, y, 2200);
                    reveal_in_explorer(&p);
                    json!({"ok": true, "path": p.display().to_string(), "count": count}).to_string()
                }
                Err(e) => json!({"ok": false, "error": e}).to_string(),
            };
            mainwin::eval_js(&format!("window.__cc_history_exported && window.__cc_history_exported({payload});"));
        }
        "import_history" => {
            let data = v.get("data").and_then(|x| x.as_str()).unwrap_or("");
            let limit = config::current().history_limit;
            let payload = match history::import_json(data, limit) {
                Ok(n) => {
                    mainwin::push_state();
                    let (x, y) = hook::cursor_pos();
                    toast::show(&format!("✓ 已导入 {n} 条历史"), true, x, y, 1800);
                    json!({"ok": true, "count": n}).to_string()
                }
                Err(e) => json!({"ok": false, "error": e}).to_string(),
            };
            mainwin::eval_js(&format!("window.__cc_import_result && window.__cc_import_result({payload});"));
        }
        "export_diag" => {
            let payload = match diag::export_bundle(paddle::backend_name()) {
                Ok(p) => {
                    log::log(&format!("diagnostics exported to {}", p.display()));
                    let (x, y) = hook::cursor_pos();
                    toast::show("✓ 诊断包已生成 → exports 文件夹", true, x, y, 2200);
                    reveal_in_explorer(&p);
                    json!({"ok": true, "path": p.display().to_string()}).to_string()
                }
                Err(e) => json!({"ok": false, "error": e}).to_string(),
            };
            mainwin::eval_js(&format!("window.__cc_diag_result && window.__cc_diag_result({payload});"));
        }
        "open_log" | "get_log" => mainwin::push_log(),
        "copy_log" => {
            let text = log::tail(3000);
            if clipboard::set_text(&text).is_ok() {
                let (x, y) = hook::cursor_pos();
                toast::show("✓ 日志已复制到剪贴板", true, x, y, 1400);
            }
        }
        "open_log_folder" => reveal_in_explorer(&log::path()),
        "check_update" => settings::check_update(hwnd),
        "open_release_url" => {
            let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
            if let Err(e) = crate::core::update::open_release_page(url) {
                let (x, y) = hook::cursor_pos();
                toast::show(&format!("✕ {e}"), false, x, y, 2200);
            }
        }
        "copy_history" => {
            if let Some(i) = v.get("index").and_then(|x| x.as_u64()) {
                let items = history::list();
                if let Some(it) = items.get(i as usize) {
                    match clipboard::set_text(&it.text) {
                        Ok(()) => {
                            let (x, y) = hook::cursor_pos();
                            toast::show(
                                &format!("✓ 已恢复历史记录（{} 字）", it.text.chars().count()),
                                true,
                                x,
                                y,
                                1500,
                            );
                        }
                        Err(e) => {
                            let (x, y) = hook::cursor_pos();
                            toast::show(&format!("✕ {e}"), false, x, y, 2000);
                        }
                    }
                }
            }
        }
        "clear_history" => {
            history::clear();
            mainwin::push_state();
        }
        "close" => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}
