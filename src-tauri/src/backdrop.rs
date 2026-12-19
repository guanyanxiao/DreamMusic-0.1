//! 系统级透明：把客户区交给 DWM 合成，网页里的透明背景才能真正透出桌面。
//!
//! WebView2 是独立子窗口，窗口级 opacity 管不到它，只能走 DWM 的系统背景层
//! （对应 C# 的 `ShellWindow.SetBackdrop`）：
//! - `glass`：客户区彻底透出桌面 —— 不糊、不染色
//! - `mica` ：Win11 22H2 起的系统云母材质
//! - `none` ：撤掉玻璃，客户区还原成实心
//!
//! 三个坑（都实测过，缺一个就是"半透明"、"纯黑"或者"顶上多一条蓝条"）：
//! 1. 窗口不能带系统边框位。tao 的 `decorations(false)` 只把边框藏起来，样式里仍然
//!    带着 WS_CAPTION / WS_THICKFRAME / WS_SYSMENU / WS_MINIMIZEBOX；只要其中有边框类
//!    的位，一旦 extend frame，Win11 就把顶部当标题栏，画出一条带强调色的系统标题栏
//!    （原生 — ▢ ✕，和前端的按钮重叠），客户区还被当玻璃边框糊成亚克力。
//!    C# 版是 FormBorderStyle.None，样式里这些位一个都没有，同样的 DWM 代码在那边原样透出。
//! 2. tao 每次窗口状态变化（最小化/还原/最大化）都会用自己缓存的样式位重写
//!    `GWL_STYLE`，这些位又回来了。所以要挂子类过程：`WM_STYLECHANGING` 里直接改掉
//!    待写入的 style_new，`WM_SIZE`/`WM_WINDOWPOSCHANGED` 之后再兜一次。
//! 4. wry 建窗时还会挂一层 acrylic 强调色策略，DWM 因此给客户区加"模糊 + 17% 压暗"，
//!    透明像素只有 83% 透光。必须用 `SetWindowCompositionAttribute` 把它置 0。
//! 3. `glass` 不是"什么都不做"。只 extend frame 不挂玻璃，DWM 会把客户区填成纯黑；
//!    必须 `DwmEnableBlurBehindWindow` + 空区域，这才是"标记成玻璃、但不要模糊"。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

#[repr(C)]
struct AccentPolicy {
    state: i32,
    flags: i32,
    color: u32,
    animation: i32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attribute: u32,
    data: *mut AccentPolicy,
    size: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> usize;
}

/// `SetWindowCompositionAttribute` 是未文档化导出，导入库里没有这个符号，
/// 只能在运行时从 user32 里取地址（拿不到就静默跳过，透明降级为旧表现）。
fn set_window_composition(hwnd: isize, data: *mut WindowCompositionAttribData) -> bool {
    static ADDR: AtomicUsize = AtomicUsize::new(0);
    let mut addr = ADDR.load(Ordering::Relaxed);
    if addr == 0 {
        unsafe {
            let m = GetModuleHandleA(b"user32.dll\0".as_ptr());
            if m == 0 {
                return false;
            }
            addr = GetProcAddress(m, b"SetWindowCompositionAttribute\0".as_ptr());
            if addr == 0 {
                return false;
            }
        }
        ADDR.store(addr, Ordering::Relaxed);
    }
    let f: unsafe extern "system" fn(isize, *mut WindowCompositionAttribData) -> i32 =
        unsafe { std::mem::transmute(addr) };
    unsafe { f(hwnd, data) != 0 }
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
const WCA_ACCENT_POLICY: u32 = 19;

const GWL_STYLE: i32 = -16;
/// C# 版是 `FormBorderStyle.None`，样式里没有这些位；tao 建窗口时全带上。
/// 带着它们，窗口一旦 extend frame，Win11 就会把顶部当成标题栏画一条带强调色的
/// 系统标题栏（原生 — ▢ ✕），并且把客户区当玻璃边框糊成亚克力。
const WS_CAPTION: isize = 0x00C0_0000;
const WS_THICKFRAME: isize = 0x0004_0000;
const WS_SYSMENU: isize = 0x0008_0000;
const WS_MINIMIZEBOX: isize = 0x0002_0000;
const WS_CLIPCHILDREN: isize = 0x0200_0000;
const FRAME_BITS: isize = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_FRAMECHANGED: u32 = 0x0020;

const WM_ERASEBKGND: u32 = 0x0014;
const WM_SIZE: u32 = 0x0005;
const WM_WINDOWPOSCHANGED: u32 = 0x0047;
const WM_STYLECHANGING: u32 = 0x007C;

/// `STYLESTRUCT`，GWL_STYLE 的改写在 WM_STYLECHANGING 里就能拦下。
#[repr(C)]
struct StyleStruct {
    style_old: u32,
    style_new: u32,
}

static FIXING: AtomicBool = AtomicBool::new(false);

/// 摘掉系统边框/标题栏样式位，窗口才不会被 DWM 当成带标题栏的玻璃框；
/// 顺手补上 WS_CLIPCHILDREN（C# 那版 Form 天生带，tao 不带）。
fn drop_frame(hwnd: isize) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let want = (style & !FRAME_BITS) | WS_CLIPCHILDREN;
        if want == style {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, want);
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
    // 客户区一律不画底。C# 那版是 SetStyle(Opaque, UserPaint) + 空 OnPaintBackground，
    // 即"窗口自己一笔都不画"，客户区才能原样透出桌面；tao 的窗口会走 DefWindowProc 把
    // 类背景刷上去，黑底被 DWM 按玻璃合成后就变成一层约 17% 的压暗（读 211 而不是 255）。
    if msg == WM_ERASEBKGND {
        return 1;
    }
    // tao 在最大化/还原时会按自己的缓存重写 GWL_STYLE。在 WM_STYLECHANGING 阶段就把
    // 系统边框位抹掉，这次改写从一开始就不生效，不会"先画出蓝条再被摘掉"。
    if msg == WM_STYLECHANGING && wp as i32 == GWL_STYLE && lp != 0 {
        let ss = lp as *mut StyleStruct;
        (*ss).style_new =
            ((*ss).style_new & !(FRAME_BITS as u32)) | (WS_CLIPCHILDREN as u32);
    }
    let r = DefSubclassProc(hwnd, msg, wp, lp);
    if msg == WM_WINDOWPOSCHANGED || msg == WM_SIZE {
        if !FIXING.swap(true, Ordering::SeqCst) {
            drop_frame(hwnd);
            kill_accent(hwnd);
            FIXING.store(false, Ordering::SeqCst);
        }
    }
    r
}

/// 关掉窗口上的"强调色模糊"（acrylic）。这是本轮抓到的真凶：
/// Tauri/wry 建窗时给窗口挂了一层 `SetWindowCompositionAttribute` 的 acrylic 策略，
/// DWM 就在客户区背后画"模糊 + 暗色染色"，透明像素只剩约 83% 透光（纯洋红读 211），
/// 近边缘还带一圈糊掉的影子——用户看到的"半透明"就是它，跟页面 CSS 一点关系没有。
/// 运行时置 `ACCENT_STATE = 0` 后，同一位置立刻读回 255 纯透，实测可逆、无副作用。
fn kill_accent(hwnd: isize) {
    let mut policy = AccentPolicy {
        state: 0,
        flags: 0,
        color: 0,
        animation: 0,
    };
    let mut data = WindowCompositionAttribData {
        attribute: WCA_ACCENT_POLICY,
        data: &mut policy,
        size: std::mem::size_of::<AccentPolicy>(),
    };
    set_window_composition(hwnd, &mut data);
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
    // 绝不能 extend frame。只要 extend，DWM 就把客户区顶部当标题栏：用强调色画一条
    // 系统标题栏（窗口标题"梦之音乐"顶在左上角，就是那条蓝条），并且把整块客户区
    // 按玻璃边框合成——实测透光率只剩 83%、带模糊和染色，就是"半透明"的来源。
    // 真正的百分百透明只有一条路：不 extend，只留 blur-behind + 空区域，
    // 让 DWM 把 alpha=0 的像素原样透出桌面（tao 建透明窗口本来就是这么做的）。
    unsafe {
        let zero = Margins {
            left: 0,
            right: 0,
            top: 0,
            bottom: 0,
        };
        DwmExtendFrameIntoClientArea(hwnd, &zero);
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
    }
    kill_accent(hwnd);
}

/// 开窗后立刻做样式修正，并挂上子类过程盯着后续状态变化。
pub fn init(win: &WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        let h = hwnd.0 as isize;
        drop_frame(h);
        kill_accent(h);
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
