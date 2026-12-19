//! `chrome.webview` 兼容层。
//!
//! 原前端用 WebView2 的两个 API：`postMessage`（JS→C#）和 `addEventListener('message')`
//! （C#→JS）。这里把它们分别接到 Tauri 的 `invoke` 与事件总线上，前端因此不需要
//! 任何改动。

use serde_json::Value;

/// 注入到页面最前面的 shim。命中顺序与原 WebView2 一致，前端探测
/// `window.chrome && chrome.webview` 会直接通过。
///
/// 坑：Tauri 在 Windows 上的内核就是 WebView2，`chrome.webview` 是**它自己的宿主对象**，
/// 直接整体赋值可能静默失败（宿主对象上的属性不一定可写）。所以这里按三级降级去装：
/// 改写实例方法 → 在 chrome 上重定义 → 整个 chrome 换成普通对象。装完才算数。
pub const SHIM_JS: &str = r#"
(function () {
  if (!window.__TAURI__ && window.chrome && window.chrome.webview) return;

  var listeners = [];
  var api = {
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

  var how = 'pending';
  function install() {
    if (how === 'instance' || how === 'define' || how === 'chrome') return how;

    var w = window.chrome && window.chrome.webview;
    if (w) {
      try {
        w.postMessage = api.postMessage;
        w.addEventListener = api.addEventListener;
        w.removeEventListener = api.removeEventListener;
        if (w.postMessage === api.postMessage) { how = 'instance'; return how; }
      } catch (e) {}
    }
    try {
      window.chrome = window.chrome || {};
      Object.defineProperty(window.chrome, 'webview', {
        value: api, configurable: true, writable: true
      });
      if (window.chrome.webview === api) { how = 'define'; return how; }
    } catch (e) {}
    try {
      Object.defineProperty(window, 'chrome', {
        value: { webview: api }, configurable: true, writable: true
      });
      if (window.chrome && window.chrome.webview === api) { how = 'chrome'; return how; }
    } catch (e) {}
    how = 'fail';
    return how;
  }

  install();
  document.addEventListener('DOMContentLoaded', install);
  setTimeout(install, 0);
  setTimeout(install, 300);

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
