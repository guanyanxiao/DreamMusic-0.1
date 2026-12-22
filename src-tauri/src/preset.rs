//! 预设导入/导出（`.dmpreset`，本质是 UTF-8 无 BOM 的 JSON）。
//!
//! 格式对照 C# `PresetFile`：`app/kind/version/savedAt/note/localStorage/prefs`。
//! 唯一刻意排除的是 `dm.clear.wall`（背景图是本机素材路径/内联图，换机无意义）。

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use tauri::{Emitter, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

const EXCLUDED_KEY: &str = "dm.clear.wall";
const NOTE: &str = "背景图片属于本地素材，不在预设里，换机后请在设置里重新选图";

fn emit(win: &WebviewWindow, v: Value) {
    let _ = win.emit("dm://msg", v);
}

/// 从页面交上来的 `ls` 里只收字符串键值，并剔除背景图键。
fn clean_ls(ls: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(Value::Object(obj)) = ls {
        for (k, v) in obj {
            if k == EXCLUDED_KEY {
                continue;
            }
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

/// `export-preset {ls}`：弹保存框并写盘。
pub fn export(win: &WebviewWindow, ls: Option<&Value>) {
    let clean = clean_ls(ls);
    if clean.is_empty() {
        crate::library::toast(win, "没有可导出的设置");
        return;
    }

    let stamp_file = chrono::Local::now().format("%Y%m%d-%H%M").to_string();
    let stamp_saved = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let default_name = format!("梦之音乐-预设-{stamp_file}.dmpreset");
    let count = clean.len();
    let w = win.clone();

    win.dialog()
        .file()
        .set_title("导出预设")
        .set_file_name(default_name.as_str())
        .add_filter("梦之音乐预设", &["dmpreset", "json"])
        .save_file(move |picked| {
            let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
                crate::library::toast(&w, "已取消导出");
                return;
            };

            let ls_json: Map<String, Value> = clean
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            let payload = json!({
                "app": "梦之音乐",
                "kind": "dreammusic-preset",
                "version": 1,
                "savedAt": stamp_saved,
                "note": NOTE,
                "localStorage": ls_json,
                "prefs": crate::prefs::get(),
            });

            match std::fs::write(&path, serde_json::to_string_pretty(&payload).unwrap_or_default())
            {
                Ok(()) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    crate::library::toast(&w, &format!("预设已导出（{count} 项）：{name}"));
                }
                Err(e) => emit(
                    &w,
                    json!({ "type": "error", "message": format!("导出预设失败：{e}") }),
                ),
            }
        });
}

/// 解析预设文本：localStorage 必须是对象；prefs 损坏不影响 ls 导入。
fn parse_preset(text: &str) -> Result<(BTreeMap<String, String>, Option<crate::prefs::Prefs>), String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("预设文件不是有效 JSON：{e}"))?;
    let ls_el = root
        .get("localStorage")
        .filter(|v| v.is_object())
        .ok_or_else(|| "这个文件里没有 localStorage 段，不像是梦之音乐导出的预设。".to_string())?;

    let mut ls = BTreeMap::new();
    if let Some(obj) = ls_el.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                ls.insert(k.clone(), s.to_string());
            }
        }
    }

    let prefs = root
        .get("prefs")
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::from_value::<crate::prefs::Prefs>(v.clone()).ok());

    Ok((ls, prefs))
}

/// `import-preset`：弹打开框，校验后回 `preset-loaded`，前端写 localStorage 并刷新。
pub fn import(win: &WebviewWindow) {
    let w = win.clone();
    win.dialog()
        .file()
        .set_title("导入预设")
        .add_filter("梦之音乐预设", &["dmpreset", "json"])
        .pick_file(move |picked| {
            let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
                crate::library::toast(&w, "已取消导入");
                return;
            };

            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    emit(&w, json!({ "type": "error", "message": format!("读不到预设文件：{e}") }));
                    return;
                }
            };

            let (ls, prefs) = match parse_preset(&text) {
                Ok(v) => v,
                Err(e) => {
                    emit(&w, json!({ "type": "error", "message": format!("导入预设失败：{e}") }));
                    return;
                }
            };

            if let Some(p) = prefs.clone() {
                crate::prefs::replace(p);
            }

            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let prefs_json = prefs
                .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);

            emit(
                &w,
                json!({
                    "type": "preset-loaded",
                    "file": file_name,
                    "ls": ls,
                    "prefs": prefs_json,
                }),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_minimal_preset_and_ignores_bad_prefs() {
        let text = r#"{
            "app":"梦之音乐","kind":"dreammusic-preset","version":1,
            "localStorage":{"dm.theme":"dark","n":3,"dm.clear.wall":"x"},
            "prefs":{"closeToTray":false}
        }"#;
        let (ls, prefs) = parse_preset(text).unwrap();
        // 非字符串值不收；排除键在 clean_ls 阶段处理，parse 保留原样以忠实导入。
        assert_eq!(ls.get("dm.theme").unwrap(), "dark");
        assert!(!ls.contains_key("n"));
        assert!(prefs.is_some());
        assert!(!prefs.unwrap().close_to_tray);
    }

    #[test]
    fn parse_rejects_missing_local_storage() {
        assert!(parse_preset(r#"{"app":"x"}"#).is_err());
    }

    #[test]
    fn clean_ls_drops_wall_key() {
        let v = json!({"dm.a":"1","dm.clear.wall":"big"});
        let clean = clean_ls(Some(&v));
        assert_eq!(clean.get("dm.a").unwrap(), "1");
        assert!(!clean.contains_key(EXCLUDED_KEY));
    }
}
