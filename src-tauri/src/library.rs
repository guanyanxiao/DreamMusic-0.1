//! 曲库：目录选择、扫描、标签/封面读取、回灌界面。
//!
//! 只做"把本地文件变成界面能吃的数据"，出声那部分是下一步（播放链）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use base64::Engine;
use lofty::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

/// 一首歌在界面上的样子。字段名与前端 `library` 里用的完全一致。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub path: String,
    pub format: String,
    pub thumb: String,
}

impl Track {
    pub fn to_json(&self) -> Value {
        json!({
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "durationMs": self.duration_ms,
            "path": self.path,
            "format": self.format,
            "thumb": self.thumb,
        })
    }
}

/// 曲库本体与播放队列。队列存的是 Track 的副本，索引 -1 表示还没开始放。
static LIB: Mutex<Vec<Track>> = Mutex::new(Vec::new());
static QUEUE: Mutex<(Vec<Track>, i32)> = Mutex::new((Vec::new(), -1));

/// 扫描过的目录，重启后跟着恢复，不用每次重新选。
static DIRS: Mutex<Vec<String>> = Mutex::new(Vec::new());

const AUDIO_EXTS: [&str; 11] = [
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "ape", "aiff", "aif",
];

fn push(win: &WebviewWindow, v: Value) {
    let _ = win.emit("dm://msg", v);
}

fn toast(win: &WebviewWindow, text: &str) {
    push(win, json!({ "type": "toast", "text": text }));
}

/// 前端启动后的第一句 `ready`：把界面需要的初始状态一次性推回去。
pub fn ready(win: &WebviewWindow) {
    push(win, json!({ "type": "ver", "v": env!("CARGO_PKG_VERSION") }));
    push(win, json!({
        "type": "fx",
        "rate": 1.0, "keepPitch": true, "semitones": 0,
        "eqEnabled": false, "eqPreset": "Flat",
        "abA": -1, "abB": -1,
        "sleepTrackEnd": false, "sleepLeftMs": -1
    }));
    crate::prefs::push(win);
    push(win, json!({ "type": "winstate",
        "media": false, "registered": false, "exts": 0, "total": 12, "defaults": 0 }));
    crate::stats::push(win);
    push_library(win);
    mark("ready 回灌曲库完成");
    resume(win);
}

pub fn push_library(win: &WebviewWindow) {
    let items: Vec<Value> = LIB
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(Track::to_json)
        .collect();
    push(win, json!({ "type": "library", "items": items }));
}

/// `open-folder`：选一个目录，扫完替换曲库。
pub fn open_folder(win: &WebviewWindow) {
    let w = win.clone();
    win.dialog().file().pick_folder(move |picked| {
        let Some(p) = picked else { return };
        let Ok(dir) = p.into_path() else { return };
        scan_into(&w, vec![dir]);
    });
}

/// `open-files`：选若干文件，只进播放队列，不动曲库。
pub fn open_files(win: &WebviewWindow) {
    let w = win.clone();
    win.dialog().file().pick_files(move |picked| {
        let Some(list) = picked else { return };
        let files: Vec<PathBuf> = list.into_iter().filter_map(|f| f.into_path().ok()).collect();
        let w2 = w.clone();
        std::thread::spawn(move || {
            let tracks: Vec<Track> = files.iter().filter_map(|p| read_track(p)).collect();
            if tracks.is_empty() {
                toast(&w2, "选中的文件里没有能识别的音频");
                return;
            }
            set_queue(&w2, tracks, 0);
            // 用户是「打开这些文件来听」的，摆好队列就直接起播第一首
            play_current(&w2);
        });
    });
}

/// 扫描目录（后台线程），完成后回灌曲库。
fn scan_into(win: &WebviewWindow, dirs: Vec<PathBuf>) {
    let w = win.clone();
    toast(&w, "正在扫描…");
    std::thread::spawn(move || {
        let mut tracks: Vec<Track> = Vec::new();
        for dir in &dirs {
            for entry in walkdir::WalkDir::new(dir)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let ext = p
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if !AUDIO_EXTS.contains(&ext.as_str()) {
                    continue;
                }
                if let Some(t) = read_track(p) {
                    tracks.push(t);
                }
            }
        }
        tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        let n = tracks.len();
        *LIB.lock().unwrap_or_else(|e| e.into_inner()) = tracks;
        {
            let mut d = DIRS.lock().unwrap_or_else(|e| e.into_inner());
            d.clear();
            d.extend(dirs.iter().map(|p| p.to_string_lossy().to_string()));
            save_dirs(&d);
        }
        push_library(&w);
        save_cache();
        // 曲库到位后把队列也摆成整个曲库，点播放就能直接出声。
        // 索引要跟着正在放的那一首走：续播着扫完盘，不能把选中项跳回第一首。
        let all = LIB.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !all.is_empty() {
            let cur = crate::audio::current_path();
            let idx = cur
                .and_then(|p| all.iter().position(|t| t.path == p))
                .unwrap_or(0) as i32;
            *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (all, idx);
            push_queue(&w);
        }
        toast(&w, &format!("扫描完成，曲库 {n} 首"));
    });
}

fn read_track(p: &Path) -> Option<Track> {
    let tagged = lofty::read_from_path(p).ok()?;
    let duration_ms = tagged.properties().duration().as_millis() as u64;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());

    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut thumb = String::new();
    if let Some(tag) = tag {
        title = tag.title().map(|s| s.to_string()).unwrap_or_default();
        artist = tag.artist().map(|s| s.to_string()).unwrap_or_default();
        album = tag.album().map(|s| s.to_string()).unwrap_or_default();
        if let Some(pic) = tag.pictures().first() {
            thumb = thumb_data_url(pic.data());
        }
    }
    if title.trim().is_empty() {
        title = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
    }
    let format = p
        .extension()
        .map(|e| e.to_string_lossy().to_uppercase())
        .unwrap_or_default();

    Some(Track {
        title,
        artist,
        album,
        duration_ms,
        path: p.to_string_lossy().to_string(),
        format,
        thumb,
    })
}

/// 列表缩略图：96px 就够了，整库塞原图会把 library 消息撑到几十 MB。
fn thumb_data_url(bytes: &[u8]) -> String {
    cover_data_url(bytes, 96)
}

/// 封面缓存：同一首同一尺寸只解一次图；超 64 条淘汰最久没用的那一条（整表清空会让
/// 翻歌单时反复重解同样的图，列表照样要显示封面）。
static COVERS: std::sync::LazyLock<Mutex<std::collections::HashMap<(String, u32), (String, u64)>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
static COVER_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cover_tick() -> u64 {
    COVER_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 取内嵌封面原图字节。lofty 只读文件头部元数据区，120MB 的 FLAC 也是毫秒级。
pub fn cover_bytes(path: &str) -> Option<Vec<u8>> {
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    tag.pictures().first().map(|p| p.data().to_vec())
}

/// 原图直出：连解码都不做。封面是 webp/gif/bmp 时 `image` 里没编解码器，
/// 解不开就变空白（前端那张纸飞机），而这些格式 WebView2 自己就能画。
fn raw_data_url(bytes: &[u8]) -> String {
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        "jpeg"
    };
    format!(
        "data:image/{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// 封面转 data URL。`size` 为 0 表示原图直出；小图槽（96/160）原图够用就不放大，
/// 放大只会更糊。大图槽（>=256）反过来：内嵌封面普遍只有 480 见方，播放页那张在
/// 144DPI 下要铺到 650 物理像素，直接交给浏览器双线性拉伸就是一片糊，
/// 所以这里用 Lanczos3 放大再轻微锐化，观感贴着原图。
pub fn cover_data_url(bytes: &[u8], size: u32) -> String {
    if size == 0 {
        return raw_data_url(bytes);
    }
    let Ok(img) = image::load_from_memory(bytes) else {
        return raw_data_url(bytes);
    };
    let (w, h) = (img.width(), img.height());
    if size < 256 && w <= size && h <= size {
        return raw_data_url(bytes);
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let small = if side < size {
        cropped
            .resize(size, size, image::imageops::FilterType::Lanczos3)
            .unsharpen(0.8, 1)
    } else {
        cropped.resize(size, size, image::imageops::FilterType::Lanczos3)
    };
    let mut buf = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 88);
    if small.write_with_encoder(enc).is_err() {
        return raw_data_url(bytes);
    }
    format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&buf)
    )
}

/// 封面磁盘缓存目录：`%LOCALAPPDATA%\DreamMusic\cache\covers`。
/// 内存表只活一个进程，而 720 大图要 Lanczos 重采样再 JPEG 编码（几十毫秒），
/// 每次启动都重算就是启动时先看见纸飞机的那一下。落盘后下次直接读文件。
fn covers_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let dir = base.join("DreamMusic").join("cache").join("covers");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 进程启动时刻，打点用（`boot()` 在 main 最开头调一次）。
static BOOT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// 启动打点：重写 `cache\startup.log`，之后每次 `mark` 追加一行毫秒数。
/// 只用来验证"封面到底还在不在重算"，不参与任何逻辑。
pub fn boot() {
    *BOOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    if let Some(dir) = covers_dir().and_then(|d| d.parent().map(Path::to_path_buf)) {
        let _ = std::fs::write(dir.join("startup.log"), "");
    }
}

fn mark(text: &str) {
    let Some(dir) = covers_dir().and_then(|d| d.parent().map(Path::to_path_buf)) else {
        return;
    };
    let ms = BOOT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|t| t.elapsed().as_millis())
        .unwrap_or(0);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("startup.log"))
    {
        let _ = f.write_all(format!("+{ms:>6}ms  {text}\n").as_bytes());
    }
}

fn path_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// 某首歌某尺寸的缓存文件。文件里存的就是完整 data URL，命中时连 base64 都不用再编。
fn cover_file(path: &str, size: u32) -> Option<PathBuf> {
    covers_dir().map(|d| d.join(format!("{:016x}-{size}.txt", path_hash(path))))
}

/// 按路径取封面 data URL：内存 → 磁盘 → 现算并落盘。
pub fn cover_for(path: &str, size: u32) -> String {
    let key = (path.to_string(), size);
    {
        let mut cache = COVERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((hit, t)) = cache.get_mut(&key) {
            if !hit.is_empty() {
                let url = hit.clone();
                *t = cover_tick();
                return url;
            }
        }
    }
    // 磁盘命中：音频文件没有比缓存新就直接用，省掉解标签 + 重采样 + 编码
    if let Some(f) = cover_file(path, size) {
        let fresh = match (std::fs::metadata(path), std::fs::metadata(&f)) {
            (Ok(src), Ok(cached)) => match (src.modified(), cached.modified()) {
                (Ok(a), Ok(b)) => b >= a,
                _ => false,
            },
            _ => false,
        };
        if fresh {
            if let Ok(url) = std::fs::read_to_string(&f) {
                if !url.is_empty() {
                    let mut cache = COVERS.lock().unwrap_or_else(|e| e.into_inner());
                    cache.insert(key, (url.clone(), cover_tick()));
                    if size >= 256 {
                        mark(&format!("封面 {size}px 命中磁盘"));
                    }
                    return url;
                }
            }
        }
    }
    let Some(bytes) = cover_bytes(path) else {
        return String::new();
    };
    let url = cover_data_url(&bytes, size);
    if url.is_empty() {
        return url;
    }
    let mut cache = COVERS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 64 {
        if let Some(old) = cache.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) {
            cache.remove(&old);
        }
    }
    cache.insert(key, (url.clone(), cover_tick()));
    drop(cache);
    // 顺手落盘：下次启动这一步直接读文件，不再解标签、不再重采样
    if let Some(f) = cover_file(path, size) {
        let _ = std::fs::write(f, &url);
    }
    if size >= 256 {
        mark(&format!("封面 {size}px 现算并落盘"));
    }
    url
}

/// 前端 `get-cover{index,lib,size}`：按需回一张对应尺寸的封面。
/// 小图统一按 160 出（列表、队列够用）；`size` 原样回给前端，它靠 `>=256` 决定存大图槽还是列表槽。
pub fn push_cover(win: &WebviewWindow, index: i32, from_lib: bool, size: u32) {
    if index < 0 {
        return;
    }
    let track = if from_lib {
        LIB.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(index as usize)
            .cloned()
    } else {
        QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .get(index as usize)
            .cloned()
    };
    let Some(t) = track else {
        return;
    };
    let want = if size >= 256 { size } else { 160 };
    let cover = cover_for(&t.path, want);
    push(
        win,
        json!({ "type": "cover", "index": index, "lib": from_lib, "size": size, "cover": cover }),
    );
}

/// 只摆队列、不出声：扫盘收尾、换一整队歌都走这里。
/// 出声必须由用户动作触发（`select` / `open-files` 之后的 `play_current`），
/// 否则每次启动扫完盘都会自己从第一首放起来。
/// 现在播放的这一首（懒加载、异步线程里要用它的歌名歌手去查歌词）。
pub fn current_track() -> Option<Track> {
    let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.1 < 0 {
        return None;
    }
    q.0.get(q.1 as usize).cloned()
}

pub fn set_queue(win: &WebviewWindow, items: Vec<Track>, index: i32) {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (items, index);
    push_queue(win);
}

pub fn push_queue(win: &WebviewWindow) {
    let (items, index) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.clone(), q.1)
    };
    let list: Vec<Value> = items.iter().map(Track::to_json).collect();
    push(win, json!({ "type": "queue", "items": list, "index": index }));
}

/// `select {value}`：点队列里的第 N 首，直接换歌播放
pub fn select(win: &WebviewWindow, value: i32) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if value < 0 || value as usize >= q.0.len() {
        return;
    }
    q.1 = value;
    let t = q.0[value as usize].clone();
    drop(q);
    push_queue(win);
    play(win, value, &t);
}

/// 装一首并开声（装载失败的提示由 audio 层发）
fn play(win: &WebviewWindow, index: i32, t: &Track) {
    crate::audio::play_index(win, index, t);
}

/// 播放当前选中的那首；还没选过就从头开始
pub fn play_current(win: &WebviewWindow) {
    let (items, index) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.clone(), q.1)
    };
    let idx = if index < 0 { 0 } else { index };
    if let Some(t) = items.get(idx as usize) {
        let t = t.clone();
        {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            q.1 = idx;
        }
        push_queue(win);
        play(win, idx, &t);
    }
}

/// 换到上一首 / 下一首（到头绕回另一头）
pub fn step(win: &WebviewWindow, dir: i32) {
    let (items, index) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.clone(), q.1)
    };
    if items.is_empty() {
        return;
    }
    let n = items.len() as i32;
    let next = ((index.max(0) + dir) % n + n) % n;
    let t = items[next as usize].clone();
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.1 = next;
    }
    push_queue(win);
    play(win, next, &t);
}

/// `queue {indices}`：按曲库下标换一队歌，并从第一首开始放。
/// 界面点曲库任意一行、点「播放全部」走的都是这条（它把"从这首往后"整队发过来，
/// 所以第一项就该响）。仅摆队列不出声的场合（扫盘收尾）走 `set_queue`，不要走这里。
pub fn queue_from_lib(win: &WebviewWindow, indices: &[usize]) {
    let lib = LIB.lock().unwrap_or_else(|e| e.into_inner());
    let items: Vec<Track> = indices.iter().filter_map(|i| lib.get(*i).cloned()).collect();
    drop(lib);
    if items.is_empty() {
        return;
    }
    set_queue(win, items, 0);
    play_current(win);
}

/// 启动：先把上次的曲库缓存摆上（几千首也秒开），再按偏好决定要不要重扫、要不要续播。
pub fn startup(win: &WebviewWindow) {
    let cached = load_cache();
    if !cached.is_empty() {
        let idx = 0;
        mark(&format!("曲库缓存载入 {} 首", cached.len()));
        *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (cached.clone(), idx);
        *LIB.lock().unwrap_or_else(|e| e.into_inner()) = cached;
        push_library(win);
        push_queue(win);
    }

    let dirs = load_dirs();
    if !dirs.is_empty() && crate::prefs::get().scan_on_start {
        let paths: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
        scan_into(win, paths);
    }
}

/// 续播：把上次那一首摆回去、定位到那一秒，但保持暂停。
/// 必须等界面 `ready` 之后再调用——建窗那一刻页面还没挂监听，推什么都是丢的。
fn resume(win: &WebviewWindow) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    if !crate::prefs::get().resume_on_start {
        return;
    }
    let Some(s) = crate::session::load() else { return };
    let found = {
        let lib = LIB.lock().unwrap_or_else(|e| e.into_inner());
        lib.iter()
            .position(|t| t.path == s.path)
            .map(|i| (i as i32, lib[i].clone()))
    };
    let Some((index, track)) = found else { return };
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).1 = index;
    push_queue(win);
    crate::audio::load_paused(win, index, &track, s.position_ms);
}

/// 曲库缓存沿用旧版的文件名与形状（裸数组），两边互相能读。
fn cache_path() -> Option<PathBuf> {
    app_dir().map(|d| d.join("library-cache.json"))
}

fn save_cache() {
    let Some(p) = cache_path() else { return };
    let items = LIB.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let _ = std::fs::write(p, serde_json::to_string(&items).unwrap_or_default());
}

fn load_cache() -> Vec<Track> {
    let Some(txt) = cache_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&txt) else { return Vec::new() };
    // 旧版是裸数组，万一以后包成 {items:[…]} 也认
    let arr = match v.get("items") {
        Some(items) => items.clone(),
        None => v,
    };
    serde_json::from_value::<Vec<Track>>(arr).unwrap_or_default()
}

/// `%APPDATA%\DreamMusic`：曲库、偏好、账本、续播位置都放这一层。
pub fn app_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let dir = base.join("DreamMusic");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn config_path() -> Option<PathBuf> {
    app_dir().map(|d| d.join("library.json"))
}

fn load_dirs() -> Vec<String> {
    let Some(p) = config_path() else {
        return Vec::new();
    };
    let Ok(txt) = std::fs::read_to_string(p) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    v.get("dirs")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn save_dirs(dirs: &[String]) {
    let Some(p) = config_path() else { return };
    let _ = std::fs::write(p, json!({ "dirs": dirs }).to_string());
}
