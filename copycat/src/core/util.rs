//! 通用小工具。

/// 截断字符串到 n 个字符，超出部分用 "…" 代替。
pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}
