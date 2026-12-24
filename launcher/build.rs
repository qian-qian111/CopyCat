//! 构建脚本：把 res/launcher.rc、res/installer.rc（图标、版本信息、DPI 清单）用 windres
//! 编成 COFF 对象，并分别链接进 launcher.exe / installer.exe（各自的 OriginalFilename 不同）。
//! 找不到 windres / 非 Windows 目标时跳过（只打印 warning，不阻断构建）。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    for f in ["res/launcher.rc", "res/installer.rc", "res/app.ico", "res/app.manifest"] {
        println!("cargo:rerun-if-changed={f}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres not found, skipping icon/version resources");
        return;
    };
    for (bin, rc) in [("launcher", "res/launcher.rc"), ("installer", "res/installer.rc")] {
        let out = PathBuf::from(&out_dir).join(format!("{bin}_res.o"));
        let status = Command::new(&windres)
            .args(["--codepage=65001", "-I", "res", "-O", "coff", rc, "-o"])
            .arg(&out)
            .status();
        match status {
            Ok(s) if s.success() && out.exists() => {
                println!("cargo:rustc-link-arg-bin={bin}={}", out.display());
            }
            Ok(s) => println!("cargo:warning=windres failed for {rc} with status {s}"),
            Err(e) => println!("cargo:warning=could not run windres: {e}"),
        }
    }
}

fn find_windres() -> Option<String> {
    if let Ok(w) = std::env::var("WINDRES") {
        if PathBuf::from(&w).exists() {
            return Some(w);
        }
    }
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
    if Command::new("windres")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some("windres".to_string());
    }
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
