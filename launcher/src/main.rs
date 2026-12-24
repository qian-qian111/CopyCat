//! CopyCat 单文件版启动器：
//! - 从自身末尾读取内嵌 tar.gz（支持 CCPAYL2 SHA-256 完整性校验与旧版 CCPAYL1 兼容）
//! - 默认解压到 %LOCALAPPDATA%\CopyCat\app\
//! - 若 exe 同级存在 portable.flag / CopyCat.portable 或传 --portable：进入真便携模式，
//!   运行环境与用户数据都放在 <exe_dir>\CopyCat-data\
//! - 支持 --uninstall 一键清理便携版运行环境、开机自启项与可选用户数据
#![windows_subsystem = "windows"]

mod payload;
mod splash;

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use splash::Splash;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("CopyCat.exe"));
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));

    let portable_mode = args.iter().any(|a| a == "--portable")
        || exe_dir.join("portable.flag").exists()
        || exe_dir.join("CopyCat.portable").exists();

    let root = if portable_mode {
        exe_dir.join("CopyCat-data")
    } else {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(&local).join("CopyCat")
    };

    if args.iter().any(|a| a == "--uninstall") {
        run_uninstall(&root, portable_mode);
        return;
    }

    let Some(info) = payload::payload_info(&exe) else {
        splash::error_box("这不是完整的 CopyCat 单文件包（缺少内嵌运行环境）。\n请重新下载。");
        return;
    };

    let app = root.join("app");
    let marker = root.join("payload.marker");
    let main_exe = app.join("CopyCat.exe");
    let expected_marker = info.marker_value();

    let required_ok = [
        app.join("CopyCat.exe"),
        app.join("WebView2Loader.dll"),
        app.join("onnxruntime.dll"),
    ]
    .iter()
    .all(|p| p.is_file())
        && (has_models(&app.join("models")) || has_models(&app.join("engine").join("models")));

    let up_to_date = fs::read_to_string(&marker)
        .map(|s| s.trim() == expected_marker)
        .unwrap_or(false)
        && required_ok;

    if !up_to_date {
        let sp = Splash::new();
        let res = payload::extract(&exe, &info, &app, |pct| sp.set(pct));
        sp.close();
        match res {
            Ok(()) => {
                let _ = fs::create_dir_all(&root);
                let _ = fs::write(&marker, &expected_marker);
            }
            Err(e) => {
                splash::error_box(&format!(
                    "解压运行环境失败：{e}\n\n如果 CopyCat 正在运行，请先退出后再试。"
                ));
                return;
            }
        }
    }

    // 真便携标记放在 CopyCat-data/portable.flag，确保绕过启动器直接运行 app\CopyCat.exe
    // 也能解析到相同的 CopyCat-data/data/ 数据目录
    if portable_mode {
        let _ = fs::create_dir_all(&root);
        let _ = fs::write(root.join("portable.flag"), "1");
        let _ = fs::remove_file(app.join("portable.flag"));
    } else {
        let _ = fs::remove_file(root.join("portable.flag"));
        let _ = fs::remove_file(app.join("portable.flag"));
    }

    if !main_exe.exists() {
        splash::error_box("CopyCat.exe 不存在，请重新下载完整的单文件包。");
        return;
    }

    let mut cmd = Command::new(&main_exe);
    cmd.current_dir(&app);
    if portable_mode {
        cmd.env("COPYCAT_DATA_DIR", root.join("data"));
    }
    let _ = cmd.spawn();
}

fn has_models(dir: &std::path::Path) -> bool {
    let v5 = dir.join("ch_PP-OCRv5_det_mobile.onnx").is_file()
        && dir.join("ch_PP-OCRv5_rec_mobile.onnx").is_file()
        && dir.join("ppocrv5_keys.txt").is_file();
    let v4 = dir.join("ch_PP-OCRv4_det_infer.onnx").is_file()
        && dir.join("ch_PP-OCRv4_rec_infer.onnx").is_file()
        && dir.join("ppocr_keys_v1.txt").is_file();
    v5 || v4
}

fn confirm_yes_no(title: &str, body: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_TOPMOST, MB_YESNO};
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let b: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(b.as_ptr()), PCWSTR(t.as_ptr()), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST)
            == IDYES
    }
}

fn run_uninstall(root: &PathBuf, portable_mode: bool) {
    if !confirm_yes_no(
        "卸载 CopyCat 便携版",
        &format!("确定要清理 CopyCat 运行环境与开机自启项吗？\n\n目标目录：{}", root.display()),
    ) {
        return;
    }
    // 按路径精准停止当前 root 目录下的 CopyCat.exe，避免误杀其它目录的同名进程
    let root_esc = root.display().to_string().replace('\'', "''");
    let stop_cmd = format!(
        "Get-Process CopyCat -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -and $_.Path.StartsWith('{root_esc}', [StringComparison]::OrdinalIgnoreCase) }} | Stop-Process -Force"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &stop_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    std::thread::sleep(std::time::Duration::from_millis(400));

    let _ = Command::new("reg")
        .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "CopyCat", "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    let _ = fs::remove_dir_all(root);

    if !portable_mode {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let user_dir = PathBuf::from(appdata).join("CopyCat");
            if user_dir.exists()
                && confirm_yes_no(
                    "清理用户数据",
                    &format!("是否同时删除配置、历史记录和导出文件？\n\n{}", user_dir.display()),
                )
            {
                let _ = fs::remove_dir_all(&user_dir);
            }
        }
    }
    splash::info_box("CopyCat 便携版清理完成。你可以直接删掉这个 exe 文件。");
}
