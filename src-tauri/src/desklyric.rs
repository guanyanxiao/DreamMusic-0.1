//! 桌面歌词：另开一个置顶透明窗口，口径照 C# 版 `Lyric/LyricWindow.cs`。
//!
//! C# 是分层窗口 GDI 自绘；这里把排版交给 WebView（CSS 做描边/逐字/竖排比 GDI 省事），
//! 但**结构和交互保持一致**：
//!   · 贴顶窄条（宽度=屏幕比例），可拖，位置记忆
//!   · 悬停浮出底部控制条：上一首 / 播放暂停 / 下一首 / 锁定 / 设置 / 关闭（46px 高，六枚圆按钮）
//!   · 锁定后整窗对鼠标透明（WS_EX_TRANSPARENT，能跨进程），只有右上角的小锁还认鼠标
//!   · 单行/双行、已播/当前/未播三色、逐字高亮、字号字体粗斜体、透明度、描边、竖排
//! 设置窗是第二个 webview（`lyricset`），改动实时生效并落盘。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

const LBL: &str = "lyric";
const LBL_SET: &str = "lyricset";
/// 控制条高度（C# 的 BarH）
const BAR_H: f64 = 46.0;
const WM_ERASEBKGND: u32 = 0x0014;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TRANSPARENT: isize = 0x0000_0020;
const WS_EX_LAYERED: isize = 0x0008_0000;
/// 小锁热区的额外容差（物理像素），光标边缘擦到也算
const BADGE_PAD: i32 = 3;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

extern "system" {
    fn SetWindowSubclass(hwnd: isize, proc_: usize, id: usize, data: usize) -> i32;
    fn DefSubclassProc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    fn ScreenToClient(hwnd: isize, pt: *mut Point) -> i32;
    fn GetCursorPos(pt: *mut Point) -> i32;
    fn GetWindowLongPtrW(hwnd: isize, idx: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, idx: i32, val: isize) -> isize;
}

// ---------------- 样式（字段和 C# LyricStyle 一一对应） ----------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Style {
    pub font_family: String,
    pub font_size: f64,
    pub bold: bool,
    pub italic: bool,
    /// 1 = 单行，2 = 双行
    pub line_count: i32,
    /// next = 当前句 + 下一句，prev = 上一句 + 当前句
    pub two_line_layout: String,
    pub color_past: String,
    pub color_current: String,
    pub color_future: String,
    pub color_word_sung: String,
    pub color_word_unsung: String,
    pub opacity: f64,
    pub locked: bool,
    pub vertical: bool,
    pub width_ratio: f64,
    pub x: i32,
    pub y: i32,
    pub show_translation: bool,
    pub word_highlight: bool,
    pub stroke_width: f64,
    pub color_stroke: String,
    pub bar_auto_hide: bool,
    pub show_backdrop: bool,
}

impl Default for Style {
    fn default() -> Self {
        // 默认值和 C# LyricStyle 的初始化完全对齐
        Self {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 30.0,
            bold: true,
            italic: false,
            line_count: 2,
            two_line_layout: "next".into(),
            color_past: "#FFFFFF8C".into(),
            color_current: "#FFFFFFFF".into(),
            color_future: "#FFFFFF9E".into(),
            color_word_sung: "#FFFFFFFF".into(),
            color_word_unsung: "#FFFFFF9E".into(),
            opacity: 0.96,
            locked: false,
            vertical: false,
            width_ratio: 0.50,
            x: -1,
            y: -1,
            show_translation: true,
            word_highlight: true,
            stroke_width: 2.6,
            color_stroke: "#000000CC".into(),
            bar_auto_hide: true,
            show_backdrop: true,
        }
    }
}

static STYLE: LazyLock<Mutex<Style>> = LazyLock::new(|| Mutex::new(load_style().unwrap_or_default()));
static SHOWN: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
/// 歌词行：(这首歌的路径, 行)；换歌才重解析
static LINES: LazyLock<Mutex<(String, Vec<Line>)>> = LazyLock::new(|| Mutex::new((String::new(), Vec::new())));
/// 锁定态里那枚小锁的客户区矩形（物理像素），给穿透看门狗用
static BADGE: LazyLock<Mutex<(i32, i32, i32, i32)>> = LazyLock::new(|| Mutex::new((0, 0, 0, 0)));

#[derive(Clone, Serialize)]
pub struct Line {
    pub t: u64,
    pub text: String,
    /// 逐字时间戳：(毫秒, 到这里已唱几个字)；空 = 本句只有整句戳
    pub words: Vec<(u64, usize)>,
    /// 同时间戳的第二条 = 译文
    pub tr: String,
}

fn state_file() -> Option<std::path::PathBuf> {
    let base = std::env::var("APPDATA").ok()?;
    Some(std::path::Path::new(&base).join("DreamMusic").join("desklyric.json"))
}

fn load_style() -> Option<Style> {
    let txt = std::fs::read_to_string(state_file()?).ok()?;
    serde_json::from_str(&txt).ok()
}

fn save_style() {
    let Some(f) = state_file() else { return };
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let txt = serde_json::to_string_pretty(&*STYLE.lock().unwrap_or_else(|e| e.into_inner()))
        .unwrap_or_default();
    let _ = std::fs::write(f, txt);
}

fn style() -> Style {
    STYLE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// ---------------- 尺寸 / 位置 ----------------

fn work_area(w: &WebviewWindow) -> (f64, f64, f64) {
    if let Ok(Some(m)) = w.current_monitor() {
        let sc = m.scale_factor();
        let s = m.size().to_logical::<f64>(sc);
        let p = m.position().to_logical::<f64>(sc);
        return (p.x + s.width, p.y + s.height, sc);
    }
    (1600.0, 900.0, 1.0)
}

fn body_height(st: &Style) -> f64 {
    let fs = st.font_size;
    if st.line_count <= 1 {
        fs * 1.62 + fs * 0.36
    } else {
        fs * 1.30 + fs * 0.92 + fs * 0.42
    }
}

/// 照 C# Relayout：横排宽度取屏幕比例、高度=正文+控制条；竖排固定高度、宽度按字号。
fn relayout(w: &WebviewWindow, st: &Style) {
    let (aw, ah, sc) = work_area(w);
    let (lw, lh) = if st.vertical {
        let h = ah * 0.62;
        let wide = st.font_size * if st.line_count == 2 { 4.6 } else { 2.6 } + 28.0;
        (wide, h)
    } else {
        (aw * st.width_ratio.clamp(0.28, 0.98), body_height(st) + BAR_H)
    };
    let _ = w.set_size(LogicalSize::new(lw.max(120.0), lh.max(60.0)));

    // 位置：记过就用记的（并夹回屏幕内），没记过就贴顶居中
    let (x, y) = if st.x < 0 || st.y < 0 {
        if st.vertical {
            (aw - lw - 24.0, (ah - lh) / 2.0)
        } else {
            ((aw - lw) / 2.0, 2.0)
        }
    } else {
        (st.x as f64, st.y as f64)
    };
    let x = x.min((aw - lw).max(0.0)).max(0.0);
    let y = y.min((ah - lh).max(0.0)).max(0.0);
    let _ = w.set_position(LogicalPosition::new(x, y));

    // 小锁矩形：右上角 30x30，离右边 10、离顶 8（C# LockHintRect）
    let bw = (30.0 * sc).round() as i32;
    let bx = (lw * sc - bw as f64 - 10.0 * sc).round() as i32;
    let by = (8.0 * sc).round() as i32;
    *BADGE.lock().unwrap_or_else(|e| e.into_inner()) = (bx, by, bw, bw);
}

static LAST_SAVE: LazyLock<Mutex<std::time::Instant>> =
    LazyLock::new(|| Mutex::new(std::time::Instant::now()));

/// 拖动时 Moved 事件一串串来，落盘按 600ms 节流；内存里的坐标始终是最新的
fn save_style_throttled() {
    let mut last = LAST_SAVE.lock().unwrap_or_else(|e| e.into_inner());
    if last.elapsed() < std::time::Duration::from_millis(600) {
        return;
    }
    *last = std::time::Instant::now();
    drop(last);
    save_style();
}

/// 原生拖动是阻塞的，拖完才回来，正好在这里读一次坐标落盘
pub fn remember(w: &WebviewWindow) {
    let Ok(p) = w.outer_position() else { return };
    let sc = w.scale_factor().unwrap_or(1.0);
    {
        let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
        // 夹到 0 以上：负坐标会被当成"没记过"的哨兵，锁定时就跳到默认位（竖排=右侧）
        st.x = (p.x as f64 / sc).round().max(0.0) as i32;
        st.y = (p.y as f64 / sc).round().max(0.0) as i32;
    }
    save_style();
}

// ---------------- 建窗：用时才建，藏起来就销毁 ----------------
//
// 以前四个窗口（主窗 / 迷你条 / 歌词条 / 设置）启动就全建好藏着。WebView2 是一窗一渲染进程，
// 空着的窗口也要吃几十上百 MB。现在改成按需建、藏起来就 destroy（destroy 只是投递消息，不阻塞）。
// 坑：build() 要等事件循环跑完才返回，在主线程（命令处理里）直接建会死等，所以建窗一律扔后台线程。

fn build_lyric(app: &AppHandle) -> Option<WebviewWindow> {
    let st = style();
    let w = WebviewWindowBuilder::new(app, LBL, WebviewUrl::App("desklyric.html".into()))
        .title("梦之音乐 · 桌面歌词")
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
        .ok()?;
    // 和主窗口同一套：摘掉 tao 留在样式位里的边框/标题栏，并让客户区交给 DWM 合成，
    // 否则这块透明覆盖层会带一圈系统边框、盖住桌面（tao 的 decorations(false) 只藏不摘）
    crate::backdrop::init(&w);
    crate::backdrop::apply(&w, "glass");
    // WebView2 默认给一层底色，不置透明的话整条会是一块实心板
    let _ = w.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    // 光有无重定向表面还不够：窗口自己的类刷子还会在 WM_ERASEBKGND 里抹一层不透明底色
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            SetWindowSubclass(hwnd.0 as isize, no_erase as *const () as usize, 0x4C59, 0);
        }
    }
    relayout(&w, &st);
    LOCKED.store(false, Ordering::Relaxed);

    // 坐标跟着窗口真走。拖动走的是原生 HTCAPTION 模态循环，start_dragging 返回时读到的
    // 往往还是拖之前的坐标，之后一锁定 relayout 就按旧坐标把条"拉回去"。
    let wc = w.clone();
    w.on_window_event(move |e| {
        if let WindowEvent::Moved(p) = e {
            if let Ok(sc) = wc.scale_factor() {
                let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
                st.x = (p.x as f64 / sc).round().max(0.0) as i32;
                st.y = (p.y as f64 / sc).round().max(0.0) as i32;
            }
            save_style_throttled();
        }
    });
    Some(w)
}

fn build_settings(app: &AppHandle) -> Option<WebviewWindow> {
    WebviewWindowBuilder::new(app, LBL_SET, WebviewUrl::App("desklyric-set.html".into()))
        .title("桌面歌词设置")
        .inner_size(460.0, 640.0)
        .resizable(false)
        .always_on_top(true)
        .visible(false)
        .center()
        .initialization_script(crate::bridge::SHIM_JS)
        .build()
        .ok()
}

/// 歌词条该出现时调：没有就现建，建完按记住的样式排版、恢复锁定态，再显示。
fn spawn_lyric(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let w = match app.get_webview_window(LBL) {
            Some(w) => w,
            None => match build_lyric(&app) {
                Some(w) => w,
                None => return,
            },
        };
        let st = style();
        relayout(&w, &st);
        if st.locked {
            set_locked(&w, true);
        }
        let _ = w.show();
        let _ = w.emit("dm://lyric-style", style_json());
    });
}

unsafe extern "system" fn no_erase(hwnd: isize, msg: u32, wp: usize, lp: isize, _id: usize, _d: usize) -> isize {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

// ---------------- 锁定：整窗穿透，只留小锁可点 ----------------
//
// WM_NCHITTEST 返回 HTTRANSPARENT 只在同一线程的窗口之间让位，跨进程根本传不过去，
// 所以「锁定后点得到底下别的程序」必须用 WS_EX_TRANSPARENT（整窗对鼠标透明）。
// 但它是一刀切的，于是配一个 40ms 的光标看门狗：光标进小锁热区就把透明取掉，
// 让那一下点击落在按钮上；一离开立刻恢复透明。对外表现就是「只有锁定按钮不穿透」。

static LOCK_HWND: AtomicIsize = AtomicIsize::new(0);
static WATCHING: AtomicBool = AtomicBool::new(false);

fn set_transparent(hwnd: isize, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let want = if on {
            ex | WS_EX_TRANSPARENT | WS_EX_LAYERED
        } else {
            ex & !WS_EX_TRANSPARENT
        };
        if want != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        }
    }
}

fn cursor_over_badge(hwnd: isize) -> bool {
    let mut p = Point { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut p) == 0 || ScreenToClient(hwnd, &mut p) == 0 {
            return false;
        }
    }
    let (bx, by, bw, bh) = *BADGE.lock().unwrap_or_else(|e| e.into_inner());
    if bw <= 0 {
        return false;
    }
    p.x >= bx - BADGE_PAD && p.x < bx + bw + BADGE_PAD && p.y >= by - BADGE_PAD && p.y < by + bh + BADGE_PAD
}

/// 看门狗：只在锁定期间活着，解锁即退出，不常驻。
fn start_watchdog() {
    if WATCHING.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            if !LOCKED.load(Ordering::Relaxed) {
                WATCHING.store(false, Ordering::Relaxed);
                // 收尾这一瞬间又被锁上：接着干，别留个没人看管的透明窗口
                if !LOCKED.load(Ordering::Relaxed) {
                    break;
                }
                WATCHING.store(true, Ordering::Relaxed);
                continue;
            }
            let hwnd = LOCK_HWND.load(Ordering::Relaxed);
            if hwnd != 0 {
                set_transparent(hwnd, !cursor_over_badge(hwnd));
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    });
}

pub fn set_locked(w: &WebviewWindow, on: bool) {
    if on {
        // 先按窗口当前位置记账，再排版——不然锁定会按旧坐标把条挪回去
        remember(w);
        relayout(w, &style());
    }
    let Ok(hwnd) = w.hwnd() else { return };
    LOCK_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    LOCKED.store(on, Ordering::Relaxed);
    if on {
        set_transparent(hwnd.0 as isize, true);
        start_watchdog();
    } else {
        set_transparent(hwnd.0 as isize, false);
    }
    {
        let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
        st.locked = on;
    }
    save_style();
    let _ = w.emit("dm://lyric-style", style_json());
}

// ---------------- 开关 ----------------

pub fn toggle(app: &AppHandle) -> bool {
    let on = !SHOWN.load(Ordering::Relaxed);
    SHOWN.store(on, Ordering::Relaxed);
    if on {
        spawn_lyric(app);
    } else if let Some(w) = app.get_webview_window(LBL) {
        let _ = w.hide();
        let _ = w.destroy();
        LOCKED.store(false, Ordering::Relaxed);
    }
    let _ = app.emit("dm://msg", json!({ "type": "desktop-lyric", "on": on }));
    on
}

/// 桌面歌词条上的 × ：只收窗口（连渲染进程一起销毁），不动主程序。
pub fn hide(w: &WebviewWindow) {
    SHOWN.store(false, Ordering::Relaxed);
    LOCKED.store(false, Ordering::Relaxed);
    let _ = w.hide();
    let _ = w.destroy();
    let _ = w.app_handle().emit("dm://msg", json!({ "type": "desktop-lyric", "on": false }));
}

pub fn style_json() -> Value {
    serde_json::to_value(style()).unwrap_or(Value::Null)
}

// ---------------- 命令 ----------------

/// 给桌面歌词条拉取状态用：谁在唱、唱到哪句、这句已经唱了几个字。
#[tauri::command]
pub fn lyric_state() -> Value {
    let playing = crate::audio::is_playing();
    let (path, pos_ms) = crate::audio::current_pos().unwrap_or_default();
    let st = style();
    let (idx, cur, second, has) = {
        let mut g = LINES.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != path {
            let (txt, _) = crate::lyric::text_for(&path);
            g.1 = parse(&txt);
            g.0 = path;
        }
        let lines = &g.1;
        if lines.is_empty() {
            (0i64, Value::Null, Value::Null, false)
        } else {
            let idx = lines
                .iter()
                .rposition(|l| l.t <= pos_ms)
                .map(|i| i as i64)
                .unwrap_or(-1);
            let cur_i = idx.max(0) as usize;
            let two = st.line_count >= 2;
            let sec_i = if st.two_line_layout == "prev" { cur_i as i64 - 1 } else { cur_i as i64 + 1 };
            let sung = if idx < 0 { -1 } else { sung_chars(&lines[cur_i], pos_ms) };
            // 竖排长句要按"唱到哪"往上滚，前端得知道这句的起止时间
            let cur_t = lines[cur_i].t;
            let cur_end = lines.get(cur_i + 1).map(|n| n.t).unwrap_or(0);
            let second = if two && sec_i >= 0 && (sec_i as usize) < lines.len() {
                line_json(&lines[sec_i as usize], -1)
            } else {
                Value::Null
            };
            let mut cur = line_json(&lines[cur_i], sung);
            if let Some(o) = cur.as_object_mut() {
                o.insert("t".into(), json!(cur_t));
                o.insert("end".into(), json!(cur_end));
            }
            (idx, cur, second, true)
        }
    };
    json!({
        "type": "desk-lyric",
        "idx": idx, "cur": cur, "second": second,
        "playing": playing, "has": has, "pos": pos_ms,
        "style": serde_json::to_value(&st).unwrap_or(Value::Null),
        "on": SHOWN.load(Ordering::Relaxed),
    })
}

fn line_json(l: &Line, sung: i64) -> Value {
    json!({ "text": l.text, "tr": l.tr, "words": l.words, "sung": sung })
}

/// 这一句唱到 ms 时已经点亮几个字；没有真实字级时间戳返回 -1（整句一个颜色）
///
/// 每条标记记的是「这个时间点开始时，前面已经有几个字」——即标记所属的那一段字
/// 从这一刻起开始唱。所以已点亮的字数要取「最后一个已开始的标记的下一条标记」的
/// 累计字数；直接取当前标记自己的累计数会永远慢一个字，句子最后一个字永远不亮。
fn sung_chars(l: &Line, ms: u64) -> i64 {
    let w = &l.words;
    if w.is_empty() {
        return -1;
    }
    let total = l.text.chars().count();
    let mut last: Option<usize> = None;
    for (i, (t, _)) in w.iter().enumerate() {
        if *t <= ms {
            last = Some(i);
        } else {
            break;
        }
    }
    let Some(i) = last else { return 0 };
    let started = if i + 1 < w.len() { w[i + 1].1 } else { total };
    started.min(total) as i64
}

/// 设置窗与主窗口都改这一份：合并字段 → 落盘 → 重排 → 通知歌词窗
#[tauri::command]
pub fn lyric_style(app: AppHandle, value: Value) -> Value {
    {
        let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
        let mut merged: Value = serde_json::to_value(&*st).unwrap_or(Value::Null);
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), value.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        if let Ok(next) = serde_json::from_value::<Style>(merged) {
            *st = next;
        }
    }
    save_style();
    let st = style();
    if let Some(w) = app.get_webview_window(LBL) {
        relayout(&w, &st);
        let _ = w.emit("dm://lyric-style", style_json());
    }
    style_json()
}

/// 设置窗打开时读当前样式（空对象合并 = 不改）
#[tauri::command]
pub fn lyric_style_get() -> Value {
    style_json()
}

/// 控制条上的动作：上一首 / 播放暂停 / 下一首 / 锁定 / 设置 / 关闭
#[tauri::command]
pub fn lyric_act(app: AppHandle, action: String) {
    let main = app.get_webview_window("main");
    let lyr = app.get_webview_window(LBL);
    match action.as_str() {
        "prev" => {
            if let Some(m) = &main {
                crate::library::step(m, -1);
            }
        }
        "next" => {
            if let Some(m) = &main {
                crate::library::step(m, 1);
            }
        }
        "toggle" => {
            if let Some(m) = &main {
                crate::audio::toggle(m);
            }
        }
        "lock" => {
            if let Some(w) = &lyr {
                set_locked(w, true);
            }
        }
        "unlock" => {
            if let Some(w) = &lyr {
                set_locked(w, false);
            }
        }
        "close" => {
            if let Some(w) = &lyr {
                hide(w);
            }
        }
        "settings" => open_settings(&app),
        _ => {}
    }
}

#[tauri::command]
pub fn lyric_drag(w: WebviewWindow) {
    let _ = w.start_dragging();
    remember(&w);
}

/// 音量滚轮：C# 版滚一格 ±4
#[tauri::command]
pub fn lyric_volume(app: AppHandle, up: bool) {
    if let Some(m) = app.get_webview_window("main") {
        crate::audio::bump_volume(&m, if up { 4 } else { -4 });
    }
}

pub fn open_settings(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let w = match app.get_webview_window(LBL_SET) {
            Some(w) => w,
            None => match build_settings(&app) {
                Some(w) => w,
                None => return,
            },
        };
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    });
}

#[tauri::command]
pub fn lyric_settings(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
pub fn lyric_settings_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window(LBL_SET) {
        let _ = w.hide();
        let _ = w.destroy();
    }
}

// ---------------- LRC 解析 ----------------

/// LRC → 按时间升序的行。一行多个时间戳展开成多条；同时间戳的第二条当译文。
fn parse(text: &str) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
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
        let (txt, words) = split_words(rest.trim());
        if times.is_empty() || txt.is_empty() {
            continue;
        }
        for t in times {
            out.push(Line { t, text: txt.clone(), words: words.clone(), tr: String::new() });
        }
    }
    out.sort_by_key(|l| l.t);

    // 同时间戳的第二行当译文，并进上一条，不再单独占一行
    let mut merged: Vec<Line> = Vec::with_capacity(out.len());
    for l in out {
        if let Some(last) = merged.last_mut() {
            if last.t == l.t {
                if last.tr.is_empty() {
                    last.tr = l.text;
                }
                continue;
            }
        }
        merged.push(l);
    }
    merged
}

/// 逐字歌词（酷狗/LRC 增强格式）把每个字前面都塞一个 `<mm:ss.xxx>`。
/// 返回剥掉标签的正文 + 每个字的时间（累计字数），供逐字高亮用。
fn split_words(s: &str) -> (String, Vec<(u64, usize)>) {
    let mut out = String::new();
    let mut marks: Vec<(u64, usize)> = Vec::new();
    let mut chars = 0usize;
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        // 尖括号前那截属于上一个时间戳
        let seg = &rest[..i];
        if !seg.is_empty() {
            out.push_str(seg);
            chars += seg.chars().count();
        }
        let Some(j) = rest[i..].find('>') else { break };
        let inner = &rest[i + 1..i + j];
        let timed = inner.contains(':') && inner.starts_with(|c: char| c.is_ascii_digit());
        if timed {
            if let Some(ms) = tag_ms(inner) {
                marks.push((ms, chars));
            }
        } else {
            out.push_str(&rest[i..i + j + 1]);
            chars += rest[i..i + j + 1].chars().count();
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    (out.trim().to_string(), marks)
}

/// `<mm:ss.xxx>` 里的毫秒数
fn tag_ms(s: &str) -> Option<u64> {
    let mut it = s.split(':');
    let mm: u64 = it.next()?.trim().parse().ok()?;
    let ss: f64 = it.next()?.trim().parse().ok()?;
    Some(mm * 60_000 + (ss * 1000.0).round() as u64)
}
