//! 本地高精度 OCR 门面（仅转调原生 Rust + ONNX Runtime 引擎）。
//!
//! 旧版 Python 子进程回退栈已归档至 `legacy/python_engine/`，不再随包编译或调用。

pub use crate::ocr::types::RawOcrOutput;

pub fn backend_name() -> &'static str {
    if crate::ocr::native::available() {
        crate::ocr::native::backend_name()
    } else {
        "none"
    }
}

pub fn available() -> bool {
    crate::ocr::native::available()
}

pub fn warmup() {
    if let Err(e) = crate::ocr::native::warmup() {
        crate::core::log::log(&format!("native ocr warmup failed: {e}"));
    }
}

pub fn recognize_raw(frame: &crate::capture::Frame) -> Result<RawOcrOutput, String> {
    crate::ocr::native::recognize_raw(frame)
}
