//! 托盘图标。
//!
//! 目的只有一个：关窗收进来之后用户还有路回去。顺带把手边最常用的三个动作
//! （放/暂停、上一首、下一首、退出）放在右键菜单里，不用先把窗口叫出来。

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

/// 把主窗口叫出来：还原、置前。隐藏状态下 show 不会自己切到前台，得补一次 focus。
fn show_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        crate::set_main_perf(&win, false);
    }
}

pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let play = MenuItem::with_id(app, "play", "播放 / 暂停", true, None::<&str>)?;
    let prev = MenuItem::with_id(app, "prev", "上一首", true, None::<&str>)?;
    let next = MenuItem::with_id(app, "next", "下一首", true, None::<&str>)?;
    let lyric = MenuItem::with_id(app, "lyric", "桌面歌词", true, None::<&str>)?;
    let unlock = MenuItem::with_id(app, "unlock", "解锁桌面歌词", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &play, &prev, &next, &lyric, &unlock, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("梦之音乐")
        .menu(&menu)
        // 左键留给“叫出窗口”，右键才弹菜单
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| {
            let Some(win) = app.get_webview_window("main") else {
                return;
            };
            match ev.id().as_ref() {
                "show" => show_main(app),
                "play" => crate::audio::toggle(&win),
                "prev" => crate::library::step(&win, -1),
                "next" => crate::library::step(&win, 1),
                // 锁定后整窗穿透鼠标，条上的按钮点不到，只能从托盘解锁
                "lyric" => {
                    crate::desklyric::toggle(app);
                }
                "unlock" => {
                    crate::desklyric::set_locked(false);
                }
                "quit" => app.exit(0),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                show_main(tray.app_handle());
            }
        });
    // 图标用 exe 里已经嵌好的那一份，不额外加资源文件
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}
