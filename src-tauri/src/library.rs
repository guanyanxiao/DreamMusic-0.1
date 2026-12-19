//! 曲库：目录选择、扫描、标签/封面读取、回灌界面。
//!
//! 只做"把本地文件变成界面能吃的数据"，出声那部分是下一步（播放链）。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use lofty::prelude::*;
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

/// 一首歌在界面上的样子。字段名与前端 `library` 里用的完全一致。
#[derive(Clone)]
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
    push(win, json!({ "type": "prefs",
        "closeToTray": true, "preventSleep": false, "autoStart": false,
        "scanOnStart": true, "resumeOnStart": true }));
    push(win, json!({ "type": "winstate",
        "media": false, "registered": false, "exts": 0, "total": 12, "defaults": 0 }));
    push(win, json!({ "type": "stats",
        "todaySeconds": 0, "weekSeconds": 0, "totalSeconds": 0, "trackCount": 0,
        "days": week_days() }));
    push_library(win);
}

fn week_days() -> Value {
    // 统计账本还没做，先给 7 个空的柱子，界面不至于报错。
    let names = ["一", "二", "三", "四", "五", "六", "日"];
    Value::Array(
        names
            .iter()
            .map(|n| json!({ "date": "", "weekday": n, "seconds": 0 }))
            .collect(),
    )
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
        // 曲库到位后把队列也摆成整个曲库，点播放就能直接出声
        let all = LIB.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !all.is_empty() {
            *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (all, 0);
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

/// 封面缩成 96px 的 jpeg 再转 data URL：内嵌图动辄几百 KB，整库塞原图会把消息撑爆。
fn thumb_data_url(bytes: &[u8]) -> String {
    let Ok(img) = image::load_from_memory(bytes) else {
        return String::new();
    };
    let small = img.thumbnail(96, 96);
    let mut buf = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 70);
    if small.write_with_encoder(enc).is_err() {
        return String::new();
    }
    format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&buf)
    )
}

pub fn set_queue(win: &WebviewWindow, items: Vec<Track>, index: i32) {
    let track = items.get(index.max(0) as usize).cloned();
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (items, index);
    push_queue(win);
    if let Some(t) = track {
        play(win, index, &t);
    }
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

/// `queue {indices}`：按曲库下标换一队歌
pub fn queue_from_lib(win: &WebviewWindow, indices: &[usize]) {
    let lib = LIB.lock().unwrap_or_else(|e| e.into_inner());
    let items: Vec<Track> = indices.iter().filter_map(|i| lib.get(*i).cloned()).collect();
    drop(lib);
    if items.is_empty() {
        return;
    }
    set_queue(win, items, 0);
}

/// 启动时把上次扫过的目录接回来（扫盘要读标签，放后台，不挡开窗）
pub fn startup(win: &WebviewWindow) {
    let dirs = load_dirs();
    if dirs.is_empty() {
        return;
    }
    let paths: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
    scan_into(win, paths);
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let dir = base.join("DreamMusic");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("library.json"))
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
