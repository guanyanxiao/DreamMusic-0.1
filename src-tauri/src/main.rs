#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 梦之音乐 Rust 宿主入口。
//!
//! 界面完全沿用原 `wwwroot`（一字未改），本层只负责：开窗、把前端的
//! `{cmd}` 消息转给 `commands`，把后端 `{type}` 消息回灌给前端。

mod audio;
mod audiodec;
mod audiodec_stream;
mod backdrop;
mod bridge;
mod commands;
mod desklyric;
mod eq;
mod fonts;
mod library;
mod limiter;
mod lyric;
mod mini;
mod playfx;
mod prefs;
mod preset;
mod resample;
mod session;
mod spectrum;
mod stats;
mod sysmedia;
mod thumbar;
mod tray;
mod winassoc;
mod winsize;

use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

static MAIN_LITE: AtomicBool = AtomicBool::new(false);
static MAIN_LITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 主窗口最小化/隐藏时通知前端切到省电档，恢复时摘掉（同状态不重复发）。
/// 加锁保证「改状态 + 发通知」的先后顺序，多线程同时切不会把旧通知发在后面。
pub fn set_main_perf(win: &tauri::WebviewWindow, lite: bool) {
    let _guard = MAIN_LITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if MAIN_LITE.swap(lite, Ordering::AcqRel) == lite {
        return;
    }
    let _ = win.emit("dm://msg", serde_json::json!({ "type": "perf", "on": lite }));
}

/// 窗口尺寸/焦点变化后按实际可见性校一次省电档（任务栏最小化/还原不会走 hide/show）。
fn sync_main_perf(win: &tauri::WebviewWindow) {
    let lite = !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false);
    set_main_perf(win, lite);
}

fn main() {
    // 必须赶在 SMTC 创建前绑定进程 AUMID 与显示名（媒体卡片标题来源）。
    winassoc::set_aumid();
    library::boot();
    // 曲库缓存和续播预览赶在开窗/页面脚本之前准备好，首屏直接贴歌手封面
    library::warm_cache();
    let mut init_script = bridge::SHIM_JS.to_string();
    if let Some(preview) = library::boot_preview() {
        init_script.push_str("\nwindow.__DMBoot = ");
        init_script.push_str(&preview.to_string());
        init_script.push_str(";\n");
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            bridge::bridge_msg,
            desklyric::lyric_style,
            desklyric::lyric_style_get,
            desklyric::lyric_settings_close,
            mini::mini_state,
            mini::mini_cover,
            mini::mini_fit
        ])
        .setup(move |app| {
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("梦之音乐")
                .inner_size(1180.0, 760.0)
                .min_inner_size(880.0, 560.0)
                .decorations(false)
                .transparent(true)
                // 关键：建窗就带 WS_EX_NOREDIRECTIONBITMAP。窗口没有重定向表面，
                // DWM 就没地方画边框/标题栏（那条激活后冒出来的蓝条就是它画的），
                // 网页 alpha=0 的像素直接透出桌面，也不会被玻璃层压暗。
                .no_redirection_bitmap(true)
                // 先建不可见窗口：样式修正必须赶在 DWM 第一次合成之前，
                // 否则它会按"带标题栏的玻璃窗"先合成一帧，蓝条和压暗就留在缓存里。
                .visible(false)
                .initialization_script(init_script)
                .build()?;
            backdrop::init(&win);
            backdrop::apply(&win, "glass");
            // 默认 1180x760 是逻辑像素，150% 缩放下就是 1770x1140 物理像素，
            // 比 1080p 屏幕还高——窗口会被顶出屏幕，标题栏连同三键一起看不见。
            // 所以开窗前按显示器可见区域收一次，再居中。
            if let Ok(Some(m)) = win.current_monitor() {
                let sc = m.scale_factor();
                let area = m.size().to_logical::<f64>(sc);
                let w = 1180.0f64.min((area.width - 40.0).max(880.0));
                let h = 760.0f64.min((area.height - 70.0).max(560.0));
                if w < 1180.0 || h < 760.0 {
                    let _ = win.set_size(tauri::LogicalSize::new(w, h));
                }
                let _ = win.center();
            }
            win.show()?;
            // 托盘：关窗收进来之后，用户从这里回去、或是直接放/暂停、退出
            tray::init(win.app_handle())?;
            // 点 × 要不要真退，看偏好；不要真退就藏起来，进程和播放都留着
            let w = win.clone();
            win.on_window_event(move |event| match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if crate::prefs::get().close_to_tray {
                        api.prevent_close();
                        let _ = w.hide();
                        set_main_perf(&w, true);
                    }
                }
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Focused(_) => {
                    sync_main_perf(&w);
                }
                _ => {}
            });
            // 系统媒体会话：让 Windows 的媒体键、媒体卡片、锁屏认得这个播放器
            if let Ok(hwnd) = win.hwnd() {
                sysmedia::init(win.app_handle(), hwnd.0 as isize);
                // 无边框窗口的边缘缩放热区（不做这个窗口拉不动）
                winsize::init(hwnd);
                // 任务栏缩略图上的三个按钮（上一首 / 播放·暂停 / 下一首）
                thumbar::init(win.app_handle(), hwnd);
            }
            // 桌面歌词：第二块置顶透明窗口，先建好藏着，按钮/托盘再叫它出来
            desklyric::init(&win.app_handle().clone());
            mini::init(&win.app_handle().clone());
            // 安装版首次运行静默补登记文件关联（开发目录 target\ 下不写注册表）
            winassoc::maybe_auto_register();
            // 上次扫过的目录接回来（读标签在后台线程，不挡开窗）
            library::startup(&win);
            // 进度回灌（250ms 一次），顺带处理一首放完换下一首
            audio::start_ticker(win.clone());
            // 播放页频谱：宿主做 FFT，30fps 推 64 段对数频段（窗口藏起来就停）
            spectrum::start(win.clone());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("主窗口启动失败")
        .run(|_app, event| {
            // 退之前把账本和续播位置落一次盘（平时是 15s / 3s 一次，最多丢十几秒）
            if let tauri::RunEvent::Exit = event {
                crate::stats::save();
                if let Some(p) = crate::audio::current_pos() {
                    crate::session::save(&p.0, p.1);
                }
            }
        });
}
