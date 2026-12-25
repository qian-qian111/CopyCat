//! OCR 引擎层。
//!
//! - `types`   共享数据类型（`OcrLine` / `PLine` / `RawOcrOutput` / `Quality`）与质量评估
//! - `uia`     UI Automation 文本提取（直接读控件/网页 DOM 文字，不经过 OCR）
//! - `winocr`  Windows 内置 OCR（快）
//! - `native`  原生 Rust + ONNX Runtime（PP-OCRv5 优先、兼容 v4，零 Python 依赖）
//! - `paddle`  本地高精度 OCR 薄门面（转调 `native`）
//! - `postfix` OCR 后处理管道（general / oj_code / math_matrix / all）
//! - `ai`      视觉大模型（本地不够好时调用）
//! - `rules`   文本分类与质量启发式规则（代码 / 数学公式 / 可疑乱码）

pub mod ai;
pub mod blocks;
pub mod native;
pub mod paddle;
pub mod postfix;
pub mod rules;
pub mod types;
pub mod uia;
pub mod winocr;

pub use types::OcrLine;
