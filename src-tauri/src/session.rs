//! 续播位置：`%APPDATA%\DreamMusic\session.json`
//!
//! 每 3 秒落一次，掉电/关机最多丢几秒；启动时读回来摆成暂停状态，用户按播放才出声。

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
pub struct Session {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub position_ms: u64,
}

fn file() -> Option<std::path::PathBuf> {
    crate::library::app_dir().map(|d| d.join("session.json"))
}

pub fn save(path: &str, position_ms: u64) {
    let Some(f) = file() else { return };
    let snap = Session { path: path.to_string(), position_ms };
    let _ = std::fs::write(f, serde_json::to_string(&snap).unwrap_or_default());
}

pub fn load() -> Option<Session> {
    let txt = std::fs::read_to_string(file()?).ok()?;
    let s: Session = serde_json::from_str(&txt).ok()?;
    if s.path.is_empty() {
        return None;
    }
    Some(s)
}
