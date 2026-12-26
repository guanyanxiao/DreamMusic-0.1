//! 歌词：按来源分级一级一级往下找。
//!
//! 顺序由设置页拖出来（前端 `lyric-order` 发过来），默认
//! 内嵌标签 → SPL 逐字 → 同目录 LRC → 网络 → 自定义源，
//! 和 C# 版 `PlayerBridge` 的 `_lyricOrder` 一个口径：
//!
//! - `embed`  音频文件自己的标签（FLAC 的 VORBIS_COMMENT、MP3 的 ID3）
//! - `spl`    逐字歌词存本：`%APPDATA%\DreamMusic\wordlrc` 或同目录 `.spl`
//! - `lrc`    同目录同名 `.lrc/.txt`
//! - `web`    先吃 `%APPDATA%\DreamMusic\lyric-cache` 的存本，真没有再联网（lrclib）
//! - `custom` 交给页面跑用户自己的脚本 / 接口模板，宿主只负责喊一声并收结果
//!
//! 宿主只把 LRC 原文递给前端（`{type:'lyric', text, src}`），打轴、双语、
//! 当前行高亮全由 `wwwroot/lyrics.js` 自己算。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;

use base64::Engine;
use lofty::prelude::*;
use lofty::tag::ItemKey;
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

/// 解析过就记住（原文 + 命中哪一级），切歌来回切不重复读 170MB 的 FLAC 头。
/// 超 16 条淘汰最久没用的那一条，整表清空等于把刚看过的那几首也扔掉。
static CACHE: LazyLock<Mutex<HashMap<String, (String, String, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 缓存内容每次变化（写入/清空）递增，供桌面歌词同路径时判断是否要重载。
static CACHE_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 来源顺序；设置页一改就覆盖（前端自己持久化，启动 1.2 秒后会同步一次）。
static ORDER: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(default_order()));

/// 自定义源同一首只问一次，免得每次重发都喊页面。
static ASKED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// 联网同一首只问一次。
static NET: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// 走到自定义源时记下“下一级从哪继续”，回调空手就按这条接着往下走。
static NEXT: LazyLock<Mutex<Option<(String, usize)>>> = LazyLock::new(|| Mutex::new(None));

fn default_order() -> Vec<String> {
    ["embed", "spl", "lrc", "web", "custom"].iter().map(|s| s.to_string()).collect()
}

fn order() -> Vec<String> {
    ORDER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/* ---------- 本地这几级 ---------- */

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
        let synced = has_timestamp(&val);
        if best.as_ref().is_none_or(|b| synced && !has_timestamp(b)) {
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

/// 只认 `[mm:ss` 这个形状，不认死 `[00:`——首句超过一分钟的歌是 `[01:05.00]`。
fn has_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len()).any(|i| {
        if b[i] != b'[' {
            return false;
        }
        let mut j = i + 1;
        let start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        j > start && j < b.len() && b[j] == b':'
    })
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
        let synced = has_timestamp(&val);
        if best.as_ref().is_none_or(|b| synced && !has_timestamp(b)) {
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

/// 读文本文件：按 UTF-8 读，坏字节按替换符顶上，`\u{feff}` 去掉。
fn read_text(p: &Path) -> Option<String> {
    let bytes = std::fs::read(p).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let txt = String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').trim().to_string();
    if txt.is_empty() { None } else { Some(txt) }
}

/// 路径小写后取哈希前 n 位十六进制；存本文件都按这个命名。
fn key_hex(s: &str, n: usize) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(s.to_lowercase().as_bytes());
    let full: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    full[..n.min(full.len())].to_string()
}

fn cache_dir() -> Option<PathBuf> {
    let d = crate::library::app_dir()?.join("lyric-cache");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn wordlrc_dir() -> Option<PathBuf> {
    let d = crate::library::app_dir()?.join("wordlrc");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

/// 逐字歌词这一级：自家 wordlrc 存本，其次同目录同名 `.spl`。
fn word_lyric(path: &str) -> Option<String> {
    if let Some(dir) = wordlrc_dir() {
        if let Some(t) = read_text(&dir.join(format!("{}.lrc", key_hex(path, 16)))) {
            return Some(t);
        }
    }
    let p = Path::new(path);
    for ext in ["spl", "SPL"] {
        if let Some(t) = read_text(&p.with_extension(ext)) {
            return Some(t);
        }
    }
    None
}

/// 同目录同名 `.lrc/.LRC/.txt`。
fn sidecar(path: &str) -> Option<String> {
    let p = Path::new(path);
    for ext in ["lrc", "LRC", "Lrc", "txt"] {
        if let Some(t) = read_text(&p.with_extension(ext)) {
            return Some(t);
        }
    }
    None
}

/// 网络这一级的存本。
fn net_cache_read(path: &str) -> Option<String> {
    read_text(&cache_dir()?.join(format!("{}.lrc", key_hex(path, 20))))
}

fn net_cache_write(path: &str, text: &str) {
    if let Some(dir) = cache_dir() {
        let _ = std::fs::write(dir.join(format!("{}.lrc", key_hex(path, 20))), text);
    }
}

/// 取某一级的原文；自定义源不在这里（要页面跑），网络只读存本。
fn local_level(src: &str, path: &str) -> Option<String> {
    match src {
        "embed" => embedded(path),
        "spl" => word_lyric(path),
        "lrc" => sidecar(path),
        "web" => net_cache_read(path),
        _ => None,
    }
}

/* ---------- 递送 ---------- */

fn memorize(path: &str, text: &str, src: &str) {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if c.len() >= 16 && !c.contains_key(path) {
        if let Some(old) = c.iter().min_by_key(|(_, (_, _, t))| *t).map(|(k, _)| k.clone()) {
            c.remove(&old);
        }
    }
    let t = TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    c.insert(path.to_string(), (text.to_string(), src.to_string(), t));
    CACHE_VER.fetch_add(1, std::sync::atomic::Ordering::Release);
}

pub fn cache_version() -> u64 {
    CACHE_VER.load(std::sync::atomic::Ordering::Acquire)
}

fn emit_lyric(win: &WebviewWindow, path: &str, text: &str, src: &str) {
    let _ = win.emit(
        "dm://msg",
        json!({ "type": "lyric", "path": path, "text": text, "src": src }),
    );
}

/// 从第 `i` 级开始往下找；走到自定义源/要联网就先挂起，等回调或线程回来再接着走。
fn advance(win: &WebviewWindow, path: &str, ord: &[String], mut i: usize) {
    while i < ord.len() {
        match ord[i].as_str() {
            "custom" => {
                *NEXT.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_string(), i + 1));
                ask_custom(win, path);
                return;
            }
            "web" => {
                *NEXT.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_string(), i + 1));
                spawn_online(win.clone(), path.to_string(), ord.to_vec(), i + 1);
                return;
            }
            src => {
                if let Some(t) = local_level(src, path) {
                    memorize(path, &t, src);
                    emit_lyric(win, path, &t, src);
                    return;
                }
            }
        }
        i += 1;
    }
    emit_lyric(win, path, "", "");
}

fn ask_custom(win: &WebviewWindow, path: &str) {
    if !ASKED.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string()) {
        return;
    }
    let cur = crate::library::current_track().filter(|t| t.path == path);
    let (title, artist, album, dur) = match cur {
        Some(t) => (t.title, t.artist, t.album, t.duration_ms),
        None => (String::new(), String::new(), String::new(), 0),
    };
    let _ = win.emit(
        "dm://msg",
        json!({
            "type": "lyric-need-custom",
            "path": path,
            "title": title,
            "artist": artist,
            "album": album,
            "durationMs": dur
        }),
    );
}

/// 推给前端。前端三种歌词层（经典页 / 沉浸 / 桌面条）都认这条消息。
pub fn push(win: &WebviewWindow, path: &str) {
    if path.is_empty() {
        emit_lyric(win, "", "", "");
        return;
    }
    advance(win, path, &order(), 0);
}

/// 只走本地这几级（桌面歌词每 200ms 拉一次，不能触发联网）。
pub fn text_for(path: &str) -> (String, String) {
    if path.is_empty() {
        return (String::new(), String::new());
    }
    {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, s, tick)) = c.get_mut(path) {
            *tick = TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return (t.clone(), s.clone());
        }
    }
    for src in order() {
        if src == "custom" {
            continue;
        }
        if let Some(t) = local_level(&src, path) {
            memorize(path, &t, &src);
            return (t, src);
        }
    }
    (String::new(), String::new())
}

/* ---------- 自定义源 ---------- */

/// 设置页改了来源顺序：记住、清掉“问过一次”的账，立刻按新顺序重取当前这首。
pub fn set_order(win: &WebviewWindow, msg: &Value) {
    let list: Vec<String> = msg
        .get("order")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if list.is_empty() {
        return;
    }
    *ORDER.lock().unwrap_or_else(|e| e.into_inner()) = list;
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    NET.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CACHE_VER.fetch_add(1, std::sync::atomic::Ordering::Release);
    if let Some(p) = crate::audio::current_path() {
        push(win, &p);
    }
}

/// 自定义源的回话：有内容就走统一出口，空手就接着试它后面排的级。
pub fn custom(win: &WebviewWindow, msg: &Value) {
    let path = msg.get("path").and_then(Value::as_str).unwrap_or_default();
    if path.is_empty() {
        return;
    }
    if crate::audio::current_path().as_deref() != Some(path) {
        return;
    }
    let text = msg.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    if !text.is_empty() {
        let name = msg.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("custom");
        memorize(path, &text, name);
        emit_lyric(win, path, &text, name);
        return;
    }
    let next = NEXT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match next {
        Some((p, i)) if p == path => advance(win, path, &order(), i),
        _ => emit_lyric(win, path, "", ""),
    }
}

/// `%APPDATA%\DreamMusic\lyric-sources`：用户自己写的 `.js`，宿主只把源码交给页面。
fn script_dir() -> PathBuf {
    let d = crate::library::app_dir().unwrap_or_default().join("lyric-sources");
    std::fs::create_dir_all(&d).ok();
    d
}

pub fn src_list(win: &WebviewWindow) {
    let dir = script_dir();
    let mut items = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("js")) {
                continue;
            }
            if let Some(code) = read_text(&p) {
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                items.push(json!({ "name": name, "code": code }));
            }
        }
    }
    let _ = win.emit(
        "dm://msg",
        json!({
            "type": "lyric-src-list",
            "dir": dir.to_string_lossy(),
            "items": items
        }),
    );
}

pub fn src_open() {
    let _ = std::process::Command::new("explorer").arg(script_dir()).spawn();
}

/* ---------- 网络这一级 ---------- */

fn spawn_online(win: WebviewWindow, path: String, ord: Vec<String>, next: usize) {
    // 同一首问过就不再联网，直接接着走后面的级（不然这首就卡在没有歌词上）
    if !NET.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone()) {
        advance(&win, &path, &ord, next);
        return;
    }
    thread::spawn(move || {
        let cur = crate::library::current_track().filter(|t| t.path == path);
        let got = cur.and_then(|t| online(&t.title, &t.artist, &t.album));
        match got {
            Some(text) => {
                net_cache_write(&path, &text);
                if crate::audio::current_path().as_deref() == Some(path.as_str()) {
                    memorize(&path, &text, "online");
                    emit_lyric(&win, &path, &text, "online");
                }
            }
            // 网络也没找到：接着试它后面排的那几级（自定义源多半就在这里）
            None => {
                if crate::audio::current_path().as_deref() == Some(path.as_str()) {
                    advance(&win, &path, &ord, next);
                }
            }
        }
    });
}

/// lrclib.net：先按精确接口要，404 再用模糊搜索兜一次。
#[cfg(windows)]
fn online(title: &str, artist: &str, album: &str) -> Option<String> {
    if title.trim().is_empty() {
        return None;
    }
    let mut q = format!("track_name={}", enc(title));
    if !artist.trim().is_empty() {
        q.push_str(&format!("&artist_name={}", enc(artist)));
    }
    if !album.trim().is_empty() {
        q.push_str(&format!("&album_name={}", enc(album)));
    }
    if let Some(body) = http_get(&format!("https://lrclib.net/api/get?{q}")) {
        if let Some(t) = pick_online(&body, title, artist, true) {
            return Some(t);
        }
    }
    let q2 = format!("{} {}", artist.trim(), title.trim());
    let body = http_get(&format!("https://lrclib.net/api/search?q={}", enc(&q2)))?;
    pick_online(&body, title, artist, false)
}

#[cfg(not(windows))]
fn online(_title: &str, _artist: &str, _album: &str) -> Option<String> {
    None
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// 解析 lrclib 的回包：对象直接取，数组逐条按歌名/歌手比对。
fn pick_online(body: &str, title: &str, artist: &str, trusted: bool) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    match &v {
        Value::Object(_) => pick_one(&v, title, artist, trusted),
        Value::Array(list) => list.iter().find_map(|el| pick_one(el, title, artist, false)),
        _ => None,
    }
}

fn pick_one(el: &Value, title: &str, artist: &str, trusted: bool) -> Option<String> {
    let lyr = ["syncedLyrics", "plainLyrics"]
        .iter()
        .filter_map(|k| el.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| s.chars().count() >= 4)?
        .to_string();
    if trusted {
        return Some(lyr);
    }
    let tn = el.get("trackName").and_then(Value::as_str).unwrap_or_default();
    let an = el.get("artistName").and_then(Value::as_str).unwrap_or_default();
    if !similar_title(tn, title) {
        return None;
    }
    if !artist.trim().is_empty() && !similar_artist(an, artist) {
        return None;
    }
    Some(lyr)
}

/// 去掉括号内容、标点、空格，只留字母数字汉字假名，用来做歌名比对。
fn norm_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut skip = false;
    for c in s.chars() {
        match c {
            '(' | '（' | '[' | '【' => {
                skip = true;
                continue;
            }
            ')' | '）' | ']' | '】' => {
                skip = false;
                continue;
            }
            _ => {}
        }
        if skip {
            continue;
        }
        for l in c.to_lowercase() {
            if l.is_alphanumeric() {
                out.push(l);
            }
        }
    }
    out
}

fn split_artists(s: &str) -> Vec<String> {
    s.split(['、', '/', '&', ',', ';', '，', '＋', '+'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

fn similar_title(remote: &str, local: &str) -> bool {
    let a = norm_key(remote);
    let b = norm_key(local);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.contains(&b) || b.contains(&a)
}

fn similar_artist(remote: &str, local: &str) -> bool {
    let ls: Vec<String> = split_artists(local).iter().map(|s| norm_key(s)).filter(|s| s.chars().count() >= 2).collect();
    let rs: Vec<String> = split_artists(remote).iter().map(|s| norm_key(s)).filter(|s| s.chars().count() >= 2).collect();
    if ls.is_empty() || rs.is_empty() {
        return true;
    }
    ls.iter().any(|l| rs.iter().any(|r| l.contains(r.as_str()) || r.contains(l.as_str())))
}

/// 走系统 HTTP 栈（WinHTTP）：自动用系统代理和系统证书，不额外带 TLS 库。
#[cfg(windows)]
fn http_get(url: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    };

    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let agent = wide("DreamMusic/0.1 (Rust)");
    let whost = wide(host);
    let wpath = wide(path);

    unsafe {
        let ses = WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if ses.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(ses, 5000, 5000, 5000, 9000);
        let conn = WinHttpConnect(ses, PCWSTR(whost.as_ptr()), 443, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(ses);
            return None;
        }
        let req = WinHttpOpenRequest(conn, PCWSTR::null(), PCWSTR(wpath.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
        let mut out = Vec::new();
        if !req.is_null() {
            if WinHttpSendRequest(req, None, None, 0, 0, 0).is_ok()
                && WinHttpReceiveResponse(req, std::ptr::null_mut()).is_ok()
            {
                loop {
                    let mut avail = 0u32;
                    if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                        break;
                    }
                    let mut buf = vec![0u8; avail as usize];
                    let mut read = 0u32;
                    if WinHttpReadData(req, buf.as_mut_ptr().cast(), avail, &mut read).is_err() || read == 0 {
                        break;
                    }
                    buf.truncate(read as usize);
                    out.extend_from_slice(&buf);
                    if out.len() > 2 * 1024 * 1024 {
                        break;
                    }
                }
            }
            let _ = WinHttpCloseHandle(req);
        }
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(ses);
        String::from_utf8(out).ok()
    }
}
