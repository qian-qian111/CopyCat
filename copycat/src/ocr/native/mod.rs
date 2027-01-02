//! 原生 Rust + ONNX Runtime（动态加载 onnxruntime.dll）的 PP-OCRv5/v4 离线引擎。
//!
//! 特性：
//! - 优先加载 PP-OCRv5（18,383 字符字典，完整覆盖希腊字母、上下标与常用数学符号，手写体大幅增强）
//! - 支持可选的用户覆盖模型目录（`<data_dir>/models` 或 `exe/models`），可自行放入 server 级大模型
//! - 兼容回退 PP-OCRv4（若仅存在旧模型）
//! - 自适应留白边框 + 小图放大 + `box_thresh` + 竖排旋转 + 多栏 XY-Cut 阅读顺序

mod det;
mod img;
mod rec;

use std::path::PathBuf;
use std::sync::Mutex;

use ort::{
    environment::Environment,
    session::{builder::GraphOptimizationLevel, Session},
    value::Tensor,
};

use crate::capture::Frame;
use crate::ocr::types::{LineRot, PLine, RawOcrOutput};

/// 检测模型最长边上限（1920：1080p 原尺寸无损）
const MAX_SIDE: usize = 1920;
/// 识别模型固定输入高度（PP-OCRv4/v5 约束）
const REC_HEIGHT: usize = 48;
/// 识别模型单行最大宽度
const MAX_REC_WIDTH: usize = 2000;
/// 最小保留置信度（常规行 0.62；单独代码括号/数学符号 0.42，避免 `}` / `∫` 被丢弃）
const MIN_CONF: f32 = 0.62;
const MIN_CONF_SYMBOL: f32 = 0.42;
/// 动态 batch 大小上限
const MAX_BATCH: usize = 8;
/// 最大允许解码/推理像素数（防止超大异常图片耗尽内存）
const MAX_PIXELS: u64 = 40_000_000;

#[derive(Clone, Debug)]
struct ModelSet {
    label: &'static str,
    det: PathBuf,
    rec: PathBuf,
    dict: PathBuf,
}

struct KrRec {
    session: Session,
    input: String,
    chars: Vec<String>,
}

struct NativeEngine {
    _env: Environment,
    label: &'static str,
    det: Session,
    rec: Session,
    det_in: String,
    rec_in: String,
    chars: Vec<String>,
    kr_paths: Option<(PathBuf, PathBuf)>,
    kr_rec: Option<KrRec>,
}

static ENGINE: Mutex<Option<NativeEngine>> = Mutex::new(None);

/// 定位 onnxruntime.dll
pub fn find_dll() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("COPYCAT_ORT_DLL") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut cur = exe.parent();
    for _ in 0..5 {
        if let Some(d) = cur {
            for c in [
                d.join("onnxruntime.dll"),
                d.join("runtime").join("onnxruntime.dll"),
                d.join("engine").join("onnxruntime.dll"),
            ] {
                if c.is_file() {
                    return Some(c);
                }
            }
            cur = d.parent();
        }
    }
    None
}

fn check_model_dir(dir: &std::path::Path) -> Option<ModelSet> {
    let dict_v5 = dir.join("ppocrv5_keys.txt");
    if dict_v5.is_file() {
        // 1) 优先 PP-OCRv5 server（若用户自行放入 data_dir/models）
        let det_srv = dir.join("ch_PP-OCRv5_det_server.onnx");
        let rec_srv = dir.join("ch_PP-OCRv5_rec_server.onnx");
        if det_srv.is_file() && rec_srv.is_file() {
            return Some(ModelSet {
                label: "native-ort-v5-server",
                det: det_srv,
                rec: rec_srv,
                dict: dict_v5,
            });
        }
        let det_m = dir.join("ch_PP-OCRv5_det_mobile.onnx");
        let rec_m = dir.join("ch_PP-OCRv5_rec_mobile.onnx");
        if det_m.is_file() && rec_m.is_file() {
            return Some(ModelSet {
                label: "native-ort-v5",
                det: det_m,
                rec: rec_m,
                dict: dict_v5,
            });
        }
    }

    // 2) 兼容回退 PP-OCRv4
    let det_v4 = dir.join("ch_PP-OCRv4_det_infer.onnx");
    let rec_v4 = dir.join("ch_PP-OCRv4_rec_infer.onnx");
    let dict_v4 = dir.join("ppocr_keys_v1.txt");
    if det_v4.is_file() && rec_v4.is_file() && dict_v4.is_file() {
        return Some(ModelSet {
            label: "native-ort-v4",
            det: det_v4,
            rec: rec_v4,
            dict: dict_v4,
        });
    }
    None
}

/// 定位最佳可用模型集（优先用户自定义 `<data_dir>/models`，其次随包 `models/` 或 `engine/models/`）。
fn find_models() -> Option<ModelSet> {
    if let Ok(custom) = std::env::var("COPYCAT_MODELS_DIR") {
        if let Some(ms) = check_model_dir(std::path::Path::new(&custom)) {
            return Some(ms);
        }
    }
    let user_models = crate::core::config::data_dir().join("models");
    if let Some(ms) = check_model_dir(&user_models) {
        return Some(ms);
    }
    let exe = std::env::current_exe().ok()?;
    let mut cur = exe.parent();
    for _ in 0..5 {
        if let Some(d) = cur {
            for cand in [d.join("models"), d.join("engine").join("models")] {
                if let Some(ms) = check_model_dir(&cand) {
                    return Some(ms);
                }
            }
            cur = d.parent();
        }
    }
    None
}

fn find_korean_models() -> Option<(PathBuf, PathBuf)> {
    let check = |dir: &std::path::Path| -> Option<(PathBuf, PathBuf)> {
        let m = dir.join("korean_PP-OCRv5_mobile_rec.onnx");
        let d = dir.join("ppocrv5_korean_dict.txt");
        if m.is_file() && d.is_file() {
            Some((m, d))
        } else {
            None
        }
    };
    if let Ok(custom) = std::env::var("COPYCAT_MODELS_DIR") {
        if let Some(p) = check(std::path::Path::new(&custom)) {
            return Some(p);
        }
    }
    if let Some(p) = check(&crate::core::config::data_dir().join("models")) {
        return Some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let mut cur = exe.parent();
    for _ in 0..5 {
        if let Some(d) = cur {
            for cand in [d.join("models"), d.join("engine").join("models")] {
                if let Some(p) = check(&cand) {
                    return Some(p);
                }
            }
            cur = d.parent();
        }
    }
    None
}

pub fn available() -> bool {
    find_dll().is_some() && find_models().is_some()
}

pub fn korean_available() -> bool {
    find_korean_models().is_some()
}

pub fn backend_name() -> &'static str {
    find_models().map(|m| m.label).unwrap_or("none")
}

fn ensure_loaded<'a>(slot: &'a mut Option<NativeEngine>) -> Result<&'a mut NativeEngine, String> {
    if slot.is_some() {
        return Ok(slot.as_mut().unwrap());
    }
    let dll = find_dll().ok_or("找不到 onnxruntime.dll")?;
    let ms = find_models().ok_or("找不到 PP-OCRv5/v4 模型目录")?;

    let env = ort::init_from(&dll)
        .map_err(|e| format!("加载 onnxruntime.dll 失败: {e}"))?
        .with_name("copycat")
        .build()
        .map_err(|e| format!("初始化 ONNX 环境失败: {e}"))?;

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 6))
        .unwrap_or(4);

    let det = Session::builder(&env)
        .map_err(|e| format!("创建 det Session 失败: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设置 det 优化级别失败: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("设置 det 线程数失败: {e}"))?
        .commit_from_file(&ms.det)
        .map_err(|e| format!("加载 det 模型失败: {e}"))?;

    let rec = Session::builder(&env)
        .map_err(|e| format!("创建 rec Session 失败: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设置 rec 优化级别失败: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("设置 rec 线程数失败: {e}"))?
        .commit_from_file(&ms.rec)
        .map_err(|e| format!("加载 rec 模型失败: {e}"))?;

    let keys_txt = std::fs::read_to_string(&ms.dict)
        .map_err(|e| format!("读取字符字典失败: {e}"))?;
    let mut chars = Vec::with_capacity(keys_txt.lines().count() + 2);
    chars.push("blank".to_string());
    for line in keys_txt.lines() {
        chars.push(line.trim_end_matches('\r').to_string());
    }
    chars.push(" ".to_string());

    let det_in = det.inputs()[0].name().to_string();
    let rec_in = rec.inputs()[0].name().to_string();
    let kr_paths = find_korean_models();

    *slot = Some(NativeEngine {
        _env: env,
        label: ms.label,
        det,
        rec,
        det_in,
        rec_in,
        chars,
        kr_paths,
        kr_rec: None,
    });
    Ok(slot.as_mut().unwrap())
}

fn ensure_kr_loaded(eng: &mut NativeEngine) -> Result<bool, String> {
    if eng.kr_rec.is_some() {
        return Ok(true);
    }
    let Some((ref mpath, ref dpath)) = eng.kr_paths else {
        return Ok(false);
    };
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 6))
        .unwrap_or(4);
    let session = Session::builder(&eng._env)
        .map_err(|e| format!("创建韩文 rec Session 失败: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设置韩文 rec 优化级别失败: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("设置韩文 rec 线程数失败: {e}"))?
        .commit_from_file(mpath)
        .map_err(|e| format!("加载韩文 rec 模型失败: {e}"))?;
    let keys_txt = std::fs::read_to_string(dpath)
        .map_err(|e| format!("读取韩文字符字典失败: {e}"))?;
    let mut chars = Vec::with_capacity(keys_txt.lines().count() + 2);
    chars.push("blank".to_string());
    for line in keys_txt.lines() {
        chars.push(line.trim_end_matches('\r').to_string());
    }
    chars.push(" ".to_string());
    let input = session.inputs()[0].name().to_string();
    crate::core::log::log(&format!(
        "native korean ocr loaded (vocab={})",
        chars.len()
    ));
    eng.kr_rec = Some(KrRec {
        session,
        input,
        chars,
    });
    Ok(true)
}

pub fn warmup() -> Result<(), String> {
    let mut g = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let eng = ensure_loaded(&mut g)?;
    crate::core::log::log(&format!(
        "native ocr loaded: {} (vocab={})",
        eng.label,
        eng.chars.len()
    ));
    Ok(())
}

/// 单片识别目标最大宽度（超过则按空白列智能切段，防止 2K/4K 全宽长英文行被压扁丢字）
const SPLIT_REC_WIDTH: usize = 1400;

/// 将超宽文本行裁剪图在接近 `seg_src_w` 处寻找最干净的空白列（避开文字墨迹），切分成多段识别。
fn split_wide_crop_ranges(rgb: &[u8], w: usize, h: usize, max_seg_src_w: usize) -> Vec<(usize, usize)> {
    if w <= max_seg_src_w || max_seg_src_w < 32 || h == 0 {
        return vec![(0, w)];
    }
    // 估算背景亮度（取上下边缘中位抽样灰度）
    let mut bg_samples = Vec::new();
    let step_x = (w / 32).max(1);
    let mut sx = 0usize;
    while sx < w {
        for &sy in &[0usize, h - 1] {
            let i = (sy * w + sx) * 3;
            if i + 2 < rgb.len() {
                let lum = (rgb[i] as u32 * 299 + rgb[i + 1] as u32 * 587 + rgb[i + 2] as u32 * 114) / 1000;
                bg_samples.push(lum as u8);
            }
        }
        sx += step_x;
    }
    bg_samples.sort_unstable();
    let bg_lum = bg_samples.get(bg_samples.len() / 2).copied().unwrap_or(255) as i32;

    // 统计每一列与背景差异较大的“墨迹像素”数量
    let mut col_ink = vec![0u32; w];
    for y in 0..h {
        let row = y * w * 3;
        for x in 0..w {
            let i = row + x * 3;
            let lum = (rgb[i] as i32 * 299 + rgb[i + 1] as i32 * 587 + rgb[i + 2] as i32 * 114) / 1000;
            if (lum - bg_lum).abs() > 28 {
                col_ink[x] += 1;
            }
        }
    }

    let mut ranges = Vec::new();
    let mut start = 0usize;
    let search_win = (max_seg_src_w / 5).max(24);
    // 真实空白谷底判定阈值：优先 3 列全空（score == 0），最多容忍极轻微抗锯齿噪点
    let max_valley_score = (h as u32 / 10).clamp(1, 3);
    let max_center_ink = (h as u32 / 16).min(1);
    while w - start > max_seg_src_w {
        let target = start + max_seg_src_w;
        let find_valley = |lo: usize, hi: usize| -> Option<usize> {
            if lo >= hi {
                return None;
            }
            let mut best_x: Option<usize> = None;
            let mut best_score = u32::MAX;
            for x in lo..hi {
                let c_ink = col_ink[x];
                if c_ink > max_center_ink {
                    continue;
                }
                let score = col_ink[x.saturating_sub(1)] + c_ink + col_ink[(x + 1).min(w - 1)];
                if score > max_valley_score {
                    continue;
                }
                let better = match best_x {
                    None => true,
                    Some(bx) => {
                        score < best_score
                            || (score == best_score && x.abs_diff(target) < bx.abs_diff(target))
                    }
                };
                if better {
                    best_score = score;
                    best_x = Some(x);
                }
            }
            best_x
        };
        let lo = target.saturating_sub(search_win).max(start + max_seg_src_w / 2);
        let hi = (target + 16).min(w.saturating_sub(16));
        let chosen = find_valley(lo, hi).or_else(|| {
            // 窄窗口未找到真谷底时适度扩窗，避免在字符/连字符中间硬切
            let wide_lo = (start + max_seg_src_w / 3).max(start + 16);
            let wide_hi = (target + search_win / 2).min(w.saturating_sub(16));
            find_valley(wide_lo, wide_hi)
        });
        let Some(best_x) = chosen else {
            // 整段连续无空白谷底：宁可保留整行也不劈开字符/连字符
            break;
        };
        if best_x <= start + 8 {
            break;
        }
        ranges.push((start, best_x));
        start = best_x;
    }
    if start < w {
        ranges.push((start, w));
    }
    ranges
}

/// 拼接超宽行分段识别结果：英文/数字边界自动补空格。
fn join_segment_texts(parts: &[String]) -> String {
    let mut out = String::new();
    for p in parts {
        let t = p.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            let prev = out.chars().last().unwrap_or(' ');
            let next = t.chars().next().unwrap_or(' ');
            if (prev.is_ascii_alphanumeric() || ",.;:!?)]}".contains(prev))
                && (next.is_ascii_alphanumeric() || "([{\"'".contains(next))
            {
                out.push(' ');
            }
        }
        out.push_str(t);
    }
    out
}

/// 判断某行是否值得进入韩文逐行重试（避免纯英/中/日图里单个微小图标/噪点误触发 ~500ms 韩文模型冷加载）。
fn should_queue_kr_retry(
    box_w: f32,
    box_h: f32,
    dropped_low_conf: bool,
    empty_or_garbage: bool,
    line: Option<(&str, f32)>,
    retry_conf: f32,
) -> bool {
    let min_dim = box_w.min(box_h);
    let max_dim = box_w.max(box_h);
    if min_dim < 10.0 || max_dim < 18.0 || (box_w * box_h) < 200.0 {
        return false;
    }
    if dropped_low_conf || empty_or_garbage {
        return true;
    }
    let Some((txt, conf)) = line else {
        return false;
    };
    if conf >= retry_conf {
        return false;
    }
    // 明显是干净英文/数字短词且置信度尚可时，不浪费韩文模型冷加载与推理
    if conf >= 0.72 {
        let alnum = txt.chars().filter(|c| c.is_ascii_alphanumeric()).count();
        let all_ascii_prose = txt
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || ".,:;!?-_/'\"()[]".contains(c));
        if alnum >= 3 && all_ascii_prose {
            return false;
        }
    }
    // 明显含假名且置信度尚可的日文行同样跳过（极低置信日文仍保留重试机会）
    if conf >= 0.75 && crate::ocr::blocks::has_kana(txt) {
        return false;
    }
    true
}

/// 判定逐行韩文重试结果是否优于原中/英/日识别结果（严格要求 Hangul 证据与置信度余量，防误劫持）。
fn should_replace_line_with_korean(
    def: Option<(&str, f32)>,
    kr: Option<(&str, f32)>,
) -> bool {
    let Some((kr_text, kr_conf)) = kr else {
        return false;
    };
    let kr_hangul = kr_text
        .chars()
        .filter(|&c| ('\u{AC00}'..='\u{D7AF}').contains(&c))
        .count();
    match def {
        None => kr_hangul >= 2 || (kr_hangul >= 1 && kr_conf >= 0.82),
        Some((def_text, def_conf)) => {
            if kr_hangul < 2 {
                return false;
            }
            let min_margin = if crate::ocr::blocks::has_kana(def_text) {
                0.12
            } else {
                0.08
            };
            kr_conf > def_conf + min_margin
        }
    }
}

/// 执行纯 OCR 检测与识别（不做业务后处理），返回原始行及统计信息供 `pipeline` 评估与后处理。
pub fn recognize_raw(frame: &Frame) -> Result<RawOcrOutput, String> {
    if frame.width <= 0 || frame.height <= 0 {
        return Err("空图像".to_string());
    }
    let pixels = (frame.width as u64) * (frame.height as u64);
    if pixels > MAX_PIXELS {
        return Err("选区过大（超过 4000 万像素上限）".to_string());
    }
    let mut g = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let eng = ensure_loaded(&mut g)?;

    // 1) 转 RGB；大图按面积缩小，小字号紧贴截图适度放大（提高公式/下标/小字检测召回）
    let (orig_w, orig_h) = (frame.width as usize, frame.height as usize);
    let expected_len = orig_w
        .checked_mul(orig_h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "图像尺寸溢出".to_string())?;
    if frame.bgra.len() < expected_len {
        return Err("图像缓冲区长度不足".to_string());
    }
    let mut rgb = img::bgra_to_rgb(&frame.bgra, orig_w, orig_h);
    let (mut sw, mut sh) = (orig_w, orig_h);
    let mut scale = 1.0f32;
    if sw.max(sh) > MAX_SIDE {
        scale = MAX_SIDE as f32 / sw.max(sh) as f32;
        let nw = ((sw as f32 * scale) as usize).max(1);
        let nh = ((sh as f32 * scale) as usize).max(1);
        rgb = img::resize_rgb_box(&rgb, sw, sh, nw, nh);
        sw = nw;
        sh = nh;
    } else if sh < 120 && sw.max(sh) < 600 {
        let up = (64.0 / sh.max(16) as f32).clamp(1.25, 2.5);
        let nw = ((sw as f32 * up).round() as usize).min(MAX_SIDE);
        let nh = ((sh as f32 * up).round() as usize).min(MAX_SIDE);
        if nw > sw && nh > sh {
            scale = nw as f32 / sw as f32;
            rgb = img::resize_rgb_bilinear(&rgb, sw, sh, nw, nh);
            sw = nw;
            sh = nh;
        }
    }

    // 2) 四周自适应底色留白（防止紧贴文字框拖选时首尾字符被 DBNet 切掉）
    let border_pad = if sw.min(sh) < 80 { 16usize } else { 12usize };
    let (padded_rgb, pw, ph) = img::pad_rgb_adaptive(&rgb, sw, sh, border_pad);

    // 3) 文字检测 + 多栏 XY-Cut 阅读顺序排序
    let det_res = det::detect_boxes(&mut eng.det, &eng.det_in, &padded_rgb, pw, ph)?;
    if det_res.boxes.is_empty() {
        return Ok(RawOcrOutput::default());
    }
    let total_boxes = det_res.boxes.len();

    // 4) 裁剪（倾斜 8°~45° 旋转矫正 / 竖排逆时针 90°）并缩放到 REC_HEIGHT=48
    //    对超宽全屏文本行（如 2K/4K 下的 arXiv Abstract，缩放到高 48 后超过 SPLIT_REC_WIDTH），
    //    按空白列智能分段识别，避免强行压扁到 MAX_REC_WIDTH 导致整行乱码被低置信过滤丢弃！
    struct CropItem {
        line_idx: usize,
        seg_idx: usize,
        nw: usize,
        rgb48: Vec<u8>,
    }
    let mut line_boxes: Vec<[f32; 4]> = Vec::with_capacity(det_res.boxes.len());
    let mut line_rots: Vec<Option<LineRot>> = Vec::with_capacity(det_res.boxes.len());
    let mut line_seg_counts: Vec<usize> = Vec::with_capacity(det_res.boxes.len());
    let mut crops: Vec<CropItem> = Vec::with_capacity(det_res.boxes.len());
    let pad = 2.0f32;
    let inv_scale = 1.0 / scale;
    let bp = border_pad as f32;

    for b in det_res.boxes {
        let x1p = (b.box4[0] - pad).round().clamp(0.0, pw as f32) as usize;
        let y1p = (b.box4[1] - pad).round().clamp(0.0, ph as f32) as usize;
        let x2p = (b.box4[2] + pad).round().clamp(0.0, pw as f32) as usize;
        let y2p = (b.box4[3] + pad).round().clamp(0.0, ph as f32) as usize;
        if x2p <= x1p + 2 || y2p <= y1p + 2 {
            continue;
        }
        let rot_orig = b.rot.as_ref().map(|r| {
            let d_u = (r.major * r.minor) * det::UNCLIP_RATIO
                / (2.0 * (r.major + r.minor)).max(1.0);
            let extra_w = r.major * 0.08 + (r.minor * 0.5).max(8.0);
            LineRot {
                cx: ((r.cx - bp) * inv_scale).clamp(0.0, orig_w as f32),
                cy: ((r.cy - bp) * inv_scale).clamp(0.0, orig_h as f32),
                major: (r.major + extra_w + 2.0 * d_u + 2.0 * pad) * inv_scale,
                minor: (r.minor + 2.0 * d_u + 2.0 * pad) * inv_scale,
                angle_deg: r.angle_deg,
            }
        });
        let (mut crop_rgb, mut cw, mut ch) = if let Some(rot) = b.rot {
            img::crop_rotated_rgb(&padded_rgb, pw, ph, &rot, det::UNCLIP_RATIO, MAX_SIDE, pad)
        } else {
            img::crop_rgb_rect(&padded_rgb, pw, ph, x1p, y1p, x2p, y2p)
        };
        if b.vertical {
            let (rot_rgb, rw, rh) = img::rotate_90_ccw(&crop_rgb, cw, ch);
            crop_rgb = rot_rgb;
            cw = rw;
            ch = rh;
        }
        if cw < 3 || ch < 3 {
            continue;
        }
        // 剥离边缘表格分隔线并收紧过厚垂直空白（保持 >=16% 墨迹边距），提升 } / 表格短词识别率
        let (refined_rgb, rcw, rch) = img::refine_crop_rgb(&crop_rgb, cw, ch);
        let ideal_w = ((rcw as f32 * REC_HEIGHT as f32) / rch as f32).round() as usize;
        let ranges = if ideal_w > MAX_REC_WIDTH {
            let max_src_w = ((rch as f32 * SPLIT_REC_WIDTH as f32) / REC_HEIGHT as f32)
                .round()
                .max(64.0) as usize;
            split_wide_crop_ranges(&refined_rgb, rcw, rch, max_src_w)
        } else {
            vec![(0, rcw)]
        };

        // 映射回原始截图坐标（减去留白边框与缩放系数）
        let ox1 = ((x1p as f32 - bp) * inv_scale).clamp(0.0, orig_w as f32);
        let oy1 = ((y1p as f32 - bp) * inv_scale).clamp(0.0, orig_h as f32);
        let ox2 = ((x2p as f32 - bp) * inv_scale).clamp(0.0, orig_w as f32);
        let oy2 = ((y2p as f32 - bp) * inv_scale).clamp(0.0, orig_h as f32);
        let line_idx = line_boxes.len();
        line_boxes.push([ox1, oy1, ox2, oy2]);
        line_rots.push(rot_orig);
        line_seg_counts.push(ranges.len());

        for (seg_idx, (sx0, sx1)) in ranges.into_iter().enumerate() {
            let sw_seg = sx1.saturating_sub(sx0);
            if sw_seg < 2 {
                continue;
            }
            let (seg_rgb, scw, sch) = if sx0 == 0 && sx1 == rcw {
                (refined_rgb.clone(), rcw, rch)
            } else {
                img::crop_rgb_rect(&refined_rgb, rcw, rch, sx0, 0, sx1, rch)
            };
            let nw = (((scw as f32 * REC_HEIGHT as f32) / sch as f32).round() as usize)
                .clamp(1, MAX_REC_WIDTH);
            let rgb48 = img::resize_rgb_adaptive(&seg_rgb, scw, sch, nw, REC_HEIGHT);
            crops.push(CropItem {
                line_idx,
                seg_idx,
                nw,
                rgb48,
            });
        }
    }
    if crops.is_empty() {
        return Ok(RawOcrOutput {
            total_boxes,
            has_vertical: det_res.has_vertical,
            multi_column: det_res.multi_column,
            ..Default::default()
        });
    }

    // 5) 按宽度分桶动态 batch 识别（支持 auto / zh_jp / kr 零重复检测热切换）
    let mut order: Vec<usize> = (0..crops.len()).collect();
    order.sort_by_key(|&i| crops[i].nw);
    let _ = line_seg_counts;

    /// 本地 PP-OCRv5 识别模型逐行韩文重试阈值（auto 模式下低于此置信度的行也会尝试韩文模型）
    const KR_RETRY_CONF: f32 = 0.85;

    struct LineEval {
        line: Option<PLine>,
        low_chars: usize,
        dropped_low_conf: bool,
        empty_or_garbage: bool,
    }

    let run_pass = |rec: &mut Session,
                    rec_in: &str,
                    chars: &[String],
                    line_mask: Option<&[bool]>|
     -> Result<Vec<LineEval>, String> {
        let mut results: Vec<Option<(String, f32, usize)>> = vec![None; crops.len()];
        let active_order: Vec<usize> = match line_mask {
            None => order.clone(),
            Some(mask) => order
                .iter()
                .copied()
                .filter(|&ci| mask.get(crops[ci].line_idx).copied().unwrap_or(false))
                .collect(),
        };
        let mut idx = 0usize;
        let mut rec_lut = [0.0f32; 256];
        for v in 0..256 {
            rec_lut[v] = (v as f32 / 255.0 - 0.5) / 0.5;
        }
        while idx < active_order.len() {
            let start = idx;
            let min_w = crops[active_order[start]].nw;
            idx += 1;
            while idx < active_order.len() && (idx - start) < MAX_BATCH {
                let w = crops[active_order[idx]].nw;
                if w > (min_w as f32 * 1.5 + 32.0) as usize {
                    break;
                }
                idx += 1;
            }
            let bucket = &active_order[start..idx];
            let batch_w = bucket.iter().map(|&ci| crops[ci].nw).max().unwrap_or(1);
            let bsz = bucket.len();

            let mut input = vec![0.0f32; bsz * 3 * REC_HEIGHT * batch_w];
            let plane = REC_HEIGHT * batch_w;
            for (bi, &ci) in bucket.iter().enumerate() {
                let c = &crops[ci];
                let base = bi * 3 * plane;
                for y in 0..REC_HEIGHT {
                    for x in 0..c.nw {
                        let s = (y * c.nw + x) * 3;
                        let d = y * batch_w + x;
                        input[base + d] = rec_lut[c.rgb48[s] as usize];
                        input[base + plane + d] = rec_lut[c.rgb48[s + 1] as usize];
                        input[base + 2 * plane + d] = rec_lut[c.rgb48[s + 2] as usize];
                    }
                }
            }

            let tensor = Tensor::from_array(([bsz, 3, REC_HEIGHT, batch_w], input))
                .map_err(|e| format!("构建 rec 输入张量失败: {e}"))?;
            let outs = rec
                .run(ort::inputs![rec_in => tensor])
                .map_err(|e| format!("rec 推理失败: {e}"))?;
            let (shape, probs) = outs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("提取 rec 输出失败: {e}"))?;
            if shape.len() != 3 || shape[1] <= 0 || shape[2] <= 0 {
                return Err(format!("rec 输出维度异常: {shape:?}"));
            }
            let seq_len = shape[1] as usize;
            let vocab = shape[2] as usize;
            let needed = bsz
                .checked_mul(seq_len)
                .and_then(|n| n.checked_mul(vocab))
                .ok_or_else(|| "rec 输出尺寸溢出".to_string())?;
            if probs.len() < needed {
                return Err("rec 输出缓冲区长度不足".to_string());
            }
            for (bi, &ci) in bucket.iter().enumerate() {
                let slice = &probs[bi * seq_len * vocab..(bi + 1) * seq_len * vocab];
                let (text, conf, _min_c, low_chars) = rec::ctc_decode_stats(slice, seq_len, vocab, chars);
                results[ci] = Some((text, conf, low_chars));
            }
        }

        let mut seg_buckets: Vec<Vec<(usize, String, f32, usize)>> = vec![Vec::new(); line_boxes.len()];
        for (ci, c) in crops.iter().enumerate() {
            if let Some((text, conf, low_chars)) = results[ci].take() {
                seg_buckets[c.line_idx].push((c.seg_idx, text, conf, low_chars));
            }
        }

        let mut evals = Vec::with_capacity(line_boxes.len());
        for (li, mut segs) in seg_buckets.into_iter().enumerate() {
            if segs.is_empty() {
                evals.push(LineEval {
                    line: None,
                    low_chars: 0,
                    dropped_low_conf: false,
                    empty_or_garbage: false,
                });
                continue;
            }
            segs.sort_by_key(|s| s.0);
            let mut parts: Vec<String> = Vec::new();
            let mut w_sum = 0usize;
            let mut conf_sum = 0.0f32;
            let mut low_chars = 0usize;
            for (_, txt, cf, lc) in segs {
                let trimmed = txt.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let clen = trimmed.chars().count();
                w_sum += clen;
                conf_sum += cf * clen as f32;
                low_chars += lc;
                parts.push(trimmed.to_string());
            }
            let text = join_segment_texts(&parts);
            let conf = if w_sum > 0 { conf_sum / w_sum as f32 } else { 0.0 };
            if text.trim().is_empty() || rec::is_garbage(&text) {
                evals.push(LineEval {
                    line: None,
                    low_chars: 0,
                    dropped_low_conf: false,
                    empty_or_garbage: true,
                });
                continue;
            }
            let threshold = if rec::is_kept_single_symbol(&text) {
                MIN_CONF_SYMBOL
            } else {
                MIN_CONF
            };
            if conf < threshold {
                evals.push(LineEval {
                    line: None,
                    low_chars: 0,
                    dropped_low_conf: true,
                    empty_or_garbage: false,
                });
                continue;
            }
            let rconf = (conf * 1000.0).round() / 1000.0;
            let ob = line_boxes[li];
            evals.push(LineEval {
                line: Some(PLine {
                    text,
                    left: ob[0],
                    top: ob[1],
                    right: ob[2],
                    bottom: ob[3],
                    conf: rconf,
                    rot: line_rots[li],
                }),
                low_chars,
                dropped_low_conf: false,
                empty_or_garbage: false,
            });
        }
        Ok(evals)
    };

    let rec_lang = crate::core::config::current().ocr_rec_lang;
    let mut evals = if rec_lang == "kr" && eng.kr_paths.is_some() {
        if ensure_kr_loaded(eng)? {
            let kr = eng.kr_rec.as_mut().unwrap();
            run_pass(&mut kr.session, kr.input.as_str(), &kr.chars, None)?
        } else {
            run_pass(&mut eng.rec, eng.rec_in.as_str(), &eng.chars, None)?
        }
    } else {
        run_pass(&mut eng.rec, eng.rec_in.as_str(), &eng.chars, None)?
    };

    // auto 模式：按行筛选丢弃/低置信候选，仅对这些 crops 复用韩文识别模型重试，
    // 既能救回混排图（EN+JP+KR）里的单个韩文气泡与单行韩文截图，也不破坏其余中/英/日行。
    if rec_lang == "auto" && eng.kr_paths.is_some() {
        let mut mask = vec![false; evals.len()];
        let mut cand_count = 0usize;
        for (li, ev) in evals.iter().enumerate() {
            let ob = line_boxes[li];
            let retry = should_queue_kr_retry(
                ob[2] - ob[0],
                ob[3] - ob[1],
                ev.dropped_low_conf,
                ev.empty_or_garbage,
                ev.line.as_ref().map(|l| (l.text.as_str(), l.conf)),
                KR_RETRY_CONF,
            );
            if retry {
                mask[li] = true;
                cand_count += 1;
            }
        }
        if cand_count > 0 {
            if let Ok(true) = ensure_kr_loaded(eng) {
                let kr = eng.kr_rec.as_mut().unwrap();
                if let Ok(kr_evals) =
                    run_pass(&mut kr.session, kr.input.as_str(), &kr.chars, Some(&mask))
                {
                    let mut replaced = 0usize;
                    let mut hangul_total = 0usize;
                    for (li, kr_ev) in kr_evals.into_iter().enumerate() {
                        if !mask[li] {
                            continue;
                        }
                        if should_replace_line_with_korean(
                            evals[li].line.as_ref().map(|l| (l.text.as_str(), l.conf)),
                            kr_ev.line.as_ref().map(|l| (l.text.as_str(), l.conf)),
                        ) {
                            if let Some(ref kl) = kr_ev.line {
                                hangul_total += kl
                                    .text
                                    .chars()
                                    .filter(|&c| ('\u{AC00}'..='\u{D7AF}').contains(&c))
                                    .count();
                            }
                            evals[li] = kr_ev;
                            replaced += 1;
                        }
                    }
                    if replaced > 0 {
                        crate::core::log::log(&format!(
                            "ocr auto-rec korean per-line merge: replaced={replaced}/{cand_count} (total_lines={}, hangul={hangul_total})",
                            evals.len()
                        ));
                    }
                }
            }
        }
    }

    let mut lines = Vec::new();
    let mut dropped_low_conf = 0usize;
    let mut total_chars = 0usize;
    let mut total_low_chars = 0usize;
    let mut min_line_conf = 1.0f32;
    for ev in evals {
        if ev.dropped_low_conf {
            dropped_low_conf += 1;
            continue;
        }
        if let Some(l) = ev.line {
            total_chars += l.text.chars().count();
            total_low_chars += ev.low_chars;
            if !rec::is_kept_single_symbol(&l.text) && l.conf < min_line_conf {
                min_line_conf = l.conf;
            }
            lines.push(l);
        }
    }
    let low_char_ratio = if total_chars > 0 {
        total_low_chars as f32 / total_chars as f32
    } else {
        0.0
    };
    let eff_min_line_conf = if lines.is_empty() { 0.0 } else { min_line_conf };

    Ok(RawOcrOutput {
        lines,
        dropped_low_conf,
        total_boxes,
        has_vertical: det_res.has_vertical,
        multi_column: det_res.multi_column,
        low_char_ratio,
        min_line_conf: eff_min_line_conf,
        det_boxes: line_boxes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_png_frame(path: &std::path::Path) -> Frame {
        let f = std::fs::File::open(path).unwrap();
        let mut dec = png::Decoder::new(std::io::BufReader::new(f));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        let bytes = &buf[..info.buffer_size()];
        let (w, h) = (info.width as usize, info.height as usize);
        let mut bgra = vec![0u8; w * h * 4];
        let set = |bgra: &mut [u8], i: usize, r: u8, g: u8, b: u8| {
            bgra[i * 4] = b;
            bgra[i * 4 + 1] = g;
            bgra[i * 4 + 2] = r;
            bgra[i * 4 + 3] = 255;
        };
        match info.color_type {
            png::ColorType::Rgba => {
                for i in 0..w * h {
                    set(&mut bgra, i, bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2]);
                }
            }
            png::ColorType::Rgb => {
                for i in 0..w * h {
                    set(&mut bgra, i, bytes[i * 3], bytes[i * 3 + 1], bytes[i * 3 + 2]);
                }
            }
            png::ColorType::Grayscale => {
                for i in 0..w * h {
                    let v = bytes[i];
                    set(&mut bgra, i, v, v, v);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for i in 0..w * h {
                    let v = bytes[i * 2];
                    set(&mut bgra, i, v, v, v);
                }
            }
            other => panic!("unsupported png color type: {other:?}"),
        }
        Frame {
            width: w as i32,
            height: h as i32,
            bgra,
        }
    }

    #[test]
    fn splits_ultra_wide_line_at_whitespace_valley() {
        let (w, h) = (1200usize, 20usize);
        let mut rgb = vec![255u8; w * h * 3];
        // 在 x=400..430 放空白谷底，其余模拟深色字笔画
        for y in 4..16 {
            for x in 0..w {
                if (400..430).contains(&x) || (810..840).contains(&x) {
                    continue;
                }
                if x % 5 != 0 {
                    let i = (y * w + x) * 3;
                    rgb[i] = 20;
                    rgb[i + 1] = 20;
                    rgb[i + 2] = 20;
                }
            }
        }
        let ranges = split_wide_crop_ranges(&rgb, w, h, 420);
        assert!(ranges.len() >= 3);
        let cut1 = ranges[0].1;
        assert!((400..430).contains(&cut1), "cut1={cut1} should hit whitespace valley");
        assert_eq!(ranges.last().unwrap().1, w);
        assert_eq!(
            join_segment_texts(&["The dominant sequence".into(), "transduction models.".into()]),
            "The dominant sequence transduction models."
        );
    }

    /// 回归对比测试（默认忽略，手动运行）：
    /// 可通过 COPYCAT_MODELS_DIR 指定 v4 或 v5 模型目录进行 A/B 评测。
    #[test]
    #[ignore]
    fn native_synth_corpus_accuracy() {
        let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let dll = ws.join("copycat/runtime/onnxruntime.dll");
        assert!(dll.exists(), "onnxruntime.dll not found: {}", dll.display());
        std::env::set_var("COPYCAT_ORT_DLL", &dll);
        assert!(available(), "native engine unavailable (models?)");
        let t0 = std::time::Instant::now();
        warmup().expect("warmup");
        eprintln!("backend={} warmup={}ms", backend_name(), t0.elapsed().as_millis());
        let dir = ws.join("_tools/synth");
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| {
                let p = e.unwrap().path();
                if p.extension().map(|x| x == "png").unwrap_or(false) {
                    Some(p.file_stem().unwrap().to_string_lossy().to_string())
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        let mut out = serde_json::Map::new();
        for name in names {
            let path = dir.join(format!("{name}.png"));
            let frame = load_png_frame(&path);
            let t = std::time::Instant::now();
            let raw = recognize_raw(&frame).expect("recognize_raw");
            let lines = crate::ocr::postfix::run(raw.lines.clone(), "all");
            let ms = t.elapsed().as_millis();
            let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
            eprintln!(
                "NATIVE {name} {ms}ms lines={} dropped={} multi_col={} vert={}\n{}",
                text.len(),
                raw.dropped_low_conf,
                raw.multi_column,
                raw.has_vertical,
                text.join("\n")
            );
            out.insert(
                name,
                serde_json::json!({
                    "ms": ms as u64,
                    "lines": text,
                    "dropped": raw.dropped_low_conf,
                    "multi_column": raw.multi_column,
                    "has_vertical": raw.has_vertical,
                    "text": text.join("\n")
                }),
            );
        }
        // 附加实拍手写 / 公式 / 复杂截图
        for real in [
            "handwriting_test.png",
            "math_line.png",
            "course_test.png",
            "course_test_dark.png",
            "brace_capture.png",
            "dense_capture.png",
            "f_capture.png",
        ] {
            let p = ws.join("_tools").join(real);
            if !p.is_file() {
                continue;
            }
            let frame = load_png_frame(&p);
            let t = std::time::Instant::now();
            let raw = recognize_raw(&frame).expect("recognize_raw real");
            let q = crate::ocr::types::assess_with_stats(&raw.lines, raw.dropped_low_conf, raw.total_boxes);
            let ms = t.elapsed().as_millis();
            let text: Vec<&str> = raw.lines.iter().map(|l| l.text.as_str()).collect();
            eprintln!(
                "REAL {real} {ms}ms lines={} dropped={} q={:.2}({})\n{}",
                text.len(),
                raw.dropped_low_conf,
                q.score,
                q.reason,
                text.join("\n")
            );
            out.insert(
                format!("real:{real}"),
                serde_json::json!({
                    "ms": ms as u64,
                    "lines": text,
                    "dropped": raw.dropped_low_conf,
                    "q_score": q.score,
                    "q_reason": q.reason,
                    "text": text.join("\n")
                }),
            );
        }
        let tag = std::env::var("COPYCAT_EVAL_OUT")
            .unwrap_or_else(|_| "native_synth_out.json".to_string());
        let outp = ws.join("_tools").join(tag);
        std::fs::write(&outp, serde_json::to_string_pretty(&out).unwrap()).unwrap();
        eprintln!("wrote {}", outp.display());
    }

    /// 难度梯度全链路评测（recognize_raw -> assess_with_stats -> postfix -> clean::process）
    #[test]
    #[ignore]
    fn gradient_eval_pipeline() {
        let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let dll = ws.join("copycat/runtime/onnxruntime.dll");
        std::env::set_var("COPYCAT_ORT_DLL", &dll);
        assert!(available(), "native engine unavailable");
        let t0 = std::time::Instant::now();
        warmup().expect("warmup");
        eprintln!("backend={} warmup={}ms", backend_name(), t0.elapsed().as_millis());

        let gdir = ws.join("_tools/grad_eval");
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(gdir.join("manifest.json")).unwrap())
                .unwrap();
        let cases = manifest["cases"].as_array().unwrap();
        let mut results = Vec::new();
        for c in cases {
            let id = c["id"].as_str().unwrap();
            let file = c["file"].as_str().unwrap();
            let pm = c["post_mode"].as_str().unwrap_or("general");
            let frame = load_png_frame(&gdir.join(file));
            let t = std::time::Instant::now();
            let raw = recognize_raw(&frame).expect("recognize_raw");
            let q = crate::ocr::types::assess_with_detail(
                &raw.lines,
                raw.dropped_low_conf,
                raw.total_boxes,
                raw.low_char_ratio,
                raw.min_line_conf,
            );
            let post = crate::ocr::postfix::run(raw.lines.clone(), pm);
            let ocr_lines: Vec<crate::ocr::OcrLine> =
                post.iter().map(crate::ocr::OcrLine::from).collect();
            let mut cfg = crate::core::config::Config::default();
            cfg.post_mode = pm.to_string();
            let final_text = crate::text::clean::process(&ocr_lines, &cfg);
            let raw_text = raw
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let is_math = crate::ocr::rules::looks_like_math_or_code(&raw_text);
            let ms = t.elapsed().as_millis() as u64;
            let avg_conf = if raw.lines.is_empty() {
                0.0
            } else {
                raw.lines.iter().map(|l| l.conf).sum::<f32>() / raw.lines.len() as f32
            };
            let would_ai = q.score < cfg.ai_fallback_score || (is_math && q.score < 0.88);
            results.push(serde_json::json!({
                "id": id,
                "level": c["level"],
                "category": c["category"],
                "ms": ms,
                "raw_lines": raw.lines.len(),
                "total_boxes": raw.total_boxes,
                "dropped": raw.dropped_low_conf,
                "avg_conf": (avg_conf * 1000.0).round() / 1000.0,
                "q_score": (q.score * 1000.0).round() / 1000.0,
                "q_reason": q.reason,
                "multi_column": raw.multi_column,
                "has_vertical": raw.has_vertical,
                "is_math_code": is_math,
                "would_ai": would_ai,
                "raw_text": raw_text,
                "final_text": final_text,
            }));
            eprintln!(
                "GRAD {id:24} {ms:3}ms boxes={} kept={} drop={} conf={:.2} q={:.2} mc={} vt={} ai={}",
                raw.total_boxes, raw.lines.len(), raw.dropped_low_conf, avg_conf, q.score, raw.multi_column, raw.has_vertical, would_ai
            );
        }
        let out_name = std::env::var("COPYCAT_EVAL_OUT")
            .unwrap_or_else(|_| "result_v5.json".to_string());
        std::fs::write(
            gdir.join(out_name),
            serde_json::to_string_pretty(&serde_json::json!({"backend": backend_name(), "results": results})).unwrap(),
        )
        .unwrap();
    }

    /// 日漫难例 + 英/日/韩混排单图 + 单行韩文实测（默认忽略，手动运行）
    #[test]
    #[ignore]
    fn jp_manga_eval_pipeline() {
        let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let dll = ws.join("copycat/runtime/onnxruntime.dll");
        std::env::set_var("COPYCAT_ORT_DLL", &dll);
        assert!(available(), "native engine unavailable");
        warmup().expect("warmup");

        let dir = ws.join("_tools/jp_manga_eval");
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap())
                .unwrap();
        let mut results = Vec::new();
        for c in manifest["cases"].as_array().unwrap() {
            let id = c["id"].as_str().unwrap();
            let file = c["file"].as_str().unwrap();
            let frame = load_png_frame(&dir.join(file));
            let t = std::time::Instant::now();
            let raw = recognize_raw(&frame).expect("recognize_raw");
            let ms = t.elapsed().as_millis() as u64;
            let lines: Vec<String> = raw.lines.iter().map(|l| l.text.clone()).collect();
            let joined = lines.join("\n");
            let expects: Vec<String> = c["expect_contains"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            let missed: Vec<String> = expects
                .iter()
                .filter(|k| !joined.contains(k.as_str()))
                .cloned()
                .collect();
            let hangul = joined
                .chars()
                .filter(|&ch| ('\u{AC00}'..='\u{D7AF}').contains(&ch))
                .count();
            let kana = joined
                .chars()
                .filter(|&ch| crate::ocr::blocks::has_kana(&ch.to_string()))
                .count();
            eprintln!(
                "JP {id:18} {ms:3}ms boxes={} kept={} drop={} vt={} kana={kana} hangul={hangul} hit={}/{}\n  lines={lines:?}\n  missed={missed:?}",
                raw.total_boxes,
                raw.lines.len(),
                raw.dropped_low_conf,
                raw.has_vertical,
                expects.len() - missed.len(),
                expects.len(),
            );
            results.push(serde_json::json!({
                "id": id,
                "ms": ms,
                "boxes": raw.total_boxes,
                "kept": raw.lines.len(),
                "drop": raw.dropped_low_conf,
                "has_vertical": raw.has_vertical,
                "kana": kana,
                "hangul": hangul,
                "lines": lines,
                "missed": missed,
            }));
        }
        // 可选附加单图回归（通过 COPYCAT_EXTRA_EVAL_IMG 传入绝对路径）
        if let Ok(extra) = std::env::var("COPYCAT_EXTRA_EVAL_IMG") {
            let mix = std::path::PathBuf::from(&extra);
            if mix.is_file() {
                let frame = load_png_frame(&mix);
                let t = std::time::Instant::now();
                let raw = recognize_raw(&frame).expect("recognize_raw extra");
                let ms = t.elapsed().as_millis() as u64;
                let lines: Vec<String> = raw.lines.iter().map(|l| l.text.clone()).collect();
                let joined = lines.join("\n");
                let hangul = joined
                    .chars()
                    .filter(|&ch| ('\u{AC00}'..='\u{D7AF}').contains(&ch))
                    .count();
                let kana = joined
                    .chars()
                    .filter(|&ch| crate::ocr::blocks::has_kana(&ch.to_string()))
                    .count();
                let blks = crate::ocr::blocks::build_blocks(&raw.lines, &frame, 0, 0);
                eprintln!(
                    "JP extra {:18} {ms:3}ms boxes={} kept={} drop={} blocks={} kana={kana} hangul={hangul}\n  lines={lines:?}",
                    mix.file_name().unwrap_or_default().to_string_lossy(),
                    raw.total_boxes,
                    raw.lines.len(),
                    raw.dropped_low_conf,
                    blks.len(),
                );
            }
        }
        // 打印 furigana 过滤后的 blocks 数，验证翻译层零重复小气泡
        let furi_p = dir.join("jp_furigana.png");
        if furi_p.is_file() {
            let frame = load_png_frame(&furi_p);
            let raw = recognize_raw(&frame).expect("recognize_raw furi");
            let blks = crate::ocr::blocks::build_blocks(&raw.lines, &frame, 0, 0);
            let btexts: Vec<String> = blks.iter().map(|b| b.text.clone()).collect();
            eprintln!("JP furigana blocks={} texts={btexts:?}", blks.len());
        }
        std::fs::write(
            dir.join("result_jp_eval.json"),
            serde_json::to_string_pretty(&results).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn split_wide_crop_never_slices_solid_ink_but_splits_real_gap() {
        let (w, h) = (320usize, 24usize);
        // 1) 全列有墨迹：不得从字符/连字符中间硬切
        let mut solid = vec![255u8; w * h * 3];
        for x in 0..w {
            for y in 4..20 {
                let i = (y * w + x) * 3;
                solid[i] = 20;
                solid[i + 1] = 20;
                solid[i + 2] = 20;
            }
        }
        assert_eq!(split_wide_crop_ranges(&solid, w, h, 200), vec![(0, w)]);

        // 2) 在 x=175..190 处留真实空白谷底：应在该谷底切开
        let mut gapped = solid.clone();
        for x in 175..190 {
            for y in 0..h {
                let i = (y * w + x) * 3;
                gapped[i] = 255;
                gapped[i + 1] = 255;
                gapped[i + 2] = 255;
            }
        }
        let segs = split_wide_crop_ranges(&gapped, w, h, 200);
        assert_eq!(segs.len(), 2);
        assert!(segs[0].1 >= 175 && segs[0].1 < 190, "split at {:?}", segs);
        assert_eq!(segs[1], (segs[0].1, w));

        // 3) 同分为 0 的两处纯空白谷底（x=130..136 远离 target=200，x=196..204 紧贴 target=200）：应取靠 target 最近者
        let mut two_gaps = solid.clone();
        for (a, b) in [(130usize, 136usize), (196usize, 204usize)] {
            for x in a..b {
                for y in 0..h {
                    let i = (y * w + x) * 3;
                    two_gaps[i] = 255;
                    two_gaps[i + 1] = 255;
                    two_gaps[i + 2] = 255;
                }
            }
        }
        let segs2 = split_wide_crop_ranges(&two_gaps, w, h, 200);
        assert_eq!(segs2.len(), 2);
        assert!(segs2[0].1 >= 196 && segs2[0].1 < 204, "expected gap near target=200, got {:?}", segs2);
    }

    #[test]
    fn korean_per_line_replacement_requires_hangul_and_margin() {
        // 原行被丢弃/为空：>=2 个韩文音节直接采用；单音节需 >=0.82
        assert!(should_replace_line_with_korean(None, Some(("잠깐만", 0.78))));
        assert!(should_replace_line_with_korean(None, Some(("응", 0.85))));
        assert!(!should_replace_line_with_korean(None, Some(("응", 0.70))));
        assert!(!should_replace_line_with_korean(None, Some(("ABC", 0.99))));

        // 原行已被保留但置信度偏低：必须有 >=2 个韩文音节且显著高于原置信度
        assert!(should_replace_line_with_korean(
            Some(("E_1", 0.68)),
            Some(("안녕!", 0.95))
        ));
        assert!(!should_replace_line_with_korean(
            Some(("公式", 0.76)),
            Some(("공식", 0.81))
        ));
        // 原行含假名时要求更高余量（+0.12），避免误替换低清日文行
        assert!(!should_replace_line_with_korean(
            Some(("またね", 0.76)),
            Some(("마타네", 0.86))
        ));
        assert!(should_replace_line_with_korean(
            Some(("またね", 0.72)),
            Some(("마타네", 0.95))
        ));
    }

    #[test]
    fn korean_retry_gate_skips_tiny_icons_and_clean_ascii_or_kana() {
        // 微小图标/圆点/细竖线不触发韩文冷加载
        assert!(!should_queue_kr_retry(12.0, 12.0, true, false, None, 0.85));
        assert!(!should_queue_kr_retry(6.0, 26.0, true, false, None, 0.85));
        // 单字韩文气泡 (>=18px 且面积 >=200) 及常规韩文行仍允许重试
        assert!(should_queue_kr_retry(18.0, 18.0, true, false, None, 0.85));
        assert!(should_queue_kr_retry(120.0, 24.0, true, false, None, 0.85));
        // 干净英文/数字词 (conf>=0.72) 与清楚日文假名 (conf>=0.75) 跳过重试
        assert!(!should_queue_kr_retry(80.0, 22.0, false, false, Some(("Claude", 0.80)), 0.85));
        assert!(!should_queue_kr_retry(140.0, 24.0, false, false, Some(("またね", 0.78)), 0.85));
        // 极低置信度误读（如 "E_1" 0.68 或低清日文 0.70）继续保留重试机会
        assert!(should_queue_kr_retry(60.0, 22.0, false, false, Some(("E_1", 0.68)), 0.85));
        assert!(should_queue_kr_retry(140.0, 24.0, false, false, Some(("またね", 0.70)), 0.85));
    }
}
