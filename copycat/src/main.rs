//! CopyCat 入口。
//!
//! 各区块（按目录/模块分）：
//!   app      宿主层：单实例 / 隐藏窗口 / 热键托盘分发 / 钩子轮询
//!   pipeline 流水线：抓屏 → UIA → WinOCR/ONNX(PP-OCRv5/v4) → AI 回退 → 清洗/拼接
//!   input    输入层：鼠标钩子 / Raw Input / 热键
//!   capture  采集层：抓屏 / 框选遮罩
//!   ocr      识别层：types / uia / winocr / native(img,det,rec) / paddle / postfix / ai / rules
//!   text     文本层：同行拼接 / 弹幕字幕清洗
//!   ui       界面层：托盘 / 提示 / 无边框主界面 / IPC / 设置
//!   core     基础层：配置快照 / 日志 / 历史 / 加密 / 诊断 / 剪贴板 / 自启 / winutil
#![windows_subsystem = "windows"]

mod app;
mod capture;
mod core;
mod input;
mod ocr;
mod pipeline;
mod text;
mod ui;

fn main() {
    app::run();
}
