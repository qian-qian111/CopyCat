//! 诊断包：脱敏日志 + 脱敏配置 + 系统信息 → zip，方便发给开发者排查问题。
//!
//! 隐私：日志里 `uia/raw/paddle/ai:`、`translate sample:`、`som[i] src=...`、`translate refusal text skipped`
//! 以及 `AI 拒识:` 后附带的正文/模型输出，打包前都会被替换成只保留字数的占位符；
//! API Key 在 config-redacted.txt 里打成 ***。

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
    info.push_str("log_text_redacted: true (uia/raw/paddle/ai/translate sample/som/refusal text, URL query secrets, Bearer/sk keys omitted)\n");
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

fn is_timestamped_line(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() >= 21
        && b[0] == b'['
        && b[1..5].iter().all(u8::is_ascii_digit)
        && b[5] == b'-'
        && b[6..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'-'
        && b[9..11].iter().all(u8::is_ascii_digit)
        && b[11] == b' '
}

/// 去掉日志里的识别/翻译正文、模型拒识/拒译输出片段及内联敏感信息，
/// 替换成只保留字数的占位符；其它行（启动、热键、引擎、耗时、错误）保留并脱敏 URL 参数/密钥。
/// 兼容旧版日志中因原文含换行产生的无时间戳续行。
pub fn redact_text_log(log_txt: &str) -> String {
    let mut out = String::new();
    let mut skip_untagged_cont = false;
    for line in log_txt.lines() {
        let has_ts = is_timestamped_line(line);
        if skip_untagged_cont && !has_ts {
            out.push_str(&format!(
                "[续行文本已省略，共 {} 字]\n",
                line.trim().chars().count()
            ));
            continue;
        }
        skip_untagged_cont = false;

        let (prefix, rest) = if has_ts {
            match line.find(']') {
                Some(i) => (&line[..=i], line[i + 1..].trim_start()),
                None => ("", line.trim_start()),
            }
        } else {
            ("", line.trim_start())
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
                skip_untagged_cont = has_ts;
                break;
            }
        }
        if redacted.is_none() {
            if let Some(body) = rest.strip_prefix("translate sample:") {
                let body = body.trim();
                redacted = Some(format!(
                    "{} translate sample: [翻译文本已省略，共 {} 字]",
                    prefix,
                    body.chars().count()
                ));
                skip_untagged_cont = has_ts;
            } else if let Some(after_som) = rest.strip_prefix("som[") {
                if let Some(close) = after_som.find(']') {
                    let idx = &after_som[..close];
                    let tail = after_som[close + 1..].trim_start();
                    if !idx.is_empty()
                        && idx.bytes().all(|b| b.is_ascii_digit())
                        && tail.starts_with("src=")
                    {
                        redacted = Some(format!(
                            "{} som[{}] [翻译文本已省略，共 {} 字]",
                            prefix,
                            idx,
                            tail.chars().count()
                        ));
                        skip_untagged_cont = has_ts;
                    }
                }
            } else if rest.starts_with("translate refusal text skipped") {
                if let Some(colon) = rest.find(':') {
                    let head = rest[..colon].trim_end();
                    let body = rest[colon + 1..].trim();
                    redacted = Some(format!(
                        "{} {}: [拒译回复已省略，共 {} 字]",
                        prefix,
                        head,
                        body.chars().count()
                    ));
                    skip_untagged_cont = has_ts;
                }
            } else if let Some(pos) = rest.find("AI 拒识:") {
                let head = redact_secrets_inline(&rest[..pos]);
                let body = rest[pos + "AI 拒识:".len()..].trim();
                redacted = Some(format!(
                    "{} {}AI 拒识: [拒识回复已省略，共 {} 字]",
                    prefix,
                    head,
                    body.chars().count()
                ));
                skip_untagged_cont = has_ts;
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

    #[test]
    fn redacts_translate_som_and_refusal_lines() {
        let log = "som[0] src=\"无时间戳原文\" -> zh=\"无时间戳译文\"\n\
[2026-12-28 20:00:01.000] translate sample: Secret Source -> 秘密译文 | Other -> 其他\n\
隐藏的续行正文\n\
[2026-12-28 20:00:02.000] som[2] src=\"秘密韩文原文\" -> zh=\"秘密中文译文\"\n\
[2026-12-28 20:00:03.000] translate refusal text skipped (uid=4): 抱歉，我无法翻译该敏感内容\n\
[2026-12-28 20:00:04.000] ai failed: AI 拒识: 抱歉，我无法识别该敏感图片\n\
[2026-12-28 20:00:05.000] translate overlay ok (auto=false): det=8 dropped=0 rendered=6\n";
        let out = redact_text_log(log);
        for leaked in [
            "Secret Source",
            "秘密译文",
            "隐藏的续行正文",
            "秘密韩文原文",
            "秘密中文译文",
            "无时间戳原文",
            "无时间戳译文",
            "无法翻译该敏感内容",
            "无法识别该敏感图片",
        ] {
            assert!(!out.contains(leaked), "leaked secret text: {leaked}\nout={out}");
        }
        assert!(out.contains("translate sample: [翻译文本已省略，共 "));
        assert!(out.contains("[续行文本已省略，共 7 字]"));
        assert!(out.contains("som[2] [翻译文本已省略，共 "));
        assert!(out.contains("som[0] [翻译文本已省略，共 "));
        assert!(out.contains("translate refusal text skipped (uid=4): [拒译回复已省略，共 "));
        assert!(out.contains("ai failed: AI 拒识: [拒识回复已省略，共 "));
        assert!(out.contains("translate overlay ok (auto=false): det=8 dropped=0 rendered=6"));
    }
}
