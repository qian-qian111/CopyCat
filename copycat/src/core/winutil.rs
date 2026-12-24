//! 通用 Win32 小工具：UTF-16 编码与资源管理器定位文件。

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// 把 UTF-8 字符串编码成以 NUL 结尾的 UTF-16 缓冲区，供 Win32 W 系列 API 使用。
#[inline]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 打开资源管理器并选中指定文件。
pub fn reveal_in_explorer(path: &Path) {
    let _ = Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}
