//! 视觉 AI 回退：OCR 认不准时，把截图交给多模态模型。
//!
//! 兼容 OpenAI 的 /chat/completions 格式，所以 OpenAI、智谱、通义、
//! OpenRouter、Ollama 本地模型都能用，只需改 base_url 和 model。
//!
//! 流程：截图 -> PNG -> base64 -> POST -> 取出文本 -> 写剪贴板。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::core::util::truncate;
use base64::Engine;
use serde::Deserialize;

const TRANS_CACHE_MAX: usize = 512;
const TRANS_PROMPT_VER: &str = "p3";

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

fn cache_key(base_url: &str, model: &str, target: &str, text: &str) -> String {
    let ep = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    // 保留换行语义（避免代码/多行列表与单行误合并），仅折叠每行内部连续水平空白
    let norm = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{TRANS_PROMPT_VER}|{ep}|{model}|{target}|{norm}")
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
    pub model: String,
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
    }
    // 非 HTTP 状态错误（超时/断连/瞬时 JSON 解析问题）允许重试一次
    true
}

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

/// 本地 OpenAI 兼容服务（如 Ollama / LM Studio）允许不填 API Key。
pub fn is_local_endpoint(base_url: &str) -> bool {
    let b = base_url.trim().to_ascii_lowercase();
    let host = b
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("");
    let host_no_port = host.split(':').next().unwrap_or(host);
    matches!(host_no_port, "localhost" | "127.0.0.1" | "::1")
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
    if !translate_available(cfg) {
        return Err("未配置 AI：请先在「设置」里填写接口地址和 API Key（或本地 Ollama）".into());
    }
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
            model,
        });
    }
    if !translate_available(cfg) {
        return Err("未配置翻译接口（在设置里填 API Key 或改用本地 Ollama）".into());
    }

    let base = cfg.ai_base_url.trim().trim_end_matches('/');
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
        let k = cache_key(base, &model, target, t);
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
            model,
        });
    }

    const CHUNK_SIZE: usize = 7;
    const MAX_WORKERS: usize = 2;
    let url = format!("{base}/chat/completions");
    let api_key = cfg.ai_api_key.trim().to_string();
    let target_name = if target == "en" { "English" } else { "简体中文" };

    // 按 ≤7 条切分，最多 2 路并发（规避小模型长数组漏项及尾延迟，同时避免触发免费档 429）
    let chunks: Vec<&[String]> = unique_masked.chunks(CHUNK_SIZE).collect();
    let mut merged: Vec<Option<String>> = vec![None; unique_texts.len()];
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
                    s.spawn(move || request_indexed_chunk(u, k, m, chunk, target_name))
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
        // 仅对瞬时失败分片（408/409/425/429/5xx/超时/解析抖动）退避重试一次；400/401/403/404 直接跳过省时
        for (off, chunk, err) in failed_chunks {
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
            match request_indexed_chunk(&url, &api_key, &model, chunk, target_name) {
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

    let sent_count = unique_texts.len();
    let mut omitted_count = 0usize;
    for uid in 0..unique_texts.len() {
        let val = match merged[uid].take() {
            Some(tr) if !tr.trim().is_empty() => {
                let (restored, missed) =
                    crate::ocr::blocks::restore_tokens(&tr, &unique_protected[uid].tokens);
                if missed > 0 {
                    crate::core::log::log(&format!(
                        "translate placeholder missed ({missed}/{}, uid={uid})",
                        unique_protected[uid].tokens.len()
                    ));
                } else {
                    // 仅当占位符完整无损时写入 LRU 缓存
                    cache_put(unique_keys[uid].clone(), restored.clone());
                }
                restored
            }
            // 模型漏回某项时保留原文（同时计数供 UI 如实提示，不破坏整页译文）
            _ => {
                omitted_count += uid_slots[uid].len();
                unique_texts[uid].clone()
            }
        };
        for &slot in &uid_slots[uid] {
            out[slot] = val.clone();
        }
    }
    Ok(BatchTranslateResult {
        texts: out,
        cache_hits,
        sent_count,
        omitted_count,
        model,
    })
}

fn request_indexed_chunk(
    url: &str,
    api_key: &str,
    model: &str,
    chunk: &[String],
    target_name: &str,
) -> Result<Vec<Option<String>>, String> {
    let mut map = serde_json::Map::with_capacity(chunk.len());
    for (i, t) in chunk.iter().enumerate() {
        map.insert(i.to_string(), serde_json::Value::String(t.clone()));
    }
    let input_json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string());
    let prompt = format!(
        "你是学术文献翻译器。把下面 JSON 对象中每个键对应的英文翻译成{target_name}（即使含轻微 OCR 拼写误差如 Submited、dominent、fgures 也请按语义正常翻译）。\n\
         仅返回包含相同键（\"0\"..\"{}\"）且值为纯字符串的合法 JSON 对象，不要嵌套对象、不要解释。\n\
         仅当某项本身就是纯作者姓名、机构名（如 Google Brain）、邮箱、纯 URL/arXiv 编号、纯公式或纯论文标题时原样保留，其余正文、摘要、日期说明、Comments/Subjects/Submission history 等字段名都必须译成{target_name}，禁用“状态-of-the-art”类中英夹杂硬译，保留变量符号、引用编号与形如 ⟦0⟧、⟦1⟧ 的占位符原样不动。\n\
         输入：{input_json}",
        chunk.len().saturating_sub(1)
    );
    let body = serde_json::json!({
        "model": model,
        "temperature": 0.1,
        "messages": [{"role": "user", "content": prompt}]
    });
    let mut req = ureq::post(url)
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
    let raw_out = parsed
        .choices
        .and_then(|c| c.into_iter().next())
        .and_then(|c| c.message)
        .and_then(|m| m.content)
        .unwrap_or_default();
    parse_indexed_translations(&raw_out, chunk.len())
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
    let parse_map = |s: &str| -> Option<serde_json::Map<String, serde_json::Value>> {
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s)
            .ok()
            .or_else(|| {
                let fixed = repair_loose_json(s);
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&fixed).ok()
            })
    };

    if let (Some(s), Some(e)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if e > s {
            if let Some(mut obj) = parse_map(&cleaned[s..=e]) {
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
                    truncate(&cleaned[s..=e], 180)
                ));
            }
        }
    }
    let arr = parse_batch_translations(&cleaned, expected)
        .map_err(|e| format!("{e}（样本={}）", truncate(&cleaned, 180)))?;
    Ok(arr.into_iter().map(Some).collect())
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
}
