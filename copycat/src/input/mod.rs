//! 输入层：全局鼠标/键盘事件采集。
//!
//! - `hook`     低级鼠标钩子（主通道，Alt + 右键拖动）
//! - `rawinput` Raw Input（钩子被安全软件拦截时的备用通道）
//! - `hotkey`   全局热键（Alt+Q 等）

pub mod hook;
pub mod hotkey;
pub mod rawinput;
