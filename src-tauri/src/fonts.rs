//! 本机字体族清单。
//!
//! 播放页与外观设置里的字体下拉要的是“机器上装了哪些字体”，宿主用 GDI 枚举一遍发过去，
//! 页面自己筛。和 C# 版 `PushFonts` 一个口径：`@` 开头的是竖排变体，去掉。

use std::collections::BTreeSet;

use serde_json::json;
use tauri::{Emitter, WebviewWindow};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{
    EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
};

/// 名字表要跨回调累加，用裸指针递进去（GDI 回调签名固定，只能这样带状态）
unsafe extern "system" fn collect(
    lf: *const LOGFONTW,
    _tm: *const TEXTMETRICW,
    _ty: u32,
    lp: LPARAM,
) -> i32 {
    let set = &mut *(lp.0 as *mut BTreeSet<String>);
    let name = &(*lf).lfFaceName;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let s = String::from_utf16_lossy(&name[..end]);
    if !s.is_empty() && !s.starts_with('@') {
        set.insert(s);
    }
    1
}

/// 本机字体族，按名字排好序；枚举失败给空表（页面会退回手输）。
fn list() -> Vec<String> {
    let mut set = BTreeSet::new();
    unsafe {
        let hdc = GetDC(None);
        if hdc.0.is_null() {
            return Vec::new();
        }
        let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        let _ = EnumFontFamiliesExW(hdc, &lf, Some(collect), LPARAM(&mut set as *mut _ as isize), 0);
        ReleaseDC(None, hdc);
    }
    set.into_iter().collect()
}

/// 前端 `{cmd:'fonts'}`：一次性回 `{type:'fonts', list}`。
pub fn push(win: &WebviewWindow) {
    let _ = win.emit("dm://msg", json!({ "type": "fonts", "list": list() }));
}
