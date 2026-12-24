//! 桌面歌词：原生 Win32 分层窗口 + GDI+ 自绘（口径照 C# 版 `Lyric/LyricWindow.cs`）。
//!
//! 与 WebView 版相同的交互边界：贴顶窄条、可拖、位置记忆、悬停浮出底部控制条（46px 高、
//! 六枚圆按钮）、锁定后整窗穿透只留右上角小锁、单行/双行、已播/当前/未播三色、逐字高亮、
//! 字号字体粗斜体、透明度、描边、竖排（中文逐字正立、连续英文整段侧倒横嵌）。
//! 正文与控制条是同一线程里的两个逐像素透明分层窗口：真正的 alpha 命中、真正的鼠标穿透，
//! 不依赖 WebView2 的透明/穿透能力。设置窗仍是独立 webview（`lyricset`），接口不变。

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Graphics::GdiPlus::{
    CombineModeReplace, FillModeWinding, FlushIntentionSync, GdipAddPathArc, GdipClosePathFigure,
    GdipCreateBitmapFromScan0, GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDisposeImage, GdipDrawEllipse, GdipDrawPath, GdipDrawString,
    GdipFillEllipse, GdipFillPath, GdipFlush, GdipGetFontSize, GdipGetImageGraphicsContext,
    GdipGraphicsClear, GdipMeasureString, GdipRestoreGraphics, GdipRotateWorldTransform,
    GdipSaveGraphics, GdipSetClipRect, GdipSetInterpolationMode, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdipSetStringFormatAlign, GdipSetStringFormatLineAlign,
    GdipSetStringFormatTrimming, GdipSetTextRenderingHint, GdipTranslateWorldTransform,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily, GpGraphics,
    GpImage, GpPath, GpPen, GpSolidFill, GpStringFormat, InterpolationModeHighQualityBicubic,
    MatrixOrderAppend, MatrixOrderPrepend, Ok as GpOk, PixelOffsetModeHighQuality, RectF,
    SmoothingModeAntiAlias, StringAlignmentCenter, StringFormatFlagsNoWrap,
    StringTrimmingEllipsisCharacter, TextRenderingHintAntiAliasGridFit, UnitPixel,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_DBLCLKS,
    GWL_EXSTYLE, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const LBL_SET: &str = "lyricset";
const CLASS_NAME: &str = "DreamMusicDeskLyric";
static APP: OnceLock<AppHandle> = OnceLock::new();

const WM_APP_REFRESH: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ID: usize = 1;
/// 锁定时小锁热区的额外容差（物理像素）
const BADGE_PAD: i32 = 3;
const BADGE_PX: f64 = 30.0;
const BADGE_RIGHT: f64 = 10.0;
const BADGE_TOP: f64 = 8.0;
/// 控制条逻辑尺寸（C# 的 BarH / Btn / Gap / 胶囊内边距）
const BAR_H: f64 = 46.0;
const BTN: f64 = 32.0;
const GAP: f64 = 7.0;
const PILL_PAD: f64 = 14.0;
/// 胶囊圆角/上下留白（逻辑像素）
const PILL_Y: f64 = 2.0;
const PILL_H: f64 = 40.0;
const PILL_OUTER: f64 = 2.0;
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;

// ---------------- 样式（字段和 C# LyricStyle 一一对应） ----------------

#[derive(Clone, Serialize, Deserialize, PartialEq)]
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
    /// 新存档：x/y 为物理屏幕像素，支持任意负数坐标与跨屏/混合 DPI；
    /// 旧存档无此字段，按主屏 DPI 从逻辑坐标迁移。
    #[serde(default)]
    pub pos_physical: bool,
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
            pos_physical: false,
            show_translation: true,
            word_highlight: true,
            stroke_width: 2.6,
            color_stroke: "#000000CC".into(),
            bar_auto_hide: true,
            show_backdrop: true,
        }
    }
}

impl Style {
    fn sanitize(&mut self) {
        if !self.font_size.is_finite() {
            self.font_size = 30.0;
        }
        self.font_size = self.font_size.clamp(8.0, 200.0);
        if !self.stroke_width.is_finite() {
            self.stroke_width = 0.0;
        }
        self.stroke_width = self.stroke_width.clamp(0.0, 20.0);
        if !self.opacity.is_finite() {
            self.opacity = 0.96;
        }
        self.opacity = self.opacity.clamp(0.05, 1.0);
        if !self.width_ratio.is_finite() {
            self.width_ratio = 0.50;
        }
        self.width_ratio = self.width_ratio.clamp(0.28, 0.98);
        self.line_count = if self.line_count >= 2 { 2 } else { 1 };
        if self.two_line_layout != "prev" && self.two_line_layout != "next" {
            self.two_line_layout = "next".into();
        }
        if self.font_family.trim().is_empty() {
            self.font_family = "Microsoft YaHei UI".into();
        }
        if self.x != -1 || self.y != -1 {
            self.x = self.x.clamp(-1_000_000, 1_000_000);
            self.y = self.y.clamp(-1_000_000, 1_000_000);
        }
    }
}

static STYLE: LazyLock<Mutex<Style>> =
    LazyLock::new(|| Mutex::new(load_style().unwrap_or_default()));
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static STYLE_VER: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicBool = AtomicBool::new(false);
static BODY_HWND: AtomicIsize = AtomicIsize::new(0);

fn state_file() -> Option<PathBuf> {
    let base = std::env::var("APPDATA").ok()?;
    Some(
        PathBuf::from(base)
            .join("DreamMusic")
            .join("desklyric.json"),
    )
}

fn load_style() -> Option<Style> {
    let txt = std::fs::read_to_string(state_file()?).ok()?;
    let mut st: Style = serde_json::from_str(&txt).ok()?;
    st.sanitize();
    Some(st)
}

fn save_style() {
    let Some(f) = state_file() else { return };
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let txt = serde_json::to_string_pretty(&*STYLE.lock().unwrap_or_else(|e| e.into_inner()))
        .unwrap_or_default();
    let tmp = f.with_extension("json.tmp");
    if std::fs::write(&tmp, &txt).is_ok() && std::fs::rename(&tmp, &f).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(f, txt);
}

fn mutate_style(f: impl FnOnce(&mut Style)) -> bool {
    let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
    let before = st.clone();
    f(&mut st);
    *st != before
}

fn style() -> Style {
    STYLE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn bump_style() {
    STYLE_VER.fetch_add(1, Ordering::Release);
    wake();
}

fn wake() {
    let h = BODY_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(h as *mut c_void)),
                WM_APP_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

// ---------------- 纯逻辑：LRC 解析、竖排混排、布局（可单测） ----------------

#[derive(Clone, Serialize)]
pub struct Line {
    pub t: u64,
    pub text: String,
    /// 逐字时间戳：(毫秒, 到这里已唱几个字)；空 = 本句只有整句戳
    pub words: Vec<(u64, usize)>,
    /// 同时间戳的第二条 = 译文
    pub tr: String,
}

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
            let Some(len) = rest[start..].find(']') else {
                break;
            };
            let tag = &rest[start + 1..start + len];
            rest = &rest[start + len + 1..];
            let mut it = tag.split(':');
            let (Some(mm), Some(ss)) = (it.next(), it.next()) else {
                continue;
            };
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
            out.push(Line {
                t,
                text: txt.clone(),
                words: words.clone(),
                tr: String::new(),
            });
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

fn tag_ms(s: &str) -> Option<u64> {
    let mut it = s.split(':');
    let mm: u64 = it.next()?.trim().parse().ok()?;
    let ss: f64 = it.next()?.trim().parse().ok()?;
    Some(mm * 60_000 + (ss * 1000.0).round() as u64)
}

/// 这一句唱到 ms 时已经点亮几个字；没有真实字级时间戳返回 -1（整句一个颜色）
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

#[derive(Clone, Debug, PartialEq)]
struct Run {
    text: String,
    latin: bool,
}

fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(
            c,
            '\'' | '-'
                | '’'
                | ','
                | '.'
                | '!'
                | '?'
                | ';'
                | ':'
                | '"'
                | '/'
                | '&'
                | '+'
                | '='
                | '@'
                | '#'
                | '%'
                | '*'
        )
}

fn split_runs(text: &str) -> Vec<Run> {
    let chars: Vec<char> = text.chars().collect();
    let mut runs: Vec<Run> = Vec::new();
    let mut buf = String::new();
    let mut latin: Option<bool> = None;
    let flush = |buf: &mut String, latin: &mut Option<bool>, runs: &mut Vec<Run>| {
        if buf.is_empty() {
            return;
        }
        runs.push(Run {
            text: std::mem::take(buf),
            latin: latin.unwrap_or(false),
        });
    };
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' || ch == '　' || ch == '\t' {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | '　' | '\t') {
                j += 1;
            }
            let next_latin = j < chars.len() && is_latin(chars[j]);
            if latin == Some(true) && next_latin {
                buf.push(' ');
                i = j;
                continue;
            }
            flush(&mut buf, &mut latin, &mut runs);
            latin = None;
            i = j;
            continue;
        }
        let is_l = is_latin(ch);
        match latin {
            None => {
                latin = Some(is_l);
                buf.push(ch);
            }
            Some(l) if l == is_l => buf.push(ch),
            Some(_) => {
                flush(&mut buf, &mut latin, &mut runs);
                latin = Some(is_l);
                buf.push(ch);
            }
        }
        i += 1;
    }
    flush(&mut buf, &mut latin, &mut runs);
    runs
}

fn body_height(st: &Style) -> f64 {
    let fs = st.font_size;
    if st.line_count <= 1 {
        fs * 1.62 + fs * 0.36
    } else {
        fs * 1.30 + fs * 0.92 + fs * 0.42
    }
}

/// 竖排正文的逻辑宽高（不含控制条）；正文+控制条总高保持旧版/ C# 的工作区 62%。
fn vertical_body_logical(st: &Style, work_w: f64, work_h: f64) -> (f64, f64) {
    let wide = st.font_size * if st.line_count == 2 { 4.6 } else { 2.6 } + 28.0;
    let body_h = (work_h * 0.62 - BAR_H).max(60.0);
    (wide.min(work_w.max(120.0)), body_h)
}

/// 横排正文的逻辑宽高（不含控制条）
fn horizontal_body_logical(st: &Style, work_w: f64) -> (f64, f64) {
    (
        (work_w * st.width_ratio.clamp(0.28, 0.98)).max(120.0),
        body_height(st),
    )
}

/// 控制条六个按钮的矩形（窗口客户区物理像素），胶囊背景包住全部按钮并留出左右内边距。
/// 屏幕太窄时按比例压缩按钮和间距，确保首尾按钮仍在胶囊内。
fn bar_metrics(w: f64, sc: f64) -> BarMetrics {
    let outer = PILL_OUTER * sc;
    let pill_h = PILL_H * sc;
    let pill_y = PILL_Y * sc;
    let pill_r = pill_h / 2.0;
    let pill_x = outer;
    let pill_w = (w - outer * 2.0).max(0.0);
    let pad = PILL_PAD * sc;
    let btn0 = BTN * sc;
    let gap0 = GAP * sc;
    let full = btn0 * 6.0 + gap0 * 5.0;
    let avail = (pill_w - pad * 2.0).max(0.0);
    let ratio = if full > 0.0 {
        (avail / full).clamp(0.15, 1.0)
    } else {
        1.0
    };
    let btn = btn0 * ratio;
    let gap = gap0 * ratio;
    let content = btn * 6.0 + gap * 5.0;
    let x0 = (w - content) / 2.0;
    let by = (PILL_Y + (PILL_H - BTN) / 2.0) * sc;
    let mut buttons = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); 6];
    for (i, b) in buttons.iter_mut().enumerate() {
        let x = x0 + i as f64 * (btn + gap);
        *b = (x as f32, by as f32, (x + btn) as f32, (by + btn) as f32);
    }
    BarMetrics {
        pill: (
            pill_x as f32,
            pill_y as f32,
            (pill_x + pill_w) as f32,
            (pill_y + pill_h) as f32,
        ),
        radius: pill_r as f32,
        buttons,
    }
}

#[derive(Clone, Copy, Debug)]
struct BarMetrics {
    pill: (f32, f32, f32, f32),
    radius: f32,
    buttons: [(f32, f32, f32, f32); 6],
}

fn bar_window_logical_width(work_w_log: f64) -> f64 {
    let want = PILL_OUTER * 2.0 + PILL_PAD * 2.0 + BTN * 6.0 + GAP * 5.0; // 259
    want.min((work_w_log - 8.0).max(120.0))
}

fn intersect_point(r: &Rect, p: (i32, i32)) -> bool {
    p.0 >= r.x && p.0 < r.x + r.w && p.1 >= r.y && p.1 < r.y + r.h
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl Rgba {
    fn parse(s: &str, fallback: Rgba) -> Self {
        let h = s.trim().trim_start_matches('#');
        let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
        if h.len() != 6 && h.len() != 8 {
            return fallback;
        }
        let (Some(r), Some(g), Some(b)) = (byte(0), byte(2), byte(4)) else {
            return fallback;
        };
        let a = if h.len() == 8 {
            byte(6).unwrap_or(255)
        } else {
            255
        };
        Rgba { r, g, b, a }
    }
    fn argb(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }
    fn with_alpha(self, a: u8) -> Self {
        Rgba { a, ..self }
    }
    fn scale_alpha(self, k: f32) -> Self {
        let a = (self.a as f32 * k.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, 255.0) as u8;
        Rgba { a, ..self }
    }
}

const WHITE: Rgba = Rgba {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

// ---------------- GDI+ 资源包装 ----------------

static GDIP: OnceLock<usize> = OnceLock::new();

fn gdiplus() {
    let _ = GDIP.get_or_init(|| unsafe {
        let mut input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: false.into(),
            SuppressExternalCodecs: false.into(),
        };
        let mut token: usize = 0;
        let _ = GdiplusStartup(&mut token, &mut input, null_mut());
        token
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct GdiFont {
    ptr: *mut GpFont,
    family: *mut GpFontFamily,
}

const FONT_CACHE_CAP: usize = 24;

thread_local! {
    static FONT_CACHE: RefCell<Vec<(String, u32, i32, Rc<GdiFont>)>> = RefCell::new(Vec::new());
}

impl GdiFont {
    fn from_family(name: &str, px: f32, style: i32) -> Option<Self> {
        unsafe {
            let mut family: *mut GpFontFamily = null_mut();
            let w = wide(name);
            if GdipCreateFontFamilyFromName(PCWSTR(w.as_ptr()), null_mut(), &mut family) != GpOk {
                return None;
            }
            let mut ptr: *mut GpFont = null_mut();
            if GdipCreateFont(family, px, style, UnitPixel, &mut ptr) != GpOk {
                let _ = GdipDeleteFontFamily(family);
                return None;
            }
            Some(Self { ptr, family })
        }
    }
    fn cached(name: &str, px: f32, style: i32) -> Option<Rc<Self>> {
        let bits = px.to_bits();
        let hit = FONT_CACHE.with(|c| {
            c.borrow()
                .iter()
                .find(|(n, b, s, _)| n == name && *b == bits && *s == style)
                .map(|(_, _, _, f)| Rc::clone(f))
        });
        if hit.is_some() {
            return hit;
        }
        let font = Rc::new(Self::from_family(name, px, style)?);
        FONT_CACHE.with(|c| {
            let mut v = c.borrow_mut();
            if v.len() >= FONT_CACHE_CAP {
                v.remove(0);
            }
            v.push((name.to_string(), bits, style, Rc::clone(&font)));
        });
        Some(font)
    }
    fn new(st: &Style, px: f32) -> Option<Rc<Self>> {
        let mut style = 0i32;
        if st.bold {
            style |= 1;
        }
        if st.italic {
            style |= 2;
        }
        // 字体不存在时退回默认 UI 字体
        Self::cached(&st.font_family, px, style).or_else(|| Self::cached("Segoe UI", px, style))
    }
    fn icon(px: f32) -> Option<Rc<Self>> {
        Self::cached("Segoe MDL2 Assets", px, 0)
    }
    fn size(&self) -> f32 {
        let mut s = 0f32;
        unsafe {
            let _ = GdipGetFontSize(self.ptr, &mut s);
        }
        s
    }
}

impl Drop for GdiFont {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                let _ = GdipDeleteFont(self.ptr);
            }
            if !self.family.is_null() {
                let _ = GdipDeleteFontFamily(self.family);
            }
        }
    }
}

struct Gfx {
    g: *mut GpGraphics,
    fmt: *mut GpStringFormat,
}

impl Gfx {
    fn new(g: *mut GpGraphics, fmt: *mut GpStringFormat) -> Option<Self> {
        if fmt.is_null() {
            return None;
        }
        unsafe {
            let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            let _ = GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
            let _ = GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            let _ = GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
            Some(Self { g, fmt })
        }
    }

    unsafe fn solid(&self, color: Rgba) -> Option<*mut GpSolidFill> {
        let mut b: *mut GpSolidFill = null_mut();
        if GdipCreateSolidFill(color.argb(), &mut b) == GpOk && !b.is_null() {
            Some(b)
        } else {
            None
        }
    }
    unsafe fn draw_text_raw(
        &self,
        text: &str,
        font: &GdiFont,
        color: Rgba,
        rect: (f32, f32, f32, f32),
    ) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        let Some(brush) = self.solid(color) else {
            return;
        };
        let w: Vec<u16> = text.encode_utf16().collect();
        let r = RectF {
            X: rect.0,
            Y: rect.1,
            Width: rect.2,
            Height: rect.3,
        };
        let _ = GdipDrawString(
            self.g,
            PCWSTR(w.as_ptr()),
            w.len() as i32,
            font.ptr,
            &r as *const RectF,
            self.fmt,
            brush as *const GpBrush,
        );
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }
    unsafe fn measure(&self, text: &str, font: &GdiFont) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let w: Vec<u16> = text.encode_utf16().collect();
        let layout = RectF {
            X: 0.0,
            Y: 0.0,
            Width: 100000.0,
            Height: 100000.0,
        };
        let mut box_ = RectF::default();
        let _ = GdipMeasureString(
            self.g,
            PCWSTR(w.as_ptr()),
            w.len() as i32,
            font.ptr,
            &layout as *const RectF,
            self.fmt,
            &mut box_ as *mut RectF,
            null_mut(),
            null_mut(),
        );
        box_.Width
    }
    unsafe fn fill_rounded(&self, rect: (f32, f32, f32, f32), radius: f32, color: Rgba) {
        if color.a == 0 || rect.2 <= 0.0 || rect.3 <= 0.0 {
            return;
        }
        let Some(path) = round_path(rect.0, rect.1, rect.2, rect.3, radius) else {
            return;
        };
        let Some(brush) = self.solid(color) else {
            let _ = GdipDeletePath(path);
            return;
        };
        let _ = GdipFillPath(self.g, brush as *mut GpBrush, path);
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
        let _ = GdipDeletePath(path);
    }
    unsafe fn stroke_rounded(
        &self,
        rect: (f32, f32, f32, f32),
        radius: f32,
        color: Rgba,
        width: f32,
    ) {
        if color.a == 0 || width <= 0.0 {
            return;
        }
        let Some(path) = round_path(rect.0, rect.1, rect.2, rect.3, radius) else {
            return;
        };
        let mut pen: *mut GpPen = null_mut();
        if GdipCreatePen1(color.argb(), width, UnitPixel, &mut pen) == GpOk && !pen.is_null() {
            let _ = GdipDrawPath(self.g, pen, path);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeletePath(path);
    }
    unsafe fn fill_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        if let Some(b) = self.solid(color) {
            let _ = GdipFillEllipse(self.g, b as *mut GpBrush, x, y, w, h);
            let _ = GdipDeleteBrush(b as *mut GpBrush);
        }
    }
    unsafe fn stroke_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: Rgba, width: f32) {
        let mut pen: *mut GpPen = null_mut();
        if GdipCreatePen1(color.argb(), width, UnitPixel, &mut pen) == GpOk && !pen.is_null() {
            let _ = GdipDrawEllipse(self.g, pen, x, y, w, h);
            let _ = GdipDeletePen(pen);
        }
    }

    /// 一段文字带描边/暗影绘制，自动按可用宽度等比缩字号（下限 9px）
    unsafe fn draw_outlined_raw(
        &self,
        st: &Style,
        text: &str,
        base_font: &GdiFont,
        color: Rgba,
        rect: (f32, f32, f32, f32),
        stroke_px: f32,
        stroke_color: Rgba,
    ) {
        if text.is_empty() {
            return;
        }
        let own = self.fit_font(st, text, base_font, rect.2);
        let font = own.as_deref().unwrap_or(base_font);
        self.draw_outlined_fitted(text, font, color, rect, stroke_px, stroke_color);
    }

    unsafe fn fit_font(
        &self,
        st: &Style,
        text: &str,
        base_font: &GdiFont,
        max_w: f32,
    ) -> Option<Rc<GdiFont>> {
        if max_w <= 8.0 {
            return None;
        }
        let w = self.measure(text, base_font);
        if w > max_w && w > 0.0 {
            let fs = (base_font.size() * max_w / w).max(9.0);
            GdiFont::new(st, fs)
        } else {
            None
        }
    }

    unsafe fn draw_outlined_fitted(
        &self,
        text: &str,
        font: &GdiFont,
        color: Rgba,
        rect: (f32, f32, f32, f32),
        stroke_px: f32,
        stroke_color: Rgba,
    ) {
        if text.is_empty() {
            return;
        }
        if stroke_px > 0.05 && stroke_color.a > 0 {
            let offsets = [
                (-stroke_px, 0.0),
                (stroke_px, 0.0),
                (0.0, -stroke_px),
                (0.0, stroke_px),
                (-stroke_px * 0.7, -stroke_px * 0.7),
                (stroke_px * 0.7, -stroke_px * 0.7),
                (-stroke_px * 0.7, stroke_px * 0.7),
                (stroke_px * 0.7, stroke_px * 0.7),
            ];
            for (dx, dy) in offsets {
                self.draw_text_raw(
                    text,
                    font,
                    stroke_color,
                    (rect.0 + dx, rect.1 + dy, rect.2, rect.3),
                );
            }
        }
        self.draw_text_raw(text, font, color, rect);
    }

    /// 逐字/逐词染色：未唱色整句先铺一遍，已唱部分用亮色按前缀宽度裁剪重画
    unsafe fn draw_split(
        &self,
        st: &Style,
        text: &str,
        base_font: &GdiFont,
        sung_color: Rgba,
        unsung: Rgba,
        rect: (f32, f32, f32, f32),
        sung: i64,
        stroke_px: f32,
        stroke_color: Rgba,
    ) {
        let total = text.chars().count() as i64;
        let own = self.fit_font(st, text, base_font, rect.2);
        let font = own.as_deref().unwrap_or(base_font);
        self.draw_outlined_fitted(text, font, unsung, rect, stroke_px, stroke_color);
        if total == 0 || sung <= 0 {
            return;
        }
        if sung >= total {
            self.draw_outlined_fitted(text, font, sung_color, rect, stroke_px, stroke_color);
            return;
        }
        let full_w = self.measure(text, font);
        let left = rect.0 + (rect.2 - full_w) / 2.0;
        let prefix: String = text.chars().take(sung as usize).collect();
        let cut = self.measure(&prefix, font);
        let mut state = 0u32;
        if GdipSaveGraphics(self.g, &mut state) == GpOk {
            let _ = GdipSetClipRect(
                self.g,
                left - 2.0,
                rect.1,
                cut + 2.0,
                rect.3,
                CombineModeReplace,
            );
            self.draw_outlined_fitted(text, font, sung_color, rect, stroke_px, stroke_color);
            let _ = GdipRestoreGraphics(self.g, state);
        }
    }
}

unsafe fn round_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<*mut GpPath> {
    let mut path: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeWinding, &mut path) != GpOk || path.is_null() {
        return None;
    }
    let d = (r * 2.0).min(w.min(h)).max(0.01);
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    Some(path)
}

struct Surface {
    w: i32,
    h: i32,
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    bmp: *mut GpBitmap,
    gfx: *mut GpGraphics,
    fmt: *mut GpStringFormat,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 {
            return None;
        }
        gdiplus();
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = null_mut();
            let Ok(dib) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem_dc);
                return None;
            };
            let old = SelectObject(mem_dc, HGDIOBJ(dib.0));
            let mut bmp: *mut GpBitmap = null_mut();
            let status = GdipCreateBitmapFromScan0(
                w,
                h,
                w * 4,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(bits as *const u8),
                &mut bmp,
            );
            if status != GpOk || bmp.is_null() {
                SelectObject(mem_dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let mut gfx: *mut GpGraphics = null_mut();
            let gs = GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut gfx);
            if gs != GpOk || gfx.is_null() {
                let _ = GdipDisposeImage(bmp as *mut GpImage);
                SelectObject(mem_dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let mut fmt: *mut GpStringFormat = null_mut();
            if GdipCreateStringFormat(StringFormatFlagsNoWrap.0, 0, &mut fmt) != GpOk
                || fmt.is_null()
            {
                let _ = GdipDeleteGraphics(gfx);
                let _ = GdipDisposeImage(bmp as *mut GpImage);
                SelectObject(mem_dc, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let _ = GdipSetStringFormatAlign(fmt, StringAlignmentCenter);
            let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
            let _ = GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            Some(Self {
                w,
                h,
                mem_dc,
                dib,
                old,
                bits: bits as *mut u8,
                bmp,
                gfx,
                fmt,
            })
        }
    }

    fn clear(&self) {
        unsafe {
            let _ = GdipGraphicsClear(self.gfx, 0);
        }
    }

    /// 解锁态铺一层肉眼不可见的 alpha=1 底：分层窗口按 alpha 做命中测试，
    /// 全透明像素会把鼠标漏到桌面，导致透明间隙里无法悬停唤醒/按住拖动
    fn clear_hit(&self) {
        unsafe {
            let _ = GdipGraphicsClear(self.gfx, 0x0100_0000);
        }
    }

    fn flush(&self) {
        unsafe {
            let _ = GdipFlush(self.gfx, FlushIntentionSync);
        }
    }

    fn push(&self, hwnd: HWND, x: i32, y: i32) {
        unsafe {
            let screen = GetDC(None);
            let dst = POINT { x, y };
            let size = SIZE {
                cx: self.w,
                cy: self.h,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&dst),
                Some(&size),
                Some(self.mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.fmt.is_null() {
                let _ = GdipDeleteStringFormat(self.fmt);
            }
            if !self.gfx.is_null() {
                let _ = GdipDeleteGraphics(self.gfx);
            }
            if !self.bmp.is_null() {
                let _ = GdipDisposeImage(self.bmp as *mut GpImage);
            }
            if !self.mem_dc.0.is_null() {
                SelectObject(self.mem_dc, self.old);
                let _ = DeleteObject(HGDIOBJ(self.dib.0));
                let _ = DeleteDC(self.mem_dc);
            }
            let _ = self.bits;
        }
    }
}

// ---------------- 绘制：正文与控制条 ----------------

#[derive(Clone, PartialEq)]
struct SubView {
    text: String,
    translation: bool,
}

#[derive(Clone, PartialEq)]
struct View {
    has: bool,
    idx: i64,
    cur_text: String,
    sung: i64,
    sub: Option<SubView>,
    playing: bool,
    title: String,
}

impl Default for View {
    fn default() -> Self {
        Self {
            has: false,
            idx: -1,
            cur_text: String::new(),
            sung: -1,
            sub: None,
            playing: false,
            title: String::new(),
        }
    }
}

struct BodyPaint<'a> {
    view: &'a View,
    width: i32,
    height: i32,
    sc: f64,
    locked: bool,
    badge_fade: f32,
    badge_hot: bool,
    alpha: f32,
}

fn paint_body(gfx: &mut Gfx, st: &Style, p: &BodyPaint) {
    let w = p.width as f32;
    let sc = p.sc as f32;
    let fs = (st.font_size * p.sc) as f32;
    let stroke_px = (st.stroke_width * p.sc) as f32;
    let alpha_k = p.alpha;
    let cur_col = Rgba::parse(&st.color_current, WHITE).scale_alpha(alpha_k);
    let future_col = Rgba::parse(&st.color_future, WHITE).scale_alpha(alpha_k);
    let past_col = Rgba::parse(&st.color_past, WHITE).scale_alpha(alpha_k);
    let sung_col = Rgba::parse(&st.color_word_sung, cur_col).scale_alpha(alpha_k);
    let unsung_col = Rgba::parse(&st.color_word_unsung, future_col).scale_alpha(alpha_k);
    let stroke_col = Rgba::parse(
        &st.color_stroke,
        Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 204,
        },
    )
    .scale_alpha(alpha_k);

    unsafe {
        if st.show_backdrop {
            let body_h = (body_height(st) * p.sc).min(p.height as f64) as f32;
            let radius = if st.vertical {
                22.0 * sc
            } else {
                (body_h / 2.0).min(26.0 * sc)
            };
            let inset = 2.0 * sc;
            let rw = (w - inset * 2.0).max(0.0);
            let rh = (body_h - inset * 2.0).max(0.0);
            gfx.fill_rounded(
                (inset, inset, rw, rh),
                radius,
                Rgba {
                    r: 10,
                    g: 12,
                    b: 18,
                    a: (255.0 * 0.10 * alpha_k) as u8,
                },
            );
            gfx.stroke_rounded(
                (inset, inset, rw, rh),
                radius,
                Rgba {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: (255.0 * 0.10 * alpha_k) as u8,
                },
                1.0 * sc,
            );
        }
        if !p.view.has {
            let name = if p.view.title.is_empty() {
                "梦之音乐".to_string()
            } else {
                p.view.title.clone()
            };
            if st.vertical {
                let text = format!("♪ {name}");
                let col = VCol {
                    text,
                    color: cur_col,
                    unsung: cur_col,
                    sung: -1,
                };
                draw_vertical_cols(
                    gfx,
                    st,
                    &[col],
                    w,
                    p.height as f32,
                    fs,
                    stroke_px,
                    stroke_col,
                );
            } else {
                let text = format!("♪ {name}　·　暂无歌词");
                if let Some(base_font) = GdiFont::new(st, fs) {
                    let body_h = (body_height(st) * p.sc).min(p.height as f64) as f32;
                    let pad_x = fs * 0.9;
                    gfx.draw_outlined_raw(
                        st,
                        &text,
                        &base_font,
                        cur_col,
                        (pad_x, 0.0, (w - pad_x * 2.0).max(8.0), body_h),
                        stroke_px,
                        stroke_col,
                    );
                }
            }
        } else if !st.vertical {
            if let Some(base_font) = GdiFont::new(st, fs) {
                draw_horizontal(
                    gfx, st, p, &base_font, fs, stroke_px, stroke_col, cur_col, past_col,
                    future_col, sung_col, unsung_col,
                );
            }
        } else {
            let cur_col_v = if p.view.idx < 0 { future_col } else { cur_col };
            let cur_unsung_v = if st.word_highlight {
                unsung_col
            } else {
                cur_col_v
            };
            let sung_v = if p.view.idx < 0 { -1 } else { p.view.sung };
            let mut cols = Vec::new();
            if let Some(sub) = &p.view.sub {
                let col = sub_column_color(st, sub, future_col, past_col);
                cols.push(VCol {
                    text: sub.text.clone(),
                    color: col,
                    unsung: col,
                    sung: -1,
                });
            }
            cols.push(VCol {
                text: p.view.cur_text.clone(),
                color: if st.word_highlight && sung_v >= 0 {
                    sung_col
                } else {
                    cur_col_v
                },
                unsung: cur_unsung_v,
                sung: sung_v,
            });
            draw_vertical_cols(
                gfx,
                st,
                &cols,
                w,
                p.height as f32,
                fs,
                stroke_px,
                stroke_col,
            );
        }
    }

    if p.locked && p.badge_fade > 0.01 {
        let fade = p.badge_fade / 100.0;
        let size = BADGE_PX * p.sc;
        let bx = (p.width as f64 - size - BADGE_RIGHT * p.sc).max(2.0 * p.sc) as f32;
        let by = (BADGE_TOP * p.sc) as f32;
        let bs = size as f32;
        unsafe {
            let disc_a = ((if p.badge_hot { 0.62 } else { 0.46 }) * fade * 255.0) as u8;
            gfx.fill_ellipse(
                bx,
                by,
                bs,
                bs,
                Rgba {
                    r: 6,
                    g: 7,
                    b: 11,
                    a: disc_a,
                },
            );
            let ring_a = (fade * (if p.badge_hot { 1.0 } else { 0.86 }) * 0.55 * 255.0) as u8;
            gfx.stroke_ellipse(
                bx,
                by,
                bs,
                bs,
                Rgba {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: ring_a,
                },
                1.2 * sc,
            );
            if let Some(icon) = GdiFont::icon(13.0 * sc) {
                let ink_a = (fade * 255.0) as u8;
                gfx.draw_text_raw(
                    "\u{E72E}",
                    &icon,
                    Rgba {
                        r: 255,
                        g: 255,
                        b: 255,
                        a: ink_a,
                    },
                    (bx, by, bs, bs),
                );
            }
        }
    }
}

fn sub_column_color(st: &Style, sub: &SubView, future_col: Rgba, past_col: Rgba) -> Rgba {
    if sub.translation {
        future_col.scale_alpha(0.74).scale_alpha(0.78)
    } else if st.two_line_layout == "prev" {
        past_col.scale_alpha(0.62)
    } else {
        future_col.scale_alpha(0.74)
    }
}

unsafe fn draw_horizontal(
    gfx: &Gfx,
    st: &Style,
    p: &BodyPaint,
    base_font: &GdiFont,
    fs: f32,
    stroke_px: f32,
    stroke_col: Rgba,
    cur_col: Rgba,
    past_col: Rgba,
    future_col: Rgba,
    sung_col: Rgba,
    unsung_col: Rgba,
) {
    let w = p.width as f32;
    let pad_x = fs * 0.9;
    let rect_w = (w - pad_x * 2.0).max(8.0);
    let two = st.line_count >= 2;
    let body_h = (body_height(st) * p.sc).min(p.height as f64) as f32;
    let cur_en = if p.view.idx < 0 { future_col } else { cur_col };
    let has_sub = two && p.view.sub.is_some();
    let main_top = if has_sub {
        fs * 0.21
    } else {
        ((body_h - fs * 1.30) / 2.0).max(0.0)
    };
    let cur_rect = (pad_x, main_top, rect_w, fs * 1.30);
    if let Some(sub) = &p.view.sub {
        if two {
            let sub_y = fs * 0.21 + fs * 1.30 + fs * 0.06;
            let sub_rect = (pad_x, sub_y, rect_w, fs * 0.92);
            let sub_col = sub_column_color(st, sub, future_col, past_col);
            gfx.draw_outlined_raw(
                st, &sub.text, base_font, sub_col, sub_rect, stroke_px, stroke_col,
            );
        }
    }
    if p.view.idx < 0 {
        gfx.draw_outlined_raw(
            st,
            &p.view.cur_text,
            base_font,
            cur_en,
            cur_rect,
            stroke_px,
            stroke_col,
        );
    } else if st.word_highlight && p.view.sung >= 0 {
        gfx.draw_split(
            st,
            &p.view.cur_text,
            base_font,
            sung_col,
            unsung_col,
            cur_rect,
            p.view.sung,
            stroke_px,
            stroke_col,
        );
    } else {
        gfx.draw_outlined_raw(
            st,
            &p.view.cur_text,
            base_font,
            cur_col,
            cur_rect,
            stroke_px,
            stroke_col,
        );
    }
}

struct VCol {
    text: String,
    color: Rgba,
    unsung: Rgba,
    sung: i64,
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_vertical_cols(
    gfx: &Gfx,
    st: &Style,
    cols: &[VCol],
    w: f32,
    limit: f32,
    fs: f32,
    stroke_px: f32,
    stroke_col: Rgba,
) {
    if cols.is_empty() {
        return;
    }
    let col_w = fs * 1.22;
    let gap = col_w * 0.68;
    let total_w = col_w * cols.len() as f32 + gap * (cols.len() as f32 - 1.0);
    let x_start = (w - total_w) / 2.0;
    for (ci, col) in cols.iter().enumerate() {
        let col_x = x_start + ci as f32 * (col_w + gap);
        draw_vertical_col(
            gfx, st, &col.text, col_x, col_w, limit, col.color, col.unsung, fs, stroke_px,
            stroke_col, col.sung,
        );
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_vertical_col(
    gfx: &Gfx,
    st: &Style,
    text: &str,
    col_x: f32,
    col_w: f32,
    limit: f32,
    color: Rgba,
    unsung: Rgba,
    fs: f32,
    stroke_px: f32,
    stroke_col: Rgba,
    sung: i64,
) {
    if text.is_empty() {
        return;
    }
    let runs = split_runs(text);
    // 竖排超长句：按高度比例缩字号，最多 4 次迭代，下限 9 逻辑像素（随 DPI 放大）
    let mut fitted = fs;
    let min_fs = 9.0 * (fs / (st.font_size as f32).max(1.0)).max(1.0);
    let mut use_font: Option<Rc<GdiFont>> = None;
    for _ in 0..4 {
        let Some(font) = GdiFont::new(st, fitted) else {
            return;
        };
        let mut total = 0.0f32;
        for run in &runs {
            if run.latin {
                total += gfx.measure(&run.text, &font) * 1.12 + fitted * 0.12;
            } else {
                for ch in run.text.chars() {
                    total += if ch == ' ' {
                        fitted * 0.36
                    } else {
                        fitted * 1.16
                    };
                }
            }
        }
        if total <= limit || fitted <= min_fs {
            use_font = Some(font);
            break;
        }
        let next = (fitted * (limit / total) * 0.985).max(min_fs);
        if (fitted - next).abs() < 0.5 {
            use_font = Some(font);
            break;
        }
        fitted = next;
    }
    let Some(font) = use_font else { return };
    let mut y = fitted * 0.55;
    let mut seen = 0usize;
    let cx = col_x;
    for run in &runs {
        if run.latin {
            let sz = gfx.measure(&run.text, &font);
            let draw_w = sz * 1.12 + fitted * 0.4;
            let lit = sung < 0 || (seen as i64) < sung;
            let c = if lit { color } else { unsung };
            let mut state = 0u32;
            if GdipSaveGraphics(gfx.g, &mut state) == GpOk {
                // 行向量约定下 W = R * T：先把局部 x 轴转到屏幕下方，再平移到列起点；顺序反了文字会跑出窗口
                let _ = GdipTranslateWorldTransform(gfx.g, cx, y, MatrixOrderAppend);
                let _ = GdipRotateWorldTransform(gfx.g, 90.0, MatrixOrderPrepend);
                gfx.draw_outlined_fitted(
                    &run.text,
                    &font,
                    c,
                    (0.0, -col_w / 2.0, draw_w, col_w),
                    stroke_px,
                    stroke_col,
                );
                let _ = GdipRestoreGraphics(gfx.g, state);
            }
            y += sz * 1.12 + fitted * 0.12;
            seen += run.text.chars().count();
        } else {
            for ch in run.text.chars() {
                if ch == ' ' {
                    y += fitted * 0.36;
                    continue;
                }
                let lit = sung < 0 || (seen as i64) < sung;
                let c = if lit { color } else { unsung };
                gfx.draw_outlined_raw(
                    st,
                    &ch.to_string(),
                    &font,
                    c,
                    (cx, y - fitted * 0.5, col_w, fitted * 1.1),
                    stroke_px,
                    stroke_col,
                );
                y += fitted * 1.16;
                seen += 1;
            }
        }
    }
}

fn paint_bar(
    gfx: &mut Gfx,
    st: &Style,
    w: i32,
    h: i32,
    sc: f64,
    alpha_k: f32,
    fade: f32,
    hot: i32,
    playing: bool,
) {
    let m = bar_metrics(w as f64, sc);
    let pill = (m.pill.0, m.pill.1, m.pill.2 - m.pill.0, m.pill.3 - m.pill.1);
    unsafe {
        if fade <= 0.01 {
            // 收回时留一层极淡底，鼠标移上去还能触发 hover 唤醒
            gfx.fill_rounded(
                pill,
                m.radius,
                Rgba {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 8,
                },
            );
            return;
        }
        let a = alpha_k * fade / 100.0;
        gfx.fill_rounded(
            pill,
            m.radius,
            Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: (a * 0.80 * 255.0).round().clamp(0.0, 255.0) as u8,
            },
        );
        gfx.stroke_rounded(
            pill,
            m.radius,
            Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: (a * 0.12 * 255.0).round() as u8,
            },
            1.0 * sc as f32,
        );
        let icon_font = GdiFont::icon((12.5 * sc) as f32);
        let Some(icon_font) = icon_font else { return };
        let cur_col = Rgba::parse(&st.color_current, WHITE);
        for i in 0..6 {
            let (x0, y0, x1, y1) = m.buttons[i];
            let cx = (x0 + x1) / 2.0;
            let cy = (y0 + y1) / 2.0;
            let d = x1 - x0;
            let is_hot = hot == i as i32;
            let disc = Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: (a * if is_hot { 0.22 } else { 0.13 } * 255.0).round() as u8,
            };
            gfx.fill_ellipse(x0, y0, d, d, disc);
            let alpha_icon = a * if is_hot { 1.0 } else { 0.86 };
            let ink = if is_hot {
                cur_col
            } else {
                Rgba {
                    r: 240,
                    g: 240,
                    b: 244,
                    a: 255,
                }
            };
            let ink = ink.with_alpha((ink.a as f32 * alpha_icon).round().clamp(0.0, 255.0) as u8);
            let glyph = match i {
                0 => "\u{E892}",
                1 => {
                    if playing {
                        "\u{E769}"
                    } else {
                        "\u{E768}"
                    }
                }
                2 => "\u{E893}",
                3 => "\u{E72E}",
                4 => "\u{E713}",
                _ => "\u{E711}",
            };
            let size = d * 0.62;
            gfx.draw_text_raw(
                glyph,
                &icon_font,
                ink,
                (cx - size / 2.0, cy - size / 2.0 - d * 0.02, size, size),
            );
        }
        let _ = h;
    }
}

// ---------------- 运行期 UI 状态 ----------------

struct Ui {
    body: HWND,
    bar: HWND,
    style: Option<Style>,
    applied_ver: u64,
    shown: bool,
    scale: f64,
    body_rect: Rect,
    bar_rect: Rect,
    body_surface: Option<Surface>,
    bar_surface: Option<Surface>,
    view: View,
    lyrics_path: String,
    lyrics_ver: u64,
    lines: Vec<Line>,
    // 交互
    hover_body: bool,
    hover_bar: bool,
    leave_since: Option<Instant>,
    bar_visible: bool,
    bar_fade: f32,
    hot_btn: i32,
    dragging: bool,
    drag_start: (i32, i32),
    drag_origin: (i32, i32),
    // 锁定小锁
    locked: bool,
    badge_visible: bool,
    badge_fade: f32,
    badge_hot: bool,
    badge_last_inside: Instant,
    body_transparent: bool,
    bar_transparent: bool,
    body_painted: bool,
}

fn apply_window_transparent(hwnd: HWND, current: &mut bool, on: bool) {
    if *current == on {
        return;
    }
    *current = on;
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let want = if on {
            ex | WS_EX_TRANSPARENT.0 as isize | WS_EX_LAYERED.0 as isize
        } else {
            ex & !(WS_EX_TRANSPARENT.0 as isize)
        };
        if want != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        }
    }
}

fn monitor_work_for_window(hwnd: HWND) -> (Rect, u32) {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let dpi = GetDpiForWindow(hwnd);
            (
                Rect {
                    x: mi.rcWork.left,
                    y: mi.rcWork.top,
                    w: mi.rcWork.right - mi.rcWork.left,
                    h: mi.rcWork.bottom - mi.rcWork.top,
                },
                if dpi == 0 { 96 } else { dpi },
            )
        } else {
            (
                Rect {
                    x: 0,
                    y: 0,
                    w: 1600,
                    h: 900,
                },
                96,
            )
        }
    }
}

fn monitor_work_for_point(x: i32, y: i32) -> (Rect, u32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let mut dx = 0u32;
            let mut dy = 0u32;
            let dpi =
                if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
                    dx
                } else {
                    96
                };
            (
                Rect {
                    x: mi.rcWork.left,
                    y: mi.rcWork.top,
                    w: mi.rcWork.right - mi.rcWork.left,
                    h: mi.rcWork.bottom - mi.rcWork.top,
                },
                dpi,
            )
        } else {
            (
                Rect {
                    x: 0,
                    y: 0,
                    w: 1600,
                    h: 900,
                },
                96,
            )
        }
    }
}

fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

impl Ui {
    fn new(body: HWND, bar: HWND) -> Self {
        Self {
            body,
            bar,
            style: None,
            applied_ver: u64::MAX,
            shown: false,
            scale: 1.0,
            body_rect: Rect::default(),
            bar_rect: Rect::default(),
            body_surface: None,
            bar_surface: None,
            view: View::default(),
            lyrics_path: String::new(),
            lyrics_ver: 0,
            lines: Vec::new(),
            hover_body: false,
            hover_bar: false,
            leave_since: None,
            bar_visible: false,
            bar_fade: 0.0,
            hot_btn: -1,
            dragging: false,
            drag_start: (0, 0),
            drag_origin: (0, 0),
            locked: false,
            badge_visible: false,
            badge_fade: 0.0,
            badge_hot: false,
            badge_last_inside: Instant::now(),
            body_transparent: false,
            bar_transparent: false,
            body_painted: false,
        }
    }

    fn sync_globals(&mut self) {
        let ver = STYLE_VER.load(Ordering::Acquire);
        if ver != self.applied_ver {
            self.applied_ver = ver;
            let latest = style();
            self.apply_style(latest);
        }
        let show = SHOWN.load(Ordering::Relaxed);
        if show != self.shown {
            self.set_shown(show);
        }
    }

    fn apply_style(&mut self, new_style: Style) {
        let was_locked = self.locked;
        self.style = Some(new_style.clone());
        self.locked = new_style.locked;
        self.relayout(&new_style);
        if self.shown {
            if self.locked != was_locked {
                self.apply_lock_state(self.locked);
            }
            self.redraw_body();
            if !self.locked {
                self.redraw_bar();
            }
        }
    }

    fn set_shown(&mut self, show: bool) {
        self.shown = show;
        if show {
            if let Some(st) = self.style.clone() {
                self.relayout(&st);
            }
            self.hover_body = false;
            self.hover_bar = false;
            self.leave_since = None;
            self.hot_btn = -1;
            self.dragging = false;
            self.bar_visible = false;
            self.bar_fade = 0.0;
            self.bar_transparent = false;
            self.body_painted = false;
            self.badge_visible = false;
            self.badge_fade = 0.0;
            self.badge_hot = false;
            self.apply_lock_state(self.locked);
            self.redraw_body();
            if !self.locked {
                self.redraw_bar();
            }
            unsafe {
                let flags = SWP_NOACTIVATE
                    | SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE;
                let _ = SetWindowPos(self.body, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                let _ = ShowWindow(self.body, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(self.bar, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                let _ = ShowWindow(
                    self.bar,
                    if self.locked {
                        SW_HIDE
                    } else {
                        SW_SHOWNOACTIVATE
                    },
                );
                let _ = SetTimer(Some(self.body), TIMER_ID, 40, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.body), TIMER_ID);
                let _ = ReleaseCapture();
                let _ = ShowWindow(self.body, SW_HIDE);
                let _ = ShowWindow(self.bar, SW_HIDE);
            }
            self.dragging = false;
            self.hover_body = false;
            self.hover_bar = false;
            self.leave_since = None;
            self.hot_btn = -1;
            self.badge_visible = false;
            self.badge_fade = 0.0;
            self.badge_hot = false;
            self.bar_visible = false;
            self.bar_fade = 0.0;
            if self.body_transparent {
                self.set_body_transparent(false);
            }
            if self.bar_transparent {
                self.set_bar_transparent(false);
            }
            // 隐藏即释放 DIB/GDI+/GDI 渲染资源，重新显示时再重建
            self.body_surface = None;
            self.bar_surface = None;
            self.body_painted = false;
        }
    }

    fn apply_lock_state(&mut self, on: bool) {
        self.locked = on;
        if on {
            self.hover_bar = false;
            self.hot_btn = -1;
            self.bar_visible = false;
            self.bar_fade = 0.0;
            self.badge_visible = true;
            self.badge_fade = 100.0;
            self.badge_hot = false;
            self.badge_last_inside = Instant::now();
            if self.shown {
                self.set_body_transparent(true);
                if self.bar_transparent {
                    self.set_bar_transparent(false);
                }
                self.push_window_visible(self.bar, false);
            }
        } else {
            self.badge_visible = false;
            self.badge_fade = 0.0;
            self.badge_hot = false;
            if self.shown {
                self.set_body_transparent(false);
                if self.bar_transparent {
                    self.set_bar_transparent(false);
                }
                self.bar_visible = true;
                self.bar_fade = 100.0;
                self.push_window_visible(self.bar, true);
            }
        }
    }

    fn set_body_transparent(&mut self, on: bool) {
        apply_window_transparent(self.body, &mut self.body_transparent, on);
    }

    fn set_bar_transparent(&mut self, on: bool) {
        apply_window_transparent(self.bar, &mut self.bar_transparent, on);
    }

    fn push_window_visible(&self, hwnd: HWND, visible: bool) {
        unsafe {
            if visible {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE
                        | SWP_NOZORDER
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
                );
            } else {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    fn relayout(&mut self, st: &Style) {
        let unset = st.x == -1 && st.y == -1;
        // 新存档 x/y 是物理像素；旧逻辑坐标只在迁移时按主屏 DPI 换算一次
        let saved_phys = if unset {
            None
        } else if st.pos_physical {
            Some((st.x, st.y))
        } else {
            let (_, primary_dpi) = monitor_work_for_point(0, 0);
            let psc = primary_dpi as f64 / 96.0;
            Some((
                (st.x as f64 * psc).round() as i32,
                (st.y as f64 * psc).round() as i32,
            ))
        };
        let (work, dpi) = match saved_phys {
            Some((x, y)) => monitor_work_for_point(x, y),
            None => monitor_work_for_window(self.body),
        };
        let sc = dpi as f64 / 96.0;
        let work_w_log = work.w as f64 / sc;
        let work_h_log = work.h as f64 / sc;
        let (bw_l, bh_l) = if st.vertical {
            vertical_body_logical(st, work_w_log, work_h_log)
        } else {
            horizontal_body_logical(st, work_w_log)
        };
        let total_h_l = bh_l + BAR_H;
        let body_w = (bw_l * sc).round().max(1.0) as i32;
        let body_h = (bh_l * sc).round().max(1.0) as i32;
        let bar_h = (BAR_H * sc).round().max(1.0) as i32;
        let bar_w_l = bar_window_logical_width(work_w_log);
        let bar_w = (bar_w_l * sc).round().max(1.0) as i32;
        let total_h = body_h + bar_h;

        let (mut px, mut py) = match saved_phys {
            Some((x, y)) => (x, y),
            None => {
                let xl = if st.vertical {
                    work_w_log - bw_l - 24.0
                } else {
                    (work_w_log - bw_l) / 2.0
                };
                let yl = if st.vertical {
                    (work_h_log - total_h_l) / 2.0
                } else {
                    2.0
                };
                (
                    work.x + (xl * sc).round() as i32,
                    work.y + (yl * sc).round() as i32,
                )
            }
        };
        let max_x = work.x + (work.w - body_w).max(0);
        let max_y = work.y + (work.h - total_h).max(0);
        px = px.clamp(work.x, max_x.max(work.x));
        py = py.clamp(work.y, max_y.max(work.y));
        let bx = px + body_w / 2 - bar_w / 2;
        let bx = bx.clamp(work.x, (work.x + (work.w - bar_w).max(0)).max(work.x));
        let by = py + body_h;
        let by = by.clamp(work.y, (work.y + (work.h - bar_h).max(0)).max(work.y));

        self.scale = sc;
        self.body_rect = Rect {
            x: px,
            y: py,
            w: body_w,
            h: body_h,
        };
        self.bar_rect = Rect {
            x: bx,
            y: by,
            w: bar_w,
            h: bar_h,
        };
        // 表面按需在 redraw 里重建
        let same_body = self
            .body_surface
            .as_ref()
            .is_some_and(|s| s.w == body_w && s.h == body_h);
        if !same_body {
            self.body_surface = None;
        }
        let same_bar = self
            .bar_surface
            .as_ref()
            .is_some_and(|s| s.w == bar_w && s.h == bar_h);
        if !same_bar {
            self.bar_surface = None;
        }
    }

    fn alpha(&self, st: &Style) -> f32 {
        (255.0 * st.opacity.clamp(0.05, 1.0)).round() as f32 / 255.0
    }

    fn redraw_body(&mut self) {
        let Some(st) = self.style.clone() else { return };
        let r = self.body_rect;
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let need_new = self.body_surface.as_ref().map(|s| (s.w, s.h)) != Some((r.w, r.h));
        if need_new {
            self.body_surface = Surface::new(r.w, r.h);
        }
        let alpha = self.alpha(&st);
        let Some(surf) = self.body_surface.as_mut() else {
            return;
        };
        if self.locked {
            surf.clear();
        } else {
            surf.clear_hit();
        }
        if let Some(mut gfx) = Gfx::new(surf.gfx, surf.fmt) {
            let paint = BodyPaint {
                view: &self.view,
                width: r.w,
                height: r.h,
                sc: self.scale,
                locked: self.locked,
                badge_fade: self.badge_fade,
                badge_hot: self.badge_hot,
                alpha,
            };
            paint_body(&mut gfx, &st, &paint);
        }
        surf.flush();
        self.body_painted = true;
        surf.push(self.body, r.x, r.y);
    }

    fn redraw_bar(&mut self) {
        let Some(st) = self.style.clone() else { return };
        let r = self.bar_rect;
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let need_new = self.bar_surface.as_ref().map(|s| (s.w, s.h)) != Some((r.w, r.h));
        if need_new {
            self.bar_surface = Surface::new(r.w, r.h);
        }
        let alpha = self.alpha(&st);
        let scale = self.scale;
        let fade = self.bar_fade;
        let hot = self.hot_btn;
        let playing = self.view.playing;
        let Some(surf) = self.bar_surface.as_mut() else {
            return;
        };
        surf.clear();
        if let Some(mut gfx) = Gfx::new(surf.gfx, surf.fmt) {
            paint_bar(&mut gfx, &st, r.w, r.h, scale, alpha, fade, hot, playing);
        }
        surf.flush();
        surf.push(self.bar, r.x, r.y);
    }

    fn refresh_lyrics(&mut self, st: &Style) -> bool {
        let (title, playing, pos_ms, path) = match crate::audio::lyric_snapshot() {
            Some(v) => v,
            None => (String::new(), false, 0u64, String::new()),
        };
        let ver = crate::lyric::cache_version();
        let reload = path != self.lyrics_path || ver != self.lyrics_ver;
        if reload {
            let txt = if path.is_empty() {
                String::new()
            } else {
                crate::lyric::text_for(&path).0
            };
            self.lines = parse(&txt);
            self.lyrics_path = path;
            // 存调用前的版本：若本次 text_for 自己写入缓存或并发在线歌词到达，下一拍还会重读一次
            self.lyrics_ver = ver;
        }
        if self.lines.is_empty() {
            let v = View {
                playing,
                title,
                ..View::default()
            };
            if v == self.view {
                return false;
            }
            self.view = v;
            return true;
        }
        let idx = self
            .lines
            .iter()
            .rposition(|l| l.t <= pos_ms)
            .map(|i| i as i64)
            .unwrap_or(-1);
        let cur_i = idx.max(0) as usize;
        let cur = &self.lines[cur_i];
        let sung = if idx < 0 || !st.word_highlight {
            -1
        } else {
            sung_chars(cur, pos_ms)
        };
        let sub_ref: Option<(&str, bool)> = if st.line_count >= 2 {
            if st.show_translation && !cur.tr.is_empty() {
                Some((cur.tr.as_str(), true))
            } else {
                let sec = if st.two_line_layout == "prev" {
                    cur_i as i64 - 1
                } else {
                    cur_i as i64 + 1
                };
                if sec >= 0 && (sec as usize) < self.lines.len() {
                    Some((self.lines[sec as usize].text.as_str(), false))
                } else {
                    None
                }
            }
        } else {
            None
        };
        let sub_same = match (&self.view.sub, sub_ref) {
            (None, None) => true,
            (Some(s), Some((text, translation))) => s.text == text && s.translation == translation,
            _ => false,
        };
        if !reload
            && self.view.has
            && self.view.idx == idx
            && self.view.sung == sung
            && self.view.playing == playing
            && self.view.title == title
            && self.view.cur_text == cur.text
            && sub_same
        {
            return false;
        }
        let cur_text = cur.text.clone();
        let sub = sub_ref.map(|(text, translation)| SubView {
            text: text.to_string(),
            translation,
        });
        self.view = View {
            has: true,
            idx,
            cur_text,
            sung,
            sub,
            playing,
            title,
        };
        true
    }

    fn tick(&mut self, now: Instant) {
        self.sync_globals();
        if !self.shown {
            return;
        }
        let Some(st) = self.style.clone() else { return };
        let mut body_dirty = false;
        let mut bar_dirty = false;
        let was_playing = self.view.playing;
        if self.refresh_lyrics(&st) {
            body_dirty = true;
            if self.view.playing != was_playing {
                bar_dirty = true;
            }
        }
        if self.locked {
            let (cx, cy) = cursor_pos();
            let size = BADGE_PX * self.scale;
            let bx =
                (self.body_rect.w as f64 - size - BADGE_RIGHT * self.scale).max(2.0 * self.scale);
            let by = BADGE_TOP * self.scale;
            let badge = Rect {
                x: self.body_rect.x + bx.round() as i32 - BADGE_PAD,
                y: self.body_rect.y + by.round() as i32 - BADGE_PAD,
                w: (size.round() as i32) + BADGE_PAD * 2,
                h: (size.round() as i32) + BADGE_PAD * 2,
            };
            let inside = intersect_point(&self.body_rect, (cx, cy));
            if inside {
                self.badge_last_inside = now;
                self.badge_visible = true;
            }
            let over_badge = intersect_point(&badge, (cx, cy));
            if !over_badge
                && self.badge_visible
                && st.bar_auto_hide
                && now.duration_since(self.badge_last_inside) > Duration::from_millis(1300)
            {
                self.badge_visible = false;
            }
            if over_badge != self.badge_hot {
                self.badge_hot = over_badge;
                body_dirty = true;
            }
            self.set_body_transparent(!over_badge);
            let target = if self.badge_visible { 100.0 } else { 0.0 };
            if (self.badge_fade - target).abs() > 0.01 {
                if target > self.badge_fade {
                    self.badge_fade = (self.badge_fade + 50.0).min(100.0);
                } else {
                    self.badge_fade = (self.badge_fade - 30.0).max(0.0);
                }
                body_dirty = true;
            }
        } else {
            if !st.bar_auto_hide {
                self.bar_visible = true;
            }
            if self.bar_visible
                && st.bar_auto_hide
                && !self.hover_body
                && !self.hover_bar
                && !self.dragging
            {
                match self.leave_since {
                    Some(since) if now.duration_since(since) > Duration::from_millis(160) => {
                        self.bar_visible = false;
                        self.leave_since = None;
                    }
                    Some(_) => {}
                    None => self.leave_since = Some(now),
                }
            } else {
                self.leave_since = None;
            }
            let target = if self.bar_visible || !st.bar_auto_hide {
                100.0
            } else {
                0.0
            };
            if (self.bar_fade - target).abs() > 0.01 {
                if target > self.bar_fade {
                    self.bar_fade = (self.bar_fade + 40.0).min(100.0);
                } else {
                    self.bar_fade = (self.bar_fade - 22.0).max(0.0);
                }
                bar_dirty = true;
            }
            // 完全淡出后控制条整窗穿透，不再吃掉下方窗口的点击；悬停正文唤醒时恢复可交互
            let want_transparent = self.bar_fade <= 0.01;
            if want_transparent != self.bar_transparent {
                self.set_bar_transparent(want_transparent);
            }
            // 悬停在哪枚按钮
            let hot = if self.bar_fade > 50.0 {
                let (cx, cy) = cursor_pos();
                let lx = cx - self.bar_rect.x;
                let ly = cy - self.bar_rect.y;
                if lx >= 0 && ly >= 0 && lx < self.bar_rect.w && ly < self.bar_rect.h {
                    let m = bar_metrics(self.bar_rect.w as f64, self.scale);
                    let mut found = -1;
                    for (i, b) in m.buttons.iter().enumerate() {
                        if (lx as f32) >= b.0
                            && (lx as f32) < b.2
                            && (ly as f32) >= b.1
                            && (ly as f32) < b.3
                        {
                            found = i as i32;
                            break;
                        }
                    }
                    found
                } else {
                    -1
                }
            } else {
                -1
            };
            if hot != self.hot_btn {
                self.hot_btn = hot;
                bar_dirty = true;
            }
        }
        if body_dirty {
            self.redraw_body();
        }
        if bar_dirty && !self.locked {
            self.redraw_bar();
        }
    }

    fn wake_bar(&mut self) {
        if self.locked {
            return;
        }
        if self.bar_transparent {
            self.set_bar_transparent(false);
        }
        let changed = !self.bar_visible || self.bar_fade < 100.0;
        self.bar_visible = true;
        self.bar_fade = 100.0;
        self.leave_since = None;
        if changed {
            self.redraw_bar();
        }
    }

    fn button_at(&self, lx: i32, ly: i32) -> i32 {
        let m = bar_metrics(self.bar_rect.w as f64, self.scale);
        for (i, b) in m.buttons.iter().enumerate() {
            if (lx as f32) >= b.0 && (lx as f32) < b.2 && (ly as f32) >= b.1 && (ly as f32) < b.3 {
                return i as i32;
            }
        }
        -1
    }

    fn change_lock(&mut self, on: bool) {
        if self.locked == on {
            return;
        }
        if !mutate_style(|st| st.locked = on) {
            return;
        }
        save_style();
        let ver = STYLE_VER.fetch_add(1, Ordering::AcqRel) + 1;
        self.applied_ver = ver;
        let latest = style();
        self.apply_lock_state(latest.locked);
        self.style = Some(latest);
        self.redraw_body();
        if !self.locked {
            self.redraw_bar();
        }
        if let Some(app) = APP.get() {
            let _ = app.emit("dm://lyric-style", style_json());
        }
    }

    fn unlock_now(&mut self) {
        self.change_lock(false);
    }

    fn lock_now(&mut self) {
        self.change_lock(true);
    }

    fn drag_move(&mut self, cursor: (i32, i32)) {
        let nx = self.drag_origin.0 + (cursor.0 - self.drag_start.0);
        let ny = self.drag_origin.1 + (cursor.1 - self.drag_start.1);
        self.body_rect.x = nx;
        self.body_rect.y = ny;
        let (work, _dpi) =
            monitor_work_for_point(nx + self.body_rect.w / 2, ny + self.body_rect.h / 2);
        let bx = nx + self.body_rect.w / 2 - self.bar_rect.w / 2;
        let bx = bx.clamp(
            work.x,
            (work.x + (work.w - self.bar_rect.w).max(0)).max(work.x),
        );
        let by = ny + self.body_rect.h;
        let by = by.clamp(
            work.y,
            (work.y + (work.h - self.bar_rect.h).max(0)).max(work.y),
        );
        self.bar_rect.x = bx;
        self.bar_rect.y = by;
        if let Some(s) = &self.body_surface {
            s.push(self.body, nx, ny);
        }
        if let Some(s) = &self.bar_surface {
            if self.bar_visible || !self.locked {
                s.push(self.bar, bx, by);
            }
        }
    }

    fn drag_end(&mut self) {
        self.dragging = false;
        unsafe {
            let _ = ReleaseCapture();
        }
        // 单击未移动不写盘、不重排
        if self.body_rect.x == self.drag_origin.0 && self.body_rect.y == self.drag_origin.1 {
            return;
        }
        let (work, _dpi) = monitor_work_for_point(
            self.body_rect.x + self.body_rect.w / 2,
            self.body_rect.y + self.body_rect.h / 2,
        );
        let max_x = work.x + (work.w - self.body_rect.w).max(0);
        let max_y = work.y + (work.h - (self.body_rect.h + self.bar_rect.h)).max(0);
        self.body_rect.x = self.body_rect.x.clamp(work.x, max_x.max(work.x));
        self.body_rect.y = self.body_rect.y.clamp(work.y, max_y.max(work.y));
        let bx = self.body_rect.x + self.body_rect.w / 2 - self.bar_rect.w / 2;
        let bx = bx.clamp(
            work.x,
            (work.x + (work.w - self.bar_rect.w).max(0)).max(work.x),
        );
        let by = self.body_rect.y + self.body_rect.h;
        let by = by.clamp(
            work.y,
            (work.y + (work.h - self.bar_rect.h).max(0)).max(work.y),
        );
        self.bar_rect.x = bx;
        self.bar_rect.y = by;
        let (fx, fy) = (self.body_rect.x, self.body_rect.y);
        let _ = mutate_style(|st| {
            st.x = fx;
            st.y = fy;
            st.pos_physical = true;
        });
        // 按落点所在屏的 DPI 重新排版（跨混合 DPI 屏拖动后尺寸/缩放跟随新屏）
        let latest = style();
        self.relayout(&latest);
        if self.body_rect.x != fx || self.body_rect.y != fy {
            let (mx, my) = (self.body_rect.x, self.body_rect.y);
            let _ = mutate_style(|st| {
                st.x = mx;
                st.y = my;
                st.pos_physical = true;
            });
        }
        save_style();
        self.applied_ver = STYLE_VER.fetch_add(1, Ordering::AcqRel) + 1;
        self.style = Some(style());
        if self.body_surface.is_none() {
            self.redraw_body();
        } else if let Some(s) = &self.body_surface {
            s.push(self.body, self.body_rect.x, self.body_rect.y);
        }
        if !self.locked {
            if self.bar_surface.is_none() {
                self.redraw_bar();
            } else if let Some(s) = &self.bar_surface {
                s.push(self.bar, self.bar_rect.x, self.bar_rect.y);
            }
        }
    }
}

// ---------------- 消息处理 ----------------

fn track_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

unsafe fn on_body_message(ui: &mut Ui, msg: u32, wp: WPARAM, _lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_APP_REFRESH => ui.tick(Instant::now()),
        WM_TIMER => {
            if wp.0 == TIMER_ID {
                ui.tick(Instant::now());
            }
        }
        WM_DPICHANGED => {
            if ui.dragging {
                return Some(LRESULT(0));
            }
            ui.sync_globals();
            if let Some(st) = ui.style.clone() {
                ui.relayout(&st);
                if ui.shown {
                    ui.redraw_body();
                    if !ui.locked {
                        ui.redraw_bar();
                    }
                }
            }
        }
        WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_MOUSEMOVE => {
            let (cx, cy) = cursor_pos();
            if ui.dragging && !ui.locked {
                ui.drag_move((cx, cy));
                return Some(LRESULT(0));
            }
            if !ui.hover_body {
                ui.hover_body = true;
                track_leave(ui.body);
            }
            if !ui.locked {
                ui.wake_bar();
            }
        }
        WM_MOUSELEAVE => {
            ui.hover_body = false;
            if ui.leave_since.is_none() {
                ui.leave_since = Some(Instant::now());
            }
        }
        WM_LBUTTONDOWN => {
            if ui.locked {
                let (cx, cy) = cursor_pos();
                let size = BADGE_PX * ui.scale;
                let bx =
                    (ui.body_rect.w as f64 - size - BADGE_RIGHT * ui.scale).max(2.0 * ui.scale);
                let by = BADGE_TOP * ui.scale;
                let badge = Rect {
                    x: ui.body_rect.x + bx.round() as i32 - BADGE_PAD,
                    y: ui.body_rect.y + by.round() as i32 - BADGE_PAD,
                    w: (size.round() as i32) + BADGE_PAD * 2,
                    h: (size.round() as i32) + BADGE_PAD * 2,
                };
                if intersect_point(&badge, (cx, cy)) {
                    ui.unlock_now();
                }
                return Some(LRESULT(0));
            }
            let (cx, cy) = cursor_pos();
            ui.dragging = true;
            ui.drag_start = (cx, cy);
            ui.drag_origin = (ui.body_rect.x, ui.body_rect.y);
            SetCapture(ui.body);
            ui.hover_body = true;
            track_leave(ui.body);
            ui.wake_bar();
            return Some(LRESULT(0));
        }
        WM_LBUTTONUP => {
            if ui.dragging {
                ui.drag_end();
            }
        }
        WM_CAPTURECHANGED => {
            if ui.dragging {
                ui.drag_end();
            }
        }
        WM_LBUTTONDBLCLK => {
            if !ui.locked {
                if let Some(app) = APP.get() {
                    open_settings(app);
                }
            }
        }
        WM_MOUSEWHEEL => {
            if !ui.locked {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
                if let Some(app) = APP.get() {
                    if let Some(m) = app.get_webview_window("main") {
                        crate::audio::bump_volume(&m, if delta > 0 { 4 } else { -4 });
                    }
                }
            }
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

unsafe fn on_bar_message(ui: &mut Ui, msg: u32, wp: WPARAM, _lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_MOUSEMOVE => {
            if !ui.hover_bar {
                ui.hover_bar = true;
                track_leave(ui.bar);
            }
            ui.wake_bar();
            let (cx, cy) = cursor_pos();
            let hot = ui.button_at(cx - ui.bar_rect.x, cy - ui.bar_rect.y);
            if hot != ui.hot_btn {
                ui.hot_btn = hot;
                ui.redraw_bar();
            }
        }
        WM_MOUSELEAVE => {
            ui.hover_bar = false;
            if ui.hot_btn != -1 {
                ui.hot_btn = -1;
                ui.redraw_bar();
            }
            if ui.leave_since.is_none() {
                ui.leave_since = Some(Instant::now());
            }
        }
        WM_MOUSEWHEEL => {
            if !ui.locked {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
                if let Some(app) = APP.get() {
                    if let Some(m) = app.get_webview_window("main") {
                        crate::audio::bump_volume(&m, if delta > 0 { 4 } else { -4 });
                    }
                }
            }
            return Some(LRESULT(0));
        }
        WM_LBUTTONDOWN => {
            if ui.locked {
                return Some(LRESULT(0));
            }
            let (cx, cy) = cursor_pos();
            let btn = ui.button_at(cx - ui.bar_rect.x, cy - ui.bar_rect.y);
            match btn {
                0 => {
                    if let Some(app) = APP.get() {
                        if let Some(m) = app.get_webview_window("main") {
                            crate::library::step(&m, -1);
                        }
                    }
                }
                1 => {
                    if let Some(app) = APP.get() {
                        if let Some(m) = app.get_webview_window("main") {
                            crate::audio::toggle(&m);
                        }
                    }
                }
                2 => {
                    if let Some(app) = APP.get() {
                        if let Some(m) = app.get_webview_window("main") {
                            crate::library::step(&m, 1);
                        }
                    }
                }
                3 => ui.lock_now(),
                4 => {
                    if let Some(app) = APP.get() {
                        open_settings(app);
                    }
                }
                5 => hide(),
                _ => {}
            }
            return Some(LRESULT(0));
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = UI.with(|cell| {
        // ShowWindow/SetWindowPos/SetCapture 等会同步回调窗口过程；重入时交给系统默认处理，
        // 不能让 RefCell 二次借用 panic
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let Some(ui) = guard.as_mut() else {
            return None;
        };
        if hwnd == ui.body {
            on_body_message(ui, msg, wp, lp)
        } else if hwnd == ui.bar {
            on_bar_message(ui, msg, wp, lp)
        } else {
            None
        }
    });
    match r {
        Some(v) => v,
        None => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

// ---------------- 建窗与线程 ----------------

fn register_class() -> bool {
    unsafe {
        let hinst: HINSTANCE = match GetModuleHandleW(None) {
            Ok(h) => h.into(),
            Err(_) => return false,
        };
        let cursor = LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_ARROW)
            .unwrap_or_default();
        let class_w = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: Default::default(),
            hCursor: cursor,
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR(null()),
            lpszClassName: PCWSTR(class_w.as_ptr()),
            hIconSm: Default::default(),
        };
        RegisterClassExW(&wc) != 0
    }
}

fn create_layered_window(class: &str) -> Option<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let wc = wide(class);
        let title = wide("梦之音乐 · 桌面歌词");
        CreateWindowExW(
            ex,
            PCWSTR(wc.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .ok()
    }
}

fn lyric_thread() {
    unsafe {
        // 歌词线程必须自己声明 Per-Monitor V2，否则无 DPI 感知的窗口拿到 96 DPI 的虚拟坐标
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !register_class() {
            return;
        }
        let Some(body) = create_layered_window(CLASS_NAME) else {
            return;
        };
        let Some(bar) = create_layered_window(CLASS_NAME) else {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(body);
            return;
        };
        BODY_HWND.store(body.0 as isize, Ordering::Release);
        let ui = Ui::new(body, bar);
        UI.with(|c| *c.borrow_mut() = Some(ui));
        // 初始把样式/显隐同步一次
        UI.with(|c| {
            if let Some(ui) = c.borrow_mut().as_mut() {
                ui.sync_globals();
            }
        });
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    // 设置窗同样先建好藏着：在命令里现建窗口会把主线程卡住（build 等事件循环），
    // 表现就是弹出一个空白窗、invoke 不返回。这里跟迷你条一个做法。
    if let Ok(w) =
        WebviewWindowBuilder::new(app, LBL_SET, WebviewUrl::App("desklyric-set.html".into()))
            .title("桌面歌词设置")
            .inner_size(460.0, 640.0)
            .resizable(false)
            .always_on_top(true)
            .visible(false)
            .center()
            .initialization_script(crate::bridge::SHIM_JS)
            .build()
    {
        // 点系统标题栏 × 只隐藏不销毁，之后桌面歌词/控制条的设置按钮仍能重新打开
        let wc = w.clone();
        w.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = wc.hide();
            }
        });
    }
    let _ = std::thread::Builder::new()
        .name("desklyric".into())
        .spawn(lyric_thread);
}

// ---------------- 对外开关与命令 ----------------

pub fn toggle(app: &AppHandle) -> bool {
    let on = !SHOWN.load(Ordering::Relaxed);
    SHOWN.store(on, Ordering::Relaxed);
    wake();
    if on {
        if let Some(w) = app.get_webview_window(LBL_SET) {
            let _ = w.emit("dm://lyric-style", style_json());
        }
    }
    let _ = app.emit("dm://msg", json!({ "type": "desktop-lyric", "on": on }));
    on
}

pub fn hide() {
    SHOWN.store(false, Ordering::Relaxed);
    wake();
    if let Some(app) = APP.get() {
        let _ = app.emit("dm://msg", json!({ "type": "desktop-lyric", "on": false }));
    }
}

pub fn set_locked(on: bool) {
    if !mutate_style(|st| st.locked = on) {
        return;
    }
    save_style();
    bump_style();
    if let Some(app) = APP.get() {
        let _ = app.emit("dm://lyric-style", style_json());
    }
}

pub fn style_json() -> Value {
    serde_json::to_value(style()).unwrap_or(Value::Null)
}

/// 设置窗与主窗口都改这一份：合并字段 → 落盘 → 通知原生歌词线程
#[tauri::command]
pub fn lyric_style(app: AppHandle, value: Value) -> Value {
    let changed = value.as_object().is_some_and(|src| {
        let mut st = STYLE.lock().unwrap_or_else(|e| e.into_inner());
        let before = st.clone();
        let mut merged: Value = serde_json::to_value(&*st).unwrap_or(Value::Null);
        if let Some(dst) = merged.as_object_mut() {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        if let Ok(mut next) = serde_json::from_value::<Style>(merged) {
            next.sanitize();
            *st = next;
        }
        *st != before
    });
    if changed {
        save_style();
        bump_style();
        let _ = app.emit("dm://lyric-style", style_json());
    }
    style_json()
}

/// 设置窗打开时读当前样式（空对象合并 = 不改）
#[tauri::command]
pub fn lyric_style_get() -> Value {
    style_json()
}

pub fn open_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(LBL_SET) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[tauri::command]
pub fn lyric_settings_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window(LBL_SET) {
        let _ = w.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lrc_and_translation() {
        let txt =
            "[00:01.00]第一句\n[00:01.00]first\n[00:05.50]<00:05.50>逐<00:06.00>字<00:06.50>歌词\n";
        let lines = parse(txt);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].t, 1000);
        assert_eq!(lines[0].text, "第一句");
        assert_eq!(lines[0].tr, "first");
        assert_eq!(lines[1].t, 5500);
        assert_eq!(lines[1].text, "逐字歌词");
        assert_eq!(lines[1].words, vec![(5500, 0), (6000, 1), (6500, 2)]);
    }

    #[test]
    fn split_runs_keeps_latin_and_cjk_upright_rules() {
        let runs = split_runs("你好 Big World 2026");
        assert_eq!(
            runs,
            vec![
                Run {
                    text: "你好".into(),
                    latin: false
                },
                Run {
                    text: "Big World".into(),
                    latin: true
                },
                Run {
                    text: "2026".into(),
                    latin: false
                },
            ]
        );
        // 空格只在英文词之间保留；中文标点、数字逐字正立（由绘制层逐字处理）
        let runs2 = split_runs("A，B C");
        assert_eq!(
            runs2,
            vec![
                Run {
                    text: "A".into(),
                    latin: true
                },
                Run {
                    text: "，".into(),
                    latin: false
                },
                Run {
                    text: "B C".into(),
                    latin: true
                },
            ]
        );
    }

    #[test]
    fn sung_chars_counts_started_tokens() {
        let l = Line {
            t: 0,
            text: "一二三".into(),
            words: vec![(0, 0), (100, 1), (200, 2)],
            tr: String::new(),
        };
        assert_eq!(sung_chars(&l, 0), 1);
        assert_eq!(sung_chars(&l, 150), 2);
        assert_eq!(sung_chars(&l, 300), 3);
        assert_eq!(sung_chars(&l, 0) as usize, 1);
        let whole = Line {
            t: 0,
            text: "整句".into(),
            words: vec![],
            tr: String::new(),
        };
        assert_eq!(sung_chars(&whole, 999), -1);
    }

    #[test]
    fn bar_metrics_contain_all_six_buttons() {
        // 正常宽度：六枚 32px 按钮 + 5*7 间距，胶囊左右各留 14px
        let sc = 1.0;
        let w = bar_window_logical_width(1600.0);
        assert_eq!(w, 259.0);
        let m = bar_metrics(w, sc);
        let (pl, pt, pr, pb) = m.pill;
        assert!(m.pill.0 == 2.0 && m.pill.1 == 2.0 && m.pill.2 == 257.0 && pb > m.buttons[0].3);
        for (i, b) in m.buttons.iter().enumerate() {
            assert!(
                b.0 >= pl && b.2 <= pr,
                "btn {i} x out of pill: {b:?} pill={:?}",
                m.pill
            );
            assert!(b.1 >= pt && b.3 <= pb, "btn {i} y out of pill");
            if i > 0 {
                assert!(b.0 - m.buttons[i - 1].2 >= 6.9, "gap too small");
            }
        }
        // 最左/最右按钮到胶囊边有 14 逻辑像素内边距
        assert!((m.buttons[0].0 - pl - 14.0).abs() < 0.01);
        assert!((pr - m.buttons[5].2 - 14.0).abs() < 0.01);

        // 竖排窄单行/双行：之前出圈的场景，六枚按钮都必须在 150% 缩放下也被包住
        for fs in [20.0, 30.0, 48.0] {
            for two in [1, 2] {
                let mut st = Style::default();
                st.vertical = true;
                st.font_size = fs;
                st.line_count = two;
                let (bw, _bh) = vertical_body_logical(&st, 1280.0, 720.0);
                let bar_w_log = bar_window_logical_width(1280.0);
                assert!(
                    bar_w_log >= 259.0,
                    "bar wider than old narrow lyric window, body_w={bw}"
                );
                let _ = bw;
            }
        }
        // 极端窄工作区：压缩按钮后首尾仍在胶囊内
        let sc2 = 1.5;
        let w_phys = (bar_window_logical_width(160.0) * sc2).round();
        let m2 = bar_metrics(w_phys, sc2);
        for b in m2.buttons {
            assert!(
                b.0 >= m2.pill.0 && b.2 <= m2.pill.2,
                "narrow screen btn out: {b:?} pill={:?}",
                m2.pill
            );
        }
    }

    #[test]
    fn vertical_layout_fits_in_body_and_bar_is_not_cropped() {
        let mut st = Style::default();
        st.vertical = true;
        st.font_size = 30.0;
        st.line_count = 1;
        let (bw, bh) = vertical_body_logical(&st, 1280.0, 720.0);
        assert!(bw >= 100.0 && bh > 300.0);
        let bar_w = bar_window_logical_width(1280.0);
        // 竖排正文窗口宽度 vs 控制条窗口：控制条独立窗口，不再被正文宽度裁切
        assert!(bar_w > bw);
        let sc = 1.5;
        let m = bar_metrics((bar_w * sc).round(), sc);
        assert!(m.buttons[0].0 >= m.pill.0 && m.buttons[5].2 <= m.pill.2);
        assert!(
            (m.buttons[5].2 - m.buttons[0].0 - (6.0 * 32.0 + 5.0 * 7.0) * (sc as f32)).abs() < 0.5
        );
    }

    #[test]
    fn style_sanitize_clamps_values_and_keeps_negative_position() {
        let mut st = Style::default();
        st.font_size = 9999.0;
        st.stroke_width = -3.0;
        st.opacity = 7.0;
        st.width_ratio = 0.01;
        st.line_count = 9;
        st.two_line_layout = "bad".into();
        st.font_family = "   ".into();
        st.x = -1920;
        st.y = 120;
        st.sanitize();
        assert_eq!(st.font_size, 200.0);
        assert_eq!(st.stroke_width, 0.0);
        assert_eq!(st.opacity, 1.0);
        assert_eq!(st.width_ratio, 0.28);
        assert_eq!(st.line_count, 2);
        assert_eq!(st.two_line_layout, "next");
        assert_eq!(st.font_family, "Microsoft YaHei UI");
        assert_eq!((st.x, st.y), (-1920, 120));

        let mut unsets = Style::default();
        unsets.font_size = 2.0;
        unsets.line_count = 0;
        unsets.x = -1;
        unsets.y = -1;
        unsets.sanitize();
        assert_eq!(unsets.font_size, 8.0);
        assert_eq!(unsets.line_count, 1);
        assert_eq!((unsets.x, unsets.y), (-1, -1));
        assert!(!unsets.pos_physical);
    }

    #[test]
    fn old_style_json_defaults_pos_physical_false() {
        let mut v = serde_json::to_value(Style::default()).unwrap();
        v.as_object_mut().unwrap().remove("posPhysical");
        let st: Style = serde_json::from_value(v).unwrap();
        assert!(!st.pos_physical);

        let mut st = Style::default();
        st.x = -2560;
        st.y = -40;
        st.pos_physical = true;
        let round: Style = serde_json::from_value(serde_json::to_value(&st).unwrap()).unwrap();
        assert_eq!((round.x, round.y, round.pos_physical), (-2560, -40, true));
    }
}
