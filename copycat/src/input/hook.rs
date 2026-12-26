//! 全局鼠标检测：**Alt + 右键拖动** = 取字。
//!
//! ## 三路输入源，自动择优
//!
//! 不同软件对输入的拦截方式不同，所以同时准备三条路：
//!
//! 1. **低级钩子 `WH_MOUSE_LL`**（最可靠）
//!    - 能收到所有鼠标事件，包括 UU 加速器这类会吞输入的窗口
//!    - **回调里只写原子变量，绝不调用任何 API、绝不写日志、绝不做 IO**
//!    - 这是上一版卡死鼠标的原因：回调里写文件了
//!
//! 2. **Raw Input**（不被钩子链影响）
//!    - 设备驱动直送，别的软件的钩子吞不掉
//!
//! 3. **`GetAsyncKeyState` 轮询**（最后兜底）
//!    - 只在上面两路都没数据时才用
//!
//! 三路都是只写状态，真正的状态机在独立工作线程里跑。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

const VK_RBUTTON: i32 = 0x02;
const VK_MENU: i32 = 0x12;
const VK_LMENU: i32 = 0xA4;
const VK_RMENU: i32 = 0xA5;
const VK_ESCAPE: i32 = 0x1B;

pub static THRESHOLD: AtomicI32 = AtomicI32::new(8);
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// 拖动结束松开右键时是否成对吞掉 Alt+右键（DOWN 与 UP 必须对称，绝不能只吞 UP）
pub static SUPPRESS_MENU: AtomicBool = AtomicBool::new(true);

/// 钩子是否收到过事件且当前仍存活
pub static HOOK_LIVE: AtomicBool = AtomicBool::new(false);
/// 钩子累计收到的事件数（用于检测 Windows 超时静默摘钩子）
static HOOK_EVENTS: AtomicU64 = AtomicU64::new(0);
/// 滚轮事件序号（供原位翻译覆盖层检测页面滚动并自动隐藏，零 API 开销）
static WHEEL_SEQ: AtomicU64 = AtomicU64::new(0);
const WM_MOUSEWHEEL_MSG: u32 = 0x020A;
const WM_MOUSEHWHEEL_MSG: u32 = 0x020E;

#[inline]
pub fn wheel_seq() -> u64 {
    WHEEL_SEQ.load(Ordering::Relaxed)
}

#[inline]
pub fn bump_wheel_seq() {
    WHEEL_SEQ.fetch_add(1, Ordering::Relaxed);
}
/// 键盘低级钩子同步维护的 Alt 状态（避免钩子回调里调 GetAsyncKeyState）
static HOOK_ALT: AtomicBool = AtomicBool::new(false);
static KBD_HOOK_LIVE: AtomicBool = AtomicBool::new(false);
/// 仅当 WM_RBUTTONDOWN 被我们成对吞掉后置 true；确保 WM_RBUTTONUP 与之 100% 对称吞掉。
/// 旧版在 `CallNextHookEx` 放行了 `WM_RBUTTONDOWN` 后又单独吞掉 `WM_RBUTTONUP`，
/// 会让 Edge/Chromium 认为右键永久处于按下状态而导致鼠标交互失灵！
static SWALLOWED_R_DOWN: AtomicBool = AtomicBool::new(false);

/// 钩子失活检测状态（仅工作线程访问）
static LAST_RAW_SEEN: AtomicI32 = AtomicI32::new(0);
static LAST_HOOK_SEEN: AtomicU64 = AtomicU64::new(0);
static STALE_RAW_STREAK: AtomicU32 = AtomicU32::new(0);
static ALT_RELEASE_STREAK: AtomicU32 = AtomicU32::new(0);

// ---- 钩子回调写入的原始状态（回调里只碰这几个原子变量）----
static HOOK_R: AtomicBool = AtomicBool::new(false);
static HOOK_X: AtomicI32 = AtomicI32::new(0);
static HOOK_Y: AtomicI32 = AtomicI32::new(0);

// ---- 状态机 ----
static STATE: AtomicU32 = AtomicU32::new(0); // 0=空闲 1=按下 2=拖动中
static SX: AtomicI32 = AtomicI32::new(0);
static SY: AtomicI32 = AtomicI32::new(0);
static RES_X: AtomicI32 = AtomicI32::new(0);
static RES_Y: AtomicI32 = AtomicI32::new(0);
static RES_W: AtomicI32 = AtomicI32::new(0);
static RES_H: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);

static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
static KBD_HOOK: AtomicIsize = AtomicIsize::new(0);

#[inline]
pub fn cursor_pos() -> (i32, i32) {
    unsafe {
        let mut p = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&mut p);
        (p.x, p.y)
    }
}

#[inline]
fn async_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16) & 0x8000 != 0 }
}

#[inline]
fn alt_down_now() -> bool {
    async_down(VK_MENU) || async_down(VK_LMENU) || async_down(VK_RMENU)
}

#[inline]
fn is_alt_vk(vk: u32) -> bool {
    vk == VK_MENU as u32 || vk == VK_LMENU as u32 || vk == VK_RMENU as u32
}

/// 纯函数：判断当前 WM_RBUTTONDOWN / WM_RBUTTONUP 是否应被吞掉，保证 DOWN/UP 严格成对。
#[inline]
fn should_swallow_rbutton(
    is_down: bool,
    enabled: bool,
    suppress_menu: bool,
    alt_held: bool,
    swallowed_r_down: &AtomicBool,
) -> bool {
    if is_down {
        if enabled && suppress_menu && alt_held {
            swallowed_r_down.store(true, Ordering::Relaxed);
            true
        } else {
            swallowed_r_down.store(false, Ordering::Relaxed);
            false
        }
    } else {
        swallowed_r_down.swap(false, Ordering::Relaxed)
    }
}

#[inline]
fn norm(sx: i32, sy: i32, cx: i32, cy: i32) -> (i32, i32, i32, i32) {
    (sx.min(cx), sy.min(cy), (sx - cx).abs(), (sy - cy).abs())
}

#[inline]
fn set_result(x: i32, y: i32, w: i32, h: i32) {
    RES_X.store(x, Ordering::Relaxed);
    RES_Y.store(y, Ordering::Relaxed);
    RES_W.store(w, Ordering::Relaxed);
    RES_H.store(h, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// 低级钩子（回调里只读写原子变量，微秒级返回，严禁 IO/日志/阻塞 API）
// ---------------------------------------------------------------------------

unsafe extern "system" fn kbd_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let vk = *(lparam.0 as *const u32); // KBDLLHOOKSTRUCT.vkCode 位于偏移 0
        if is_alt_vk(vk) {
            let msg = wparam.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                KBD_HOOK_LIVE.store(true, Ordering::Relaxed);
                HOOK_ALT.store(true, Ordering::Relaxed);
            } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                KBD_HOOK_LIVE.store(true, Ordering::Relaxed);
                HOOK_ALT.store(false, Ordering::Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    HOOK_EVENTS.fetch_add(1, Ordering::Relaxed);
    HOOK_LIVE.store(true, Ordering::Relaxed);

    let msg = wparam.0 as u32;
    match msg {
        WM_RBUTTONDOWN => {
            if lparam.0 != 0 {
                // MSLLHOOKSTRUCT 布局: POINT pt; DWORD mouseData; DWORD flags; DWORD time;
                let ptr = lparam.0 as *const i32;
                let x = *ptr;
                let y = *ptr.add(1);
                HOOK_X.store(x, Ordering::Relaxed);
                HOOK_Y.store(y, Ordering::Relaxed);
            }
            HOOK_R.store(true, Ordering::Relaxed);
            let alt = if KBD_HOOK_LIVE.load(Ordering::Relaxed) {
                HOOK_ALT.load(Ordering::Relaxed)
            } else {
                crate::input::rawinput::ALT_DOWN.load(Ordering::Relaxed)
            };
            if should_swallow_rbutton(
                true,
                ENABLED.load(Ordering::Relaxed),
                SUPPRESS_MENU.load(Ordering::Relaxed),
                alt,
                &SWALLOWED_R_DOWN,
            ) {
                return LRESULT(1);
            }
        }
        WM_RBUTTONUP => {
            HOOK_R.store(false, Ordering::Relaxed);
            // 仅当对应的 WM_RBUTTONDOWN 确实被我们吞掉时才吞掉 WM_RBUTTONUP，
            // 无论中途是否松开 Alt / 按 Esc / 修改设置，都严格保证 DOWN/UP 成对。
            if should_swallow_rbutton(false, false, false, false, &SWALLOWED_R_DOWN) {
                return LRESULT(1);
            }
        }
        WM_MOUSEWHEEL_MSG | WM_MOUSEHWHEEL_MSG => {
            bump_wheel_seq();
        }
        WM_MOUSEMOVE => {}
        _ => {}
    }

    CallNextHookEx(None, code, wparam, lparam)
}

pub fn install_hook() -> bool {
    unsafe {
        let kbd_ok = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_hook_proc), None, 0) {
            Ok(h) => {
                KBD_HOOK.store(h.0 as isize, Ordering::Relaxed);
                true
            }
            Err(_) => false,
        };
        let mouse_ok = match SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) {
            Ok(h) => {
                MOUSE_HOOK.store(h.0 as isize, Ordering::Relaxed);
                true
            }
            Err(_) => false,
        };
        if !mouse_ok && kbd_ok {
            let kh = KBD_HOOK.swap(0, Ordering::Relaxed);
            if kh != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(kh as *mut _));
            }
        }
        mouse_ok
    }
}

pub fn uninstall_hook() {
    unsafe {
        let mh = MOUSE_HOOK.swap(0, Ordering::Relaxed);
        if mh != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(mh as *mut _));
        }
        let kh = KBD_HOOK.swap(0, Ordering::Relaxed);
        if kh != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(kh as *mut _));
        }
        HOOK_LIVE.store(false, Ordering::Relaxed);
        KBD_HOOK_LIVE.store(false, Ordering::Relaxed);
        HOOK_ALT.store(false, Ordering::Relaxed);
        HOOK_R.store(false, Ordering::Relaxed);
        SWALLOWED_R_DOWN.store(false, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// 状态机（工作线程每 ~10ms 调一次）
// ---------------------------------------------------------------------------

pub fn tick() {
    let alt = alt_down_now();
    let st = STATE.load(Ordering::Relaxed);

    // 防 UAC/安全桌面切窗或设备重连漏掉 key-up 导致 HOOK_ALT 与 rawinput::ALT_DOWN 双双卡死：
    // 连续 3 拍（~30ms）物理 Alt 已松开时一并复位两套状态
    if st == 0 && !alt {
        if ALT_RELEASE_STREAK.fetch_add(1, Ordering::Relaxed) >= 2 {
            HOOK_ALT.store(false, Ordering::Relaxed);
            crate::input::rawinput::clear_alt();
        }
    } else {
        ALT_RELEASE_STREAK.store(0, Ordering::Relaxed);
    }
    let raw_alt = crate::input::rawinput::alt_down();

    if !ENABLED.load(Ordering::Relaxed) {
        if st != 0 {
            cancel();
        }
        return;
    }

    // Esc 取消
    if st != 0 && async_down(VK_ESCAPE) {
        cancel();
        return;
    }

    // 检测低级钩子是否被系统静默摘掉：Raw Input 持续来事件而 HOOK_EVENTS 连续停滞时自动降级
    let raw_events = crate::input::rawinput::EVENT_COUNT.load(Ordering::Relaxed);
    let hook_events = HOOK_EVENTS.load(Ordering::Relaxed);
    let last_raw = LAST_RAW_SEEN.swap(raw_events, Ordering::Relaxed);
    let last_hook = LAST_HOOK_SEEN.load(Ordering::Relaxed);
    if hook_events != last_hook {
        LAST_HOOK_SEEN.store(hook_events, Ordering::Relaxed);
        STALE_RAW_STREAK.store(0, Ordering::Relaxed);
        HOOK_LIVE.store(true, Ordering::Relaxed);
    } else if raw_events != last_raw && HOOK_LIVE.load(Ordering::Relaxed) {
        let streak = STALE_RAW_STREAK.fetch_add(1, Ordering::Relaxed) + 1;
        if streak >= 20 {
            HOOK_LIVE.store(false, Ordering::Relaxed);
            KBD_HOOK_LIVE.store(false, Ordering::Relaxed);
            HOOK_ALT.store(false, Ordering::Relaxed);
            HOOK_R.store(false, Ordering::Relaxed);
            SWALLOWED_R_DOWN.store(false, Ordering::Relaxed);
        }
    }

    // 按键状态：钩子优先，Raw Input 次之，轮询兜底
    let hook_alive = HOOK_LIVE.load(Ordering::Relaxed);
    let raw_alive = crate::input::rawinput::READY.load(Ordering::Relaxed) && raw_events > 0;

    let (r, a) = if hook_alive {
        (HOOK_R.load(Ordering::Relaxed), alt)
    } else if raw_alive {
        (crate::input::rawinput::right_down(), raw_alt)
    } else {
        (async_down(VK_RBUTTON), alt)
    };

    diag_trace(st, r, a);

    match st {
        0 => {
            if r && a {
                let (x, y) = if hook_alive {
                    (HOOK_X.load(Ordering::Relaxed), HOOK_Y.load(Ordering::Relaxed))
                } else {
                    cursor_pos()
                };
                begin(x, y);
            }
        }
        1 => {
            if !r {
                STATE.store(0, Ordering::Relaxed);
                return;
            }
            if !a {
                cancel();
                return;
            }
            let (x, y) = cursor_pos();
            let sx = SX.load(Ordering::Relaxed);
            let sy = SY.load(Ordering::Relaxed);
            let dx = (x - sx) as i64;
            let dy = (y - sy) as i64;
            let th = THRESHOLD.load(Ordering::Relaxed) as i64;
            if dx * dx + dy * dy > th * th {
                STATE.store(2, Ordering::Relaxed);
                let (rx, ry, rw, rh) = norm(sx, sy, x, y);
                set_result(rx, ry, rw, rh);
                PENDING.store(1, Ordering::Relaxed);
            }
        }
        2 => {
            let (x, y) = cursor_pos();
            let (sx, sy) = (SX.load(Ordering::Relaxed), SY.load(Ordering::Relaxed));
            if r {
                let (rx, ry, rw, rh) = norm(sx, sy, x, y);
                set_result(rx, ry, rw, rh);
                PENDING.store(2, Ordering::Relaxed);
            } else {
                STATE.store(0, Ordering::Relaxed);
                let (rx, ry, rw, rh) = norm(sx, sy, x, y);
                set_result(rx, ry, rw, rh);
                PENDING.store(3, Ordering::Relaxed);
            }
        }
        _ => {
            STATE.store(0, Ordering::Relaxed);
        }
    }
}

fn begin(x: i32, y: i32) {
    SX.store(x, Ordering::Relaxed);
    SY.store(y, Ordering::Relaxed);
    STATE.store(1, Ordering::Relaxed);
}

fn cancel() {
    STATE.store(0, Ordering::Relaxed);
    PENDING.store(4, Ordering::Relaxed);
}

// ---- 诊断：只在状态变化时写日志（低频，安全）----
static LAST_R: AtomicBool = AtomicBool::new(false);
static LAST_ALT: AtomicBool = AtomicBool::new(false);

fn diag_trace(st: u32, r: bool, alt: bool) {
    let lr = LAST_R.swap(r, Ordering::Relaxed);
    let la = LAST_ALT.swap(alt, Ordering::Relaxed);
    if lr == r && la == alt {
        return;
    }
    if !r && !alt {
        return;
    }
    let hook_alive = HOOK_LIVE.load(Ordering::Relaxed);
    let raw_events = crate::input::rawinput::EVENT_COUNT.load(Ordering::Relaxed);
    crate::core::log::log(&format!(
        "input r={r} alt={alt} st={st} hook={hook_alive} raw_events={raw_events}"
    ));
}

pub fn take() -> Ev {
    match PENDING.swap(0, Ordering::Relaxed) {
        1 => Ev::Start,
        2 => Ev::Move(
            RES_X.load(Ordering::Relaxed),
            RES_Y.load(Ordering::Relaxed),
            RES_W.load(Ordering::Relaxed),
            RES_H.load(Ordering::Relaxed),
        ),
        3 => Ev::Finish(
            RES_X.load(Ordering::Relaxed),
            RES_Y.load(Ordering::Relaxed),
            RES_W.load(Ordering::Relaxed),
            RES_H.load(Ordering::Relaxed),
        ),
        4 => Ev::Cancel,
        _ => Ev::None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ev {
    None,
    Start,
    Move(i32, i32, i32, i32),
    Finish(i32, i32, i32, i32),
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_vk_excludes_ctrl_keys() {
        assert!(is_alt_vk(0x12)); // VK_MENU
        assert!(is_alt_vk(0xA4)); // VK_LMENU
        assert!(is_alt_vk(0xA5)); // VK_RMENU
        assert!(!is_alt_vk(0xA2)); // VK_LCONTROL
        assert!(!is_alt_vk(0xA3)); // VK_RCONTROL
    }

    #[test]
    fn rbutton_swallow_is_strictly_paired() {
        let s = AtomicBool::new(false);
        // Normal right-click without Alt: neither DOWN nor UP swallowed
        assert!(!should_swallow_rbutton(true, true, true, false, &s));
        assert!(!should_swallow_rbutton(false, true, true, false, &s));

        // Alt+RMB when enabled & suppress_menu: both DOWN and UP swallowed
        assert!(should_swallow_rbutton(true, true, true, true, &s));
        // Even if Alt is released or settings flip mid-drag, matching UP MUST be swallowed
        assert!(should_swallow_rbutton(false, false, false, false, &s));
        // Subsequent UP must NOT be swallowed
        assert!(!should_swallow_rbutton(false, true, true, true, &s));

        // Alt+RMB when suppress_menu=false: neither DOWN nor UP swallowed
        assert!(!should_swallow_rbutton(true, true, false, true, &s));
        assert!(!should_swallow_rbutton(false, true, false, true, &s));
    }
}


