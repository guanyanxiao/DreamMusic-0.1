//! 歌词：内嵌标签 → 同目录同名 .lrc。
//!
//! 宿主只负责把 LRC 原文递给前端（`{type:'lyric', text, path}`），
//! 打轴、双语、当前行高亮全由 `wwwroot/lyrics.js` 自己算——那套逻辑一行没动。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use base64::Engine;
use lofty::prelude::*;
use lofty::tag::ItemKey;
use serde_json::json;
use tauri::{Emitter, WebviewWindow};

/// 解析过就记住，切歌来回切不重复读 170MB 的 FLAC 头。
static CACHE: std::sync::LazyLock<Mutex<HashMap<String, String>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// 内嵌的 LRC 原文，两条路：
/// 1. lofty 的标准键（MP3 的 USLT、按规范写的 `UNSYNCEDLYRICS`）
/// 2. 原始读 FLAC 的 Vorbis 注释块——酷狗那批把歌词塞在 `LYRICS=` 这种自定义键里，
///    lofty 不认自定义键，只能自己按规范解一遍（块结构见 FLAC 格式 4.6 节）
fn embedded(path: &str) -> Option<String> {
    if let Some(t) = from_tag(path) {
        return Some(t);
    }
    raw_vorbis_lyric(path)
}

fn from_tag(path: &str) -> Option<String> {
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let mut best: Option<String> = None;
    for item in tag.items() {
        if !matches!(item.key(), ItemKey::Lyrics | ItemKey::UnsyncLyrics) {
            continue;
        }
        let Some(raw) = item.value().text() else { continue };
        let val = normalize(raw);
        if val.is_empty() {
            continue;
        }
        let synced = val.contains("[00:");
        if best.as_ref().is_none_or(|b| synced && !b.contains("[00:")) {
            best = Some(val);
        }
    }
    best
}

fn raw_vorbis_lyric(path: &str) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 4];
    f.read_exact(&mut head).ok()?;
    if &head != b"fLaC" {
        return None;
    }
    let mut offset = 4u64;
    // 元数据块都在一起，扫到音频帧之前就结束；8MB 足够放一张封面加歌词
    while offset < 8 * 1024 * 1024 {
        let mut hdr = [0u8; 4];
        if f.read_exact(&mut hdr).is_err() {
            return None;
        }
        let last = hdr[0] & 0x80 != 0;
        let kind = hdr[0] & 0x7F;
        let len = (hdr[1] as usize) << 16 | (hdr[2] as usize) << 8 | hdr[3] as usize;
        if kind == 4 {
            let mut body = vec![0u8; len];
            f.read_exact(&mut body).ok()?;
            return pick_lyric_field(&body);
        }
        offset += 4 + len as u64;
        if std::io::Seek::seek(&mut f, std::io::SeekFrom::Current(len as i64)).is_err() {
            return None;
        }
        if last {
            return None;
        }
    }
    None
}

/// Vorbis 注释块：小端 u32 的 vendor 长度 + vendor + u32 条目数 + 每条 `KEY=value`。
fn pick_lyric_field(body: &[u8]) -> Option<String> {
    let rd = |p: usize| -> Option<u32> {
        body.get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let vlen = rd(0)? as usize;
    let mut p = 4 + vlen;
    let count = rd(p)? as usize;
    p += 4;
    let mut best: Option<String> = None;
    for _ in 0..count.min(4096) {
        let l = rd(p)? as usize;
        p += 4;
        let raw = body.get(p..p + l)?;
        p += l;
        let Ok(s) = std::str::from_utf8(raw) else { continue };
        let Some((k, v)) = s.split_once('=') else { continue };
        if !k.trim().to_ascii_uppercase().contains("LYRIC") {
            continue;
        }
        let val = normalize(v);
        if val.is_empty() {
            continue;
        }
        let synced = val.contains("[00:");
        if best.as_ref().is_none_or(|b| synced && !b.contains("[00:")) {
            best = Some(val);
        }
    }
    best
}

/// 有的写入器把整段 LRC 又 base64 了一遍，这里兜一层；解不出来就原样用。
fn normalize(raw: &str) -> String {
    let s = raw.trim();
    if s.contains('[') || s.len() < 16 {
        return s.to_string();
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(s) else {
        return s.to_string();
    };
    let Ok(txt) = String::from_utf8(bytes) else {
        return s.to_string();
    };
    if txt.contains('[') { txt.trim().to_string() } else { s.to_string() }
}

/// 同目录同名 .lrc（大小写都试）。
fn sidecar(path: &str) -> Option<String> {
    let p = Path::new(path);
    for ext in ["lrc", "LRC"] {
        let cand = p.with_extension(ext);
        if cand.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&cand) {
                return Some(txt.trim().trim_start_matches('\u{feff}').to_string());
            }
        }
    }
    None
}

/// 返回 (LRC 原文, 来源说明)。
pub fn text_for(path: &str) -> (String, &'static str) {
    if path.is_empty() {
        return (String::new(), "");
    }
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        return (hit.clone(), "cache");
    }
    let (txt, src) = match embedded(path) {
        Some(t) => (t, "embed"),
        None => match sidecar(path) {
            Some(t) => (t, "lrc"),
            None => (String::new(), ""),
        },
    };
    if !txt.is_empty() {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() > 16 {
            c.clear();
        }
        c.insert(path.to_string(), txt.clone());
    }
    (txt, src)
}

/// 推给前端。前端三种歌词层（经典页 / 沉浸 / 桌面条）都认这条消息。
pub fn push(win: &WebviewWindow, path: &str) {
    let (text, src) = text_for(path);
    let _ = win.emit(
        "dm://msg",
        json!({ "type": "lyric", "path": path, "text": text, "src": src }),
    );
}
