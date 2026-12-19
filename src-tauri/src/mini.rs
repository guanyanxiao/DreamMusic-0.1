//! 迷你播放条：和主窗口平级的置顶小窗，只放「封面 + 歌名 + 上一首/播放/下一首」。
//! 鼠标移上去才浮出玻璃底、歌手行、词/展开/关闭和底部进度线（C# 版 `Mini/MiniWindow.cs` 的口径）。
//!
//! C# 那版是分层窗口自绘，为的是不再多起一个 WebView；这里沿用桌面歌词那套——
//! 第二块 Tauri 窗口共用同一个 WebView2 浏览器进程，边际开销比另起一个进程小得多，
//! 换来的好处是排版/配色全在 CSS 里，不必再写一遍 GDI 绘制和命中区。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::json;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const LBL: &str = "mini";
const W: f64 = 420.0;
const H: f64 = 56.0;

static SHOWN: AtomicBool = AtomicBool::new(false);
static POS: LazyLock<Mutex<Option<(i32, i32)>>> = LazyLock::new(|| Mutex::new(None));

fn state_file() -> Option<std::path::PathBuf> {
    let base = std::env::var("APPDATA").ok()?;
    Some(std::path::Path::new(&base).join("DreamMusic").join("mini.json"))
}

pub fn init(app: &AppHandle) {
    let Ok(w) = WebviewWindowBuilder::new(app, LBL, WebviewUrl::App("mini.html".into()))
        .title("梦之音乐 · 迷你条")
        .inner_size(W, H)
        .decorations(false)
        .transparent(true)
        .no_redirection_bitmap(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .initialization_script(crate::bridge::SHIM_JS)
        .build()
    else {
        return;
    };
    crate::backdrop::init(&w);
    crate::backdrop::apply(&w, "glass");
    let _ = w.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    // WS_EX_TOOLWINDOW：不占任务栏、不进 Alt+Tab。刻意不加 NOACTIVATE——
    // WebView2 里的按钮要靠窗口激活才收键盘，鼠标点击倒是两种都行，别为省一点焦点去冒险。
    if let Ok(hwnd) = w.hwnd() {
        unsafe { add_tool_window(hwnd.0 as isize) };
    }
    if let Some((x, y)) = load_pos() {
        *POS.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
        return;
    }
    // 首次给个默认位：右下角，避开任务栏
    if let Ok(Some(m)) = w.current_monitor() {
        let sc = m.scale_factor();
        let area = m.size().to_logical::<f64>(sc);
        let x = area.width - W - 28.0;
        let y = area.height - H - 96.0;
        let _ = w.set_position(tauri::LogicalPosition::new(x.max(0.0), y.max(0.0)));
    }
}

fn load_pos() -> Option<(i32, i32)> {
    let txt = std::fs::read_to_string(state_file()?).ok()?;
    let v: serde_json::Value = serde_json::from_str(&txt).ok()?;
    Some((v.get("x")?.as_i64()? as i32, v.get("y")?.as_i64()? as i32))
}

/// 原生拖动是阻塞的，拖完才回来，正好在这里读一次坐标落盘
pub fn remember(w: &WebviewWindow) {
    let Ok(p) = w.outer_position() else { return };
    *POS.lock().unwrap_or_else(|e| e.into_inner()) = Some((p.x, p.y));
    if let Some(f) = state_file() {
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(f, json!({ "x": p.x, "y": p.y }).to_string());
    }
}

/// 开 / 关迷你条。开的时候顺手把主窗口收起来，关的时候不弹主窗口（走托盘或双击还原）。
pub fn set(app: &AppHandle, on: bool) {
    let Some(w) = app.get_webview_window(LBL) else { return };
    if on {
        if let Some(main) = app.get_webview_window("main") {
            let _ = main.hide();
        }
        if let Ok(hwnd) = w.hwnd() {
            // tao 建窗时会重写扩展样式，建窗阶段加的会被冲掉，显示前再补一次
            unsafe { add_tool_window(hwnd.0 as isize) };
        }
        let _ = w.show();
    } else {
        let _ = w.hide();
    }
    SHOWN.store(on, Ordering::Relaxed);
}

/// 迷你条上的按钮是「切换」语义：主窗口没开就开，开着就收
pub fn toggle(app: &AppHandle) {
    if SHOWN.load(Ordering::Relaxed) {
        restore(app);
    } else {
        set(app, true);
    }
}

/// 迷你条上的「展开」/双击：回到主窗口
pub fn restore(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(LBL) {
        let _ = w.hide();
    }
    SHOWN.store(false, Ordering::Relaxed);
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.show();
        let _ = main.unminimize();
        let _ = main.set_focus();
    }
}

/// 迷你条上的 ×：只收窗口，播放继续，主窗口也不弹出来
pub fn hide(w: &WebviewWindow) {
    let _ = w.hide();
    SHOWN.store(false, Ordering::Relaxed);
}

#[tauri::command]
pub fn mini_state() -> serde_json::Value {
    match crate::audio::snapshot() {
        Some((title, artist, playing, pos, dur)) => json!({
            "title": title, "artist": artist, "playing": playing,
            "pos": pos, "dur": dur,
        }),
        None => json!({ "title": "", "artist": "", "playing": false, "pos": 0, "dur": 0 }),
    }
}

/// 封面单独拉：96px 缩略图只在这首歌换掉时取一次，别跟着 400ms 的轮询一起推
#[tauri::command]
pub fn mini_cover() -> String {
    crate::audio::current_path()
        .map(|p| crate::library::cover_for(&p, 96))
        .unwrap_or_default()
}

const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: isize = 0x0000_0080;

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
}

unsafe fn add_tool_window(hwnd: isize) {
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW);
}
