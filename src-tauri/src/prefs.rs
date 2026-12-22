//! 系统级偏好：`%APPDATA%\DreamMusic\prefs.json`
//!
//! 跟播放状态无关（播放状态在页面 localStorage 里），这里只放四个开关：
//! 关窗收托盘、播放防睡眠、启动重扫、启动续播，以及一个不在文件里的开机自启
//! （自启状态一律现读注册表，用户拿别的工具改过也能对上）。

use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    #[serde(alias = "CloseToTray")]
    pub close_to_tray: bool,
    #[serde(alias = "PreventSleep")]
    pub prevent_sleep: bool,
    #[serde(alias = "ScanOnStart")]
    pub scan_on_start: bool,
    #[serde(alias = "ResumeOnStart")]
    pub resume_on_start: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            prevent_sleep: true,
            scan_on_start: true,
            resume_on_start: true,
        }
    }
}

static P: Mutex<Option<Prefs>> = Mutex::new(None);

pub fn get() -> Prefs {
    let mut guard = P.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let loaded = crate::library::app_dir()
            .and_then(|d| std::fs::read_to_string(d.join("prefs.json")).ok())
            .and_then(|txt| serde_json::from_str::<Prefs>(&txt).ok())
            .unwrap_or_default();
        *guard = Some(loaded);
    }
    guard.as_ref().unwrap().clone()
}

fn save(p: &Prefs) {
    let Some(dir) = crate::library::app_dir() else { return };
    let _ = std::fs::write(
        dir.join("prefs.json"),
        serde_json::to_string_pretty(p).unwrap_or_default(),
    );
}

/// 导入预设时整体替换偏好：落盘、更新内存、立刻应用防睡眠策略。
pub fn replace(p: Prefs) {
    save(&p);
    *P.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    apply_sleep_block();
}

/// 回推一次真实状态：页面按回推值渲染，不信自己点的那个值。
pub fn push(win: &WebviewWindow) {
    let p = get();
    let _ = win.emit(
        "dm://msg",
        json!({
            "type": "prefs",
            "closeToTray": p.close_to_tray,
            "preventSleep": p.prevent_sleep,
            "scanOnStart": p.scan_on_start,
            "resumeOnStart": p.resume_on_start,
            "autoStart": autostart_is_on(),
        }),
    );
}

/// `prefs {patch:{closeToTray:true}}`
pub fn set_patch(win: &WebviewWindow, patch: Option<&Value>) {
    let Some(patch) = patch.filter(|p| p.is_object()) else {
        push(win);
        return;
    };
    let mut p = get();
    let mut notes: Vec<&str> = Vec::new();

    if let Some(v) = patch.get("closeToTray").or_else(|| patch.get("minimizeToTray")) {
        p.close_to_tray = truthy(v);
        notes.push(if p.close_to_tray { "关闭窗口时收进托盘" } else { "关闭窗口时直接退出程序" });
    }
    if let Some(v) = patch.get("preventSleep") {
        p.prevent_sleep = truthy(v);
        notes.push(if p.prevent_sleep { "播放时阻止系统睡眠" } else { "播放时允许系统睡眠" });
    }
    if let Some(v) = patch.get("scanOnStart") {
        p.scan_on_start = truthy(v);
        notes.push(if p.scan_on_start { "启动时重新扫描音乐库" } else { "启动时不再扫描，用上次的曲库" });
    }
    if let Some(v) = patch.get("resumeOnStart") {
        p.resume_on_start = truthy(v);
        notes.push(if p.resume_on_start { "启动时接着上次那首放" } else { "启动时不再续播" });
    }
    if let Some(v) = patch.get("autoStart") {
        if autostart_set(truthy(v)) {
            notes.push(if autostart_is_on() { "已加入开机启动" } else { "已取消开机启动" });
        } else {
            let _ = win.emit("dm://msg", json!({ "type": "toast", "text": "开机启动项写入失败，可能被安全软件拦了" }));
        }
    }

    save(&p);
    *P.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    apply_sleep_block();
    if !notes.is_empty() {
        let _ = win.emit("dm://msg", json!({ "type": "toast", "text": notes.join(" · ") }));
    }
    push(win);
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => matches!(s.as_str(), "1" | "true" | "on" | "yes"),
        _ => false,
    }
}

/// 播放时让系统别睡；暂停就放开。每次状态变化调一次即可。
pub fn apply_sleep_block() {
    #[cfg(windows)]
    {
        let playing = crate::audio::is_playing();
        let want = get().prevent_sleep && playing;
        // ES_CONTINUOUS 必须一直带着，否则系统只认这一次调用
        const CONTINUOUS: u32 = 0x8000_0000;
        const SYSTEM_REQUIRED: u32 = 0x0000_0001;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetThreadExecutionState(es: u32) -> u32;
        }
        unsafe {
            SetThreadExecutionState(if want { CONTINUOUS | SYSTEM_REQUIRED } else { CONTINUOUS });
        }
    }
}

// ---------------- 开机自启：HKCU 的 Run 键，不需要管理员权限 ----------------

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_NAME: &str = "DreamMusic";

#[cfg(windows)]
pub fn autostart_is_on() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_KEY) else { return false };
    let Ok(saved) = key.get_value::<String, _>(RUN_NAME) else { return false };
    saved.trim().trim_matches('"').eq_ignore_ascii_case(&exe.to_string_lossy())
}

#[cfg(windows)]
fn autostart_set(on: bool) -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY) else {
        return false;
    };
    if on {
        key.set_value(RUN_NAME, &format!("\"{}\"", exe.to_string_lossy())).is_ok()
    } else {
        key.delete_value(RUN_NAME).is_ok() || !autostart_is_on()
    }
}

#[cfg(not(windows))]
pub fn autostart_is_on() -> bool {
    false
}

#[cfg(not(windows))]
fn autostart_set(_on: bool) -> bool {
    false
}

/// 关于页「声明」：用系统默认程序打开第三方声明。
///
/// 优先打开安装目录里那份（安装器会铺一份，用户自己能找到、能打印），
/// 免安装直接跑 exe 时退回内嵌副本，落到临时目录再打开。
pub fn open_notices(win: &WebviewWindow) {
    let on_disk = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("THIRD-PARTY-NOTICES.txt")))
        .filter(|p| p.is_file());
    let path = match on_disk {
        Some(p) => p,
        None => {
            let tmp = std::env::temp_dir().join("DreamMusic-THIRD-PARTY-NOTICES.txt");
            if std::fs::write(&tmp, include_str!("../../THIRD-PARTY-NOTICES.txt")).is_err() {
                let _ = win.emit("dm", json!({ "type": "error", "message": "打不开声明文件" }));
                return;
            }
            tmp
        }
    };
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    let file: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
