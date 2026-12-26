//! 通过 Raw Input API 读取鼠标/键盘状态。
//!
//! ## 为什么必须用它
//!
//! 之前用 `GetAsyncKeyState` 轮询，在浏览器、Steam 里都正常，
//! 但在 **UU 加速器**窗口上完全失效。
//!
//! 原因是 UU 这类游戏加速器会安装自己的 `WH_MOUSE_LL` 低级钩子，
//! 而**一旦有低级钩子在链上，`GetAsyncKeyState` 就可能读不到更新**
//! （已用最小复现程序验证：装钩子后 `GetAsyncKeyState` 返回 0）。
//!
//! Raw Input 走的是设备驱动 → WM_INPUT 的独立通道：
//! - **不经过任何钩子链**，别的软件吞不掉
//! - 配合 `RIDEV_INPUTSINK` 可以在**没有焦点**时也收到（后台常驻必需）
//! - 是消息驱动，不是钩子，**不会阻塞或拖慢输入**

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};

const VK_MENU: u16 = 0x12;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;

// RAWMOUSE.usButtonFlags
const RI_MOUSE_RIGHT_BUTTON_DOWN: u16 = 0x0004;
const RI_MOUSE_RIGHT_BUTTON_UP: u16 = 0x0008;
const RI_MOUSE_WHEEL: u16 = 0x0400;
const RI_MOUSE_HWHEEL: u16 = 0x0800;
// RAWKEYBOARD.Flags
const RI_KEY_BREAK: u16 = 0x01;

/// 右键当前是否按下
pub static RIGHT_DOWN: AtomicBool = AtomicBool::new(false);
/// Alt 当前是否按下
pub static ALT_DOWN: AtomicBool = AtomicBool::new(false);
/// 是否成功注册了 raw input
pub static READY: AtomicBool = AtomicBool::new(false);
/// 累计收到的事件数（用于判断是否真的在工作）
pub static EVENT_COUNT: AtomicI32 = AtomicI32::new(0);

/// 注册 Raw Input 设备。hwnd 必须是一个已存在的窗口（不需要可见）。
pub fn register(hwnd: HWND) -> bool {
    unsafe {
        let devices = [
            // 鼠标
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
            // 键盘（用来读 Alt 状态）
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x06,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
        ];
        let ok = RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .is_ok();
        ALT_DOWN.store(false, Ordering::Relaxed);
        RIGHT_DOWN.store(false, Ordering::Relaxed);
        READY.store(ok, Ordering::Relaxed);
        ok
    }
}

/// 在 wndproc 的 WM_INPUT 里调用，解析出按键状态。
/// 返回 true 表示这次输入改变了我们关心的状态。
pub fn handle(lparam: LPARAM) -> bool {
    unsafe {
        let hri = HRAWINPUT(lparam.0 as *mut _);
        let hdr_sz = std::mem::size_of::<RAWINPUTHEADER>() as u32;

        // 快路径：常见鼠标/键盘 RAWINPUT 均 <= 64 字节，使用栈缓冲避免 1000Hz 鼠标下每秒千次堆分配
        let mut stack_buf = [0u64; 16]; // 128 字节，8 字节对齐
        let mut size: u32 = std::mem::size_of_val(&stack_buf) as u32;
        let mut heap_buf: Vec<u8>;
        let ptr: *const u8;

        let got = GetRawInputData(
            hri,
            RID_INPUT,
            Some(stack_buf.as_mut_ptr() as *mut _),
            &mut size,
            hdr_sz,
        );
        if got != u32::MAX {
            ptr = stack_buf.as_ptr() as *const u8;
        } else {
            // 缓冲区不足时再探测真实大小并回退堆分配
            let mut needed: u32 = 0;
            let probe = GetRawInputData(hri, RID_INPUT, None, &mut needed, hdr_sz);
            if probe == u32::MAX || needed == 0 || needed > 4096 {
                return false;
            }
            heap_buf = vec![0u8; needed as usize];
            let got2 = GetRawInputData(
                hri,
                RID_INPUT,
                Some(heap_buf.as_mut_ptr() as *mut _),
                &mut needed,
                hdr_sz,
            );
            if got2 == u32::MAX {
                return false;
            }
            ptr = heap_buf.as_ptr();
        }

        let raw = &*(ptr as *const RAWINPUT);
        EVENT_COUNT.fetch_add(1, Ordering::Relaxed);
        let mut changed = false;

        match raw.header.dwType {
            t if t == RIM_TYPEMOUSE.0 => {
                let m = &raw.data.mouse;
                let flags = m.Anonymous.Anonymous.usButtonFlags;
                if flags & RI_MOUSE_RIGHT_BUTTON_DOWN != 0 {
                    RIGHT_DOWN.store(true, Ordering::Relaxed);
                    changed = true;
                }
                if flags & RI_MOUSE_RIGHT_BUTTON_UP != 0 {
                    RIGHT_DOWN.store(false, Ordering::Relaxed);
                    changed = true;
                }
                if flags & (RI_MOUSE_WHEEL | RI_MOUSE_HWHEEL) != 0 {
                    crate::input::hook::bump_wheel_seq();
                }
            }
            t if t == RIM_TYPEKEYBOARD.0 => {
                let k = &raw.data.keyboard;
                let vk = k.VKey;
                let is_alt = vk == VK_MENU || vk == VK_LMENU || vk == VK_RMENU;
                if is_alt {
                    let up = k.Flags & RI_KEY_BREAK != 0;
                    ALT_DOWN.store(!up, Ordering::Relaxed);
                    changed = true;
                }
            }
            _ => {}
        }

        changed
    }
}

pub fn right_down() -> bool {
    RIGHT_DOWN.load(Ordering::Relaxed)
}

pub fn clear_alt() {
    ALT_DOWN.store(false, Ordering::Relaxed);
}


pub fn alt_down() -> bool {
    ALT_DOWN.load(Ordering::Relaxed)
}

