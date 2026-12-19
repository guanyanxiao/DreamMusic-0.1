//! 无边框窗口的缩放热区。
//!
//! `decorations(false)` 之后系统不画边框，`WM_NCHITTEST` 一律回 `HTCLIENT`，
//! 鼠标压在窗口边缘也拖不动——这就是"窗口拉大拉小没反应"的原因。
//! 给主窗口挂一个子类化过程：四边 6px 判成对应的 `HT*`，交回系统去做真正的缩放。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IsZoomed, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, WM_NCHITTEST,
};

/// 边缘判定宽度（物理像素）。6 和 C# 版一致，太窄不好抓、太宽会吃掉页面点击。
const GRIP: i32 = 6;

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // 最大化时不该再缩放，否则拖边缘会把窗口拽回还原态
    if msg == WM_NCHITTEST && !IsZoomed(hwnd).as_bool() {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_ok() {
            // lParam 低 16 位是 x、高 16 位是 y，都是屏幕坐标的有符号短整型
            let mut pt = POINT {
                x: (lp.0 as i32 & 0xFFFF) as i16 as i32,
                y: ((lp.0 >> 16) as i32 & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let (w, h) = (rc.right, rc.bottom);
            let left = pt.x <= GRIP;
            let right = pt.x >= w - GRIP;
            let top = pt.y <= GRIP;
            let bottom = pt.y >= h - GRIP;
            let hit = if top && left {
                Some(HTTOPLEFT)
            } else if top && right {
                Some(HTTOPRIGHT)
            } else if bottom && left {
                Some(HTBOTTOMLEFT)
            } else if bottom && right {
                Some(HTBOTTOMRIGHT)
            } else if left {
                Some(HTLEFT)
            } else if right {
                Some(HTRIGHT)
            } else if top {
                Some(HTTOP)
            } else if bottom {
                Some(HTBOTTOM)
            } else {
                None
            };
            if let Some(code) = hit {
                return LRESULT(code as isize);
            }
        }
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub fn init(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(wndproc), 0x5253, 0);
    }
}
