//! 极简日志：写到 exe 同目录的 copycat.log，带 2 MB 自动轮转与清空接口。
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);
static INIT: std::sync::Once = std::sync::Once::new();

pub fn path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("copycat.log");
        }
    }
    PathBuf::from("copycat.log")
}

fn backup_path() -> PathBuf {
    path().with_extension("log.1")
}

fn open_append(p: &PathBuf) -> Option<std::fs::File> {
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .ok()
}

fn rotate_if_needed(g: &mut Option<std::fs::File>) {
    let p = path();
    let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    if len < MAX_LOG_BYTES {
        return;
    }
    *g = None;
    let bak = backup_path();
    let _ = std::fs::remove_file(&bak);
    let _ = std::fs::rename(&p, &bak);
    *g = open_append(&p);
}

fn ensure() {
    INIT.call_once(|| {
        let p = path();
        if let Ok(mut g) = LOG.lock() {
            let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            if len >= MAX_LOG_BYTES {
                let bak = backup_path();
                let _ = std::fs::remove_file(&bak);
                let _ = std::fs::rename(&p, &bak);
            }
            *g = open_append(&p);
        }
    });
}

pub fn log(msg: &str) {
    ensure();
    // 强制单行日志：防止多行 OCR/翻译/拒译文本把续行甩出前缀标签，绕过诊断包脱敏。
    let single;
    let body = if msg.contains('\n') || msg.contains('\r') {
        single = msg.replace("\r\n", "\\n").replace('\r', "\\r").replace('\n', "\\n");
        single.as_str()
    } else {
        msg
    };
    let line = format!("[{}] {}\n", now(), body);
    if let Ok(mut g) = LOG.lock() {
        rotate_if_needed(&mut g);
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
}

/// 清空日志文件（包括轮转备份 copycat.log.1）
pub fn clear() {
    ensure();
    if let Ok(mut g) = LOG.lock() {
        *g = None;
        let p = path();
        let _ = std::fs::remove_file(backup_path());
        let _ = std::fs::write(&p, "");
        *g = open_append(&p);
    }
}

/// 读取日志最后 `max_lines` 行（界面「运行日志」用）
pub fn tail(max_lines: usize) -> String {
    let Ok(bytes) = std::fs::read(path()) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn now() -> String {
    unsafe {
        let t = windows::Win32::System::SystemInformation::GetLocalTime();
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        )
    }
}
