//! CopyCat 安装程序（单文件 Setup）：
//!   1. 从自身末尾读内嵌 tar.gz 运行环境
//!   2. 解压到 %LOCALAPPDATA%\Programs\CopyCat（带进度窗口）
//!   3. 创建桌面 / 开始菜单快捷方式、写「应用和功能」卸载项
//!   4. 启动 CopyCat
#![windows_subsystem = "windows"]

mod payload;
mod splash;

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use splash::Splash;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("CopyCat-Setup.exe"));
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let Some(info) = payload::payload_info(&exe) else {
        splash::error_box("这不是完整的 CopyCat 安装包（缺少内嵌程序数据），请重新下载。");
        return;
    };

    let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    let target = PathBuf::from(&local).join("Programs").join("CopyCat");
    let main_exe = target.join("CopyCat.exe");

    // 1) 校验并解压
    let sp = Splash::new_with("正在校验并安装 CopyCat 到当前用户目录，请稍候…");
    let res = payload::extract(&exe, &info, &target, |pct| sp.set(pct));
    sp.close();
    if let Err(e) = res {
        splash::error_box(&format!(
            "安装失败：{e}\n\n如果 CopyCat 正在运行，请先退出（托盘图标 → 退出）后重试。"
        ));
        return;
    }

    // 2) 快捷方式 + 卸载项（创建快捷方式需要 COM）
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut errs = String::new();
    if let Err(e) = create_shortcuts(&main_exe, &target) {
        errs.push_str(&format!("快捷方式: {e}\n"));
    }
    if let Err(e) = register_uninstall(&target, &main_exe) {
        errs.push_str(&format!("卸载项: {e}\n"));
    }

    // 3) 启动主程序
    if let Err(e) = Command::new(&main_exe).current_dir(&target).spawn() {
        errs.push_str(&format!("启动主程序失败: {e}\n"));
    }

    if errs.is_empty() {
        splash::info_box("CopyCat 安装完成！\n\n已创建桌面快捷方式和开始菜单项，并已启动。\n卸载：Windows 设置 → 应用 → 已安装的应用 → CopyCat。");
    } else {
        splash::info_box(&format!(
            "CopyCat 已安装到：\n{}\n\n部分步骤未成功：\n{}",
            target.display(),
            errs
        ));
    }
}

// ---------------------------------------------------------------- 快捷方式

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_shortcut(lnk: &Path, exe: &Path, dir: &Path, desc: &str) -> Result<(), String> {
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance: {e}"))?;
        let exe_w = wide(&exe.display().to_string());
        let dir_w = wide(&dir.display().to_string());
        let desc_w = wide(desc);
        link.SetPath(PCWSTR(exe_w.as_ptr())).map_err(|e| e.to_string())?;
        link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr())).map_err(|e| e.to_string())?;
        link.SetDescription(PCWSTR(desc_w.as_ptr())).map_err(|e| e.to_string())?;
        link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0).map_err(|e| e.to_string())?;
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        if let Some(p) = lnk.parent() {
            fs::create_dir_all(p).map_err(|e| format!("创建快捷方式目录失败: {e}"))?;
        }
        let lnk_w = wide(&lnk.display().to_string());
        pf.Save(PCWSTR(lnk_w.as_ptr()), true).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn create_shortcuts(exe: &Path, dir: &Path) -> Result<(), String> {
    let profile = std::env::var("USERPROFILE").map_err(|_| "找不到 USERPROFILE".to_string())?;
    let mut desktop = PathBuf::from(&profile).join("Desktop");
    if !desktop.is_dir() {
        let alt = PathBuf::from(&profile).join("OneDrive").join("Desktop");
        if alt.is_dir() {
            desktop = alt;
        }
    }
    let mut errs = Vec::new();
    if let Err(e) = create_shortcut(&desktop.join("CopyCat.lnk"), exe, dir, "CopyCat 屏幕取字") {
        errs.push(format!("桌面: {e}"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let sm = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("CopyCat.lnk");
        if let Err(e) = create_shortcut(&sm, exe, dir, "CopyCat 屏幕取字") {
            errs.push(format!("开始菜单: {e}"));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("；"))
    }
}

// ---------------------------------------------------------------- 卸载信息

fn dir_size_bytes(p: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            if let Ok(md) = e.metadata() {
                if md.is_dir() {
                    total += dir_size_bytes(&path);
                } else {
                    total += md.len();
                }
            }
        }
    }
    total
}

fn dir_size_kb(p: &Path) -> u64 {
    dir_size_bytes(p) / 1024
}

fn register_uninstall(target: &Path, exe: &Path) -> Result<(), String> {
    // 卸载脚本（放在安装目录里）
    let ps = r#"$ErrorActionPreference='SilentlyContinue'
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
Get-Process CopyCat | Where-Object { $_.Path -and $_.Path.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force
Start-Sleep -Milliseconds 600
Remove-Item (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\CopyCat.lnk')
Remove-Item (Join-Path $env:USERPROFILE 'Desktop\CopyCat.lnk')
Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'CopyCat' -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CopyCat' -Recurse
Remove-Item $dir -Recurse -Force
$cfgDir = Join-Path $env:APPDATA 'CopyCat'
if (Test-Path $cfgDir) {
  Add-Type -AssemblyName System.Windows.Forms
  $ans = [System.Windows.Forms.MessageBox]::Show("是否同时删除配置、历史记录和导出文件？`n`n$cfgDir","卸载 CopyCat",[System.Windows.Forms.MessageBoxButtons]::YesNo,[System.Windows.Forms.MessageBoxIcon]::Question)
  if ($ans -eq [System.Windows.Forms.DialogResult]::Yes) { Remove-Item $cfgDir -Recurse -Force }
}
"#;
    let unins = target.join("unins.ps1");
    fs::write(&unins, ps).map_err(|e| e.to_string())?;

    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CopyCat";
    let icons = format!("\"{}\",0", exe.display());
    let unins_cmd = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"",
        unins.display()
    );
    let size = dir_size_kb(target).to_string();
    let reg = |args: &[&str]| -> Result<(), String> {
        let out = Command::new("reg")
            .args(["add", key])
            .args(args)
            .arg("/f")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    };
    reg(&["/v", "DisplayName", "/t", "REG_SZ", "/d", "CopyCat 屏幕取字"])?;
    reg(&["/v", "DisplayVersion", "/t", "REG_SZ", "/d", VERSION])?;
    reg(&["/v", "Publisher", "/t", "REG_SZ", "/d", "CopyCat"])?;
    reg(&["/v", "InstallLocation", "/t", "REG_SZ", "/d", &target.display().to_string()])?;
    reg(&["/v", "DisplayIcon", "/t", "REG_SZ", "/d", &icons])?;
    reg(&["/v", "UninstallString", "/t", "REG_SZ", "/d", &unins_cmd])?;
    reg(&["/v", "NoModify", "/t", "REG_DWORD", "/d", "1"])?;
    reg(&["/v", "NoRepair", "/t", "REG_DWORD", "/d", "1"])?;
    reg(&["/v", "EstimatedSize", "/t", "REG_DWORD", "/d", &size])?;
    Ok(())
}
