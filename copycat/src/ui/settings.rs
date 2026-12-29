//! 「设置」视图（主界面同一个 WebView2 窗口里的第二个页面）的数据与命令处理。
//!
//! 页面在 `assets/main.html` 的 `#settingsView`。这里不做窗口，只负责：
//!   - 组装配置数据（配置 / 默认值 / 服务商预设）
//!   - 保存配置
//!   - 后台拉取模型列表 / 测试 AI 连接（完成后用 `MSG_AI_RESULT` 回传 UI 线程）

use serde_json::{json, Value};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::core::config::{self, Config};
use crate::ocr::ai;

/// 后台 AI 操作的结果消息（发给主界面窗口，lParam = Box<String> 的 JSON）
pub const MSG_AI_RESULT: u32 = WM_APP + 71;

pub fn cfg_json(c: &Config) -> Value {
    json!({
        "hotkey_pick": c.hotkey_pick,
        "hotkey_toggle": c.hotkey_toggle,
        "hotkey_translate": c.hotkey_translate,
        "ocr_rec_lang": c.ocr_rec_lang,
        "engine": c.engine,
        "uia_first": c.uia_first,
        "upscale": ((c.upscale as f64) * 100.0).round() / 100.0,
        "ai_base_url": c.ai_base_url,
        "ai_model": c.ai_model,
        "translate_model": c.translate_model,
        "auto_translate": c.auto_translate,
        "auto_translate_delay_ms": c.auto_translate_delay_ms,
        "overlay_font_size": c.overlay_font_size,
        "context_inject": c.context_inject,
        // 只写不读：不把解密后的明文 API Key 下发给 WebView JS
        "ai_api_key_set": !c.ai_api_key.trim().is_empty(),
        "allow_insecure_http": c.allow_insecure_http,
        "auto_check_update": c.auto_check_update,
        "ai_fallback_score": ((c.ai_fallback_score as f64) * 100.0).round() / 100.0,
        "show_toast": c.show_toast,
        "merge_lines": c.merge_lines,
        "strip_prefix": c.strip_prefix,
        "strip_trailing_count": c.strip_trailing_count,
        "dedupe": c.dedupe,
        "history_limit": c.history_limit,
        "autostart": c.autostart,
        "save_capture": c.save_capture,
        "preview_before_copy": c.preview_before_copy,
        "post_mode": c.post_mode,
        "theme": c.theme,
    })
}

pub fn config_payload() -> String {
    let c = config::current();
    let d = Config::default();
    let providers: Vec<Value> = ai::PROVIDERS
        .iter()
        .map(|(name, url, models)| json!({"name": name, "url": url, "models": models}))
        .collect();
    json!({
        "config": cfg_json(&c),
        "defaults": cfg_json(&d),
        "providers": providers,
        "glossary": config::load_glossary_text(),
        "ocr_prompt": config::load_ocr_prompt_text(),
        "translate_prompt": config::load_translate_prompt_text(),
        "default_ocr_prompt": ai::DEFAULT_OCR_PROMPT,
        "default_translate_prompt": ai::DEFAULT_TRANSLATE_PROMPT,
        "korean_ocr_ready": crate::ocr::native::korean_available(),
        "app_version": crate::core::update::CURRENT_VERSION,
    })
    .to_string()
}

/// 把设置页面传来的 `cfg` 对象（已解包）合并进当前配置并保存，返回保存后的配置。
pub fn save_from_cfg(g: &Value) -> Config {
    let c = config::update(|c| {
        let s = |key: &str| g.get(key).and_then(|x| x.as_str()).map(|s| s.trim().to_string());
        if let Some(p) = s("hotkey_pick") {
            if !p.is_empty() {
                c.hotkey_pick = p;
            }
        }
        if let Some(t) = s("hotkey_toggle") {
            if !t.is_empty() {
                c.hotkey_toggle = t;
            }
        }
        if let Some(tr) = s("hotkey_translate") {
            if !tr.is_empty() {
                c.hotkey_translate = tr;
            }
        }
        if let Some(rl) = s("ocr_rec_lang") {
            let rl = rl.to_ascii_lowercase();
            if matches!(rl.as_str(), "auto" | "zh_jp" | "kr") {
                c.ocr_rec_lang = rl;
            }
        }
        if let Some(fs) = s("overlay_font_size") {
            let fs = fs.to_ascii_lowercase();
            if matches!(
                fs.as_str(),
                "auto" | "auto-2" | "auto+2" | "11" | "14" | "16" | "19" | "22"
            ) {
                c.overlay_font_size = fs;
            }
        }
        if let Some(b) = g.get("context_inject").and_then(|x| x.as_bool()) {
            c.context_inject = b;
        }
        if let Some(gl) = g.get("glossary_text").and_then(|x| x.as_str()) {
            config::save_glossary_text(gl);
        }
        if let Some(op) = g.get("ocr_prompt").and_then(|x| x.as_str()) {
            let trimmed = op.trim();
            if trimmed.is_empty() || trimmed == ai::DEFAULT_OCR_PROMPT {
                config::save_ocr_prompt_text("");
            } else {
                config::save_ocr_prompt_text(op);
            }
        }
        if let Some(tp) = g.get("translate_prompt").and_then(|x| x.as_str()) {
            let trimmed = tp.trim();
            if trimmed.is_empty() || trimmed == ai::DEFAULT_TRANSLATE_PROMPT {
                config::save_translate_prompt_text("");
            } else {
                config::save_translate_prompt_text(tp);
            }
        }
        c.engine = match g.get("engine").and_then(|x| x.as_str()) {
            Some("win") => "win".to_string(),
            _ => "paddle".to_string(),
        };
        if let Some(b) = g.get("uia_first").and_then(|x| x.as_bool()) {
            c.uia_first = b;
        }
        if let Some(f) = g.get("upscale").and_then(|x| x.as_f64()) {
            c.upscale = (f as f32).clamp(0.0, 5.0);
        }
        if let Some(u) = s("ai_base_url") {
            c.ai_base_url = u;
        }
        if let Some(m) = s("ai_model") {
            c.ai_model = m;
        }
        if let Some(tm) = s("translate_model") {
            c.translate_model = tm;
        }
        if let Some(b) = g.get("auto_translate").and_then(|x| x.as_bool()) {
            c.auto_translate = b;
        }
        if let Some(n) = g.get("auto_translate_delay_ms").and_then(|x| x.as_u64()) {
            c.auto_translate_delay_ms = n.clamp(400, 3000);
        }
        if g.get("ai_api_key_clear").and_then(|x| x.as_bool()).unwrap_or(false) {
            c.ai_api_key.clear();
        } else if let Some(k) = s("ai_api_key") {
            if !k.is_empty() {
                c.ai_api_key = k;
            }
        }
        if let Some(b) = g.get("allow_insecure_http").and_then(|x| x.as_bool()) {
            c.allow_insecure_http = b;
        }
        if let Some(b) = g.get("auto_check_update").and_then(|x| x.as_bool()) {
            c.auto_check_update = b;
        }
        if let Some(f) = g.get("ai_fallback_score").and_then(|x| x.as_f64()) {
            c.ai_fallback_score = (f as f32).clamp(0.0, 1.0);
        }
        if let Some(b) = g.get("show_toast").and_then(|x| x.as_bool()) {
            c.show_toast = b;
        }
        if let Some(b) = g.get("merge_lines").and_then(|x| x.as_bool()) {
            c.merge_lines = b;
        }
        if let Some(b) = g.get("strip_prefix").and_then(|x| x.as_bool()) {
            c.strip_prefix = b;
        }
        if let Some(b) = g.get("strip_trailing_count").and_then(|x| x.as_bool()) {
            c.strip_trailing_count = b;
        }
        if let Some(b) = g.get("dedupe").and_then(|x| x.as_bool()) {
            c.dedupe = b;
        }
        if let Some(n) = g.get("history_limit").and_then(|x| x.as_u64()) {
            c.history_limit = (n as usize).clamp(1, 50);
        }
        if let Some(b) = g.get("autostart").and_then(|x| x.as_bool()) {
            c.autostart = b;
        }
        if let Some(b) = g.get("save_capture").and_then(|x| x.as_bool()) {
            c.save_capture = b;
        }
        if let Some(b) = g.get("preview_before_copy").and_then(|x| x.as_bool()) {
            c.preview_before_copy = b;
        }
        if let Some(m) = s("post_mode") {
            let m = m.to_ascii_lowercase();
            if matches!(m.as_str(), "general" | "oj_code" | "math_matrix" | "all") {
                c.post_mode = m;
            }
        }
        if let Some(t) = s("theme") {
            let t = t.to_ascii_lowercase();
            if matches!(t.as_str(), "light" | "dark" | "system") {
                c.theme = t;
            }
        }
    });
    let _ = crate::core::autostart::apply(c.autostart);
    c
}

unsafe fn post_result(hwnd: HWND, payload: String) {
    let boxed = Box::into_raw(Box::new(payload));
    if PostMessageW(hwnd, MSG_AI_RESULT, WPARAM(0), LPARAM(boxed as isize)).is_err() {
        drop(Box::from_raw(boxed));
    }
}

/// 若前端留空 Key，仅在目标与已保存配置同源时才复用已存 Key（防止更换 URL 测试时把旧 Key 误发往新主机）。
fn resolve_request_key(base_url: &str, supplied_key: String) -> String {
    if !supplied_key.trim().is_empty() {
        return supplied_key;
    }
    let cur = config::current();
    let req_orig = ai::endpoint_origin(base_url);
    let cur_orig = ai::endpoint_origin(&cur.ai_base_url);
    if !req_orig.is_empty() && req_orig == cur_orig {
        cur.ai_api_key
    } else {
        String::new()
    }
}

/// 后台线程拉取模型列表，完成后回传。
pub fn fetch_models(hwnd: HWND, base_url: String, api_key: String, allow_insecure_http: bool) {
    if let Err(e) = ai::validate_base_url(&base_url, allow_insecure_http) {
        let payload = json!({"kind":"models","ok":false,"message": e}).to_string();
        unsafe { post_result(hwnd, payload) };
        return;
    }
    let effective_key = resolve_request_key(&base_url, api_key);
    let h_val = hwnd.0 as isize;
    std::thread::spawn(move || {
        let payload = match ai::list_models(&base_url, &effective_key, allow_insecure_http) {
            Ok(list) => {
                let pidx = ai::provider_index(&base_url);
                let presets: Vec<String> = ai::PROVIDERS[pidx].2.iter().map(|s| s.to_string()).collect();
                let merged = ai::merge_models(&presets, &list);
                json!({
                    "kind": "models",
                    "ok": true,
                    "models": merged,
                    "message": format!("已拉取 {} 个模型（视觉模型已排在前面）", list.len()),
                })
                .to_string()
            }
            Err(e) => json!({
                "kind": "models",
                "ok": false,
                "message": format!("拉取失败：{e}（可使用内置常用模型）"),
            })
            .to_string(),
        };
        unsafe { post_result(HWND(h_val as *mut _), payload) };
    });
}

/// 后台线程检查 GitHub Releases 最新版本，完成后回传至设置页。
pub fn check_update(hwnd: HWND) {
    let Some(guard) = crate::core::update::try_begin_check() else {
        let payload = json!({
            "kind": "update",
            "ok": true,
            "has_update": false,
            "message": "正在检查更新，请稍候…",
        })
        .to_string();
        unsafe { post_result(hwnd, payload) };
        return;
    };
    let h_val = hwnd.0 as isize;
    std::thread::spawn(move || {
        let _guard = guard;
        let payload = match crate::core::update::check_latest() {
            Ok(info) => {
                crate::core::log::log(&format!(
                    "update check: current=v{} latest={} has_update={}",
                    info.current_version, info.latest_tag, info.has_update
                ));
                let msg = if info.has_update {
                    format!("发现新版本 {}（当前 v{}）", info.latest_tag, info.current_version)
                } else {
                    format!("✓ 当前已是最新版本 v{}", info.current_version)
                };
                json!({
                    "kind": "update",
                    "ok": true,
                    "has_update": info.has_update,
                    "latest_tag": info.latest_tag,
                    "published_at": info.published_at,
                    "html_url": info.html_url,
                    "notes_preview": info.notes_preview,
                    "message": msg,
                })
                .to_string()
            }
            Err(e) => {
                crate::core::log::log(&format!("update check failed: {e}"));
                json!({
                    "kind": "update",
                    "ok": false,
                    "has_update": false,
                    "message": format!("✕ 检查更新失败：{e}"),
                })
                .to_string()
            }
        };
        unsafe { post_result(HWND(h_val as *mut _), payload) };
    });
}

/// 后台线程测试 AI 连接，完成后回传。
pub fn test_ai(
    hwnd: HWND,
    base_url: String,
    api_key: String,
    model: String,
    allow_insecure_http: bool,
) {
    if let Err(e) = ai::validate_base_url(&base_url, allow_insecure_http) {
        let payload = json!({"kind":"test","ok":false,"message": format!("✕ {e}")}).to_string();
        unsafe { post_result(hwnd, payload) };
        return;
    }
    let effective_key = resolve_request_key(&base_url, api_key);
    let h_val = hwnd.0 as isize;
    std::thread::spawn(move || {
        let payload = match ai::test_connection(&base_url, &effective_key, &model, allow_insecure_http) {
            Ok(reply) => {
                let r = if reply.is_empty() {
                    "OK".to_string()
                } else {
                    reply.chars().take(60).collect::<String>()
                };
                json!({"kind":"test","ok":true,"message": format!("✓ 连接成功，模型返回：{r}")}).to_string()
            }
            Err(e) => json!({"kind":"test","ok":false,"message": format!("✕ 连接失败：{}", e.chars().take(160).collect::<String>())}).to_string(),
        };
        unsafe { post_result(HWND(h_val as *mut _), payload) };
    });
}
