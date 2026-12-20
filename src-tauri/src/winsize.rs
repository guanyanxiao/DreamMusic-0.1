//! 无边框窗口的缩放热区。
//!
//! `decorations(false)` 之后系统不画边框，`WM_NCHITTEST` 一律回 `HTCLIENT`，
//! 鼠标压在窗口边缘也拖不动——这就是"窗口拉大拉小没反应"的原因。
//! 给主窗口挂一个子类化过程：四边 6px 判成对应的 `HT*`，交回系统去做真正的缩放。
//!
//! 顶边是例外：Tauri 2.14 会铺一层 `TAURI_DRAG_RESIZE_BORDERS` 子窗盖住客户区顶条，
//! 这层子窗要父窗带 `WS_SIZEBOX` 才肯报 `HTTOP`，而 tao 建无边框窗口时正好把
//! `WS_SIZEBOX` 摘掉，于是它既不缩放又把鼠标吃掉——顶边永远拖不动。见 `border_proc`。

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClientRect, GetParent, IsZoomed, PostMessageW, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, WM_NCHITTEST, WM_NCLBUTTONDOWN,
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

/// Tauri 铺的顶条子窗：命中照旧回 `HTTOP`，按下时转成父窗的 `WM_NCLBUTTONDOWN`，
/// 让系统按父窗进缩放循环（父窗左右边已经实测能拖，说明不带 WS_SIZEBOX 也进得去）。
unsafe extern "system" fn border_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // 最大化时不能再起缩放：否则一拖顶条就把窗口拽回还原态（和主窗 wndproc 同一个判断）
    let zoomed = GetParent(hwnd).map(|p| IsZoomed(p).as_bool()).unwrap_or(true);
    match msg {
        WM_NCHITTEST if !zoomed => return LRESULT(HTTOP as isize),
        WM_NCLBUTTONDOWN if !zoomed => {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = PostMessageW(Some(parent), WM_NCLBUTTONDOWN, wp, lp);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub fn init(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(wndproc), 0x5253, 0);
        if let Ok(border) = FindWindowExW(
            Some(hwnd),
            None,
            w!("TAURI_DRAG_RESIZE_BORDERS"),
            None,
        ) {
            let _ = SetWindowSubclass(border, Some(border_proc), 0x5254, 0);
        }
    }
}
