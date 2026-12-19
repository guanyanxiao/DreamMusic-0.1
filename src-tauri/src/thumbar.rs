//! 任务栏缩略图上的工具按钮：上一首 / 播放·暂停 / 下一首。
//!
//! 鼠标停在任务栏图标上，缩略图下方会出现这三个按钮（和播放器、浏览器一样）。
//! 按钮点击不走命令通道，是系统以 `WM_COMMAND` 发回窗口消息，所以这里给窗口挂了一层子类化
//! （`SetWindowSubclass` 是可叠加的，不会顶掉 Tauri 自己的消息处理）。
//!
//! 图标不依赖任何资源文件：按位现画 32×32 的白色符号，转成 HICON 交给系统。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    DefSubclassProc, ITaskbarList3, SetWindowSubclass, TaskbarList, THUMBBUTTON, THUMBBUTTONFLAGS,
    THBN_CLICKED, THB_FLAGS, THB_ICON, THB_TOOLTIP,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const ID_PREV: u32 = 0x5041;
const ID_PLAY: u32 = 0x5042;
const ID_NEXT: u32 = 0x5043;
const WM_COMMAND: u32 = 0x0111;

static APP: OnceLock<AppHandle> = OnceLock::new();
/// 建好的按钮更新线程收这条通道的消息
static TX: OnceLock<std::sync::mpsc::Sender<bool>> = OnceLock::new();
/// 画出来的图标句柄要一直留着，系统那边引用的是它
static ICONS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// 中间按钮当前显示的是不是“暂停”图标
static SHOWING_PAUSE: AtomicBool = AtomicBool::new(false);

fn app_window() -> Option<tauri::WebviewWindow> {
    APP.get().and_then(|a| a.get_webview_window("main"))
}

// ---------------- 三个符号：按位画 ----------------

fn tri(mask: &mut [bool], s: usize, a: (f32, f32), b: (f32, f32), c: (f32, f32)) {
    let edge = |p: (f32, f32), q: (f32, f32), x: f32, y: f32| (q.0 - p.0) * (y - p.1) - (q.1 - p.1) * (x - p.0);
    for y in 0..s {
        for x in 0..s {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let e0 = edge(a, b, px, py);
            let e1 = edge(b, c, px, py);
            let e2 = edge(c, a, px, py);
            if (e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0) || (e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0) {
                mask[y * s + x] = true;
            }
        }
    }
}

fn rect(mask: &mut [bool], s: usize, x0: f32, y0: f32, x1: f32, y1: f32) {
    for y in 0..s {
        for x in 0..s {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            if px >= x0 && px <= x1 && py >= y0 && py <= y1 {
                mask[y * s + x] = true;
            }
        }
    }
}

fn glyph(kind: u8, s: usize) -> Vec<bool> {
    let mut m = vec![false; s * s];
    let u = s as f32 / 32.0;
    match kind {
        0 => tri(&mut m, s, (10.0 * u, 7.0 * u), (10.0 * u, 25.0 * u), (25.0 * u, 16.0 * u)),
        1 => {
            rect(&mut m, s, 10.0 * u, 7.0 * u, 14.0 * u, 25.0 * u);
            rect(&mut m, s, 18.0 * u, 7.0 * u, 22.0 * u, 25.0 * u);
        }
        2 => {
            rect(&mut m, s, 6.0 * u, 7.0 * u, 9.5 * u, 25.0 * u);
            tri(&mut m, s, (23.0 * u, 7.0 * u), (23.0 * u, 25.0 * u), (9.5 * u, 16.0 * u));
        }
        _ => {
            rect(&mut m, s, 22.5 * u, 7.0 * u, 26.0 * u, 25.0 * u);
            tri(&mut m, s, (9.0 * u, 7.0 * u), (9.0 * u, 25.0 * u), (22.5 * u, 16.0 * u));
        }
    }
    m
}

/// 把位图画成 HICON：32 位 DIB 当彩色图、1 位空白位图当掩码，
/// 再 `CreateIconIndirect` 合成。不引外部 ico 资源。
fn make_icon(kind: u8) -> Option<HICON> {
    const S: i32 = 32;
    let m = glyph(kind, S as usize);
    let mut px = vec![0u8; (S * S * 4) as usize];
    for i in 0..(S * S) as usize {
        if m[i] {
            px[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: S,
            biHeight: -S,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        let mask = CreateBitmap(S, S, 1, 1, None);
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: dib,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(dib.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

fn keep(icon: HICON) -> HICON {
    ICONS.lock().unwrap_or_else(|e| e.into_inner()).push(icon.0 as isize);
    icon
}

fn button(id: u32, tip: &str, icon: HICON) -> THUMBBUTTON {
    let mut sz = [0u16; 260];
    for (i, c) in tip.encode_utf16().take(259).enumerate() {
        sz[i] = c;
    }
    THUMBBUTTON {
        dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
        iId: id,
        iBitmap: 0,
        hIcon: icon,
        szTip: sz,
        dwFlags: THUMBBUTTONFLAGS(0),
    }
}

fn taskbar() -> Option<ITaskbarList3> {
    unsafe {
        let bar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
        bar.HrInit().ok()?;
        Some(bar)
    }
}

pub fn init(app: &AppHandle, hwnd_raw: HWND) {
    let _ = APP.set(app.clone());
    // 按钮点了要从窗口消息回来，子类化先挂上，跟后面按钮加不加得上无关
    unsafe {
        let _ = SetWindowSubclass(hwnd_raw, Some(wndproc), 0x4444, 0);
    }
    // ITaskbarList3 不是线程安全的，连图标带更新都放在这条线程上做，
    // 外部只往通道里塞“现在是不是在播”，免得 COM 在没初始化的线程上乱跑。
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let raw = hwnd_raw.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        // 窗口进任务栏才拿得到接口，刚起来时可能还不行
        let mut bar = None;
        for _ in 0..10 {
            if let Some(b) = taskbar() {
                bar = Some(b);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let Some(bar) = bar else {
            log("taskbar: give up");
            return;
        };
        let mut added = false;
        for i in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(if i == 0 { 800 } else { 600 }));
            match add_buttons(&bar, hwnd) {
                Ok(()) => {
                    added = true;
                    break;
                }
                Err(e) => log(&format!("add try {i}: {e}")),
            }
        }
        if !added {
            log("buttons: give up");
            return;
        }
        log("buttons: ok");
        let _ = TX.set(tx);
        while let Ok(playing) = rx.recv() {
            let kind = if playing { 1 } else { 0 };
            let Some(icon) = make_icon(kind) else { continue };
            let tip = if playing { "暂停" } else { "播放" };
            let one = [button(ID_PLAY, tip, keep(icon))];
            unsafe {
                if let Err(e) = bar.ThumbBarUpdateButtons(hwnd, &one) {
                    log(&format!("update: {e}"));
                }
            }
        }
    });
}

fn add_buttons(bar: &ITaskbarList3, hwnd_raw: HWND) -> windows::core::Result<()> {
    let (Some(prev), Some(play), Some(next)) = (make_icon(2), make_icon(0), make_icon(3)) else {
        return Err(windows::core::Error::from_thread());
    };
    let buttons = [
        button(ID_PREV, "上一首", keep(prev)),
        button(ID_PLAY, "播放", keep(play)),
        button(ID_NEXT, "下一首", keep(next)),
    ];
    unsafe { bar.ThumbBarAddButtons(hwnd_raw, &buttons) }
}

/// 系统集成出问题不能影响放歌，所以这里只往临时目录写一行，从不 panic
fn log(msg: &str) {
    let Ok(tmp) = std::env::var("TEMP") else { return };
    let p = std::path::Path::new(&tmp).join("DreamMusic").join("thumbar.log");
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = writeln!(f, "{msg}");
    }
}

/// 播放状态变了就换中间那颗按钮的图与提示；没变什么都不做（tick 每 250ms 会调）。
pub fn set_playing(playing: bool) {
    if SHOWING_PAUSE.load(Ordering::Relaxed) == playing {
        return;
    }
    SHOWING_PAUSE.store(playing, Ordering::Relaxed);
    if let Some(tx) = TX.get() {
        let _ = tx.send(playing);
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_COMMAND {
        let id = (wparam.0 & 0xFFFF) as u32;
        let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
        if code == THBN_CLICKED {
            if APP.get().is_some() {
                // 窗口过程里不干重活，挪到别的线程再动播放器
                std::thread::spawn(move || {
                    let Some(win) = app_window() else { return };
                    match id {
                        ID_PREV => crate::library::step(&win, -1),
                        ID_PLAY => crate::audio::toggle(&win),
                        ID_NEXT => crate::library::step(&win, 1),
                        _ => {}
                    }
                });
            }
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
