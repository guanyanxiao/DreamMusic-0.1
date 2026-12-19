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
                .initialization_script(bridge::SHIM_JS)
                .build()?;
            backdrop::init(&win);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("主窗口启动失败");
}
