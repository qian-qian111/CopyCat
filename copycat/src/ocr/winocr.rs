//! 用 Windows 内置 OCR 引擎（Windows.Media.Ocr）识别中文/英文
//! 零依赖、零下载、离线可用。
use crate::capture::Frame;
use super::OcrLine;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

/// 判断字符是否属于 CJK / 全角标点（这些字符之间不该有空格）
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F |   // CJK 标点
        0x3040..=0x30FF |   // 日文假名
        0x3400..=0x4DBF |   // CJK 扩展 A
        0x4E00..=0x9FFF |   // CJK 基本区
        0xF900..=0xFAFF |   // CJK 兼容
        0xFF00..=0xFFEF |   // 全角字符
        0x20000..=0x2FA1F   // CJK 扩展 B-F
    )
}

/// 去掉 CJK 字符之间的多余空格。
/// "更 新 日 志" -> "更新日志"；"DeepSeek V4 模型" -> "DeepSeek V4 模型"（保留英文空格）
fn collapse_cjk_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' {
            // 向前找最近的非空格
            let prev = out.chars().last();
            // 向后找最近的非空格
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let next = chars.get(j).copied();
            let drop_it = match (prev, next) {
                (Some(p), Some(n)) => is_cjk(p) && is_cjk(n),
                // 行首/行尾空格：交给外层 trim
                _ => true,
            };
            if !drop_it {
                out.push(' ');
            }
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_string()
}

pub struct OcrOutput {
    pub lines: Vec<OcrLine>,
}

thread_local! {
    static INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn ensure_winrt() {
    INIT.with(|c| {
        if !c.get() {
            unsafe {
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            c.set(true);
        }
    });
}

/// 列出系统已安装的 OCR 语言
pub fn available_languages() -> Vec<String> {
    ensure_winrt();
    let mut out = Vec::new();
    
        if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
            if let Ok(n) = langs.Size() {
                for i in 0..n {
                    if let Ok(l) = langs.GetAt(i) {
                        if let Ok(tag) = l.LanguageTag() {
                            out.push(tag.to_string());
                        }
                    }
                }
            }
        }
    out
}

fn build_engine(preferred: &str) -> Option<OcrEngine> {
    ensure_winrt();
    
        // 1) 首选语言
        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(preferred)) {
            if let Ok(e) = OcrEngine::TryCreateFromLanguage(&lang) {
                return Some(e);
            }
        }
        // 2) 中文
        for tag in ["zh-Hans-CN", "zh-Hans", "zh-CN", "zh-Hant-TW"] {
            if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag)) {
                if let Ok(e) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Some(e);
                }
            }
        }
        // 3) 用户配置语言
        if let Ok(e) = OcrEngine::TryCreateFromUserProfileLanguages() {
            return Some(e);
        }
        None
}

pub fn recognize(frame: &Frame, preferred_lang: &str) -> Result<OcrOutput, String> {
    ensure_winrt();

    let engine = build_engine(preferred_lang)
        .ok_or_else(|| "系统里没有可用的 OCR 语言包（需要设置→时间和语言→语言→中文的「光学字符识别」）".to_string())?;

    // 引擎有最大尺寸限制，超了就等比缩小，并记录坐标映射系数以便还原回传入帧坐标系
    let orig_w = frame.width.max(1) as f32;
    let orig_h = frame.height.max(1) as f32;
    let max_dim = { OcrEngine::MaxImageDimension() }.unwrap_or(4096) as f32;
    let mut f = frame.clone();
    let longest = f.width.max(f.height) as f32;
    if longest > max_dim {
        let s = max_dim / longest;
        f = f.upscale(s * 0.98);
    }
    let coord_sx = orig_w / f.width.max(1) as f32;
    let coord_sy = orig_h / f.height.max(1) as f32;

    
        let buffer = CryptographicBuffer::CreateFromByteArray(&f.bgra)
            .map_err(|e| format!("创建缓冲区失败: {e}"))?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            f.width,
            f.height,
        )
        .map_err(|e| format!("创建位图失败: {e}"))?;

        let result: OcrResult = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| format!("启动识别失败: {e}"))?
            .get()
            .map_err(|e| format!("识别失败: {e}"))?;

        let lines = result.Lines().map_err(|e| format!("读取结果失败: {e}"))?;
        let count = lines.Size().unwrap_or(0);

        let mut out = Vec::new();
        for i in 0..count {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(text) = line.Text() else { continue };
            let text = text.to_string();
            if text.trim().is_empty() {
                continue;
            }

            // 用该行所有词的包围盒求并集
            let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            if let Ok(words) = line.Words() {
                let wn = words.Size().unwrap_or(0);
                for j in 0..wn {
                    if let Ok(w) = words.GetAt(j) {
                        if let Ok(rect) = w.BoundingRect() {
                            l = l.min(rect.X);
                            t = t.min(rect.Y);
                            r = r.max(rect.X + rect.Width);
                            b = b.max(rect.Y + rect.Height);
                        }
                    }
                }
            }
            if l == f32::MAX {
                l = 0.0;
                t = 0.0;
                r = 0.0;
                b = 0.0;
            }

            // Windows OCR 会给每个汉字之间塞空格（"更 新 日 志"），
            // 这里把"两侧都是 CJK 字符"的空格去掉，英文/数字之间的空格保留。
            let text = collapse_cjk_spaces(&text);

            out.push(OcrLine {
                text,
                left: l * coord_sx,
                top: t * coord_sy,
                right: r * coord_sx,
                bottom: b * coord_sy,
            });
        }

        // 按阅读顺序排列：先按 y 中心聚成行（严格弱序，避免非传递比较器导致 panic），行内按 x 排序
        let mut lines_grp: Vec<(f32, f32, Vec<OcrLine>)> = Vec::new();
        out.sort_by(|a, b| {
            let ay = (a.top + a.bottom) * 0.5;
            let by = (b.top + b.bottom) * 0.5;
            ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal)
        });
        for item in out {
            let cy = (item.top + item.bottom) * 0.5;
            let bh = (item.bottom - item.top).max(1.0);
            let mut placed = false;
            for grp in lines_grp.iter_mut() {
                if (cy - grp.0).abs() <= grp.1.max(bh) * 0.5 {
                    let n = grp.2.len() as f32;
                    grp.0 = (grp.0 * n + cy) / (n + 1.0);
                    grp.1 = grp.1.max(bh);
                    grp.2.push(item.clone());
                    placed = true;
                    break;
                }
            }
            if !placed {
                lines_grp.push((cy, bh, vec![item]));
            }
        }
        lines_grp.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut ordered = Vec::new();
        for mut grp in lines_grp {
            grp.2.sort_by(|a, b| {
                a.left
                    .partial_cmp(&b.left)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            ordered.extend(grp.2);
        }

        Ok(OcrOutput {
            lines: ordered,
        })
}
