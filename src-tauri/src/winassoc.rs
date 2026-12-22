//! Windows 文件关联、默认应用入口与 AUMID 注册（全部写 HKCU，不需要管理员）。
//!
//! 行为对照 C# `ShellIntegration`：ProgID `DreamMusic.AudioFile`、
//! 能力键 `Software\梦之音乐\Capabilities`、注册应用名「梦之音乐」。
//! 扩展名保持 C# 的 12 项（扫描策略 B：识别但当前解码链放不了的格式，
//! 由播放层明确报错；不在这里偷偷删关联）。

use serde_json::json;
use tauri::{Emitter, WebviewWindow};
use winreg::enums::*;
use winreg::{RegKey, RegValue};

const PROG_ID: &str = "DreamMusic.AudioFile";
const CAP_KEY: &str = r"Software\梦之音乐\Capabilities";
const APP_REG_NAME: &str = "梦之音乐";
pub const AUMID: &str = "Guanyanxiao.DreamMusic";

/// 与 C# `ShellIntegration.Exts` 完全一致的 12 个后缀。
pub const EXTS: &[&str] = &[
    ".mp3", ".flac", ".wav", ".m4a", ".aac", ".ogg", ".opus", ".wma", ".ape", ".wv", ".aiff",
    ".aif",
];

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(event_id: u32, flags: u32, item1: isize, item2: isize);
    fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
}

fn notify_assoc_changed() {
    // SHCNE_ASSOCCHANGED = 0x08000000，SHCNF_IDLIST = 0x1000。
    unsafe { SHChangeNotify(0x0800_0000, 0x1000, 0, 0) };
}

fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "dreammusic.exe".to_string())
}

/// 进程级显式 AUMID，并把它和「梦之音乐」显示名/图标绑起来（SMTC 卡片标题依赖这条）。
/// 必须在 SMTC 初始化之前调用。
pub fn set_aumid() {
    let wide: Vec<u16> = AUMID.encode_utf16().chain([0]).collect();
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
    }
    if let Ok(hkcu) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\Classes\AppUserModelId\".to_string() + AUMID) {
        let k = hkcu.0;
        let _ = k.set_value("DisplayName", &APP_REG_NAME);
        let _ = k.set_value("IconUri", &exe_path());
        let _ = k.set_value("IconBackgroundColor", &"0");
    }
}

/// 写入关联与默认应用能力项，返回成功挂进「打开方式」的后缀数。
pub fn register() -> usize {
    let exe = exe_path();
    let exe_name = exe_name();
    let mut ok = 0usize;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok((classes, _)) = hkcu.create_subkey(r"Software\Classes") else {
        return 0;
    };

    if let Ok((prog, _)) = classes.create_subkey(PROG_ID) {
        let _ = prog.set_value("", &"梦之音乐 音频文件");
        if let Ok((icon, _)) = prog.create_subkey("DefaultIcon") {
            let _ = icon.set_value("", &format!("\"{exe}\",0"));
        }
        if let Ok((cmd, _)) = prog.create_subkey(r"shell\open\command") {
            let _ = cmd.set_value("", &format!("\"{exe}\" \"%1\""));
        }
        if let Ok((play, _)) = prog.create_subkey(r"shell\play\command") {
            let _ = play.set_value("", &format!("\"{exe}\" \"%1\""));
        }
        let _ = prog.set_value("FriendlyTypeName", &"梦之音乐 音频文件");
        let _ = prog.set_value("AppUserModelID", &AUMID);
    }

    for ext in EXTS {
        let Ok((ek, _)) = classes.create_subkey(ext) else {
            continue;
        };
        if let Ok((owp, _)) = ek.create_subkey("OpenWithProgids") {
            // OpenWithProgids 的约定值是零长度 REG_NONE。
            let _ = owp.set_raw_value(
                PROG_ID,
                &RegValue {
                    vtype: RegType::REG_NONE,
                    bytes: Vec::new(),
                },
            );
        }
        if let Ok((owl, _)) = ek.create_subkey(format!(r"OpenWithList\{exe_name}")) {
            let _ = owl.set_value("", &"");
        }
        ok += 1;
    }

    if let Ok((app, _)) = classes.create_subkey(format!(r"Applications\{exe_name}")) {
        if let Ok((icon, _)) = app.create_subkey("DefaultIcon") {
            let _ = icon.set_value("", &format!("\"{exe}\",0"));
        }
        if let Ok((cmd, _)) = app.create_subkey(r"shell\open\command") {
            let _ = cmd.set_value("", &format!("\"{exe}\" \"%1\""));
        }
        if let Ok((types, _)) = app.create_subkey("SupportedTypes") {
            for ext in EXTS {
                let _ = types.set_value(ext, &"");
            }
        }
        let _ = app.set_value("FriendlyAppName", &APP_REG_NAME);
        let _ = app.set_value("ApplicationName", &APP_REG_NAME);
        let _ = app.set_value("AppUserModelID", &AUMID);
    }

    if let Ok((cap, _)) = hkcu.create_subkey(CAP_KEY) {
        let _ = cap.set_value("ApplicationName", &APP_REG_NAME);
        let _ = cap.set_value(
            "ApplicationDescription",
            &"梦之音乐 桌面音乐播放器：本地曲库、逐字歌词、透明主题",
        );
        let _ = cap.set_value("ApplicationIcon", &format!("\"{exe}\",0"));
        if let Ok((fa, _)) = cap.create_subkey("FileAssociations") {
            for ext in EXTS {
                let _ = fa.set_value(ext, &PROG_ID);
            }
        }
    }
    if let Ok((ra, _)) = hkcu.create_subkey(r"Software\RegisteredApplications") {
        let _ = ra.set_value(APP_REG_NAME, &CAP_KEY);
    }

    notify_assoc_changed();
    ok
}

/// 只删自己写过的键，不碰别的播放器。
pub fn unregister() {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(classes) = hkcu.open_subkey_with_flags(r"Software\Classes", KEY_ALL_ACCESS) {
        let _ = classes.delete_subkey_all(PROG_ID);
        let _ = classes.delete_subkey_all(format!(r"Applications\{}", exe_name()));
        for ext in EXTS {
            let _ = classes.delete_subkey_all(format!(r"{ext}\OpenWithList\{}", exe_name()));
            if let Ok(owp) =
                classes.open_subkey_with_flags(format!(r"{ext}\OpenWithProgids"), KEY_SET_VALUE)
            {
                let _ = owp.delete_value(PROG_ID);
            }
        }
    }
    let _ = hkcu.delete_subkey_all(r"Software\梦之音乐");
    if let Ok(ra) =
        hkcu.open_subkey_with_flags(r"Software\RegisteredApplications", KEY_SET_VALUE)
    {
        let _ = ra.delete_value(APP_REG_NAME);
    }
    notify_assoc_changed();
}

/// (能力键已注册, 挂进打开方式的后缀数, 已是默认 ProgID 的后缀数)。
pub fn state() -> (bool, usize, usize) {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let registered = hkcu.open_subkey(CAP_KEY).is_ok();
    let mut listed = 0usize;
    let mut defaults = 0usize;

    if let Ok(classes) = hkcu.open_subkey(r"Software\Classes") {
        for ext in EXTS {
            let Ok(ek) = classes.open_subkey(ext) else {
                continue;
            };
            if let Ok(cur) = ek.get_value::<String, _>("") {
                if cur.eq_ignore_ascii_case(PROG_ID) {
                    defaults += 1;
                }
            }
            if let Ok(owp) = ek.open_subkey("OpenWithProgids") {
                if owp.get_raw_value(PROG_ID).is_ok() {
                    listed += 1;
                }
            }
        }
    }
    (registered, listed, defaults)
}

/// 登记项里的启动命令是否指向当前 exe（换目录/重装后旧路径会失效）。
fn points_at_current_exe() -> bool {
    let Ok(hkcu) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\DreamMusic.AudioFile\shell\open\command")
    else {
        return false;
    };
    let Ok(cmd) = hkcu.get_value::<String, _>("") else {
        return false;
    };
    let exe = exe_path();
    !exe.is_empty() && cmd.to_lowercase().contains(&exe.to_lowercase())
}

/// 打开 Windows 默认应用设置页（Win10 起程序不能替用户抢默认，只能引导）。
pub fn open_defaults() {
    let encoded: String = percent_encoding::utf8_percent_encode(
        APP_REG_NAME,
        &percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    let uri = format!("ms-settings:defaultapps?registeredAppUser={encoded}");
    // explorer 能直接吃 ms-settings: 协议；失败再退化成默认应用首页。
    if std::process::Command::new("explorer.exe")
        .arg(&uri)
        .spawn()
        .is_err()
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg("ms-settings:defaultapps")
            .spawn();
    }
}

/// 启动时静默自检：安装版（非 target 构建目录）若没登记或命令指向旧 exe，自动登记一次。
/// 对照 C# `MaybeAutoRegister`，只登记、不弹系统设置页。
pub fn maybe_auto_register() {
    let exe = exe_path().to_lowercase().replace('/', "\\");
    if exe.contains("\\target\\debug\\") || exe.contains("\\target\\release\\") {
        return;
    }
    let (registered, listed, _) = state();
    if registered && listed >= EXTS.len() && points_at_current_exe() {
        return;
    }
    let n = register();
    crate::library::playback_log(&format!("auto register file associations: {n}"));
}

/// 回推 `winstate` 给设置页。
pub fn push_state(win: &WebviewWindow) {
    let (registered, exts, defaults) = state();
    let _ = win.emit(
        "dm://msg",
        json!({
            "type": "winstate",
            "registered": registered,
            "exts": exts,
            "defaults": defaults,
            "total": EXTS.len(),
            "formats": EXTS,
            "media": crate::sysmedia::is_active(),
            "exe": exe_path(),
        }),
    );
}

/// `win-assoc {action}`：register（登记并打开设置）/ register-quiet / remove。
pub fn handle(win: &WebviewWindow, action: &str) {
    match action {
        "remove" => {
            unregister();
            crate::library::toast(win, "已取消音频文件关联");
        }
        "register-quiet" => {
            register();
        }
        _ => {
            let n = register();
            if n > 0 {
                crate::library::toast(
                    win,
                    &format!("已登记 {n} 种音频格式，接下来在系统设置里选梦之音乐"),
                );
            } else {
                crate::library::toast(win, "登记失败，详见 playback 日志");
            }
            open_defaults();
        }
    }
    push_state(win);
}
