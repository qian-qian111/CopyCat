//! 识别历史：保留最近 N 次结果，方便手误找回。
//!
//! 存储位置：%APPDATA%\CopyCat\history.json
//! 每次成功写入剪贴板时追加一条，超过上限自动裁剪。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryItem {
    /// 识别时间（Unix 秒）
    pub time: u64,
    /// 识别出的完整文本
    pub text: String,
    /// 来源引擎：win / paddle / ai
    pub engine: String,
}

static ITEMS: Mutex<Vec<HistoryItem>> = Mutex::new(Vec::new());

pub fn path() -> PathBuf {
    crate::core::config::data_dir().join("history.json")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn save_locked(items: &[HistoryItem]) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let _ = std::fs::write(p, json);
    }
}

/// 从磁盘加载历史（程序启动时调用一次）。
pub fn load(limit: usize) {
    let p = path();
    let mut items: Vec<HistoryItem> = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if items.len() > limit {
        let drop = items.len() - limit;
        items.drain(..drop);
    }
    let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    *g = items;
}

/// 追加一条历史（最新的在最前面）。
pub fn add(text: &str, engine: &str, limit: usize) {
    if text.trim().is_empty() {
        return;
    }
    let limit = limit.clamp(1, 50);
    let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    g.insert(
        0,
        HistoryItem {
            time: now_secs(),
            text: text.to_string(),
            engine: engine.to_string(),
        },
    );
    if g.len() > limit {
        g.truncate(limit);
    }
    save_locked(&g);
}

pub fn list() -> Vec<HistoryItem> {
    ITEMS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn clear() {
    let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    g.clear();
    save_locked(&g);
}

pub fn update_text(index: usize, text: &str) {
    let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(it) = g.get_mut(index) {
        it.text = text.to_string();
        save_locked(&g);
    }
}

/// 相对时间显示（"刚刚" / "3 分钟前" / "2 小时前"）
pub fn fmt_time(ts: u64) -> String {
    let d = now_secs().saturating_sub(ts);
    if d < 60 {
        "刚刚".to_string()
    } else if d < 3600 {
        format!("{} 分钟前", d / 60)
    } else if d < 86400 {
        format!("{} 小时前", d / 3600)
    } else {
        format!("{} 天前", d / 86400)
    }
}

/// 引擎标识 -> 界面显示名
pub fn engine_label(e: &str) -> &'static str {
    match e {
        "ai" => "AI",
        "paddle" => "Paddle",
        "win" => "WinOCR",
        "uia" => "UIA",
        _ => "未知",
    }
}

/// 导出历史到 <data_dir>\exports\CopyCat-history.json，返回路径。
pub fn export_to_file() -> Result<PathBuf, String> {
    let dir = crate::core::config::data_dir().join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let p = dir.join("CopyCat-history.json");
    let items = list();
    let json = serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?;
    std::fs::write(&p, json).map_err(|e| e.to_string())?;
    Ok(p)
}

const MAX_IMPORT_TEXT_BYTES: usize = 200_000;

/// 按 UTF-8 字符边界安全截断，避免多字节汉字/Emoji 落点触发 String::truncate panic。
fn truncate_utf8_bytes(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

/// 从 JSON 文本导入历史（合并后按时间倒序，裁剪到上限）。返回成功导入的条数。
pub fn import_json(text: &str, limit: usize) -> Result<usize, String> {
    let incoming: Vec<HistoryItem> =
        serde_json::from_str(text).map_err(|_| "不是有效的历史 JSON 文件".to_string())?;
    let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    let mut added = 0usize;
    for mut it in incoming {
        if it.text.trim().is_empty() {
            continue;
        }
        truncate_utf8_bytes(&mut it.text, MAX_IMPORT_TEXT_BYTES);
        if it.engine.is_empty() {
            it.engine = "win".to_string();
        }
        if it.time == 0 {
            it.time = now_secs();
        }
        g.push(it);
        added += 1;
    }
    g.sort_by(|a, b| b.time.cmp(&a.time));
    let limit = limit.clamp(1, 50);
    if g.len() > limit {
        g.truncate(limit);
    }
    save_locked(&g);
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::{truncate_utf8_bytes, MAX_IMPORT_TEXT_BYTES};

    #[test]
    fn truncate_utf8_bytes_handles_cjk_and_emoji_boundaries() {
        // 70_000 * 3 = 210_000 bytes; 200_000 % 3 == 2（正落在汉字中间，旧实现必 panic）
        let mut cjk = "汉".repeat(70_000);
        truncate_utf8_bytes(&mut cjk, MAX_IMPORT_TEXT_BYTES);
        assert_eq!(cjk.len(), 199_998);
        assert_eq!(cjk.chars().count(), 66_666);

        // 4 字节 Emoji 跨越边界
        let mut emoji = "😀".repeat(5); // 20 bytes
        truncate_utf8_bytes(&mut emoji, 10);
        assert_eq!(emoji.len(), 8);
        assert_eq!(emoji, "😀😀");

        // 恰好命中边界 / 未超限 / 0 上限
        let mut exact = "汉".repeat(4);
        truncate_utf8_bytes(&mut exact, 12);
        assert_eq!(exact.len(), 12);
        truncate_utf8_bytes(&mut exact, 100);
        assert_eq!(exact.len(), 12);
        truncate_utf8_bytes(&mut exact, 0);
        assert!(exact.is_empty());
    }
}
