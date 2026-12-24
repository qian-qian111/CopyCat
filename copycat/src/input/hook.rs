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

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, WH_MOUSE_LL,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

const VK_RBUTTON: i32 = 0x02;
const VK_MENU: i32 = 0x12;
const VK_LMENU: i32 = 0xA2;
const VK_RMENU: i32 = 0xA3;
const VK_ESCAPE: i32 = 0x1B;

pub static THRESHOLD: AtomicI32 = AtomicI32::new(8);
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// 拖动结束松开右键时是否吞掉 WM_RBUTTONUP 以阻止弹出右键菜单
pub static SUPPRESS_MENU: AtomicBool = AtomicBool::new(true);

/// 钩子是否收到过事件且当前仍存活
pub static HOOK_LIVE: AtomicBool = AtomicBool::new(false);
/// 钩子累计收到的事件数（用于检测 Windows 超时静默摘钩子）
static HOOK_EVENTS: AtomicU64 = AtomicU64::new(0);
/// 正在 Alt+右键拖动（仅进入 STATE=2 后置 true；用于 hook_proc 吞掉本次松开右键的菜单）
static DRAG_ACTIVE_FOR_HOOK: AtomicBool = AtomicBool::new(false);

/// 钩子失活检测状态（仅工作线程访问）
static LAST_RAW_SEEN: AtomicI32 = AtomicI32::new(0);
static LAST_HOOK_SEEN: AtomicU64 = AtomicU64::new(0);
static STALE_RAW_STREAK: AtomicU32 = AtomicU32::new(0);

// ---- 钩子回调写入的原始状态（回调里只碰这几个原子变量）----
/// 右键是否按下
static HOOK_R: AtomicBool = AtomicBool::new(false);
/// Alt 是否按下（钩子里用 lParam 判断不了 Alt，只能靠 GetAsyncKeyState，
/// 但为了不卡，改成由工作线程每 15ms 更新一次，钩子只读这个值）
/// 鼠标移动计数，工作线程靠它判断有没有新事件
/// 右键按下的坐标
static HOOK_X: AtomicI32 = AtomicI32::new(0);
static HOOK_Y: AtomicI32 = AtomicI32::new(0);
/// 右键抬起标记
/// 右键按下标记

// ---- 状态机 ----
static STATE: AtomicU32 = AtomicU32::new(0); // 0=空闲 1=按下 2=拖动中
static SX: AtomicI32 = AtomicI32::new(0);
static SY: AtomicI32 = AtomicI32::new(0);
static RES_X: AtomicI32 = AtomicI32::new(0);
static RES_Y: AtomicI32 = AtomicI32::new(0);
static RES_W: AtomicI32 = AtomicI32::new(0);
static RES_H: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);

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
// 低级钩子
// ---------------------------------------------------------------------------
//
// ！！绝对不能在这个函数里做以下任何事 ！！
//   - 写文件 / 写日志（上一版就是这样把鼠标搞卡死的）
//   - 调用 GetAsyncKeyState / GetCursorPos 等系统 API
//   - 任何可能阻塞的操作
//
// 只能读写原子变量，必须微秒级返回。
//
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
        }
        WM_RBUTTONUP => {
            HOOK_R.store(false, Ordering::Relaxed);
            if SUPPRESS_MENU.load(Ordering::Relaxed)
                && DRAG_ACTIVE_FOR_HOOK.swap(false, Ordering::Relaxed)
            {
                return LRESULT(1);
            }
        }
        WM_MOUSEMOVE => {}
        _ => {}
    }

    CallNextHookEx(None, code, wparam, lparam)
}

static mut HOOK: isize = 0;

pub fn install_hook() -> bool {
    unsafe {
        match SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) {
            Ok(h) => {
                HOOK = h.0 as isize;
                true
            }
            Err(_) => false,
        }
    }
}

pub fn uninstall_hook() {
    unsafe {
        if HOOK != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(HOOK as *mut _));
            HOOK = 0;
        }
    }
}

// ---------------------------------------------------------------------------
// 状态机（工作线程每 ~10ms 调一次）
// ---------------------------------------------------------------------------

pub fn tick() {
    // 更新 Alt 缓存（钩子回调里读不了，由这里每 tick 更新）
    let alt = alt_down_now();

    if !ENABLED.load(Ordering::Relaxed) {
        if STATE.load(Ordering::Relaxed) != 0 {
            cancel();
        }
        return;
    }

    let st = STATE.load(Ordering::Relaxed);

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
            HOOK_R.store(false, Ordering::Relaxed);
            DRAG_ACTIVE_FOR_HOOK.store(false, Ordering::Relaxed);
        }
    }

    // 按键状态：钩子优先，Raw Input 次之，轮询兜底
    let hook_alive = HOOK_LIVE.load(Ordering::Relaxed);
    let raw_alive = crate::input::rawinput::READY.load(Ordering::Relaxed) && raw_events > 0;

    let (r, a) = if hook_alive {
        (HOOK_R.load(Ordering::Relaxed), alt)
    } else if raw_alive {
        (crate::input::rawinput::right_down(), crate::input::rawinput::alt_down())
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
                DRAG_ACTIVE_FOR_HOOK.store(hook_alive, Ordering::Relaxed);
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
                DRAG_ACTIVE_FOR_HOOK.store(false, Ordering::Relaxed);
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
    DRAG_ACTIVE_FOR_HOOK.store(false, Ordering::Relaxed);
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


