//! 命令分发表。
//!
//! 原 `PlayerBridge.cs` 共 67 条 `case`，这里逐条对着补。本轮接通窗口相关的全部命令
//! （`window` 的 min/mini/max/close、`drag` 原生拖动，以及各自独立的 close/min/max），
//! 其余先留空——空着只是不响应，不会让界面崩，因为前端所有 `postMessage` 都有 `try/catch`。
//!
//! 完整 67 条对照表见 `docs/rust-port-command-map.md`。

use std::sync::Mutex;

use serde_json::Value;
use tauri::{LogicalSize, Manager, PhysicalPosition, PhysicalSize, Position, Size};

/// 紧凑态存下的原位置与原尺寸；`None` 表示当前不是紧凑态。
static MINI: Mutex<Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>> = Mutex::new(None);

const MIN_NORMAL: LogicalSize<f64> = LogicalSize::new(1120.0, 720.0);
const MIN_MINI: LogicalSize<f64> = LogicalSize::new(520.0, 360.0);
const MINI_SIZE: LogicalSize<f64> = LogicalSize::new(780.0, 540.0);

pub fn dispatch(win: &tauri::WebviewWindow, msg: &Value) {
    let Some(cmd) = msg.get("cmd").and_then(Value::as_str) else {
        return;
    };

    match cmd {
        // 标题栏按住拖动：交给系统原生拖动，否则无边框窗口根本拖不动
        "drag" => {
            let _ = win.start_dragging();
        }
        "window" => window_action(
            win,
            msg.get("action").and_then(Value::as_str).unwrap_or_default(),
        ),
        "close" => {
            let _ = win.close();
        }
        "min" => minimize(win),
        "max" => toggle_max(win),
        // 系统背景层：glass/mica/none，外观预设切换时前端会发过来
        "backdrop" => crate::backdrop::apply(win, msg.get("mode").and_then(Value::as_str).unwrap_or("none")),
        // 前端启动第一句：把版本、偏好、统计、曲库回灌
        "ready" => crate::library::ready(win),
        // 歌词来源：面板里的脚本清单、打开目录、改顺序、自定义源回话
        "lyric-src-list" => crate::lyric::src_list(win),
        "lyric-src-open" => crate::lyric::src_open(),
        "lyric-order" => crate::lyric::set_order(win, msg),
        "lyric-custom" => crate::lyric::custom(win, msg),
        // 本机字体族：播放页/外观的字体下拉要这一份
        "fonts" => crate::fonts::push(win),
        // 曲库
        "open-folder" => crate::library::open_folder(win),
        "open-files" => crate::library::open_files(win),
        "rescan" => crate::library::startup(win),
        "select" => crate::library::select(
            win,
            msg.get("value").and_then(Value::as_i64).unwrap_or(-1) as i32,
        ),
        "queue" => {
            let idx: Vec<usize> = msg
                .get("indices")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).map(|n| n as usize).collect())
                .unwrap_or_default();
            crate::library::queue_from_lib(win, &idx);
        }
        // 播放控制
        "toggle" => crate::audio::toggle(win),
        "play" => crate::audio::set_playing(win, true),
        "pause" => crate::audio::set_playing(win, false),
        "next" => crate::library::step(win, 1),
        "prev" => crate::library::step(win, -1),
        "seek" => crate::audio::seek(
            win,
            msg.get("value").and_then(Value::as_u64).unwrap_or(0),
            msg.get("sid").and_then(Value::as_i64),
        ),
        // 歌词：前端点开歌词层、切歌时都会来要一份 LRC 原文
        // 桌面歌词开/关（主窗口那颗按钮、托盘菜单都走这里）
        "desktop-lyric" => {
            crate::desklyric::toggle(win.app_handle());
        }
        "lyric" => {
            let path = msg.get("path").and_then(Value::as_str).unwrap_or_default();
            let path = if path.is_empty() {
                crate::audio::current_path().unwrap_or_default()
            } else {
                path.to_string()
            };
            crate::lyric::push(win, &path);
        }
        // 封面：前端列表/详情/推荐卡按需拉对应尺寸，库里只存 96px 缩略图
        "get-cover" => crate::library::push_cover(
            win,
            msg.get("index").and_then(Value::as_i64).unwrap_or(-1) as i32,
            msg.get("lib").and_then(Value::as_bool).unwrap_or(false),
            msg.get("size").and_then(Value::as_u64).unwrap_or(0) as u32,
        ),
        // 迷你播放条：独立的置顶小窗（C# 的 `mini-bar`），跟主窗口的最小化互不影响
        "mini-bar" => crate::mini::set(
            win.app_handle(),
            msg.get("action").and_then(Value::as_str) != Some("hide"),
        ),
        // 系统偏好与听歌账本
        "prefs" => crate::prefs::set_patch(win, msg.get("patch")),
        // 关于页「声明」：用系统默认程序打开 THIRD-PARTY-NOTICES.txt
        "open-notices" => crate::prefs::open_notices(win),
        "stats" => crate::stats::push(win),
        "volume" => crate::audio::set_volume(
            win,
            msg.get("value").and_then(Value::as_u64).unwrap_or(80).min(100) as u8,
        ),

        // ---------------- 阶段 1：播放模式 / 队列操作 ----------------
        "play-mode" => crate::library::set_mode(
            msg.get("mode").and_then(Value::as_i64).unwrap_or(0),
        ),
        "play-lib" => crate::library::play_lib(
            win,
            msg.get("value").and_then(Value::as_i64).unwrap_or(-1),
        ),
        "queue-sort" => {
            let field = msg.get("field").and_then(Value::as_str).unwrap_or("none");
            let dir = msg.get("dir").and_then(Value::as_i64).unwrap_or(1);
            crate::library::sort_queue(win, field, dir < 0);
        }
        "queue-insert" => {
            if let Some(i) = msg.get("index").and_then(Value::as_u64) {
                crate::library::queue_insert(win, i as usize);
            }
        }

        // ---------------- 阶段 1：文件/链接/会话/系统集成 ----------------
        "reveal-path" => reveal_path(
            msg.get("path").and_then(Value::as_str).unwrap_or_default(),
        ),
        "open-url" => open_url(
            msg.get("url").and_then(Value::as_str).unwrap_or_default(),
        ),
        "session-clear" => {
            crate::session::clear();
            crate::library::toast(win, "已清掉续播记录");
        }
        "win-state" => crate::winassoc::push_state(win),
        "win-assoc" => crate::winassoc::handle(
            win,
            msg.get("action").and_then(Value::as_str).unwrap_or("register"),
        ),
        "win-open-defaults" => crate::winassoc::open_defaults(),

        // ---------------- 阶段 1：A-B / 睡眠 / 查重 / 预设 ----------------
        "ab-loop" => crate::playfx::set_ab(
            win,
            msg.get("action").and_then(Value::as_str).unwrap_or(""),
        ),
        "sleep" => crate::playfx::sleep(win, msg),
        "dupes" => crate::library::find_dupes(win),
        "export-preset" => crate::preset::export(win, msg.get("ls")),
        "import-preset" => crate::preset::import(win),

        // 均衡器与倍速已接入真实音频链；变调 / keep-pitch 仍在后续阶段实现。
        "eq" => crate::playfx::set_eq(win, msg),
        "fx-state" => crate::playfx::push_fx(win),
        "speed" => crate::playfx::set_speed(win, msg),
        "keep-pitch" | "pitch-shift" => {
            crate::library::playback_log(&format!(
                "dsp-pending(cmd={cmd}): 该音效尚未实现，当前版本不生效"
            ));
        }

        _ => {}
    }
}

/// 在资源管理器里定位并选中文件：`explorer.exe /select,"path"`。
fn reveal_path(path: &str) {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return;
    }
    shell_exec("explorer.exe", Some(&format!("/select,\"{path}\"")));
}

/// 用默认浏览器打开 http/https 链接（与 C# 一致，拒绝其他协议）。
fn open_url(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        shell_exec(url, None);
    }
}

/// ShellExecuteW 薄封装：URL 走默认浏览器，explorer 参数走文件定位。
#[cfg(windows)]
fn shell_exec(file: &str, params: Option<&str>) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let to_wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let file_w = to_wide(file);
    let params_w = params.map(to_wide);
    let params_ptr = params_w
        .as_ref()
        .map(|v| v.as_ptr())
        .unwrap_or(std::ptr::null());

    unsafe {
        ShellExecuteW(
            None,
            PCWSTR::null(),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(params_ptr),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn toggle_max(win: &tauri::WebviewWindow) {
    let _ = if win.is_maximized().unwrap_or(false) {
        win.unmaximize()
    } else {
        win.maximize()
    };
}

/// 最小化。Tauri 的 `minimize()` 在无边框 + 透明窗口上实测无效（不报错也不缩），
/// 直接调 user32 的 `ShowWindow(SW_MINIMIZE)`，与系统窗口按钮行为一致。
fn minimize(win: &tauri::WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        unsafe {
            ShowWindow(hwnd.0 as isize, SW_MINIMIZE);
        }
        crate::set_main_perf(win, true);
    }
}

const SW_MINIMIZE: i32 = 6;

#[cfg(windows)]
extern "system" {
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
}

fn window_action(win: &tauri::WebviewWindow, action: &str) {
    match action {
        "min" => minimize(win),
        "max" => toggle_max(win),
        "close" => {
            let _ = win.close();
        }
        // 紧凑窗口：把主窗口缩成一小块，再点一次还原（C# 的 `window mini`）
        "mini" => {
            let mut slot = MINI.lock().unwrap_or_else(|e| e.into_inner());
            match slot.take() {
                None => {
                    let geometry = win.outer_position().ok().zip(win.inner_size().ok());
                    let _ = win.set_min_size(Some(Size::Logical(MIN_MINI)));
                    let _ = win.set_size(Size::Logical(MINI_SIZE));
                    *slot = geometry;
                }
                Some((pos, size)) => {
                    let _ = win.set_size(Size::Physical(size));
                    let _ = win.set_position(Position::Physical(pos));
                    let _ = win.set_min_size(Some(Size::Logical(MIN_NORMAL)));
                }
            }
        }
        _ => {}
    }
}
