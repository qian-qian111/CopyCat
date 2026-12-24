//! 开机自启：写入当前用户的 Run 注册表项（HKCU，不需要管理员权限）。
//!
//! HKCU\Software\Microsoft\Windows\CurrentVersion\Run  值名 "CopyCat"

use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteKeyValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "CopyCat";

use crate::core::winutil::wide;

/// 按开关写入/删除开机自启项；成功返回 Ok。
pub fn apply(enabled: bool) -> Result<(), String> {
    let key_w = wide(RUN_KEY);
    let name_w = wide(VALUE_NAME);
    unsafe {
        if enabled {
            let mut hkey = HKEY::default();
            let rc = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            );
            if rc.0 != 0 {
                return Err(format!("打开注册表失败（错误码 {}）", rc.0));
            }
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let quoted = format!("\"{exe}\"");
            let val_w: Vec<u16> = quoted.encode_utf16().collect();
            let bytes = std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2);
            let rc = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_SZ, Some(bytes));
            let _ = RegCloseKey(hkey);
            if rc.0 != 0 {
                return Err(format!("写入开机自启失败（错误码 {}）", rc.0));
            }
            Ok(())
        } else {
            let rc = RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                PCWSTR(name_w.as_ptr()),
            );
            // 2 = ERROR_FILE_NOT_FOUND：本来就没有，也算成功
            if rc.0 != 0 && rc.0 != 2 {
                return Err(format!("删除开机自启失败（错误码 {}）", rc.0));
            }
            Ok(())
        }
    }
}
