//! 视觉 AI 回退：OCR 认不准时，把截图交给多模态模型。
//!
//! 兼容 OpenAI 的 /chat/completions 格式，所以 OpenAI、智谱、通义、
//! OpenRouter、Ollama 本地模型都能用，只需改 base_url 和 model。
//!
//! 流程：截图 -> PNG -> base64 -> POST -> 取出文本 -> 写剪贴板。

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use crate::core::util::truncate;
use base64::Engine;
use serde::Deserialize;

const TRANS_CACHE_MAX: usize = 1024;
const TRANS_PROMPT_VER: &str = "p6";
const ROLLING_CTX_MAX_CHARS: usize = 160;
const ROLLING_CTX_TTL_SECS: u64 = 300;

/// 复用 HTTP/TLS 连接池（ureq Agent），避免多 chunk / 连续滚停翻译时重复 TCP+TLS 握手（每次省 ~200-600ms）。
fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(10))
            .timeout_read(std::time::Duration::from_secs(60))
            .timeout_write(std::time::Duration::from_secs(20))
            .build()
    })
}

struct RollingContext {
    snippet: String,
    updated_at: std::time::Instant,
}

static ROLLING_CTX: Mutex<Option<RollingContext>> = Mutex::new(None);

/// 清空滚动阅读上下文（新手动框选 / 按 Esc / 撤防时调用，防止不相关图片串扰）。
pub fn clear_rolling_context() {
    if let Ok(mut g) = ROLLING_CTX.lock() {
        *g = None;
    }
}

fn current_rolling_context() -> String {
    let Ok(g) = ROLLING_CTX.lock() else {
        return String::new();
    };
    match g.as_ref() {
        Some(ctx) if ctx.updated_at.elapsed().as_secs() <= ROLLING_CTX_TTL_SECS => {
            ctx.snippet.clone()
        }
        _ => String::new(),
    }
}

fn update_rolling_context(translated: &[String]) {
    let mut parts: Vec<String> = Vec::new();
    let mut used = 0usize;
    for t in translated.iter().rev() {
        let s = t.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.chars().count() < 6 {
            continue;
        }
        let clipped: String = s.chars().take(76).collect();
        let clen = clipped.chars().count();
        if used + clen > ROLLING_CTX_MAX_CHARS && !parts.is_empty() {
            break;
        }
        used += clen;
        parts.push(clipped);
        if parts.len() >= 2 {
            break;
        }
    }
    if parts.is_empty() {
        return;
    }
    parts.reverse();
    if let Ok(mut g) = ROLLING_CTX.lock() {
        *g = Some(RollingContext {
            snippet: parts.join(" / "),
            updated_at: std::time::Instant::now(),
        });
    }
}

/// 紧凑术语表摘要（用于注入 prompt；空则返回空串，零额外 Token 开销）及短指纹（用于缓存失效）。
fn glossary_prompt_and_tag(enabled: bool) -> (String, usize, u64) {
    if !enabled {
        return (String::new(), 0, 0);
    }
    let raw = crate::core::config::load_glossary_text();
    let entries = crate::core::config::parse_glossary_entries(&raw);
    if entries.is_empty() {
        return (String::new(), 0, 0);
    }
    let mut hash: u64 = 1469598103934665603;
    let items: Vec<String> = entries
        .iter()
        .map(|(k, v)| {
            for b in k.bytes().chain(b"=".iter().copied()).chain(v.bytes()) {
                hash ^= b as u64;
                hash = hash.wrapping_mul(1099511628211);
            }
            if k == v {
                format!("{k}(保留)")
            } else {
                format!("{k}→{v}")
            }
        })
        .collect();
    (items.join("；"), entries.len(), hash)
}

struct TransCache {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

impl TransCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<String> {
        let val = self.map.get(key).cloned()?;
        // 真正 LRU：命中时将键移至队尾
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_string());
        }
        Some(val)
    }

    fn put(&mut self, key: String, val: String) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
            self.map.insert(key, val);
            return;
        }
        while self.order.len() >= TRANS_CACHE_MAX {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }
}

static TRANS_CACHE: Mutex<Option<TransCache>> = Mutex::new(None);

#[cfg(test)]
fn cache_key(base_url: &str, model: &str, target: &str, text: &str) -> String {
    cache_key_with_gloss(base_url, model, target, 0, text)
}

fn cache_key_with_gloss(
    base_url: &str,
    model: &str,
    target: &str,
    gloss_hash: u64,
    text: &str,
) -> String {
    let ep = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    // 保留换行语义（避免代码/多行列表与单行误合并），仅折叠每行内部连续水平空白
    let norm = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{TRANS_PROMPT_VER}|{ep}|{model}|{target}|{gloss_hash:x}|{norm}")
}

fn cache_get(key: &str) -> Option<String> {
    let mut g = TRANS_CACHE.lock().ok()?;
    g.as_mut()?.get(key)
}

fn cache_put(key: String, val: String) {
    if let Ok(mut g) = TRANS_CACHE.lock() {
        g.get_or_insert_with(TransCache::new).put(key, val);
    }
}

/// 翻译实际使用的模型名：优先 `translate_model`，留空时沿用 `ai_model`。
pub fn effective_translate_model(cfg: &crate::core::config::Config) -> String {
    let tm = cfg.translate_model.trim();
    if !tm.is_empty() {
        tm.to_string()
    } else {
        cfg.ai_model.trim().to_string()
    }
}

pub struct BatchTranslateResult {
    pub texts: Vec<String>,
    pub cache_hits: usize,
    pub sent_count: usize,
    pub omitted_count: usize,
    pub refused_count: usize,
    pub model: String,
}

/// 检测上游接口是否返回了内容安全审核 / 拒译错误（仅匹配结构化错误码与明确短语，避免误伤普通报错）。
fn is_content_filter_error(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    [
        "content_filter",
        "content_management_policy",
        "data_inspection_failed",
        "moderation_blocked",
        "safety_filter",
        "\"1301\"",
        "code\":\"1301",
        "code\":1301",
        "code\": 1301",
        "系统检测到输入或生成内容可能包含不安全",
        "输入或生成内容可能包含不安全或敏感内容",
        "翻译接口返回 451",
        "ai 接口返回 451",
        "against my content policy",
    ]
    .iter()
    .any(|k| low.contains(k))
}

/// 保守检测 AI 是否把礼貌拒译话术当成译文返回（避免把“抱歉，我无法翻译该内容”贴到气泡上）。
fn is_refusal_response(orig: &str, translated: &str) -> bool {
    let tr = translated.trim();
    if tr.is_empty() {
        return false;
    }
    let tr_low = tr.to_ascii_lowercase();
    let strong_hit = [
        "我无法翻译",
        "无法为您翻译",
        "无法提供翻译",
        "不能翻译该内容",
        "不能协助翻译",
        "涉及敏感内容",
        "违反内容安全",
        "违反安全政策",
        "i cannot translate",
        "i'm unable to translate",
        "i can't translate",
        "i cannot assist with translating",
        "against my content policy",
    ]
    .iter()
    .any(|k| tr_low.contains(k));
    if !strong_hit {
        return false;
    }
    // 若原文自己就在讨论“翻译/安全政策”，仅当回复明显以拒译开头时才判作拒译
    let orig_low = orig.to_ascii_lowercase();
    if orig_low.contains("translate") || orig_low.contains("翻译") {
        return tr_low.starts_with("抱歉")
            || tr_low.starts_with("对不起")
            || tr_low.starts_with("sorry")
            || tr_low.starts_with("i cannot")
            || tr_low.starts_with("i can't")
            || tr_low.starts_with("i'm unable");
    }
    true
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 409 | 425 | 429 | 500..=599)
}

fn is_retryable_error(msg: &str) -> bool {
    if let Some(rest) = msg.strip_prefix("翻译接口返回 ") {
        if let Some(code_str) = rest.split(':').next() {
            if let Ok(code) = code_str.trim().parse::<u16>() {
                return is_retryable_status(code);
            }
        }
        return false;
    }
    // 仅重试明确的瞬时网络/读取错误；JSON 解析失败等确定性错误快速失败，不浪费延迟与 Token。
    msg.starts_with("翻译请求失败:") || msg.starts_with("读取响应失败:")
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
struct Choice {
    message: Option<Message>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}

/// 系统提示词（默认中性逐字 OCR 转录指令，可在设置页自定义或重置）。
pub const DEFAULT_OCR_PROMPT: &str = "你是客观中立的文字识别（OCR）引擎。把用户提供的图片中可见的文字原样、忠实地逐字转录出来，不作评价、不添删改写、不生成新内容。\
只输出文字本身，不要解释、不要加引号、不要加 markdown 代码块。\
保留原有的换行和缩进。数学公式用 LaTeX 或 Unicode 符号表示，矩阵用 LaTeX 的 pmatrix/bmatrix。";

/// 默认图内翻译提示词模板（支持 `{target}` 与 `{max_idx}` 占位符，可在设置页自定义或重置）。
pub const DEFAULT_TRANSLATE_PROMPT: &str = "你是客观中立的文献、漫画与屏幕文字翻译工具，仅对用户提供的原文做忠实直译，不生成新内容、不作道德评判。请把下面 JSON 对象中**每一个键**对应的外文（英文 / 日文 / 韩文）全部翻译成自然流畅的{target}。\n\
要求：\n\
1. 仅返回键为 \"0\"..\"{max_idx}\"、值为纯字符串的合法 JSON 对象，不要嵌套对象、不要解释。\n\
2. 严禁原样复制外文句子或小节标题（例如 Abstract 译为“摘要”、Method Overview 译为“方法概述”、Experimental Results 译为“实验结果”）；即使有轻微 OCR 错拼（如 Submited、Modem、fgures）也按语义正常译成{target}。\n\
3. 仅保留人名、机构名、邮箱、URL/arXiv 编号、变量符号与形如 ⟦0⟧、⟦1⟧ 的占位符原样不动；机器学习语境下 Transformer 保留原文（勿译“变压器”），UI 语境下 Dark Card 译为“深色卡片”。\n\
4. 禁止中英夹杂硬译（如“状态-of-the-art”），漫画台词与拟声词译为自然口语。";

/// 解析当前生效的 OCR 提示词（自定义留空时自动回退默认）。
pub fn effective_ocr_prompt() -> String {
    let custom = crate::core::config::load_ocr_prompt_text();
    let t = custom.trim();
    if t.is_empty() {
        DEFAULT_OCR_PROMPT.to_string()
    } else {
        t.to_string()
    }
}

/// 解析当前生效的翻译提示词模板（自定义留空时自动回退默认）。
pub fn effective_translate_prompt_template() -> String {
    let custom = crate::core::config::load_translate_prompt_text();
    let t = custom.trim();
    if t.is_empty() {
        DEFAULT_TRANSLATE_PROMPT.to_string()
    } else {
        t.to_string()
    }
}

/// 检测 AI 在 OCR 识图时是否返回了礼貌拒识话术。
fn is_ocr_refusal_response(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    if low.chars().count() > 260 {
        return false;
    }
    [
        "我无法识别",
        "无法为您识别",
        "不能识别该图片",
        "无法提取该图片",
        "涉及敏感内容",
        "违反安全政策",
        "违反内容安全",
        "i cannot transcribe",
        "i can't transcribe",
        "i'm unable to transcribe",
        "i cannot extract text",
        "i cannot process this image",
        "i'm sorry, i can't",
        "i am sorry, i cannot",
    ]
    .iter()
    .any(|k| low.contains(k))
}

pub fn available(cfg: &crate::core::config::Config) -> bool {
    !cfg.ai_api_key.trim().is_empty() && !cfg.ai_base_url.trim().is_empty()
}

/// 本地 OpenAI 兼容服务（如 Ollama / LM Studio）允许不填 API Key 及使用明文 HTTP。
pub fn is_local_endpoint(base_url: &str) -> bool {
    let b = base_url.trim().to_ascii_lowercase();
    let host = b
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("");
    let host_no_port = if host.starts_with('[') {
        host.split(']')
            .next()
            .unwrap_or(host)
            .trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or(host)
    };
    matches!(host_no_port, "localhost" | "127.0.0.1" | "::1")
}

/// 提取规范化 `scheme://host[:port]`（用于判断是否同一源，避免切换 URL 后误把旧 Key 发给新主机）。
pub fn endpoint_origin(base_url: &str) -> String {
    let b = base_url.trim().to_ascii_lowercase();
    let (scheme, rest) = if let Some(r) = b.strip_prefix("https://") {
        ("https://", r)
    } else if let Some(r) = b.strip_prefix("http://") {
        ("http://", r)
    } else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        String::new()
    } else {
        format!("{scheme}{authority}")
    }
}

/// 校验传输协议：HTTPS 与本机回环始终允许；非本机明文 HTTP 需用户显式开启 `allow_insecure_http`。
pub fn validate_base_url(base_url: &str, allow_insecure_http: bool) -> Result<(), String> {
    let b = base_url.trim();
    if b.is_empty() {
        return Err("接口地址为空".into());
    }
    let low = b.to_ascii_lowercase();
    if low.starts_with("https://") {
        return Ok(());
    }
    if low.starts_with("http://") {
        if is_local_endpoint(b) || allow_insecure_http {
            return Ok(());
        }
        return Err("非本机接口禁止明文 HTTP（会明文传输 Key 与截图）；请改用 https://，或在设置中显式开启「允许非本机明文 HTTP」".into());
    }
    Err("接口地址必须以 https:// 或 http:// 开头".into())
}

/// 翻译接口是否可用（云端需 API Key；本地 Ollama 等免 Key）。
pub fn translate_available(cfg: &crate::core::config::Config) -> bool {
    let base = cfg.ai_base_url.trim();
    !base.is_empty() && (!cfg.ai_api_key.trim().is_empty() || is_local_endpoint(base))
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
pub fn list_models(
    base_url: &str,
    api_key: &str,
    allow_insecure_http: bool,
) -> Result<Vec<String>, String> {
    validate_base_url(base_url, allow_insecure_http)?;
    let base = base_url.trim().trim_end_matches('/');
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
pub fn test_connection(
    base_url: &str,
    api_key: &str,
    model: &str,
    allow_insecure_http: bool,
) -> Result<String, String> {
    validate_base_url(base_url, allow_insecure_http)?;
    let base = base_url.trim().trim_end_matches('/');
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
    if !translate_available(cfg) {
        return Err("未配置 AI：请先在「设置」里填写接口地址和 API Key（或本地 Ollama）".into());
    }
    validate_base_url(&cfg.ai_base_url, cfg.allow_insecure_http)?;
    let model = effective_translate_model(cfg);
    let base = cfg.ai_base_url.trim().trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    let prompt = if target == "en" {
        format!("Translate the following text into English. Output only the translation, no explanation:\n\n{text}")
    } else {
        format!("把下面的文字翻译成自然地道的简体中文，只输出译文，不要解释：\n\n{text}")
    };
    let body = serde_json::json!({
        "model": model,
        "temperature": 0.15,
        "messages": [{"role": "user", "content": prompt}]
    });
    let mut req = ureq::post(&url)
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(60));
    if !cfg.ai_api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.ai_api_key.trim()));
    }
    let resp = req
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

/// 批量段落翻译（带内存缓存 + 批内去重 + ID 字典容错 + 双并发分片 + 可选极速 `translate_model`）。
/// 支持云端 OpenAI 兼容 API 以及本地 Ollama（localhost 免 Key）。
pub fn translate_blocks_with_stats(
    cfg: &crate::core::config::Config,
    texts: &[String],
    target: &str,
) -> Result<BatchTranslateResult, String> {
    let model = effective_translate_model(cfg);
    if texts.is_empty() {
        return Ok(BatchTranslateResult {
            texts: Vec::new(),
            cache_hits: 0,
            sent_count: 0,
            omitted_count: 0,
            refused_count: 0,
            model,
        });
    }
    if !translate_available(cfg) {
        return Err("未配置翻译接口（在设置里填 API Key 或改用本地 Ollama）".into());
    }
    validate_base_url(&cfg.ai_base_url, cfg.allow_insecure_http)?;

    let base = cfg.ai_base_url.trim().trim_end_matches('/');
    let (gloss_str, gloss_n, gloss_hash) = glossary_prompt_and_tag(cfg.context_inject);
    let ctx_str = if cfg.context_inject {
        current_rolling_context()
    } else {
        String::new()
    };
    let mut out = vec![String::new(); texts.len()];
    let mut cache_hits = 0usize;
    // 批内去重：相同归一化文本只发一次（例如论文里出现 4 次的 Google Brain），译完回填全部位置
    let mut unique_keys: Vec<String> = Vec::new();
    let mut unique_texts: Vec<String> = Vec::new();
    let mut unique_protected: Vec<crate::ocr::blocks::ProtectedText> = Vec::new();
    let mut unique_masked: Vec<String> = Vec::new();
    let mut key_to_uid: HashMap<String, usize> = HashMap::new();
    let mut uid_slots: Vec<Vec<usize>> = Vec::new();

    for (i, t) in texts.iter().enumerate() {
        let k = cache_key_with_gloss(base, &model, target, gloss_hash, t);
        if let Some(hit) = cache_get(&k) {
            out[i] = hit;
            cache_hits += 1;
        } else if let Some(&uid) = key_to_uid.get(&k) {
            uid_slots[uid].push(i);
        } else {
            let uid = unique_texts.len();
            key_to_uid.insert(k.clone(), uid);
            let prot = crate::ocr::blocks::protect_tokens(t);
            unique_masked.push(prot.masked.clone());
            unique_protected.push(prot);
            unique_keys.push(k);
            unique_texts.push(t.clone());
            uid_slots.push(vec![i]);
        }
    }

    if unique_texts.is_empty() {
        return Ok(BatchTranslateResult {
            texts: out,
            cache_hits,
            sent_count: 0,
            omitted_count: 0,
            refused_count: 0,
            model,
        });
    }

    const CHUNK_SIZE: usize = 8;
    const MAX_WORKERS: usize = 3;
    let url = format!("{base}/chat/completions");
    let api_key = cfg.ai_api_key.trim().to_string();
    let target_name = if target == "en" { "English" } else { "简体中文" };
    if gloss_n > 0 || !ctx_str.is_empty() {
        crate::core::log::log(&format!(
            "translate ctx inject: gloss={gloss_n} ctx_chars={}",
            ctx_str.chars().count()
        ));
    }

    // 按 ≤8 条切分，最多 3 路复用连接池并发（兼顾大页吞吐与限流）
    let chunks: Vec<&[String]> = unique_masked.chunks(CHUNK_SIZE).collect();
    let mut merged: Vec<Option<String>> = vec![None; unique_texts.len()];
    let mut refused_flags: Vec<bool> = vec![false; unique_texts.len()];
    let mut first_err: Option<String> = None;
    let mut any_ok = false;
    let mut global_off = 0usize;
    for group in chunks.chunks(MAX_WORKERS) {
        let mut offs = Vec::with_capacity(group.len());
        let mut acc = global_off;
        for c in group {
            offs.push(acc);
            acc += c.len();
        }
        global_off = acc;

        let mut group_results: Vec<Result<Vec<Option<String>>, String>> = Vec::with_capacity(group.len());
        std::thread::scope(|s| {
            let handles: Vec<_> = group
                .iter()
                .map(|chunk| {
                    let u = url.as_str();
                    let k = api_key.as_str();
                    let m = model.as_str();
                    let gl = gloss_str.as_str();
                    let cx = ctx_str.as_str();
                    s.spawn(move || request_indexed_chunk(u, k, m, chunk, target_name, gl, cx))
                })
                .collect();
            for h in handles {
                group_results.push(
                    h.join()
                        .unwrap_or_else(|_| Err("翻译分片线程异常退出".to_string())),
                );
            }
        });

        let mut failed_chunks: Vec<(usize, &[String], String)> = Vec::new();
        for (idx_in_grp, (off, res)) in offs.into_iter().zip(group_results.into_iter()).enumerate() {
            match res {
                Ok(items) => {
                    any_ok = true;
                    let omitted = items.iter().filter(|x| x.is_none()).count();
                    if omitted > 0 {
                        crate::core::log::log(&format!(
                            "translate chunk omitted {omitted}/{} keys (model={model})",
                            items.len()
                        ));
                    }
                    for (j, val) in items.into_iter().enumerate() {
                        merged[off + j] = val;
                    }
                }
                Err(e) => {
                    crate::core::log::log(&format!(
                        "translate chunk failed (off={off}, len={}): {e}",
                        group[idx_in_grp].len()
                    ));
                    failed_chunks.push((off, group[idx_in_grp], e));
                }
            }
        }
        // 遇内容审核拒译时自动二分拆分：保住同批中无辜句子，仅隔离拒译单条；其余仅对瞬时错误重试一次
        for (off, chunk, err) in failed_chunks {
            if is_content_filter_error(&err) {
                let (isolated, iso_flags, fuse_tripped) =
                    fetch_chunk_isolating_refusals(&url, &api_key, &model, chunk, target_name, &gloss_str, &ctx_str);
                let ref_n = iso_flags.iter().filter(|&&f| f).count();
                let mut chunk_ok = false;
                for (j, (val, is_ref)) in isolated.into_iter().zip(iso_flags.into_iter()).enumerate() {
                    if val.is_some() {
                        any_ok = true;
                        chunk_ok = true;
                    }
                    merged[off + j] = val;
                    refused_flags[off + j] = is_ref;
                }
                if ref_n > 0 || fuse_tripped {
                    crate::core::log::log(&format!(
                        "translate chunk content-filter isolated: refused={ref_n}/{} fuse_tripped={fuse_tripped} (off={off})",
                        chunk.len()
                    ));
                }
                if first_err.is_none() && (ref_n == chunk.len() || (fuse_tripped && !chunk_ok)) {
                    first_err = Some("内容被上游 AI 审核拦截拒译".into());
                }
                continue;
            }
            if !is_retryable_error(&err) {
                crate::core::log::log(&format!(
                    "translate chunk non-retryable error (off={off}, len={}): {err}",
                    chunk.len()
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
                continue;
            }
            std::thread::sleep(std::time::Duration::from_millis(380));
            match request_indexed_chunk(&url, &api_key, &model, chunk, target_name, &gloss_str, &ctx_str) {
                Ok(items) => {
                    any_ok = true;
                    crate::core::log::log(&format!(
                        "translate chunk retry ok (off={off}, len={})",
                        chunk.len()
                    ));
                    for (j, val) in items.into_iter().enumerate() {
                        merged[off + j] = val;
                    }
                }
                Err(e2) => {
                    crate::core::log::log(&format!(
                        "translate chunk retry failed (off={off}, len={}): {e2}",
                        chunk.len()
                    ));
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
    }

    if !any_ok {
        return Err(first_err.unwrap_or_else(|| "翻译请求失败".into()));
    }

    // 仅在目标语言为中文时检测小模型“原样回显英文长句”，集中补译一次消除复制惯性
    if target == "zh" {
        let echo_uids: Vec<usize> = (0..unique_texts.len())
            .filter(|&uid| {
                merged[uid]
                    .as_deref()
                    .is_some_and(|tr| looks_like_echoed_prose(&unique_masked[uid], tr))
            })
            .collect();
        if !echo_uids.is_empty() {
            let retry_inputs: Vec<String> =
                echo_uids.iter().map(|&u| unique_masked[u].clone()).collect();
            if let Ok(retried) = retry_echoed_items(&url, &api_key, &model, &retry_inputs, target_name) {
                let mut fixed = 0usize;
                for (uid, new_val) in echo_uids.into_iter().zip(retried.into_iter()) {
                    if let Some(nv) = new_val {
                        if !nv.trim().is_empty()
                            && !crate::ocr::blocks::is_unchanged_translation(&unique_masked[uid], &nv)
                        {
                            merged[uid] = Some(nv);
                            fixed += 1;
                        }
                    }
                }
                if fixed > 0 {
                    crate::core::log::log(&format!(
                        "translate echo retry fixed {fixed}/{} items (model={model})",
                        retry_inputs.len()
                    ));
                }
            }
        }
    }

    let sent_count = unique_texts.len();
    let mut omitted_count = 0usize;
    let mut refused_count = 0usize;
    for uid in 0..unique_texts.len() {
        let val = match merged[uid].take() {
            Some(tr) if !tr.trim().is_empty() => {
                if is_refusal_response(&unique_texts[uid], &tr) {
                    refused_count += uid_slots[uid].len();
                    crate::core::log::log(&format!(
                        "translate refusal text skipped (uid={uid}): {}",
                        truncate(&tr, 40)
                    ));
                    unique_texts[uid].clone()
                } else {
                    let (restored, missed) =
                        crate::ocr::blocks::restore_tokens(&tr, &unique_protected[uid].tokens);
                    if missed > 0 {
                        crate::core::log::log(&format!(
                            "translate placeholder missed ({missed}/{}, uid={uid})",
                            unique_protected[uid].tokens.len()
                        ));
                    } else {
                        // 仅当占位符完整无损且非拒译时写入 LRU 缓存
                        cache_put(unique_keys[uid].clone(), restored.clone());
                    }
                    restored
                }
            }
            // 被内容审核拦截（refused_flags）计入 refused_count；其余漏回/网络错误计入 omitted_count，避免误报。
            _ => {
                if refused_flags[uid] {
                    refused_count += uid_slots[uid].len();
                } else {
                    omitted_count += uid_slots[uid].len();
                }
                unique_texts[uid].clone()
            }
        };
        for &slot in &uid_slots[uid] {
            out[slot] = val.clone();
        }
    }
    if cfg.context_inject && target == "zh" {
        update_rolling_context(&out);
    }
    Ok(BatchTranslateResult {
        texts: out,
        cache_hits,
        sent_count,
        omitted_count,
        refused_count,
        model,
    })
}

/// 单批内容审核二分隔离的额外请求预算上限（可完整分离 8 条里的 2 条分散拒译）
const MAX_BISECT_REQUESTS: usize = 10;
/// 连续单条触发审核拒译的熔断阈值（达到后停止继续探测剩余兄弟分片，避免全批拒译打出 15 次请求）
const MAX_CONSEC_LEAF_REFUSALS: usize = 4;

struct BisectState {
    budget: usize,
    consec_leaf_refusals: usize,
    fuse_tripped: bool,
}

fn isolate_refusals_with<F>(
    chunk_len: usize,
    fetch: &mut F,
) -> (Vec<Option<String>>, Vec<bool>, bool)
where
    F: FnMut(std::ops::Range<usize>) -> Result<Vec<Option<String>>, String>,
{
    let mut state = BisectState {
        budget: MAX_BISECT_REQUESTS,
        consec_leaf_refusals: 0,
        fuse_tripped: false,
    };
    let (out, refused) = isolate_refusals_range(0, chunk_len, fetch, &mut state);
    (out, refused, state.fuse_tripped)
}

fn isolate_refusals_range<F>(
    lo: usize,
    hi: usize,
    fetch: &mut F,
    state: &mut BisectState,
) -> (Vec<Option<String>>, Vec<bool>)
where
    F: FnMut(std::ops::Range<usize>) -> Result<Vec<Option<String>>, String>,
{
    let len = hi.saturating_sub(lo);
    if len == 0 {
        return (Vec::new(), Vec::new());
    }
    if len == 1 {
        return (vec![None], vec![true]);
    }
    let mid = lo + len / 2;
    let mut out = vec![None; len];
    let mut refused = vec![false; len];
    for (base, sub_lo, sub_hi) in [(0usize, lo, mid), (mid - lo, mid, hi)] {
        if state.fuse_tripped || state.budget == 0 {
            state.fuse_tripped = true;
            break;
        }
        state.budget -= 1;
        match fetch(sub_lo..sub_hi) {
            Ok(items) => {
                if items.iter().any(|x| x.is_some()) {
                    state.consec_leaf_refusals = 0;
                }
                for (j, v) in items.into_iter().enumerate() {
                    if base + j < out.len() {
                        out[base + j] = v;
                    }
                }
            }
            Err(e) if is_content_filter_error(&e) => {
                if sub_hi - sub_lo == 1 {
                    refused[base] = true;
                    state.consec_leaf_refusals += 1;
                    if state.consec_leaf_refusals >= MAX_CONSEC_LEAF_REFUSALS {
                        state.fuse_tripped = true;
                    }
                } else {
                    let (sub_out, sub_flags) =
                        isolate_refusals_range(sub_lo, sub_hi, fetch, state);
                    for (j, (v, is_ref)) in
                        sub_out.into_iter().zip(sub_flags.into_iter()).enumerate()
                    {
                        out[base + j] = v;
                        refused[base + j] = is_ref;
                    }
                }
            }
            // 遇 429 限流立即熔断停止二分轰炸；其余非审核错误留空计入 omitted_count，不虚报拒译
            Err(e) => {
                if e.contains("返回 429") {
                    state.fuse_tripped = true;
                    break;
                }
            }
        }
    }
    (out, refused)
}

/// 当整批触发上游内容审核（如智谱 1301 / content_filter）时递归二分隔离：
/// 避免 1 句敏感台词拖垮同批 7 句正常内容，同时内置预算与连续拒译熔断防止全批拒译放大请求。
/// 返回 `(每项译文或 None, 每项是否确因内容审核被拒, 是否触发熔断)`。
fn fetch_chunk_isolating_refusals(
    url: &str,
    api_key: &str,
    model: &str,
    chunk: &[String],
    target_name: &str,
    glossary: &str,
    rolling_ctx: &str,
) -> (Vec<Option<String>>, Vec<bool>, bool) {
    isolate_refusals_with(chunk.len(), &mut |range| {
        request_indexed_chunk(
            url,
            api_key,
            model,
            &chunk[range],
            target_name,
            glossary,
            rolling_ctx,
        )
    })
}

fn looks_like_echoed_prose(orig: &str, translated: &str) -> bool {
    if !crate::ocr::blocks::is_unchanged_translation(orig, translated) {
        return false;
    }
    let t = orig.trim();
    if t.len() < 42 || !t.contains(' ') {
        return false;
    }
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.len() < 7 {
        return false;
    }
    let alpha = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let cjk = t.chars().filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)).count();
    if alpha < 36 || cjk != 0 {
        return false;
    }
    // 排除纯标题 / 作者名（通常首字母大写且不含句号/逗号），仅对正文长句触发一次回显补译
    let lower_words = words
        .iter()
        .filter(|w| w.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
        .count();
    lower_words >= 3 || t.contains('.') || t.contains(',')
}

fn request_indexed_chunk(
    url: &str,
    api_key: &str,
    model: &str,
    chunk: &[String],
    target_name: &str,
    glossary: &str,
    rolling_ctx: &str,
) -> Result<Vec<Option<String>>, String> {
    let mut map = serde_json::Map::with_capacity(chunk.len());
    for (i, t) in chunk.iter().enumerate() {
        map.insert(i.to_string(), serde_json::Value::String(t.clone()));
    }
    let input_json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string());
    let mut extras = String::new();
    if !glossary.is_empty() {
        extras.push_str(&format!("\n术语表（严格遵循）：{glossary}"));
    }
    if !rolling_ctx.is_empty() {
        extras.push_str(&format!("\n上文参考（仅供保持用词一致，切勿输出上文）：{rolling_ctx}"));
    }
    let tmpl = effective_translate_prompt_template();
    let max_idx_s = chunk.len().saturating_sub(1).to_string();
    let mut head = tmpl
        .replace("{target}", target_name)
        .replace("{max_idx}", &max_idx_s);
    if !tmpl.contains("{max_idx}") && !head.contains("JSON") {
        head.push_str(&format!(
            "\n仅返回键为 \"0\"..\"{max_idx_s}\"、值为{target_name}纯字符串的合法 JSON 对象，不要解释。"
        ));
    }
    let prompt = format!("{head}{extras}\n输入：{input_json}");
    let body = serde_json::json!({
        "model": model,
        "temperature": 0.1,
        "messages": [{"role": "user", "content": prompt}]
    });
    let mut req = http_agent()
        .post(url)
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(60));
    if !api_key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {api_key}"));
    }
    let resp = req.send_json(&body).map_err(|e| match e {
        ureq::Error::Status(code, r) => {
            let txt = r.into_string().unwrap_or_default();
            format!("翻译接口返回 {code}: {}", truncate(&txt, 120))
        }
        other => format!("翻译请求失败: {other}"),
    })?;
    let parsed: ChatResponse = resp.into_json().map_err(|e| format!("读取响应失败: {e}"))?;
    let first_choice = parsed.choices.and_then(|c| c.into_iter().next());
    if first_choice
        .as_ref()
        .and_then(|c| c.finish_reason.as_deref())
        .is_some_and(|r| r.eq_ignore_ascii_case("content_filter"))
    {
        return Err("翻译接口触发 content_filter 拒译".into());
    }
    let raw_out = first_choice
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();
    parse_indexed_translations(&raw_out, chunk.len())
}

/// 对小模型偶发“原样回显英文长句”的条目做一次极简直译重试（不带例外规则，避免惯性复制）。
fn retry_echoed_items(
    url: &str,
    api_key: &str,
    model: &str,
    items: &[String],
    target_name: &str,
) -> Result<Vec<Option<String>>, String> {
    let mut map = serde_json::Map::with_capacity(items.len());
    for (i, t) in items.iter().enumerate() {
        map.insert(i.to_string(), serde_json::Value::String(t.clone()));
    }
    let input_json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string());
    let prompt = format!(
        "请把下面 JSON 中每个键的值直接翻译成{target_name}，严禁原样返回英文。保留 ⟦0⟧ 类占位符与 Transformer 等专有名词。仅返回键为 \"0\"..\"{}\" 的 JSON 对象：\n{input_json}",
        items.len().saturating_sub(1)
    );
    let body = serde_json::json!({
        "model": model,
        "temperature": 0.1,
        "messages": [{"role": "user", "content": prompt}]
    });
    let mut req = http_agent()
        .post(url)
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(45));
    if !api_key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {api_key}"));
    }
    let resp = req.send_json(&body).map_err(|e| format!("回显重试失败: {e}"))?;
    let parsed: ChatResponse = resp.into_json().map_err(|e| format!("读取重试响应失败: {e}"))?;
    let raw_out = parsed
        .choices
        .and_then(|c| c.into_iter().next())
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();
    parse_indexed_translations(&raw_out, items.len())
}

#[allow(dead_code)]
pub fn translate_blocks(
    cfg: &crate::core::config::Config,
    texts: &[String],
    target: &str,
) -> Result<Vec<String>, String> {
    translate_blocks_with_stats(cfg, texts, target).map(|r| r.texts)
}

/// 解析 ID 字典格式 `{"0": "...", "1": "..."}`（允许漏项，缺失位置返回 `None`）；
/// 兼容模型返回的外层包裹字典（如 `{"translations": {...}}`）、非零起始编号（如 `{"14": ..., "15": ...}`）、
/// 原始换行/尾逗号以及回退到 JSON 数组 `["...", "..."]`。
fn parse_indexed_translations(raw: &str, expected: usize) -> Result<Vec<Option<String>>, String> {
    let cleaned = strip_code_fence(raw);
    let first_obj = cleaned.find('{');
    let first_arr = cleaned.find('[');
    let prefer_obj = match (first_obj, first_arr) {
        (Some(o), Some(a)) => o < a,
        (Some(_), None) => true,
        _ => false,
    };

    let parse_map_result = |s: &str| -> Result<serde_json::Map<String, serde_json::Value>, String> {
        if let Ok(m) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s) {
            return Ok(m);
        }
        let fixed = repair_loose_json(s);
        if let Ok(m) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&fixed) {
            return Ok(m);
        }
        // 兼容 JSON 对象后面跟解释文字且解释里含 `}` 的情况：只消费首个合法 JSON 值
        let mut de = serde_json::Deserializer::from_str(&fixed).into_iter::<serde_json::Value>();
        if let Some(Ok(serde_json::Value::Object(m))) = de.next() {
            return Ok(m);
        }
        let err = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&fixed)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "invalid object".into());
        // 兜底：从含未转义引号或尾部截断的字典文本中尽力抢救合法 `"digits": "value"` 对
        let recovered = extract_loose_kv_map(s);
        if !recovered.is_empty() {
            crate::core::log::log(&format!(
                "translate json loose recovery rescued {}/{expected} entries (orig_err={})",
                recovered.len(),
                truncate(&err, 100)
            ));
            return Ok(recovered);
        }
        Err(format!("译文 JSON 对象解析失败: {err}"))
    };

    if prefer_obj {
        if let Some(s) = first_obj {
            let slice = match cleaned.rfind('}') {
                Some(e) if e > s => &cleaned[s..=e],
                _ => &cleaned[s..],
            };
            let mut obj = parse_map_result(slice)
                .map_err(|e| format!("{e}（样本={}）", truncate(slice, 180)))?;
            // 若模型多包了一层 {"translations": {...}}（即便附带 note 等元字段）或 {"result": [...]}，自动解包
            let has_top_num_key = obj.keys().any(|k| k.trim().parse::<usize>().is_ok());
            if !has_top_num_key {
                let nested_num_maps: Vec<String> = obj
                    .iter()
                    .filter_map(|(k, v)| match v {
                        serde_json::Value::Object(m)
                            if m.keys().any(|ik| ik.trim().parse::<usize>().is_ok()) =>
                        {
                            Some(k.clone())
                        }
                        _ => None,
                    })
                    .collect();
                if nested_num_maps.len() == 1 {
                    if let Some(serde_json::Value::Object(m)) = obj.remove(&nested_num_maps[0]) {
                        obj = m;
                    }
                } else if obj.len() == 1 {
                    let only_key = obj.keys().next().cloned().unwrap_or_default();
                    if let Some(inner) = obj.remove(&only_key) {
                        match inner {
                            serde_json::Value::Object(m) => obj = m,
                            serde_json::Value::Array(arr) => {
                                let vals: Vec<Option<String>> = arr
                                    .into_iter()
                                    .map(|x| x.as_str().map(|s| s.to_string()))
                                    .collect();
                                if vals.len() == expected {
                                    return Ok(vals);
                                }
                            }
                            other => {
                                obj.insert(only_key, other);
                            }
                        }
                    }
                }
            }

            let mut out = vec![None; expected];
            let mut matched = 0usize;
            let mut extra_num: Vec<(usize, String)> = Vec::new();
            let mut all_str_vals: Vec<String> = Vec::new();

            for (k, v) in &obj {
                let Some(txt) = extract_translation_str(v) else {
                    continue;
                };
                all_str_vals.push(txt.clone());
                if let Ok(idx) = k.trim().parse::<usize>() {
                    if idx < expected {
                        out[idx] = Some(txt);
                        matched += 1;
                    } else {
                        extra_num.push((idx, txt));
                    }
                }
            }
            if matched > 0 {
                return Ok(out);
            }
            // 兼容非零起始编号（如 {"14": "...", "15": "...", "16": "..."}）
            if extra_num.len() == expected {
                extra_num.sort_by_key(|(i, _)| *i);
                return Ok(extra_num.into_iter().map(|(_, t)| Some(t)).collect());
            }
            // 若返回了非数字键但条数恰好一致，按出现顺序兜底
            if all_str_vals.len() == expected {
                return Ok(all_str_vals.into_iter().map(Some).collect());
            }
            return Err(format!(
                "译文字典键未匹配（期望 0..{expected}，样本={}）",
                truncate(slice, 180)
            ));
        }
    }
    let arr = parse_batch_translations(&cleaned, expected)
        .map_err(|e| format!("{e}（样本={}）", truncate(&cleaned, 180)))?;
    Ok(arr.into_iter().map(Some).collect())
}

/// 当模型输出的 JSON 对象包含未转义内引号或尾部被截断时，按 `"digits": "value"` 边界抢救已完整输出的条目。
fn extract_loose_kv_map(s: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    while i < n {
        // 寻找 `"digits"` 键
        if chars[i] != '"' {
            i += 1;
            continue;
        }
        let k_start = i + 1;
        let mut j = k_start;
        while j < n && chars[j].is_ascii_digit() {
            j += 1;
        }
        if j == k_start || j >= n || chars[j] != '"' {
            i += 1;
            continue;
        }
        let key: String = chars[k_start..j].iter().collect();
        let mut p = j + 1;
        while p < n && chars[p].is_whitespace() {
            p += 1;
        }
        if p >= n || chars[p] != ':' {
            i = j + 1;
            continue;
        }
        p += 1;
        while p < n && chars[p].is_whitespace() {
            p += 1;
        }
        if p >= n || chars[p] != '"' {
            i = p;
            continue;
        }
        p += 1;
        let mut val = String::new();
        let mut closed = false;
        while p < n {
            let c = chars[p];
            if c == '\\' && p + 1 < n {
                match chars[p + 1] {
                    'n' => val.push('\n'),
                    'r' => val.push('\r'),
                    't' => val.push('\t'),
                    '"' => val.push('"'),
                    '\\' => val.push('\\'),
                    other => {
                        val.push(other);
                    }
                }
                p += 2;
                continue;
            }
            if c == '"' {
                // 仅当引号后紧跟空白 + (`,` 且其后像新键/结束，或 `}`，或文本结尾) 时视作值结束，避免被内嵌引号截断
                let mut q = p + 1;
                while q < n && chars[q].is_whitespace() {
                    q += 1;
                }
                let looks_end = if q >= n || chars[q] == '}' {
                    true
                } else if chars[q] == ',' {
                    let mut r = q + 1;
                    while r < n && chars[r].is_whitespace() {
                        r += 1;
                    }
                    r >= n || chars[r] == '}' || chars[r] == '"'
                } else {
                    false
                };
                if looks_end {
                    closed = true;
                    i = q;
                    break;
                }
            }
            val.push(c);
            p += 1;
        }
        if closed {
            map.insert(key, serde_json::Value::String(val));
        } else {
            break; // 尾部截断，停止扫描
        }
    }
    map
}

/// 从字典值中提取译文字符串，兼容模型在长段落时偶尔返回的 `{"0": {"原文": "译文"}}`、`{"0": {"translation": "译文"}}` 或 `["译文"]`。
fn extract_translation_str(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.to_string()),
        serde_json::Value::Array(a) if a.len() == 1 => a[0].as_str().map(|s| s.to_string()),
        serde_json::Value::Object(m) if m.len() == 1 => m
            .values()
            .next()
            .and_then(|inner| inner.as_str().map(|s| s.to_string())),
        serde_json::Value::Object(m) => m
            .get("translation")
            .or_else(|| m.get("text"))
            .or_else(|| m.get("zh"))
            .or_else(|| m.get("en"))
            .and_then(|inner| inner.as_str().map(|s| s.to_string())),
        _ => None,
    }
}

/// 修复 LLM 输出 JSON 中常见的原始换行/制表符与尾逗号。
fn repair_loose_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut in_str = false;
    let mut esc = false;
    for ch in s.chars() {
        if in_str {
            if esc {
                out.push(ch);
                esc = false;
            } else if ch == '\\' {
                out.push(ch);
                esc = true;
            } else if ch == '"' {
                out.push(ch);
                in_str = false;
            } else if ch == '\n' {
                out.push_str("\\n");
            } else if ch == '\r' {
                out.push_str("\\r");
            } else if ch == '\t' {
                out.push_str("\\t");
            } else {
                out.push(ch);
            }
        } else {
            if ch == '"' {
                in_str = true;
            }
            out.push(ch);
        }
    }
    // 去掉 `},` / `,}` / `,]` 等常见尾逗号
    let chars: Vec<char> = out.chars().collect();
    let mut clean = String::with_capacity(out.len());
    for i in 0..chars.len() {
        if chars[i] == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                continue;
            }
        }
        clean.push(chars[i]);
    }
    clean
}

fn parse_batch_translations(raw: &str, expected: usize) -> Result<Vec<String>, String> {
    let cleaned = strip_code_fence(raw);
    let candidate = if cleaned.starts_with('[') {
        cleaned.as_str()
    } else if let (Some(s), Some(e)) = (cleaned.find('['), cleaned.rfind(']')) {
        if e > s {
            &cleaned[s..=e]
        } else {
            cleaned.as_str()
        }
    } else {
        cleaned.as_str()
    };
    let arr: Vec<String> = serde_json::from_str(candidate)
        .map_err(|e| format!("译文 JSON 解析失败: {e}"))?;
    if arr.len() != expected {
        return Err(format!("译文条数不匹配（期望 {expected}，实际 {}）", arr.len()));
    }
    Ok(arr)
}

/// 裁出单个干净气泡图像（无红框/编号干扰）并按需放大，提升韩文/日文/艺术字视觉识读准确率。
fn crop_bubble_frame(
    frame: &crate::capture::Frame,
    b: &crate::ocr::blocks::TextBlock,
    origin_x: i32,
    origin_y: i32,
) -> Option<crate::capture::Frame> {
    let pad = 8i32;
    let x0 = (b.left - origin_x - pad).clamp(0, frame.width - 1);
    let y0 = (b.top - origin_y - pad).clamp(0, frame.height - 1);
    let x1 = (b.right - origin_x + pad).clamp(x0 + 1, frame.width);
    let y1 = (b.bottom - origin_y + pad).clamp(y0 + 1, frame.height);
    let cw = x1 - x0;
    let ch = y1 - y0;
    if cw < 4 || ch < 4 {
        return None;
    }
    let bytes = crate::capture::checked_bgra_len(cw, ch)?;
    let mut bgra = vec![0u8; bytes];
    let src_stride = (frame.width * 4) as usize;
    let dst_stride = (cw * 4) as usize;
    for row in 0..ch {
        let s_off = ((y0 + row) as usize) * src_stride + (x0 as usize) * 4;
        let d_off = (row as usize) * dst_stride;
        bgra[d_off..d_off + dst_stride].copy_from_slice(&frame.bgra[s_off..s_off + dst_stride]);
    }
    let crop = crate::capture::Frame {
        width: cw,
        height: ch,
        bgra,
    };
    let max_side = cw.max(ch) as f32;
    let scale = if ch < 96 {
        (96.0 / ch as f32).min(2.5).min(1024.0 / max_side)
    } else {
        1.0
    };
    if scale > 1.05 {
        Some(crop.upscale(scale))
    } else {
        Some(crop)
    }
}

/// 解析「先转录再翻译」的 `{"src": "...", "zh": "..."}` 响应。
fn parse_src_zh_pair(raw: &str) -> Result<(String, String), String> {
    let cleaned = strip_code_fence(raw);
    let s = cleaned.find('{').ok_or_else(|| format!("缺少 JSON 对象: {}", truncate(&cleaned, 120)))?;
    let slice = match cleaned.rfind('}') {
        Some(e) if e > s => &cleaned[s..=e],
        _ => &cleaned[s..],
    };
    let fixed = repair_loose_json(slice);
    let val = serde_json::from_str::<serde_json::Value>(&fixed)
        .or_else(|_| {
            serde_json::Deserializer::from_str(&fixed)
                .into_iter::<serde_json::Value>()
                .next()
                .ok_or_else(|| serde_json::Error::io(std::io::Error::new(std::io::ErrorKind::InvalidData, "empty")))?
        })
        .map_err(|e| format!("视觉 JSON 解析失败: {e}（样本={}）", truncate(slice, 120)))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "视觉响应不是 JSON 对象".to_string())?;
    let src = obj
        .get("src")
        .or_else(|| obj.get("original"))
        .or_else(|| obj.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let zh = obj
        .get("zh")
        .or_else(|| obj.get("translation"))
        .or_else(|| obj.get("translated"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Ok((src, zh))
}

pub struct SomTranslateResult {
    pub texts: Vec<String>,
    pub omitted: usize,
    pub hangul_guarded: usize,
}

/// 逐气泡干净裁剪 + 「先原样抄录再翻译」视觉直译兜底（替代易幻觉的红框角标 SoM 整图调用）。
/// 利用 DBNet 像素级框逐个送审（2 路并发），显著抑制小视觉模型幻觉；
/// 对实测韩文必幻觉的弱模型（`glm-4v-flash`）主动拦截韩文气泡，宁可留白也不贴伪造台词。
pub fn translate_image_som_blocks(
    cfg: &crate::core::config::Config,
    frame: &crate::capture::Frame,
    blocks: &[crate::ocr::blocks::TextBlock],
    origin_x: i32,
    origin_y: i32,
    target: &str,
) -> Result<SomTranslateResult, String> {
    if blocks.is_empty() {
        return Ok(SomTranslateResult {
            texts: Vec::new(),
            omitted: 0,
            hangul_guarded: 0,
        });
    }
    if !available(cfg) && !is_local_endpoint(&cfg.ai_base_url) {
        return Err("未配置视觉大模型 API Key".into());
    }
    validate_base_url(&cfg.ai_base_url, cfg.allow_insecure_http)?;
    let url = format!("{}/chat/completions", cfg.ai_base_url.trim().trim_end_matches('/'));
    let model = cfg.ai_model.trim();
    let weak_hangul_model = model.to_ascii_lowercase().contains("glm-4v-flash");
    let api_key = cfg.ai_api_key.trim();
    let target_name = if target == "en" { "English" } else { "简体中文" };
    let prompt = format!(
        "请严格按照两步处理这张裁切好的气泡/段落小图：\n\
         1. 先逐字原样抄录图中真实可见的全部文字（韩文、日文、英文或中文）到 \"src\"；不要改写，不要补充图里没有的词。\n\
         2. 再把 \"src\" 忠实自然地翻译成{target_name}到 \"zh\"（漫画台词保持口语，严禁编造图里不存在的对话或语气词）。\n\
         若图中已是{target_name}、纯编号/EP 标记/水印/无有效文字，则 \"zh\" 填空字符串 \"\"。\n\
         仅返回合法 JSON 对象：{{\"src\": \"...\", \"zh\": \"...\"}}，不要解释。"
    );

    let mut out = vec![String::new(); blocks.len()];
    let mut omitted = 0usize;
    let mut hangul_guarded = 0usize;
    let mut any_ok = false;
    let mut first_err: Option<String> = None;

    const MAX_WORKERS: usize = 2;
    for chunk in blocks.iter().enumerate().collect::<Vec<_>>().chunks(MAX_WORKERS) {
        let mut results: Vec<(usize, Result<(String, String), String>)> = Vec::with_capacity(chunk.len());
        std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|&(idx, blk)| {
                    let u = url.as_str();
                    let p = prompt.as_str();
                    s.spawn(move || {
                        let Some(crop) = crop_bubble_frame(frame, blk, origin_x, origin_y) else {
                            return (idx, Ok((String::new(), String::new())));
                        };
                        let data_url = match encode_data_url(&crop) {
                            Ok(d) => d,
                            Err(e) => return (idx, Err(e)),
                        };
                        let body = serde_json::json!({
                            "model": model,
                            "temperature": 0.0,
                            "messages": [{
                                "role": "user",
                                "content": [
                                    {"type": "text", "text": p},
                                    {"type": "image_url", "image_url": {"url": data_url, "detail": "high"}}
                                ]
                            }]
                        });
                        let mut req = http_agent()
                            .post(u)
                            .set("Content-Type", "application/json")
                            .timeout(std::time::Duration::from_secs(45));
                        if !api_key.is_empty() {
                            req = req.set("Authorization", &format!("Bearer {api_key}"));
                        }
                        let resp = match req.send_json(&body) {
                            Ok(r) => r,
                            Err(ureq::Error::Status(code, r)) => {
                                let txt = r.into_string().unwrap_or_default();
                                return (idx, Err(format!("视觉翻译接口返回 {code}: {}", truncate(&txt, 120))));
                            }
                            Err(other) => return (idx, Err(format!("视觉翻译请求失败: {other}"))),
                        };
                        let parsed: ChatResponse = match resp.into_json() {
                            Ok(v) => v,
                            Err(e) => return (idx, Err(format!("读取视觉响应失败: {e}"))),
                        };
                        let raw_out = parsed
                            .choices
                            .and_then(|c| c.into_iter().next())
                            .and_then(|c| c.message)
                            .and_then(|m| m.content)
                            .unwrap_or_default();
                        (idx, parse_src_zh_pair(&raw_out))
                    })
                })
                .collect();
            for h in handles {
                if let Ok(item) = h.join() {
                    results.push(item);
                }
            }
        });
        for (idx, res) in results {
            match res {
                Ok((src, zh)) => {
                    any_ok = true;
                    crate::core::log::log(&format!(
                        "som[{idx}] src=\"{}\" -> zh=\"{}\"",
                        truncate(&src, 60),
                        truncate(&zh, 60)
                    ));
                    if weak_hangul_model && crate::ocr::blocks::has_hangul(&src) {
                        hangul_guarded += 1;
                        crate::core::log::log(&format!(
                            "som[{idx}] skipped hangul on weak model={model} (hallucination guard)"
                        ));
                        continue;
                    }
                    if !src.trim().is_empty()
                        && !zh.trim().is_empty()
                        && !crate::ocr::blocks::is_unchanged_translation(&src, &zh)
                    {
                        out[idx] = zh;
                    }
                }
                Err(e) => {
                    omitted += 1;
                    crate::core::log::log(&format!("som[{idx}] failed: {e}"));
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }

    if !any_ok {
        return Err(first_err.unwrap_or_else(|| "视觉逐框翻译失败".into()));
    }
    Ok(SomTranslateResult {
        texts: out,
        omitted,
        hangul_guarded,
    })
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
    validate_base_url(&cfg.ai_base_url, cfg.allow_insecure_http)?;
    let data_url = encode_data_url(frame)?;
    let url = format!("{}/chat/completions", cfg.ai_base_url.trim_end_matches('/'));
    let ocr_prompt = effective_ocr_prompt();

    let body = serde_json::json!({
        "model": cfg.ai_model,
        "temperature": 0.1,
        "messages": [
            {"role": "system", "content": ocr_prompt},
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": data_url, "detail": "high"}}
            ]}
        ]
    });

    let mut req = http_agent()
        .post(&url)
        .set("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(60));
    if !cfg.ai_api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.ai_api_key.trim()));
    }
    let resp = req.send_json(&body).map_err(|e| match e {
        ureq::Error::Status(code, r) => {
            let txt = r.into_string().unwrap_or_default();
            format!("AI 接口返回 {code}: {}", truncate(&txt, 120))
        }
        other => format!("AI 请求失败: {other}"),
    })?;

    let parsed: ChatResponse = resp
        .into_json()
        .map_err(|e| format!("读取响应失败: {e}"))?;
    let first_choice = parsed.choices.and_then(|c| c.into_iter().next());
    if first_choice
        .as_ref()
        .and_then(|c| c.finish_reason.as_deref())
        .is_some_and(|r| r.eq_ignore_ascii_case("content_filter"))
    {
        return Err("AI 识图触发 content_filter 拒识".into());
    }
    let text = first_choice
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();

    // 去掉模型可能加的 ``` 包裹
    let cleaned = strip_code_fence(&text);
    if cleaned.trim().is_empty() {
        return Err("AI 没有返回文字".into());
    }
    if is_ocr_refusal_response(&cleaned) {
        return Err(format!("AI 拒识: {}", truncate(&cleaned, 60)));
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

    #[test]
    fn local_endpoint_and_batch_parse() {
        assert!(is_local_endpoint("http://localhost:11434/v1"));
        assert!(is_local_endpoint("http://127.0.0.1:1234/v1"));
        assert!(!is_local_endpoint("https://api.openai.com/v1"));

        let ok = parse_batch_translations("```json\n[\"图 1\", \"公式 E(X)\"]\n```", 2).unwrap();
        assert_eq!(ok, vec!["图 1", "公式 E(X)"]);

        let wrapped = parse_batch_translations("译文如下：[\"你好\", \"世界\"]！", 2).unwrap();
        assert_eq!(wrapped, vec!["你好", "世界"]);

        assert!(parse_batch_translations("[\"只有一条\"]", 2).is_err());
    }

    #[test]
    fn effective_model_prefers_translate_model_and_cache_preserves_scope() {
        let mut cfg = crate::core::config::Config::default();
        cfg.ai_model = "glm-4v-flash".into();
        assert_eq!(effective_translate_model(&cfg), "glm-4v-flash");
        cfg.translate_model = "  glm-4-flash  ".into();
        assert_eq!(effective_translate_model(&cfg), "glm-4-flash");

        let k1 = cache_key("https://a.example/v1", "glm-4-flash", "zh", "Hello   world\nfoo");
        let k2 = cache_key("https://a.example/v1", "glm-4-flash", "zh", "Hello world\nfoo");
        let k_line = cache_key("https://a.example/v1", "glm-4-flash", "zh", "Hello world foo");
        let k_ep = cache_key("https://b.example/v1", "glm-4-flash", "zh", "Hello world\nfoo");
        assert_eq!(k1, k2);
        assert_ne!(k1, k_line); // 保留换行语义，避免与单行误合并
        assert_ne!(k1, k_ep); // 不同服务商 endpoint 不复用
        cache_put(k1.clone(), "你好世界".into());
        assert_eq!(cache_get(&k2).as_deref(), Some("你好世界"));
        assert_eq!(cache_get(&k_ep), None);

        // 验证非瞬时 HTTP 状态不重试
        assert!(!is_retryable_error("翻译接口返回 400: bad request"));
        assert!(!is_retryable_error("翻译接口返回 401: unauthorized"));
        assert!(!is_retryable_error("翻译接口返回 404: not found"));
        assert!(is_retryable_error("翻译接口返回 429: rate limit"));
        assert!(is_retryable_error("翻译接口返回 503: unavailable"));
        assert!(is_retryable_error("翻译请求失败: timeout"));
    }

    #[test]
    fn cache_get_updates_lru_order() {
        let mut c = TransCache::new();
        let mut keys = Vec::new();
        for i in 0..TRANS_CACHE_MAX {
            let k = cache_key("https://lru.test/v1", "m", "zh", &format!("item-{i}"));
            c.put(k.clone(), format!("val-{i}"));
            keys.push(k);
        }
        // 访问最老的 item-0，使其晋升为最新使用
        assert_eq!(c.get(&keys[0]).as_deref(), Some("val-0"));
        let extra = cache_key("https://lru.test/v1", "m", "zh", "item-new");
        c.put(extra, "val-new".into());
        // item-0 应仍在缓存中，item-1 被淘汰
        assert_eq!(c.get(&keys[0]).as_deref(), Some("val-0"));
        assert_eq!(c.get(&keys[1]), None);
    }

    #[test]
    fn indexed_object_parser_tolerates_missing_ids_and_falls_back_to_array() {
        let obj = parse_indexed_translations(
            "```json\n{\"0\": \"图 1\", \"2\": \"摘要\"}\n```",
            3,
        )
        .unwrap();
        assert_eq!(obj[0].as_deref(), Some("图 1"));
        assert_eq!(obj[1], None); // 漏回的 ID 不会拖垮整页
        assert_eq!(obj[2].as_deref(), Some("摘要"));

        let arr = parse_indexed_translations("[\"甲\", \"乙\"]", 2).unwrap();
        assert_eq!(arr[0].as_deref(), Some("甲"));
        assert_eq!(arr[1].as_deref(), Some("乙"));

        // 外层包裹字典（含额外 note 元字段）、非零起始键、原始换行与尾逗号容错
        let wrapped = parse_indexed_translations(
            "{\"translations\": {\"0\": \"摘要\n第一行\", \"1\": \"脚注\",}, \"note\": \"ok\"}",
            2,
        )
        .unwrap();
        assert_eq!(wrapped[0].as_deref(), Some("摘要\n第一行"));
        assert_eq!(wrapped[1].as_deref(), Some("脚注"));

        let offset = parse_indexed_translations("{\"14\": \"甲\", \"15\": \"乙\"}", 2).unwrap();
        assert_eq!(offset[0].as_deref(), Some("甲"));
        assert_eq!(offset[1].as_deref(), Some("乙"));

        // 兼容 glm-4v-flash 在长段落上偶发的 {"0": {"English source": "中文译文"}} 嵌套回显
        let echoed = parse_indexed_translations(
            "{\"0\": {\"The dominant sequence...\": \"主流序列转导模型...\"}, \"1\": {\"translation\": \"同等贡献。\"}}",
            2,
        )
        .unwrap();
        assert_eq!(echoed[0].as_deref(), Some("主流序列转导模型..."));
        assert_eq!(echoed[1].as_deref(), Some("同等贡献。"));
    }

    #[test]
    fn indexed_object_parser_recovers_dirty_json_and_reports_real_error() {
        // JSON 后紧跟含 `}` 的说明文字
        let trailing = parse_indexed_translations(
            "{\"0\": \"第一段\", \"1\": \"第二段\"}\n注意：保留了占位符 {0}。",
            2,
        )
        .unwrap();
        assert_eq!(trailing[0].as_deref(), Some("第一段"));
        assert_eq!(trailing[1].as_deref(), Some("第二段"));

        // 内嵌未转义引号 + 尾部截断：抢救已完整输出的条目，不丢光整批
        let dirty = parse_indexed_translations(
            "{\"0\": \"他说道 \"你好\" 然后离开\", \"1\": \"第二条\", \"2\": \"未完",
            3,
        )
        .unwrap();
        assert_eq!(dirty[0].as_deref(), Some("他说道 \"你好\" 然后离开"));
        assert_eq!(dirty[1].as_deref(), Some("第二条"));
        assert_eq!(dirty[2], None);

        // 完全损坏的对象应报错对象解析失败，而不是误回退成数组错误 "expected a sequence"
        let err = parse_indexed_translations("{ not json at all }", 2).unwrap_err();
        assert!(err.contains("JSON 对象解析失败"), "unexpected err: {err}");
        assert!(!err.contains("expected a sequence"), "misleading fallback err: {err}");
    }

    #[test]
    fn src_zh_pair_parser_handles_fenced_and_prose() {
        let (s, z) = parse_src_zh_pair("```json\n{\"src\": \"잠깐만!\", \"zh\": \"等一下！\"}\n```").unwrap();
        assert_eq!(s, "잠깐만!");
        assert_eq!(z, "等一下！");

        let (s2, z2) = parse_src_zh_pair("结果如下：{\"src\": \"EP.12\", \"zh\": \"\"} 完毕").unwrap();
        assert_eq!(s2, "EP.12");
        assert_eq!(z2, "");

        assert!(looks_like_echoed_prose(
            "Modern sequence models incur quadratic cost when processing ultra-long inputs.",
            "Modern sequence models incur quadratic cost when processing ultra-long inputs."
        ));
        assert!(!looks_like_echoed_prose("Attention Is All You Need", "Attention Is All You Need"));
        assert!(!looks_like_echoed_prose("Ashish Vaswani Google Brain", "Ashish Vaswani Google Brain"));
        assert!(!looks_like_echoed_prose("Google Research", "Google Research"));
        assert!(!looks_like_echoed_prose("Abstract", "摘要"));

        assert!(is_content_filter_error("翻译接口返回 400: {\"error\":{\"code\":\"1301\",\"message\":\"不安全或敏感内容\"}}"));
        assert!(is_content_filter_error("翻译接口触发 content_filter 拒译"));
        assert!(!is_content_filter_error("翻译接口返回 404: model not found"));

        assert!(is_refusal_response("Some manga line", "抱歉，我无法翻译该内容。"));
        assert!(is_refusal_response("Some line", "I cannot translate this text."));
        assert!(!is_refusal_response("Sorry, I can't do that!", "抱歉，我做不到！"));
        assert!(!is_refusal_response("Please translate this sentence.", "请翻译这句话。"));
        assert!(is_ocr_refusal_response("抱歉，我无法识别该图片中的内容。"));
        assert!(is_ocr_refusal_response("I cannot transcribe this image."));
        assert!(!is_ocr_refusal_response("这是一段包含很多文字的正常识别结果。"));
    }

    #[test]
    fn base_url_policy_protects_remote_http_and_allows_loopback() {
        assert!(is_local_endpoint("http://localhost:11434/v1"));
        assert!(is_local_endpoint("http://127.0.0.1:8080/v1"));
        assert!(is_local_endpoint("http://[::1]:11434/v1"));
        assert!(!is_local_endpoint("http://192.168.1.20:11434/v1"));
        assert!(validate_base_url("https://api.example.com/v1", false).is_ok());
        assert!(validate_base_url("http://127.0.0.1:11434/v1", false).is_ok());
        assert!(validate_base_url("http://[::1]:11434/v1", false).is_ok());
        assert!(validate_base_url("http://192.168.1.20:11434/v1", false).is_err());
        assert!(validate_base_url("http://192.168.1.20:11434/v1", true).is_ok());
        assert!(validate_base_url("ftp://example.com/v1", true).is_err());
        assert_eq!(
            endpoint_origin("https://API.Example.com:443/v1/chat"),
            "https://api.example.com:443"
        );
        assert_eq!(endpoint_origin("http://[::1]:11434/v1"), "http://[::1]:11434");
    }

    #[test]
    fn retry_and_content_filter_matchers_are_strict() {
        // 仅瞬时 HTTP 状态或网络/IO 读取错误重试；确定性解析错误与 400/401 不重试
        assert!(is_retryable_error("翻译接口返回 429: too many requests"));
        assert!(is_retryable_error("翻译接口返回 503: service unavailable"));
        assert!(is_retryable_error("翻译请求失败: timed out"));
        assert!(is_retryable_error("读取响应失败: unexpected eof"));
        assert!(!is_retryable_error("翻译接口返回 400: bad request"));
        assert!(!is_retryable_error("翻译接口返回 401: unauthorized"));
        assert!(!is_retryable_error("译文 JSON 对象解析失败: key must be a string"));
        assert!(!is_retryable_error("翻译接口触发 content_filter 拒译"));

        // 内容审核匹配仅认结构化错误码与明确短语，不误伤包含 safety/moderation/敏感内容 的普通报错
        assert!(is_content_filter_error(r#"翻译接口返回 400: {"error":{"code":"1301","message":"系统检测到输入或生成内容可能包含不安全或敏感内容"}}"#));
        assert!(is_content_filter_error("翻译接口触发 content_filter 拒译"));
        assert!(is_content_filter_error("翻译接口返回 451: unavailable"));
        assert!(!is_content_filter_error("翻译接口返回 400: parameter safety_mode invalid"));
        assert!(!is_content_filter_error("翻译接口返回 400: moderation endpoint deprecated"));
        assert!(!is_content_filter_error("翻译接口返回 400: 敏感内容词典配置错误"));
    }

    #[test]
    fn bisect_isolates_bad_items_and_trips_fuse_on_all_refused_or_429() {
        // 1) 8 条里仅 index=0 被审核拦截：6 次额外请求即可救回 7 条
        let mut calls = 0usize;
        let (out, flags, fused) = isolate_refusals_with(8, &mut |r| {
            calls += 1;
            if r.contains(&0) {
                Err("翻译接口触发 content_filter 拒译".into())
            } else {
                Ok(r.map(|i| Some(format!("译{i}"))).collect())
            }
        });
        assert_eq!(calls, 6);
        assert!(!fused);
        assert_eq!(flags, vec![true, false, false, false, false, false, false, false]);
        assert!(out[0].is_none() && out[1..].iter().all(|x| x.is_some()));

        // 2) 8 条全触发审核拦截：连续 4 条单条拒译即熔断（7 次额外请求，总计 8 次而非 15 次）
        let mut calls_all = 0usize;
        let (out_all, flags_all, fused_all) = isolate_refusals_with(8, &mut |_| {
            calls_all += 1;
            Err("翻译接口触发 content_filter 拒译".into())
        });
        assert_eq!(calls_all, 7);
        assert!(fused_all);
        assert_eq!(flags_all.iter().filter(|&&f| f).count(), 4);
        assert_eq!(flags_all[4..], [false, false, false, false]);
        assert!(out_all.iter().all(|x| x.is_none()));

        // 3) 中途遇到 429 限流立即熔断且不虚报拒译
        let mut calls_429 = 0usize;
        let (_, flags_429, fused_429) = isolate_refusals_with(8, &mut |r| {
            calls_429 += 1;
            if r.start == 0 && r.len() == 4 {
                Err("翻译接口返回 429: rate limit".into())
            } else {
                Ok(r.map(|i| Some(format!("译{i}"))).collect())
            }
        });
        assert_eq!(calls_429, 1);
        assert!(fused_429);
        assert!(flags_429.iter().all(|&f| !f));

        // 4) 2 条分散拒译（index=0 和 index=5）在预算 10 内完整隔离并救回其余 6 条
        let mut calls_two = 0usize;
        let (out_two, flags_two, fused_two) = isolate_refusals_with(8, &mut |r| {
            calls_two += 1;
            if r.contains(&0) || r.contains(&5) {
                Err("翻译接口触发 content_filter 拒译".into())
            } else {
                Ok(r.map(|i| Some(format!("译{i}"))).collect())
            }
        });
        assert_eq!(calls_two, 10);
        assert!(!fused_two);
        assert_eq!(flags_two, vec![true, false, false, false, false, true, false, false]);
        assert_eq!(out_two.iter().filter(|x| x.is_some()).count(), 6);
    }
}
