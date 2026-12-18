//! 命令分发表。
//!
//! 原 `PlayerBridge.cs` 共 67 条 `case`，这里逐条对着补。本轮只接通不含业务状态
//! 的窗口控制（关/最小化/最大化），其余先留空——空着只是不响应，不会让界面崩，
//! 因为前端所有 `postMessage` 都有 `try/catch` 包着。
//!
//! 完整 67 条对照表见 `docs/rust-port-command-map.md`。

use serde_json::Value;

pub fn dispatch(win: &tauri::WebviewWindow, msg: &Value) {
    let Some(cmd) = msg.get("cmd").and_then(Value::as_str) else {
        return;
    };

    match cmd {
        "close" => {
            let _ = win.close();
        }
        "min" => {
            let _ = win.minimize();
        }
        "max" => {
            let maximized = win.is_maximized().unwrap_or(false);
            let _ = if maximized {
                win.unmaximize()
            } else {
                win.maximize()
            };
        }
        _ => {}
    }
}
