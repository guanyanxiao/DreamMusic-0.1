//! 桌面歌词：另开一个置顶透明窗口，只画当前一句 + 下一句。
//!
//! C# 版是 `Lyric/LyricWindow.cs` 用一张分层窗口自绘文字；这里换成 WebView，
//! 好处是字号/颜色/透明度直接用 CSS 调，不必再写一遍 GDI 排版。
//! 行定位在 Rust 侧算：播放线程每 250ms 把 `(路径, 进度)` 喂进来，切行才推消息，
//! 不跟着 250ms 抖。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const LBL: &str = "lyric";
const WM_ERASEBKGND: u32 = 0x0014;

extern "system" {
    fn SetWindowSubclass(hwnd: isize, proc_: usize, id: usize, data: usize) -> i32;
    fn DefSubclassProc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
}

unsafe extern "system" fn no_erase(hwnd: isize, msg: u32, wp: usize, lp: isize, _id: usize, _d: usize) -> isize {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

static SHOWN: AtomicBool = AtomicBool::new(false);
/// (这首歌的路径, 解析好的行)；换歌才重解析
static LINES: LazyLock<Mutex<(String, Vec<(u64, String)>)>> =
    LazyLock::new(|| Mutex::new((String::new(), Vec::new())));
/// 条子的位置：拖动结束后由原生侧读回来，下次开窗照它摆
static POS: LazyLock<Mutex<Option<(i32, i32)>>> = LazyLock::new(|| Mutex::new(None));

fn state_file() -> Option<std::path::PathBuf> {
    let base = std::env::var("APPDATA").ok()?;
    Some(std::path::Path::new(&base).join("DreamMusic").join("desklyric.json"))
}

pub fn init(app: &AppHandle) {
    let Ok(w) = WebviewWindowBuilder::new(app, LBL, WebviewUrl::App("desklyric.html".into()))
        .title("桌面歌词")
        .inner_size(920.0, 132.0)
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
    // 和主窗口同一套：摘掉 tao 留在样式位里的边框/标题栏，并让客户区交给 DWM 合成，
    // 否则这块透明覆盖层会带一圈系统边框、盖住桌面（tao 的 decorations(false) 只藏不摘）
    crate::backdrop::init(&w);
    crate::backdrop::apply(&w, "glass");
    // WebView2 默认给一层底色，不置透明的话整条会是一块实心板
    let _ = w.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    // 光有无重定向表面还不够：窗口自己的类刷子还会在 WM_ERASEBKGND 里抹一层不透明底色，
    // 那才是"整块深色板"的来源。这里直接把这个消息吃掉。
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            SetWindowSubclass(hwnd.0 as isize, no_erase as usize, 0x4C59, 0);
        }
    }
    // 位置：优先用上次拖到的地方
    if let Some((x, y)) = load_pos() {
        *POS.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
        return;
    }
    // 贴顶居中：位置只是首次默认值
    if let Ok(Some(m)) = w.current_monitor() {
        let sc = m.scale_factor();
        let area = m.size().to_logical::<f64>(sc);
        let x = ((area.width - 920.0) / 2.0).max(0.0);
        let _ = w.set_position(tauri::LogicalPosition::new(x, 12.0));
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

/// 开 / 关桌面歌词，返回开关后的状态。
pub fn toggle(app: &AppHandle) -> bool {
    let Some(w) = app.get_webview_window(LBL) else { return false };
    let on = !SHOWN.load(Ordering::Relaxed);
    SHOWN.store(on, Ordering::Relaxed);
    if on {
        let _ = w.show();
    } else {
        let _ = w.hide();
    }
    let _ = app.emit("dm://msg", json!({ "type": "desktop-lyric", "on": on }));
    on
}

/// 锁 / 解锁：锁上就整窗穿透鼠标，点不到也拖不动（C# 版是逐点放行，这里更彻底）。
pub fn set_locked(w: &WebviewWindow, on: bool) {
    let _ = w.set_ignore_cursor_events(on);
}

/// 桌面歌词条上的 × ：只收窗口，不动主程序。
pub fn hide(w: &WebviewWindow) {
    SHOWN.store(false, Ordering::Relaxed);
    let _ = w.hide();
    let _ = w.app_handle().emit("dm://msg", json!({ "type": "desktop-lyric", "on": false }));
}

/// 给桌面歌词条拉取状态用：谁在唱、唱到第几句、下一句是什么。
#[tauri::command]
pub fn lyric_state() -> serde_json::Value {
    let playing = crate::audio::is_playing();
    let (path, pos_ms) = crate::audio::current_pos().unwrap_or_default();
    let (cur, next, has) = {
        let mut g = LINES.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != path {
            let (txt, _) = crate::lyric::text_for(&path);
            g.1 = parse(&txt);
            g.0 = path;
        }
        let lines = &g.1;
        let idx = lines
            .iter()
            .rposition(|(t, _)| *t <= pos_ms)
            .map(|i| i as i64)
            .unwrap_or(-1);
        let cur = if idx >= 0 { lines[idx as usize].1.clone() } else { String::new() };
        let next = lines
            .get((idx + 1).max(0) as usize)
            .map(|x| x.1.clone())
            .unwrap_or_default();
        (cur, next, !lines.is_empty())
    };
    json!({ "type": "desk-lyric", "cur": cur, "next": next,
            "playing": playing, "has": has, "on": SHOWN.load(Ordering::Relaxed) })
}

/// LRC → 按时间升序的 (毫秒, 文本)。一行多个时间戳会展开成多条。
fn parse(text: &str) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, String)> = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        if rest.is_empty() {
            continue;
        }
        let mut times: Vec<u64> = Vec::new();
        while let Some(start) = rest.find('[') {
            let Some(len) = rest[start..].find(']') else { break };
            let tag = &rest[start + 1..start + len];
            rest = &rest[start + len + 1..];
            let mut it = tag.split(':');
            let (Some(mm), Some(ss)) = (it.next(), it.next()) else { continue };
            let (Ok(mm), Ok(ss)) = (mm.trim().parse::<u64>(), ss.trim().parse::<f64>()) else {
                continue;
            };
            times.push(mm * 60_000 + (ss * 1000.0).round() as u64);
        }
        let txt = strip_word_tags(rest.trim());
        if times.is_empty() || txt.is_empty() {
            continue;
        }
        for t in times {
            out.push((t, txt.to_string()));
        }
    }
    out.sort_by_key(|x| x.0);
    out
}

/// 逐字歌词（酷狗/LRC 增强格式）把每个字前面都塞一个 `<mm:ss.xxx>`。
/// 只认带冒号的时间段，别把歌词里正常的尖括号吃掉。
fn strip_word_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        let Some(j) = rest[i..].find('>') else { break };
        let inner = &rest[i + 1..i + j];
        let timed = inner.contains(':') && inner.starts_with(|c: char| c.is_ascii_digit());
        out.push_str(&rest[..i]);
        if !timed {
            out.push_str(&rest[i..i + j + 1]);
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out.trim().to_string()
}
