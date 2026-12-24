//! 视觉 AI 回退：OCR 认不准时，把截图交给多模态模型。
//!
//! 兼容 OpenAI 的 /chat/completions 格式，所以 OpenAI、智谱、通义、
//! OpenRouter、Ollama 本地模型都能用，只需改 base_url 和 model。
//!
//! 流程：截图 -> PNG -> base64 -> POST -> 取出文本 -> 写剪贴板。

use crate::core::util::truncate;
use base64::Engine;
use serde::Deserialize;

#[derive(Deserialize)]
struct ChatResponse {
    choices: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
struct Choice {
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}

/// 系统提示词：让模型只输出识别到的文字，不要解释。
const PROMPT: &str = "你是文字识别引擎。把图片里的文字原样转录出来，\
只输出文字本身，不要解释、不要加引号、不要加 markdown 代码块。\
保留原有的换行和缩进。数学公式用 LaTeX 或 Unicode 符号表示，\
矩阵用 LaTeX 的 pmatrix/bmatrix。";

pub fn available(cfg: &crate::core::config::Config) -> bool {
    !cfg.ai_api_key.trim().is_empty() && !cfg.ai_base_url.trim().is_empty()
}

/// 内置的服务商预设：显示名、接口地址、常用视觉模型。
/// 前端用它做下拉框，用户不用手打模型名。
pub const PROVIDERS: &[(&str, &str, &[&str])] = &[
    (
        "智谱 GLM（推荐）",
        "https://open.bigmodel.cn/api/paas/v4",
        &["glm-4v-flash", "glm-4v-plus", "glm-4v", "glm-4.1v-thinking-flash"],
    ),
    (
        "通义千问",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        &["qwen-vl-plus", "qwen-vl-max", "qwen2.5-vl-72b-instruct"],
    ),
    (
        "OpenAI",
        "https://api.openai.com/v1",
        &["gpt-4o-mini", "gpt-4o", "gpt-4.1-mini"],
    ),
    (
        "Ollama 本地",
        "http://localhost:11434/v1",
        &["llava", "qwen2.5vl", "minicpm-v"],
    ),
    ("自定义", "", &[]),
];

/// 根据接口地址猜服务商下标（匹配不上返回「自定义」）。
pub fn provider_index(base_url: &str) -> usize {
    let b = base_url.trim().to_ascii_lowercase();
    if b.is_empty() {
        return PROVIDERS.len() - 1;
    }
    for (i, (_, url, _)) in PROVIDERS.iter().enumerate() {
        if url.is_empty() {
            continue;
        }
        // 比较域名部分即可
        let host = url.trim_start_matches("https://").trim_start_matches("http://");
        let host = host.split('/').next().unwrap_or(host);
        if b.contains(host) {
            return i;
        }
    }
    PROVIDERS.len() - 1
}

/// 名字看起来像视觉模型（用于把拉取到的视觉模型排前面）。
fn looks_vision(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "-vl", "vl-", "vl_", "vision", "4v", "4.1v", "4.5v", "5v", "llava", "minicpm",
        "qwen-vl", "gpt-4o", "gpt-4.1", "gpt-5", "o4-", "pixtral", "gemini",
    ]
    .iter()
    .any(|k| n.contains(k))
}

/// 合并「内置视觉模型」与「接口返回的模型列表」：
/// 内置的排最前，其余按是否像视觉模型排序。
/// 有些服务商（如智谱）的 /models 只返回文本模型，不能直接覆盖内置列表。
pub fn merge_models(presets: &[String], fetched: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in presets {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    let mut rest: Vec<String> = fetched
        .iter()
        .filter(|f| !out.contains(f))
        .cloned()
        .collect();
    rest.sort_by_key(|m| if looks_vision(m) { 0 } else { 1 });
    out.extend(rest);
    out.truncate(150);
    out
}

/// 拉取接口支持的模型列表（OpenAI 兼容的 GET /models）。
pub fn list_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("接口地址为空".into());
    }
    let url = format!("{base}/models");
    let mut req = ureq::get(&url).timeout(std::time::Duration::from_secs(12));
    if !api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", api_key.trim()));
    }
    let resp = req.call().map_err(|e| match e {
        ureq::Error::Status(code, r) => {
            let txt = r.into_string().unwrap_or_default();
            format!("HTTP {code}: {}", truncate(&txt, 120))
        }
        other => format!("请求失败: {other}"),
    })?;

    let v: serde_json::Value = resp.into_json().map_err(|e| format!("解析响应失败: {e}"))?;
    let mut ids: Vec<String> = Vec::new();
    for key in ["data", "models"] {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            for it in arr {
                let id = it
                    .get("id")
                    .and_then(|x| x.as_str())
                    .or_else(|| it.get("name").and_then(|x| x.as_str()))
                    .or_else(|| it.as_str());
                if let Some(id) = id {
                    if !id.is_empty() && !ids.iter().any(|x| x == id) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
    }
    if ids.is_empty() {
        return Err("接口没有返回模型列表".into());
    }
    ids.sort();
    Ok(ids)
}

/// 测试连接：发一条极小的文本请求，验证地址 / Key / 模型是否可用。
pub fn test_connection(base_url: &str, api_key: &str, model: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("接口地址为空".into());
    }
    if model.trim().is_empty() {
        return Err("模型名为空".into());
    }
    let url = format!("{base}/chat/completions");
    let body = serde_json::json!({
        "model": model.trim(),
        "max_tokens": 8,
        "temperature": 0,
        "messages": [{"role": "user", "content": "ping"}]
    });
    let mut req = ureq::post(&url)
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(20));
    if !api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", api_key.trim()));
    }
    let resp = req.send_json(&body).map_err(|e| match e {
        ureq::Error::Status(code, r) => {
            let txt = r.into_string().unwrap_or_default();
            format!("HTTP {code}: {}", truncate(&txt, 120))
        }
        other => format!("请求失败: {other}"),
    })?;
    let parsed: ChatResponse = resp.into_json().map_err(|e| format!("解析响应失败: {e}"))?;
    let reply = parsed
        .choices
        .and_then(|c| c.into_iter().next())
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();
    Ok(reply.trim().to_string())
}

/// 翻译文本（走同一个 OpenAI 兼容接口；纯文本请求）。
/// target: "zh" 译成简体中文 / "en" 译成英文。
pub fn translate_text(
    cfg: &crate::core::config::Config,
    text: &str,
    target: &str,
) -> Result<String, String> {
    if cfg.ai_api_key.trim().is_empty() || cfg.ai_base_url.trim().is_empty() {
        return Err("未配置 AI：请先在「设置」里填写接口地址和 API Key".into());
    }
    let base = cfg.ai_base_url.trim().trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    let prompt = if target == "en" {
        format!("Translate the following text into English. Output only the translation, no explanation:\n\n{text}")
    } else {
        format!("把下面的文字翻译成简体中文，只输出译文，不要解释：\n\n{text}")
    };
    let body = serde_json::json!({
        "model": cfg.ai_model,
        "temperature": 0.2,
        "messages": [{"role": "user", "content": prompt}]
    });
    let resp = ureq::post(&url)
        .set("Authorization", &format!("Bearer {}", cfg.ai_api_key.trim()))
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(60))
        .send_json(&body)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                let txt = r.into_string().unwrap_or_default();
                format!("AI 接口返回 {code}: {}", truncate(&txt, 120))
            }
            other => format!("AI 请求失败: {other}"),
        })?;
    let parsed: ChatResponse = resp.into_json().map_err(|e| format!("读取响应失败: {e}"))?;
    let out = parsed
        .choices
        .and_then(|c| c.into_iter().next())
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();
    let cleaned = strip_code_fence(&out);
    if cleaned.trim().is_empty() {
        return Err("AI 没有返回译文".into());
    }
    Ok(cleaned)
}

/// 把 BGRA 像素编码成 PNG，再转 base64 data URL。
fn encode_data_url(frame: &crate::capture::Frame) -> Result<String, String> {
    let buf = crate::capture::encode_png(frame)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    Ok(format!("data:image/png;base64,{b64}"))
}

/// 调用 AI，返回识别出的文本。
pub fn recognize(
    frame: &crate::capture::Frame,
    cfg: &crate::core::config::Config,
) -> Result<String, String> {
    let data_url = encode_data_url(frame)?;
    let url = format!("{}/chat/completions", cfg.ai_base_url.trim_end_matches('/'));

    let body = serde_json::json!({
        "model": cfg.ai_model,
        "temperature": 0.1,
        "messages": [
            {"role": "system", "content": PROMPT},
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": data_url, "detail": "high"}}
            ]}
        ]
    });

    let resp = ureq::post(&url)
        .set("Authorization", &format!("Bearer {}", cfg.ai_api_key.trim()))
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(60))
        .send_json(&body)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                let txt = r.into_string().unwrap_or_default();
                format!("AI 接口返回 {code}: {}", truncate(&txt, 120))
            }
            other => format!("AI 请求失败: {other}"),
        })?;

    let parsed: ChatResponse = resp
        .into_json()
        .map_err(|e| format!("读取响应失败: {e}"))?;
    let text = parsed
        .choices
        .and_then(|c| c.into_iter().next())
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();

    // 去掉模型可能加的 ``` 包裹
    let cleaned = strip_code_fence(&text);
    if cleaned.trim().is_empty() {
        return Err("AI 没有返回文字".into());
    }
    Ok(cleaned)
}

fn strip_code_fence(s: &str) -> String {
    let t = s.trim();
    if t.starts_with("```") {
        let inner = t
            .trim_start_matches("```")
            .trim_start_matches(|c: char| c != '\n')
            .trim_end_matches("```");
        return inner.trim().to_string();
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_presets_and_puts_vision_first() {
        let presets = vec!["glm-4v-flash".to_string(), "glm-4v-plus".to_string()];
        let fetched = vec![
            "glm-4.5".to_string(),
            "glm-4.5v".to_string(),
            "glm-4v-flash".to_string(),
        ];
        let m = merge_models(&presets, &fetched);
        assert_eq!(m[0], "glm-4v-flash");
        assert_eq!(m[1], "glm-4v-plus");
        // 拉取到的视觉模型应排在普通文本模型之前
        let pos_v = m.iter().position(|x| x == "glm-4.5v").unwrap();
        let pos_t = m.iter().position(|x| x == "glm-4.5").unwrap();
        assert!(pos_v < pos_t);
        // 不应重复
        assert_eq!(m.iter().filter(|x| *x == "glm-4v-flash").count(), 1);
    }

    #[test]
    fn provider_index_matches_host() {
        assert_eq!(provider_index("https://open.bigmodel.cn/api/paas/v4"), 0);
        assert_eq!(
            provider_index("https://dashscope.aliyuncs.com/compatible-mode/v1"),
            1
        );
        assert_eq!(provider_index("http://localhost:11434/v1"), 3);
        assert_eq!(provider_index("https://my.proxy.example/v1"), 4);
    }
}
