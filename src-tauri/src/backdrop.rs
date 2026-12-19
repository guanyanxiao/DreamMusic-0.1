//! 系统级透明：把客户区交给 DWM 合成，网页里的透明背景才能真正透出桌面。
//!
//! WebView2 是独立子窗口，窗口级 opacity 管不到它，只能走 DWM 的系统背景层
//! （对应 C# 的 `ShellWindow.SetBackdrop`）：
//! - `glass`：客户区彻底透出桌面 —— 不糊、不染色
//! - `mica` ：Win11 22H2 起的系统云母材质
//! - `none` ：撤掉玻璃，客户区还原成实心
//!
//! 三个坑（都实测过，缺一个就是"半透明"、"纯黑"或者"顶上多一条蓝条"）：
//! 1. 窗口必须没有 WS_CAPTION。tao 的 `decorations(false)` 只把边框藏起来，
//!    样式位仍然带着 WS_CAPTION；带标题栏样式的窗口一旦 extend frame，Win11 会把
//!    整个客户区当玻璃边框来画 —— 一是糊成亚克力，二是顶上画出一条系统标题栏。
//!    C# 版是 FormBorderStyle.None 的无标题窗口，同样的 DWM 代码在那边原样透出。
//! 2. tao 每次窗口状态变化（最小化/还原/最大化）都会用自己缓存的样式位重写
//!    `GWL_STYLE`，WS_CAPTION 又回来了。所以要挂子类过程，状态一变就把 CAPTION 再摘掉。
//! 3. `glass` 不是"什么都不做"。只 extend frame 不挂玻璃，DWM 会把客户区填成纯黑；
//!    必须 `DwmEnableBlurBehindWindow` + 空区域，这才是"标记成玻璃、但不要模糊"。

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::WebviewWindow;

#[repr(C)]
struct Margins {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

#[repr(C)]
struct BlurBehind {
    flags: i32,
    enable: i32,
    region: isize,
    transition_on_maximized: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmEnableBlurBehindWindow(hwnd: isize, bb: *const BlurBehind) -> i32;
    fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
    fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const i32, size: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRectRgn(l: i32, t: i32, r: i32, b: i32) -> isize;
    fn DeleteObject(obj: isize) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
}

#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(hwnd: isize, proc_: usize, id: usize, data: usize) -> i32;
    fn DefSubclassProc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
}

const DWM_BB_ENABLE: i32 = 0x1;
const DWM_BB_BLURREGION: i32 = 0x2;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
const DWMSBT_NONE: i32 = 1;
const DWMSBT_MAINWINDOW: i32 = 2;

const GWL_STYLE: i32 = -16;
const WS_CAPTION: isize = 0x00C0_0000;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_FRAMECHANGED: u32 = 0x0020;

const WM_SIZE: u32 = 0x0005;
const WM_WINDOWPOSCHANGED: u32 = 0x0047;

static FIXING: AtomicBool = AtomicBool::new(false);

/// 摘掉标题栏样式位，窗口才不会被 DWM 当成玻璃边框糊成亚克力、并画出系统标题栏。
fn drop_caption(hwnd: isize) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if style & WS_CAPTION == 0 {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !WS_CAPTION);
        SetWindowPos(
            hwnd,
            0,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

unsafe extern "system" fn wnd_subclass(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
    let r = DefSubclassProc(hwnd, msg, wp, lp);
    if msg == WM_WINDOWPOSCHANGED || msg == WM_SIZE {
        if !FIXING.swap(true, Ordering::SeqCst) {
            drop_caption(hwnd);
            FIXING.store(false, Ordering::SeqCst);
        }
    }
    r
}

fn full_margins() -> Margins {
    Margins {
        left: -1,
        right: -1,
        top: -1,
        bottom: -1,
    }
}

fn glass(hwnd: isize) {
    let full = full_margins();
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &full);
        DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE, 4);

        // 空区域 = 玻璃里没有任何模糊块：客户区原样透出桌面，不糊不染色
        let region = CreateRectRgn(0, 0, -1, -1);
        let bb = BlurBehind {
            flags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            enable: 1,
            region,
            transition_on_maximized: 0,
        };
        DwmEnableBlurBehindWindow(hwnd, &bb);
        DeleteObject(region);

        // C# 那边挂完玻璃会再 extend 一次，顺序照抄
        DwmExtendFrameIntoClientArea(hwnd, &full);
    }
}

/// 开窗后立刻做样式修正，并挂上子类过程盯着后续状态变化。
pub fn init(win: &WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        let h = hwnd.0 as isize;
        drop_caption(h);
        unsafe {
            SetWindowSubclass(h, wnd_subclass as usize, 0x444D, 0);
        }
    }
}

pub fn apply(win: &WebviewWindow, mode: &str) {
    let Ok(hwnd) = win.hwnd() else {
        return;
    };
    let hwnd = hwnd.0 as isize;

    let dark = 1;
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark, 4);
    }

    if mode == "none" {
        let zero = Margins {
            left: 0,
            right: 0,
            top: 0,
            bottom: 0,
        };
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &zero);
            DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE, 4);
        }
        return;
    }

    if mode == "mica" {
        let full = full_margins();
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &full);
            DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW, 4);
        }
        return;
    }

    glass(hwnd);
}
