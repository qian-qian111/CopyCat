//! 诊断包：脱敏日志 + 脱敏配置 + 系统信息 → zip，方便发给开发者排查问题。
//!
//! 隐私：日志里 `uia/raw/paddle/ai:` 那几行是识别出来的正文，打包前会被替换成
//! 「[识别文本已省略，共 N 字]」；API Key 在 config-redacted.txt 里打成 ***。

use std::io::Write;
use std::path::PathBuf;

use crate::core::log;

/// 生成诊断包到 <data_dir>\exports\CopyCat-diagnostics.zip，返回路径。
/// 由调用方传入 `ocr_backend`，避免 `core` 层反向依赖 `ocr` 层。
pub fn export_bundle(ocr_backend: &str) -> Result<PathBuf, String> {
    let dir = crate::core::config::data_dir().join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("CopyCat-diagnostics.zip");

    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let mut zw = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    // 1) 日志（识别正文先脱敏再写进包）
    let raw_log = std::fs::read_to_string(log::path()).unwrap_or_default();
    let log_txt = redact_text_log(&raw_log);
    zw.start_file("copycat.log", opts).map_err(|e| e.to_string())?;
    zw.write_all(log_txt.as_bytes()).map_err(|e| e.to_string())?;

    // 2) 脱敏配置（API Key 打成 ***）
    let cfg_path = crate::core::config::config_path();
    let raw = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let mut redacted = String::new();
    for line in raw.lines() {
        let l = line.trim_start();
        if l.starts_with("ai_api_key_enc") {
            redacted.push_str("ai_api_key_enc = ***\n");
        } else if l.starts_with("ai_api_key") {
            redacted.push_str("ai_api_key = ***\n");
        } else {
            redacted.push_str(&redact_secrets_inline(line));
            redacted.push('\n');
        }
    }
    zw.start_file("config-redacted.txt", opts).map_err(|e| e.to_string())?;
    zw.write_all(redacted.as_bytes()).map_err(|e| e.to_string())?;

    // 3) 系统信息
    let c = crate::core::config::current();
    let mut info = String::new();
    info.push_str("CopyCat diagnostics\n");
    info.push_str(&format!("version: {}\n", env!("CARGO_PKG_VERSION")));
    info.push_str(&format!(
        "exe: {}\n",
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
    ));
    info.push_str(&format!("log: {}\n", log::path().display()));
    info.push_str(&format!("config: {}\n", cfg_path.display()));
    info.push_str(&format!("OS: {}\n", std::env::var("OS").unwrap_or_default()));
    info.push_str(&format!(
        "PROCESSOR_ARCHITECTURE: {}\n",
        std::env::var("PROCESSOR_ARCHITECTURE").unwrap_or_default()
    ));
    info.push_str(&format!(
        "NUMBER_OF_PROCESSORS: {}\n",
        std::env::var("NUMBER_OF_PROCESSORS").unwrap_or_default()
    ));
    info.push_str(&format!(
        "engine: {}  ocr_backend: {}  ocr_mode: {}  post_mode: {}  uia_first: {}\n",
        c.engine,
        ocr_backend,
        c.ocr_mode,
        c.post_mode,
        c.uia_first
    ));
    info.push_str(&format!(
        "ai_configured: {}  ai_model: {}\n",
        !c.ai_api_key.trim().is_empty(),
        c.ai_model
    ));
    info.push_str(&format!(
        "autostart: {}  concat_mode: {}  preview_before_copy: {}  save_capture: {}  portable: {}\n",
        c.autostart,
        c.concat_mode,
        c.preview_before_copy,
        c.save_capture,
        crate::core::config::is_portable_mode()
    ));
    info.push_str("log_text_redacted: true (uia/raw/paddle/ai text lines, URL query secrets, Bearer/sk keys omitted)\n");
    zw.start_file("system.txt", opts).map_err(|e| e.to_string())?;
    zw.write_all(info.as_bytes()).map_err(|e| e.to_string())?;

    zw.finish().map_err(|e| e.to_string())?;
    Ok(path)
}

/// 脱敏 URL 查询参数里的密钥、Bearer token 与 sk-... 密钥片段
pub fn redact_secrets_inline(s: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE_QP: OnceLock<Regex> = OnceLock::new();
    static RE_BEARER: OnceLock<Regex> = OnceLock::new();
    static RE_SK: OnceLock<Regex> = OnceLock::new();

    let out = RE_QP
        .get_or_init(|| {
            Regex::new(r"(?i)([?&](?:api_?key|key|token|access_?token|secret)=)[^&\s#]+").unwrap()
        })
        .replace_all(s, "${1}***");
    let out = RE_BEARER
        .get_or_init(|| Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{6,}").unwrap())
        .replace_all(&out, "${1}***");
    let out = RE_SK
        .get_or_init(|| Regex::new(r"\bsk-[A-Za-z0-9_\-]{10,}\b").unwrap())
        .replace_all(&out, "sk-***");
    out.into_owned()
}

/// 去掉日志里的识别正文及内联敏感信息：`uia:` / `raw:` / `paddle:` / `ai:` 开头的行
/// 是 OCR/界面读出来的用户文字，替换成只保留字数的占位符。
/// 其它行（启动、热键、引擎、耗时、错误）保留并脱敏 URL 参数/密钥；时间戳保留。
pub fn redact_text_log(log_txt: &str) -> String {
    let mut out = String::new();
    for line in log_txt.lines() {
        let (prefix, rest) = match line.find(']') {
            Some(i) => (&line[..=i], line[i + 1..].trim_start()),
            None => ("", line.trim_start()),
        };
        let mut redacted: Option<String> = None;
        for tag in ["uia:", "raw:", "paddle:", "ai:"] {
            if rest.starts_with(tag) {
                let body = rest[tag.len()..].trim();
                redacted = Some(format!(
                    "{}   {} [识别文本已省略，共 {} 字]",
                    prefix,
                    tag,
                    body.chars().count()
                ));
                break;
            }
        }
        match redacted {
            Some(r) => out.push_str(&r),
            None => out.push_str(&redact_secrets_inline(line)),
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{redact_secrets_inline, redact_text_log};

    #[test]
    fn redacts_url_query_and_bearer_secrets() {
        let s = "GET https://example.com/v1?api_key=abc123&foo=1 Authorization: Bearer my.secret.tok key=sk-abcdefghijklm";
        let out = redact_secrets_inline(s);
        assert!(!out.contains("abc123"));
        assert!(!out.contains("my.secret.tok"));
        assert!(!out.contains("abcdefghijklm"));
        assert!(out.contains("api_key=***"));
        assert!(out.contains("foo=1"));
        assert!(out.contains("Bearer ***"));
        assert!(out.contains("sk-***"));
    }

    #[test]
    fn redacts_recognized_text_lines_only() {
        let log = "[2026-12-20 10:00:00.001] === CopyCat starting ===\n\
[2026-12-20 10:00:01.002] clipboard set 4 chars (engine=uia)\n\
[2026-12-20 10:00:01.002]   uia: 秘密文字\n\
[2026-12-20 10:00:02.003]   raw: 这是识别正文\n\
[2026-12-20 10:00:03.004]   paddle: 公式 x=1\n\
[2026-12-20 10:00:04.005]   ai: 翻译结果\n\
[2026-12-20 10:00:05.006] engine warmup done in 800 ms\n";
        let out = redact_text_log(log);
        assert!(out.contains("[2026-12-20 10:00:00.001] === CopyCat starting ==="));
        assert!(out.contains("clipboard set 4 chars"));
        assert!(out.contains("engine warmup done in 800 ms"));
        assert!(!out.contains("秘密文字"));
        assert!(!out.contains("这是识别正文"));
        assert!(!out.contains("公式 x=1"));
        assert!(!out.contains("翻译结果"));
        assert!(out.contains("uia: [识别文本已省略，共 4 字]"));
        assert!(out.contains("raw: [识别文本已省略，共 6 字]"));
        assert!(out.contains("paddle: [识别文本已省略，共 6 字]"));
        assert!(out.contains("ai: [识别文本已省略，共 4 字]"));
    }
}
