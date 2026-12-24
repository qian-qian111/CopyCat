//! 构建脚本：把 res/app.rc（图标、版本信息、DPI 清单）用 windres 编成 COFF 对象并链接进 exe。
//! 找不到 windres / 非 Windows 目标时跳过（只打印 warning，不阻断构建）。

use std::path::PathBuf;
use std::process::Command;

fn bundle_ui_html() {
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => return,
    };
    let html_p = "src/ui/assets/main.html";
    let css_p = "src/ui/assets/main.css";
    let js_p = "src/ui/assets/main.js";
    for f in [html_p, css_p, js_p] {
        println!("cargo:rerun-if-changed={f}");
    }
    let html = std::fs::read_to_string(html_p).expect("read main.html");
    let css = std::fs::read_to_string(css_p).expect("read main.css");
    let js = std::fs::read_to_string(js_p).expect("read main.js");
    let bundled = html
        .replace("/*__CC_STYLE__*/\n", &css)
        .replace("/*__CC_SCRIPT__*/\n", &js);
    // 兼容 Windows CRLF 检出
    let bundled = bundled
        .replace("/*__CC_STYLE__*/\r\n", &css)
        .replace("/*__CC_SCRIPT__*/\r\n", &js);
    std::fs::write(out_dir.join("main_bundled.html"), bundled).expect("write main_bundled.html");
}

fn main() {
    bundle_ui_html();
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.ico");
    println!("cargo:rerun-if-changed=res/app.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let out = PathBuf::from(out_dir).join("app_res.o");
    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres not found, skipping icon/version resources");
        return;
    };
    let status = Command::new(&windres)
        .args(["--codepage=65001", "-I", "res", "-O", "coff", "res/app.rc", "-o"])
        .arg(&out)
        .status();
    match status {
        Ok(s) if s.success() && out.exists() => {
            println!("cargo:rustc-link-arg-bins={}", out.display());
        }
        Ok(s) => println!("cargo:warning=windres failed with status {s}"),
        Err(e) => println!("cargo:warning=could not run windres: {e}"),
    }
}

fn find_windres() -> Option<String> {
    if let Ok(w) = std::env::var("WINDRES") {
        if PathBuf::from(&w).exists() {
            return Some(w);
        }
    }
    // 1) 与链接器（cargo config 里的 gcc.exe）同目录的 windres.exe
    for key in [
        "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER",
        "CARGO_TARGET_I686_PC_WINDOWS_GNU_LINKER",
        "CARGO_TARGET_AARCH64_PC_WINDOWS_GNU_LINKER",
    ] {
        if let Ok(linker) = std::env::var(key) {
            let p = PathBuf::from(&linker).with_file_name("windres.exe");
            if p.exists() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    // 2) PATH 里的 windres
    if Command::new("windres")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some("windres".to_string());
    }
    // 3) 常见 mingw 路径
    for cand in [
        r"C:\wooktool\mingw64\bin\windres.exe",
        r"C:\msys64\mingw64\bin\windres.exe",
        r"C:\mingw64\bin\windres.exe",
    ] {
        if PathBuf::from(cand).exists() {
            return Some(cand.to_string());
        }
    }
    None
}
