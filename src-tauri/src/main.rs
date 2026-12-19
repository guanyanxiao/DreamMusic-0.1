#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 梦之音乐 Rust 宿主入口。
//!
//! 界面完全沿用原 `wwwroot`（一字未改），本层只负责：开窗、把前端的
//! `{cmd}` 消息转给 `commands`，把后端 `{type}` 消息回灌给前端。

mod backdrop;
mod bridge;
mod commands;

use tauri::{WebviewUrl, WebviewWindowBuilder};

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![bridge::bridge_msg])
        .setup(|app| {
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("梦之音乐")
                .inner_size(1180.0, 760.0)
                .min_inner_size(880.0, 560.0)
                .decorations(false)
                .transparent(true)
                // 先建不可见窗口：样式修正必须赶在 DWM 第一次合成之前，
                // 否则它会按"带标题栏的玻璃窗"先合成一帧，蓝条和压暗就留在缓存里。
                .visible(false)
                .initialization_script(bridge::SHIM_JS)
                .build()?;
            backdrop::init(&win);
            backdrop::apply(&win, "glass");
            win.show()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("主窗口启动失败");
}
