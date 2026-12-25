//! 全局热键注册（RegisterHotKey）。
//!
//! 不用低级钩子——火绒等安全软件会拦，浏览器手势也会抢右键。
//! 热键走系统注册，稳定、无冲突、不打扰任何其他软件。

use windows::Win32::Foundation::{HWND, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

/// 热键 ID
pub const HK_PICK: i32 = 1;
pub const HK_TOGGLE: i32 = 2;
pub const HK_TRANSLATE: i32 = 3;

pub const WM_HK: u32 = WM_HOTKEY;

/// 解析 "Alt+Q" / "Ctrl+Shift+X" / "Alt+`" 这类描述
pub fn parse_public(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    parse(spec)
}

fn parse(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut vk: Option<u32> = None;
    for part in spec.split('+').map(|s| s.trim()) {
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            other => {
                vk = Some(vk_of(other)?);
            }
        }
    }
    Some((mods, vk?))
}

fn vk_of(s: &str) -> Option<u32> {
    let up = s.to_ascii_uppercase();
    // 单个字母 / 数字
    if up.len() == 1 {
        let c = up.chars().next()?;
        if c.is_ascii_alphanumeric() {
            return Some(c as u32);
        }
    }
    // 常用符号与功能键
    Some(match up.as_str() {
        "`" | "backquote" => 0xC0,
        "-" | "minus" => 0xBD,
        "=" | "equal" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ESC" | "ESCAPE" => 0x1B,
        "ENTER" | "RETURN" => 0x0D,
        "F1" => 0x70,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7A,
        "F12" => 0x7B,
        _ => return None,
    })
}

/// 备用热键列表：主热键被占用时依次尝试
pub const FALLBACK_PICKS: &[&str] = &[
    "Alt+Q",
    "Alt+`",
    "Alt+Shift+Q",
    "Ctrl+Alt+Q",
    "Ctrl+Alt+`",
    "Alt+F9",
    "Ctrl+Shift+F9",
];

/// 尝试注册主热键，失败则依次试备用。返回实际生效的组合。
pub fn register_pick_with_fallback(hwnd: HWND, preferred: &str) -> Option<String> {
    let mut tried: Vec<&str> = Vec::new();
    let mut candidates: Vec<&str> = vec![preferred];
    for f in FALLBACK_PICKS {
        if !candidates.contains(f) {
            candidates.push(f);
        }
    }
    for spec in candidates {
        tried.push(spec);
        if let Some((m, v)) = parse(spec) {
            unsafe {
                if RegisterHotKey(hwnd, HK_PICK, m, v).is_ok() {
                    return Some(spec.to_string());
                }
            }
        }
    }
    None
}

pub fn unregister(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HK_PICK);
        let _ = UnregisterHotKey(hwnd, HK_TOGGLE);
        let _ = UnregisterHotKey(hwnd, HK_TRANSLATE);
    }
}

/// 从 WM_HOTKEY 的 wParam 里取热键 ID（注意：Win32 中 wParam 是注册 ID，lParam 才是修饰键与虚拟键码）。
pub fn hotkey_id(wparam: WPARAM) -> i32 {
    wparam.0 as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_id_reads_wparam_id_not_modifiers() {
        assert_eq!(hotkey_id(WPARAM(HK_PICK as usize)), HK_PICK);
        assert_eq!(hotkey_id(WPARAM(HK_TOGGLE as usize)), HK_TOGGLE);
        assert_eq!(hotkey_id(WPARAM(HK_TRANSLATE as usize)), HK_TRANSLATE);
    }

    #[test]
    fn parse_handles_alt_t_and_alt_shift_q() {
        let (m, vk) = parse_public("Alt+T").unwrap();
        assert!(m.contains(MOD_ALT) && m.contains(MOD_NOREPEAT));
        assert_eq!(vk, b'T' as u32);
        let (m2, vk2) = parse_public("Alt+Shift+Q").unwrap();
        assert!(m2.contains(MOD_ALT) && m2.contains(MOD_SHIFT) && m2.contains(MOD_NOREPEAT));
        assert_eq!(vk2, b'Q' as u32);
    }
}
