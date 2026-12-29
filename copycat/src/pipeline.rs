//! 取字流水线：抓屏 → UIA 精确提取 → WinOCR / 原生 ONNX (PP-OCRv5/v4) → 质量评估 / AI 回退 → 后处理 / 清洗 → 输出与连取拼接。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::capture::{self, overlay};
use crate::core::config::Config;
use crate::core::{clipboard, config, history, log, util::truncate};
use crate::ocr::{ai, blocks, paddle, postfix, rules, uia, winocr, OcrLine};
use crate::text::clean;
use crate::ui::{mainwin, toast, translate_overlay};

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

/// 异步执行「图内原位翻译」：跳过 UIA 与剪贴板，走 OCR -> 段落框合并 -> 过滤 -> 缓存/批量翻译 -> 软边圆角覆盖层。
pub fn spawn_translate_overlay(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    source_hwnd: isize,
    source_rect: windows::Win32::Foundation::RECT,
) {
    if OCR_BUSY.swap(true, Ordering::SeqCst) {
        log::log("translate overlay skipped: previous task still running");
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
        run_translate_overlay(x, y, w, h, source_hwnd, source_rect, false);
        OCR_BUSY.store(false, Ordering::SeqCst);
    });
}

/// Smart Lock 滚停自动重译：先用 8×8 指纹（<0.1ms）过滤无效抖动，画面确有变化才走缓存/翻译。
pub fn spawn_auto_translate_overlay(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    source_hwnd: isize,
    source_rect: windows::Win32::Foundation::RECT,
) {
    if OCR_BUSY.swap(true, Ordering::SeqCst) {
        log::log("auto-translate deferred: previous OCR task still running");
        translate_overlay::defer_auto_retranslate();
        return;
    }
    std::thread::spawn(move || {
        run_translate_overlay(x, y, w, h, source_hwnd, source_rect, true);
        OCR_BUSY.store(false, Ordering::SeqCst);
    });
}

fn run_translate_overlay(
    x: i32,
    y: i32,
    ww: i32,
    hh: i32,
    source_hwnd: isize,
    source_rect: windows::Win32::Foundation::RECT,
    is_auto: bool,
) {
    let c = config::current();
    let cx = x + ww / 2;
    let cy = y + hh;

    if !ai::translate_available(&c) {
        if !is_auto {
            log::log("translate overlay aborted: no API key / local endpoint");
            toast::show(
                "请先在「设置」填写 API Key 或本地 Ollama 地址",
                false,
                cx,
                cy,
                2600,
            );
        }
        return;
    }

    let t_cap = std::time::Instant::now();
    // 遮罩已隐藏：解析框选中心点底下真正的目标窗口（避免从托盘菜单触发时误绑 CopyCat 自身隐藏窗口）
    let (pt_hwnd, pt_rect, init_fg) =
        translate_overlay::capture_target_at_point(x + ww / 2, y + hh / 2);
    let (bind_hwnd, bind_rect) = if pt_hwnd != 0 {
        (pt_hwnd, pt_rect)
    } else {
        (source_hwnd, source_rect)
    };
    let Some(frame) = capture::capture_rect(x, y, ww, hh) else {
        log::log("translate overlay capture failed");
        if !is_auto {
            toast::show("✕ 抓屏失败", false, cx, cy, 1800);
        }
        return;
    };
    let fp = capture::frame_fingerprint(&frame);
    if is_auto {
        if let (Some(prev), Some(cur)) = (translate_overlay::auto_lock_last_fp(), fp) {
            let changed = capture::fingerprint_changed_cells(&prev, &cur);
            if changed < 4 {
                log::log(&format!("auto-translate skipped: frame unchanged (changed_cells={changed})"));
                return;
            }
        }
    }
    let cap_ms = t_cap.elapsed().as_millis();

    if !is_auto {
        // 新的一次手动框选视作新阅读会话，清空上一张图的滚动上下文避免串扰
        ai::clear_rolling_context();
        toast::show("图内识别与翻译中…", true, cx, cy, 15000);
    }

    // 默认直接走 OCR（避免网页 DOM 文本抢跑，专注图片内文字）
    let t_ocr = std::time::Instant::now();
    let (raw_lines, det_boxes, dropped_low, det_rects) = if paddle::available() {
        match paddle::recognize_raw(&frame) {
            Ok(raw) => (raw.lines, raw.total_boxes, raw.dropped_low_conf, raw.det_boxes),
            Err(e) => {
                log::log(&format!("translate overlay paddle failed: {e}"));
                if !is_auto {
                    toast::show(&format!("✕ OCR: {}", truncate(&e, 36)), false, cx, cy, 2400);
                }
                return;
            }
        }
    } else {
        let scaled = frame.upscale(if ww.min(hh) < 140 { 2.0 } else { 1.0 });
        match winocr::recognize(&scaled, &c.ocr_language) {
            Ok(out) => {
                let inv = if ww.min(hh) < 140 { 0.5 } else { 1.0 };
                let ls: Vec<crate::ocr::types::PLine> = out
                    .lines
                    .into_iter()
                    .map(|l| crate::ocr::types::PLine {
                        text: l.text,
                        left: l.left * inv,
                        top: l.top * inv,
                        right: l.right * inv,
                        bottom: l.bottom * inv,
                        conf: 0.85,
                        rot: None,
                    })
                    .collect();
                let rects: Vec<[f32; 4]> = ls.iter().map(|l| [l.left, l.top, l.right, l.bottom]).collect();
                let n = ls.len();
                (ls, n, 0, rects)
            }
            Err(e) => {
                log::log(&format!("translate overlay winocr failed: {e}"));
                if !is_auto {
                    toast::show(&format!("✕ OCR: {}", truncate(&e, 36)), false, cx, cy, 2400);
                }
                return;
            }
        }
    };
    let ocr_ms = t_ocr.elapsed().as_millis();

    let mut blks = blocks::build_blocks(&raw_lines, &frame, x, y);
    let total_blocks = blks.len();

    // 预过滤邮箱/URL/纯数字/符号/已是中文的段落，减少 Token 与冗余贴纸
    let mut send_indices: Vec<usize> = Vec::new();
    let mut send_texts: Vec<String> = Vec::new();
    for (i, b) in blks.iter().enumerate() {
        if blocks::is_translatable_block(&b.text, "zh") {
            send_indices.push(i);
            send_texts.push(b.text.clone());
        }
    }
    let filtered_out = total_blocks - send_indices.len();

    // 低召回智能兜底（如韩漫 / 艺术字）：DBNet 检测到了框但本地词表认不出大量行时，
    // 改走 Set-of-Mark（SoM）视觉大模型直接读图翻译，复用 DBNet 像素级精确坐标（零额外本地模型）
    let low_recall_for_som = !det_rects.is_empty()
        && det_boxes >= 2
        && ((dropped_low >= 2 && dropped_low * 2 >= det_boxes)
            || raw_lines.is_empty()
            || (det_boxes >= 4 && raw_lines.len() * 2 < det_boxes)
            || (send_texts.is_empty() && dropped_low >= 1));
    if low_recall_for_som && (ai::available(&c) || ai::is_local_endpoint(&c.ai_base_url)) {
        let mut som_blks = blocks::build_blocks_from_det_boxes(&det_rects, &frame, x, y);
        if !som_blks.is_empty() {
            let t_api = std::time::Instant::now();
            match ai::translate_image_som_blocks(&c, &frame, &som_blks, x, y, "zh") {
                Ok(som_res) => {
                    let api_ms = t_api.elapsed().as_millis();
                    for (b, tr) in som_blks.iter_mut().zip(som_res.texts.into_iter()) {
                        b.translated = tr;
                    }
                    toast::hide();
                    let sample: Vec<String> = som_blks
                        .iter()
                        .filter(|b| !b.translated.trim().is_empty())
                        .take(3)
                        .map(|b| truncate(&b.translated, 24))
                        .collect();
                    let fp = capture::frame_fingerprint(&frame);
                    if c.auto_translate {
                        if is_auto {
                            translate_overlay::update_auto_lock_fp(fp);
                        } else {
                            translate_overlay::arm_auto_lock(x, y, ww, hh, bind_hwnd, bind_rect, init_fg, fp);
                        }
                    }
                    let (rendered, unchanged) = translate_overlay::show(
                        x, y, ww, hh, som_blks, bind_hwnd, bind_rect, init_fg, is_auto,
                    );
                    log::log(&format!(
                        "translate overlay vlm-som ok (auto={is_auto}): det={det_boxes} dropped={dropped_low} lines={} omitted={} hangul_guarded={} unchanged={unchanged} rendered={rendered} src={bind_hwnd} init_fg={init_fg} cap={cap_ms}ms ocr={ocr_ms}ms api={api_ms}ms model={} (clipboard untouched)",
                        raw_lines.len(), som_res.omitted, som_res.hangul_guarded, c.ai_model
                    ));
                    if !sample.is_empty() {
                        log::log(&format!("translate sample: {}", sample.join(" | ")));
                    }
                    if som_res.hangul_guarded > 0 && !is_auto {
                        toast::show(
                            "检测到韩文：glm-4v-flash 韩文易误识已拦截，请换用 qwen-vl / gpt-4o / glm-4v-plus",
                            false,
                            cx,
                            cy,
                            3600,
                        );
                    } else if rendered == 0 && !is_auto {
                        toast::show("未检测到需翻译的外文气泡", true, cx, cy, 1800);
                    }
                    return;
                }
                Err(e) => {
                    log::log(&format!("translate overlay vlm-som failed, falling back: {e}"));
                }
            }
        }
    }

    if total_blocks == 0 {
        if !is_auto {
            toast::show("✕ 图片里没识别到文字", false, cx, cy, 1800);
        }
        return;
    }
    if send_texts.is_empty() {
        if !is_auto {
            toast::show("未检测到需要翻译的外文段落", true, cx, cy, 1800);
        }
        log::log(&format!(
            "translate overlay skipped all: total={total_blocks} filtered={filtered_out} cap={cap_ms}ms ocr={ocr_ms}ms"
        ));
        return;
    }

    let t_api = std::time::Instant::now();
    match ai::translate_blocks_with_stats(&c, &send_texts, "zh") {
        Ok(res) => {
            let api_ms = t_api.elapsed().as_millis();
            for (idx, tr) in send_indices.into_iter().zip(res.texts.into_iter()) {
                blks[idx].translated = tr;
            }
            toast::hide();
            // 先更新 Smart Lock 状态再 show()，使控制胶囊首帧即亮起「自动」绿点
            if c.auto_translate {
                if is_auto {
                    translate_overlay::update_auto_lock_fp(fp);
                } else {
                    translate_overlay::arm_auto_lock(x, y, ww, hh, bind_hwnd, bind_rect, init_fg, fp);
                }
            }
            // 打印最多 3 条样本方便排查「未翻译/过度翻译」
            let sample: Vec<String> = blks
                .iter()
                .filter(|b| !b.translated.trim().is_empty())
                .take(3)
                .map(|b| format!("{} -> {}", truncate(&b.text, 22), truncate(&b.translated, 22)))
                .collect();
            let (rendered, unchanged) = translate_overlay::show(
                x,
                y,
                ww,
                hh,
                blks,
                bind_hwnd,
                bind_rect,
                init_fg,
                is_auto,
            );
            log::log(&format!(
                "translate overlay ok (auto={is_auto}): det={det_boxes} dropped={dropped_low} total={total_blocks} filtered={filtered_out} sent={} omitted={} refused={} cache={} unchanged={unchanged} rendered={rendered} src={bind_hwnd} init_fg={init_fg} cap={cap_ms}ms ocr={ocr_ms}ms api={api_ms}ms model={} (clipboard untouched)",
                res.sent_count, res.omitted_count, res.refused_count, res.cache_hits, res.model
            ));
            if !sample.is_empty() {
                log::log(&format!("translate sample: {}", sample.join(" | ")));
            }
            if rendered == 0 && !is_auto {
                toast::show(
                    if res.refused_count > 0 {
                        "内容被 AI 审核拒译，已保留原文（可切本地 Ollama / 其他模型）"
                    } else {
                        "译文与原文一致，未遮挡原图"
                    },
                    res.refused_count == 0,
                    cx,
                    cy,
                    if res.refused_count > 0 { 3200 } else { 1600 },
                );
            } else if res.refused_count > 0 {
                toast::show(
                    &format!("{} 处内容被 AI 拒译，已保留原文（可切 Ollama / 其他模型）", res.refused_count),
                    true,
                    cx,
                    cy,
                    3200,
                );
            } else if res.omitted_count > 0 {
                toast::show(
                    &format!("部分段落（{} 处）未译出，已保留原文", res.omitted_count),
                    true,
                    cx,
                    cy,
                    2200,
                );
            }
        }
        Err(e) => {
            log::log(&format!(
                "translate overlay api failed (cap={cap_ms}ms ocr={ocr_ms}ms api={}ms model={}): {e}",
                t_api.elapsed().as_millis(),
                ai::effective_translate_model(&c)
            ));
            toast::show(&format!("✕ {}", truncate(&e, 42)), false, cx, cy, 2800);
        }
    }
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
                let local_backup = if !raw.lines.is_empty() {
                    let post_lines = postfix::run(raw.lines.clone(), &c.post_mode);
                    let ocr_lines: Vec<OcrLine> = post_lines.iter().map(OcrLine::from).collect();
                    let t = clean::process(&ocr_lines, c);
                    (!t.trim().is_empty()).then_some(t)
                } else {
                    None
                };
                run_ai_or_fallback(frame, c, cx, cy, local_backup);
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
    run_ai_or_fallback(frame, c, cx, cy, None);
}

/// 用视觉 AI 识别；若 AI 拒识或失败且手里已有本地 OCR 结果，则自动回退本地结果，绝不把拒识话术写入剪贴板。
fn run_ai_or_fallback(
    frame: &capture::Frame,
    c: &Config,
    cx: i32,
    cy: i32,
    local_backup: Option<String>,
) {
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
            if let Some(backup) = local_backup {
                log::log("ai failed/refused -> fell back to local paddle result");
                finish_copy(&backup, c, cx, cy, "paddle");
                toast::show(
                    "AI 未返回/拒识，已保留本地识别结果",
                    true,
                    cx,
                    cy,
                    2600,
                );
                return;
            }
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
