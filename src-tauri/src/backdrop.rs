//! 系统级透明：把客户区交给 DWM 合成，网页里的透明背景才能真正透出桌面。
//!
//! WebView2 是独立子窗口，窗口级 opacity 管不到它，只能走 DWM 的系统背景层
//! （对应 C# 的 `ShellWindow.SetBackdrop`）：
//! - `glass`：扩展玻璃 + 空模糊区域 —— 客户区彻底透出桌面，不糊不染色
//! - `mica` ：Win11 22H2 起的系统云母材质
//! - `none` ：撤掉玻璃，客户区还原成实心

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
    fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
    fn DwmEnableBlurBehindWindow(hwnd: isize, bb: *const BlurBehind) -> i32;
    fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const i32, size: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRectRgn(l: i32, t: i32, r: i32, b: i32) -> isize;
    fn DeleteObject(obj: isize) -> i32;
}

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
const DWMSBT_NONE: i32 = 1;
const DWMSBT_MAINWINDOW: i32 = 2;
const DWM_BB_ENABLE: i32 = 0x1;
const DWM_BB_BLURREGION: i32 = 0x2;

pub fn apply(win: &WebviewWindow, mode: &str) {
    let Ok(hwnd) = win.hwnd() else {
        return;
    };
    let hwnd = hwnd.0 as isize;

    let dark = 1;
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark, 4);

        if mode == "none" {
            let zero = Margins {
                left: 0,
                right: 0,
                top: 0,
                bottom: 0,
            };
            DwmExtendFrameIntoClientArea(hwnd, &zero);
            DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE, 4);
            return;
        }

        // 整个客户区纳入 DWM 合成，背景层才有地方画
        let full = Margins {
            left: -1,
            right: -1,
            top: -1,
            bottom: -1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &full);

        if mode == "mica" {
            DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW, 4);
            return;
        }

        // glass：先撤掉可能残留的云母/亚克力，再标记成空模糊区域的玻璃
        DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE, 4);
        let region = CreateRectRgn(0, 0, -1, -1);
        let bb = BlurBehind {
            flags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            enable: 1,
            region,
            transition_on_maximized: 0,
        };
        DwmEnableBlurBehindWindow(hwnd, &bb);
        DeleteObject(region);
    }
}
