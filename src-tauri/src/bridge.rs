//! `chrome.webview` 兼容层。
//!
//! 原前端用 WebView2 的两个 API：`postMessage`（JS→C#）和 `addEventListener('message')`
//! （C#→JS）。这里把它们分别接到 Tauri 的 `invoke` 与事件总线上，前端因此不需要
//! 任何改动。

use serde_json::Value;

/// 注入到页面最前面的 shim。命中顺序与原 WebView2 一致，前端探测
/// `window.chrome && chrome.webview` 会直接通过。
pub const SHIM_JS: &str = r#"
(function () {
  // WebView2 内核自带一个 chrome.webview（那个 postMessage 没有宿主接收），
  // 所以不能只看它存不存在就退出，必须先确认自己在 Tauri 里，再接管。
  if (!window.__TAURI__ && window.chrome && window.chrome.webview) return;
  var listeners = [];

  window.chrome = window.chrome || {};
  window.chrome.webview = {
    postMessage: function (msg) {
      try {
        var c = window.__TAURI__ && window.__TAURI__.core;
        if (c) c.invoke('bridge_msg', { msg: msg });
      } catch (e) {}
    },
    addEventListener: function (type, fn) {
      if (type === 'message' && typeof fn === 'function') listeners.push(fn);
    },
    removeEventListener: function (type, fn) {
      if (type !== 'message') return;
      var i = listeners.indexOf(fn);
      if (i >= 0) listeners.splice(i, 1);
    }
  };

  var ev = window.__TAURI__ && window.__TAURI__.event;
  if (ev) {
    ev.listen('dm://msg', function (e) {
      for (var i = 0; i < listeners.length; i++) {
        try { listeners[i]({ data: e.payload }); } catch (err) {}
      }
    });
  }
})();
"#;

/// 前端消息统一入口，等价于原 `PlayerBridge.cs` 的那一个接收入口。
#[tauri::command]
pub fn bridge_msg(window: tauri::WebviewWindow, msg: Value) {
    crate::commands::dispatch(&window, &msg);
}
