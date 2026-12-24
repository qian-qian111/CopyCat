//! 取字流水线：抓屏 → UIA 精确提取 → WinOCR / 原生 ONNX (PP-OCRv5/v4) → 质量评估 / AI 回退 → 后处理 / 清洗 → 输出与连取拼接。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::capture::{self, overlay};
use crate::core::config::Config;
use crate::core::{clipboard, config, history, log, util::truncate};
use crate::ocr::{ai, paddle, postfix, rules, uia, winocr, OcrLine};
use crate::text::clean;
use crate::ui::{mainwin, toast};

/// 连取拼接缓冲区（concat_mode 开启时累计）
static CONCAT: Mutex<String> = Mutex::new(String::new());
static OCR_BUSY: AtomicBool = AtomicBool::new(false);

/// 连取拼接缓冲区当前字数
pub fn concat_len() -> usize {
    CONCAT.lock().map(|g| g.chars().count()).unwrap_or(0)
}

/// 清空连取拼接缓冲区
pub fn clear_concat() {
    if let Ok(mut g) = CONCAT.lock() {
        g.clear();
    }
}

/// 把新的一段追加到连取缓冲区（空时直接放；非空时用换行分隔），返回追加后的完整内容
fn concat_append(buf: &mut String, text: &str) -> String {
    if !buf.is_empty() {
        buf.push('\n');
    }
    buf.push_str(text);
    buf.clone()
}

/// 在后台线程中异步执行抓屏与识别（不阻塞 UI 消息循环与输入轮询线程）。
/// 先等待遮罩真正隐藏 + 合成器短暂安定，避免把半透明黑遮罩抓进截图或让 UIA 命中遮罩。
pub fn spawn_ocr(x: i32, y: i32, w: i32, h: i32) {
    if OCR_BUSY.swap(true, Ordering::SeqCst) {
        log::log("ocr skipped: previous task still running");
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..20 {
            if !overlay::is_active() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(55));
        run_ocr(x, y, w, h);
        OCR_BUSY.store(false, Ordering::SeqCst);
    });
}

fn run_ocr(x: i32, y: i32, ww: i32, hh: i32) {
    let c = config::current();
    let cx = x + ww / 2;
    let cy = y + hh;

    let Some(frame) = capture::capture_rect(x, y, ww, hh) else {
        log::log("capture failed");
        toast::show("✕ 抓屏失败", false, cx, cy, 1800);
        return;
    };

    // 诊断：可选把抓到的画面存一份（save_capture，默认关闭）
    if let Some(p) = log::path().parent().map(|d| d.join("last_capture.bmp")) {
        if c.save_capture {
            if let Err(e) = capture::dump_bmp(&frame, &p.to_string_lossy()) {
                log::log(&format!("dump bmp failed: {e}"));
            } else {
                log::log(&format!("dumped capture to {}", p.display()));
            }
        } else if p.exists() {
            let _ = std::fs::remove_file(p);
        }
    }

    let shift_held = unsafe {
        (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10) as u16) & 0x8000 != 0
    };
    let mode = c.ocr_mode.as_str();

    // ---- UIA 精确取字（最先尝试）----
    if c.uia_first && mode != "ai" && !shift_held {
        if let Some(text) = uia::extract_rect(x, y, ww, hh) {
            let t = text.trim();
            if !t.is_empty() {
                log::log(&format!("uia ok: {} chars", t.chars().count()));
                for l in t.lines().take(12) {
                    log::log(&format!("  uia: {}", l));
                }
                finish_copy(t, &c, cx, cy, "uia");
                return;
            }
        }
        log::log("uia: no text -> fallback to ocr");
    }

    let factor = if c.upscale > 0.01 {
        c.upscale
    } else {
        let min_side = ww.min(hh) as f32;
        if min_side < 60.0 {
            3.0
        } else if min_side < 140.0 {
            2.2
        } else if min_side < 320.0 {
            1.6
        } else {
            1.0
        }
    };

    // 纯 AI 模式：直接交给视觉模型
    if mode == "ai" {
        if ai::available(&c) {
            log::log("engine: ai (mode=ai)");
            run_ai(&frame, &c, cx, cy);
            return;
        }
        log::log("mode=ai but AI not configured -> fallback to local");
        toast::show("未配置视觉 AI（设置里填 Key），已改用本地识别", false, cx, cy, 2400);
    }

    // ---- 本地路径（默认原生 ONNX PP-OCRv5/v4；Shift 可临时强制高精度）----
    let force_paddle = shift_held;
    if force_paddle || c.engine == "paddle" {
        if paddle::available() {
            log::log(if force_paddle {
                "engine: paddle (Shift held)"
            } else {
                "engine: paddle (config)"
            });
            run_paddle(&frame, &c, cx, cy);
            return;
        }
        log::log("paddle unavailable -> fallback to winocr");
    }

    let scaled = frame.upscale(factor);
    let t0 = std::time::Instant::now();
    match winocr::recognize(&scaled, &c.ocr_language) {
        Ok(out) => {
            log::log(&format!(
                "ocr ok: {} lines, {} ms",
                out.lines.len(),
                t0.elapsed().as_millis()
            ));
            for l in &out.lines {
                log::log(&format!("  raw: {}", l.text));
            }
            let text = clean::process(&out.lines, &c);
            if text.trim().is_empty() {
                log::log("empty after clean");
                if paddle::available() {
                    log::log("fallback to paddle");
                    run_paddle(&frame, &c, cx, cy);
                    return;
                }
                if mode == "hybrid" && c.ai_on_low_quality && ai::available(&c) {
                    log::log("empty -> fallback to vision AI");
                    run_ai(&frame, &c, cx, cy);
                    return;
                }
                toast::show("✕ 没识别到文字，框大一点试试", false, cx, cy, 1800);
                return;
            }

            let is_math = rules::looks_like_math_or_code(&text);
            let is_susp = rules::looks_suspicious(&text);
            if mode == "hybrid" && ai::available(&c) {
                let use_ai = (is_math && c.ai_on_math_code) || (is_susp && c.ai_on_suspicious);
                if use_ai {
                    log::log(&format!(
                        "windows-ocr math={is_math} suspicious={is_susp} -> vision AI"
                    ));
                    run_ai(&frame, &c, cx, cy);
                    return;
                }
            }
            if (is_math || is_susp) && paddle::available() {
                log::log(&format!(
                    "windows-ocr math={is_math} suspicious={is_susp} -> rerun paddle"
                ));
                run_paddle(&frame, &c, cx, cy);
                return;
            }
            finish_copy(&text, &c, cx, cy, "win");
        }
        Err(e) => {
            log::log(&format!("ocr failed: {e}"));
            if paddle::available() {
                log::log("fallback to paddle after error");
                run_paddle(&frame, &c, cx, cy);
                return;
            }
            if mode == "hybrid" && ai::available(&c) {
                log::log("winocr error -> fallback to vision AI");
                run_ai(&frame, &c, cx, cy);
                return;
            }
            toast::show(&format!("✕ {}", truncate(&e, 40)), false, cx, cy, 2600);
        }
    }
}

/// 用原生 ONNX PP-OCRv5/v4 识别：先拿原始结果做质量评估与 AI 路由，再执行后处理与清洗。
fn run_paddle(frame: &capture::Frame, c: &Config, cx: i32, cy: i32) {
    if !paddle::available() {
        toast::show("✕ 找不到本地 ONNX OCR 引擎", false, cx, cy, 2200);
        return;
    }
    toast::show("识别中（本地引擎）…", true, cx, cy, 3000);

    let t0 = std::time::Instant::now();
    match paddle::recognize_raw(frame) {
        Ok(raw) => {
            log::log(&format!(
                "paddle ({}) ok: {} lines (dropped={}, multi_col={}, vert={}), {} ms",
                paddle::backend_name(),
                raw.lines.len(),
                raw.dropped_low_conf,
                raw.multi_column,
                raw.has_vertical,
                t0.elapsed().as_millis()
            ));
            for l in &raw.lines {
                log::log(&format!("  paddle: {}", l.text));
            }
            let q = crate::ocr::types::assess_with_detail(
                &raw.lines,
                raw.dropped_low_conf,
                raw.total_boxes,
                raw.low_char_ratio,
                raw.min_line_conf,
            );
            log::log(&format!("quality score={:.2} reason={}", q.score, q.reason));

            let low_quality = q.score < c.ai_fallback_score;
            let raw_joined = raw
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let math_fallback = c.ocr_mode == "hybrid"
                && c.ai_on_math_code
                && ai::available(c)
                && !raw_joined.is_empty()
                && rules::looks_like_math_or_code(&raw_joined)
                && q.score < 0.88;
            let want_ai = c.ocr_mode == "hybrid"
                && ai::available(c)
                && ((c.ai_on_low_quality && low_quality) || math_fallback);

            if want_ai {
                log::log(&format!(
                    "hybrid fallback -> vision AI (low_quality={low_quality}, math_fallback={math_fallback})"
                ));
                run_ai(frame, c, cx, cy);
                return;
            }
            if raw.lines.is_empty() {
                toast::show("✕ 没识别到文字", false, cx, cy, 1800);
                return;
            }
            if low_quality && c.ocr_mode == "hybrid" && !ai::available(c) {
                log::log("low quality but AI not configured");
            }

            let post_lines = postfix::run(raw.lines, &c.post_mode);
            let ocr_lines: Vec<OcrLine> = post_lines.iter().map(OcrLine::from).collect();
            let text = clean::process(&ocr_lines, c);
            if text.trim().is_empty() {
                toast::show("✕ 没识别到文字", false, cx, cy, 1800);
                return;
            }
            finish_copy(&text, c, cx, cy, "paddle");
        }
        Err(e) => {
            log::log(&format!("paddle failed: {e}"));
            if c.ocr_mode == "hybrid" && ai::available(c) {
                log::log("paddle error -> fallback to vision AI");
                run_ai(frame, c, cx, cy);
                return;
            }
            toast::show(&format!("✕ 本地引擎: {}", truncate(&e, 36)), false, cx, cy, 2800);
        }
    }
}

/// 用视觉 AI 识别（已在 spawn_ocr 工作线程内运行，同步执行以保持 OCR_BUSY 互斥）。
fn run_ai(frame: &capture::Frame, c: &Config, cx: i32, cy: i32) {
    toast::show("AI 识别中…", true, cx, cy, 4000);
    let t0 = std::time::Instant::now();
    match ai::recognize(frame, c) {
        Ok(text) => {
            log::log(&format!(
                "ai ok: {} chars, {} ms",
                text.chars().count(),
                t0.elapsed().as_millis()
            ));
            for l in text.lines().take(20) {
                log::log(&format!("  ai: {}", l));
            }
            finish_copy(&text, c, cx, cy, "ai");
        }
        Err(e) => {
            log::log(&format!("ai failed: {e}"));
            toast::show(&format!("✕ AI: {}", truncate(&e, 40)), false, cx, cy, 3000);
        }
    }
}

/// 把文本写进剪贴板、记入历史并提示
fn finish_copy(text: &str, c: &Config, cx: i32, cy: i32, engine: &str) {
    let combined: String;
    let out: &str = if c.concat_mode {
        let mut g = CONCAT.lock().unwrap_or_else(|e| e.into_inner());
        combined = concat_append(&mut g, text);
        &combined
    } else {
        text
    };
    if c.preview_before_copy {
        history::add(out, engine, c.history_limit);
        crate::app::post_open_preview();
        toast::show(
            &format!("已识别 {} 字 · 请在预览框编辑后复制", out.chars().count()),
            true,
            cx,
            cy,
            2200,
        );
        return;
    }
    match clipboard::set_text(out) {
        Ok(()) => {
            log::log(&format!(
                "clipboard set {} chars (engine={engine})",
                out.chars().count()
            ));
            history::add(out, engine, c.history_limit);
            mainwin::notify_changed();
            if c.show_toast {
                let chars = out.chars().count();
                if c.concat_mode {
                    toast::show(
                        &format!("✓ 已拼接 +{} 字 · 共 {chars} 字", text.chars().count()),
                        true,
                        cx,
                        cy,
                        1600,
                    );
                } else {
                    let preview: String = out.chars().take(18).collect();
                    let ellipsis = if chars > 18 { "…" } else { "" };
                    toast::show(
                        &format!("✓ 已复制 {chars} 字 · {preview}{ellipsis}"),
                        true,
                        cx,
                        cy,
                        1600,
                    );
                }
            }
        }
        Err(e) => {
            log::log(&format!("clipboard failed: {e}"));
            toast::show(&format!("✕ {e}"), false, cx, cy, 2200);
        }
    }
}

#[cfg(test)]
mod concat_tests {
    use super::concat_append;

    #[test]
    fn concat_appends_with_newline() {
        let mut b = String::new();
        assert_eq!(concat_append(&mut b, "第一段"), "第一段");
        assert_eq!(concat_append(&mut b, "second"), "第一段\nsecond");
        assert_eq!(b, "第一段\nsecond");
    }
}
