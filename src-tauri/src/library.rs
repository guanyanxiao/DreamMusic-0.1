//! 曲库：目录选择、扫描、标签/封面读取、回灌界面。
//!
//! 只做"把本地文件变成界面能吃的数据"，出声那部分是下一步（播放链）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use lofty::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::audio::PlayError;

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

// ---------------- 播放模式（0 顺序循环 / 1 单曲循环 / 2 随机 / 3 倒序 / 4 播完即停） ----------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Seq = 0,
    One = 1,
    Shuffle = 2,
    Back = 3,
    StopAtEnd = 4,
}

impl Mode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Mode::One,
            2 => Mode::Shuffle,
            3 => Mode::Back,
            4 => Mode::StopAtEnd,
            _ => Mode::Seq,
        }
    }
}

static MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// 随机模式的「来路栈」：手动跳走前压栈，「上一首」按原路退回。
static HISTORY: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn current_mode() -> Mode {
    Mode::from_u8(MODE.load(Ordering::Relaxed))
}

/// 不引第三方随机库：系统时钟纳秒混合 xorshift，只用于选曲。
fn fast_random(n: usize) -> usize {
    if n <= 1 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut x = nanos ^ 0x243f_6a88_85a3_08d3;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    (x % n as u64) as usize
}

/// 环形 ±1，兼容 index=-1（尚未选曲）的欧几里得取模。
fn wrap_index(index: i32, delta: i32, n: usize) -> usize {
    let n = n as i32;
    let v = ((index + delta) % n + n) % n;
    v as usize
}

/// 随机选曲：n>1 时绝不落在当前这首（与 C# `RandomIndex` 同口径）。
fn shuffle_pick(cur: usize, n: usize, mut roll: impl FnMut(usize) -> usize) -> usize {
    if n <= 1 {
        return 0;
    }
    let mut p = roll(n);
    while p == cur {
        p = roll(n);
    }
    p
}

/// 一首自然播完后宿主应采取的动作。
#[derive(Debug, PartialEq, Eq)]
enum EndAction {
    Goto(usize),
    Replay,
    StopReset,
}

/// 自然结束的选曲决策（纯函数，单测覆盖边界）。
fn decide_auto(mode: Mode, cur: usize, n: usize, roll: impl FnMut(usize) -> usize) -> EndAction {
    match mode {
        Mode::One => EndAction::Replay,
        Mode::StopAtEnd => EndAction::StopReset,
        Mode::Back => {
            if cur > 0 {
                EndAction::Goto(cur - 1)
            } else {
                EndAction::StopReset
            }
        }
        Mode::Shuffle => EndAction::Goto(shuffle_pick(cur, n, roll)),
        Mode::Seq => EndAction::Goto((cur + 1) % n),
    }
}

/// 自动续播的候选顺序：正常下一首放 `first`，后续按模式排满一轮，最后兜底回到当前曲。
/// 顺序/倒序/随机各有边界；单曲/播完即停不走这里。
fn auto_candidates(
    mode: Mode,
    cur: usize,
    n: usize,
    first: usize,
    mut roll: impl FnMut(usize) -> usize,
) -> Vec<usize> {
    match mode {
        Mode::Seq => (0..n).map(|d| (first + d) % n).collect(),
        Mode::Back => (0..cur).rev().collect(),
        Mode::Shuffle => {
            if n == 0 {
                return Vec::new();
            }
            if n == 1 {
                return vec![0];
            }
            let mut out = Vec::with_capacity(n);
            if first != cur && first < n {
                out.push(first);
            }
            let mut tries = 0usize;
            let max_tries = n.saturating_mul(4).max(8);
            while out.len() + 1 < n && tries < max_tries {
                let p = roll(n);
                tries += 1;
                if p != cur && p < n && !out.contains(&p) {
                    out.push(p);
                }
            }
            for i in 0..n {
                if i != cur && !out.contains(&i) {
                    out.push(i);
                }
            }
            if out.len() < n && !out.contains(&cur) {
                out.push(cur);
            }
            out
        }
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptOutcome {
    Played(usize),
    Superseded,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AttemptSummary {
    outcome: AttemptOutcome,
    skipped: usize,
}

/// 依次尝试候选；成功即停，遇到更新 transport 动作取代则静默中止，
/// 全部失败返回 Exhausted（最多一轮，靠候选列表长度封顶）。
fn attempt_candidates(
    candidates: &[usize],
    mut attempt: impl FnMut(usize) -> Result<(), PlayError>,
) -> AttemptSummary {
    let mut skipped = 0usize;
    for &i in candidates {
        match attempt(i) {
            Ok(()) => {
                return AttemptSummary {
                    outcome: AttemptOutcome::Played(i),
                    skipped,
                }
            }
            Err(err) if err.is_superseded() => {
                return AttemptSummary {
                    outcome: AttemptOutcome::Superseded,
                    skipped,
                };
            }
            Err(_) => skipped += 1,
        }
    }
    AttemptSummary {
        outcome: AttemptOutcome::Exhausted,
        skipped,
    }
}

/// 手动切歌候选与历史位置：同一方向最多排一轮（最后兜底回当前曲）；
/// 随机「上一首」先按来路栈从栈顶往下排，再走环形兜底。
struct StepPlan {
    candidates: Vec<usize>,
    /// 随机上一首候选里前多少项来自来路栈；命中其中的项才需要消费来路历史。
    history_prefix: usize,
}

fn manual_candidates(
    mode: Mode,
    cur: usize,
    n: usize,
    dir: i32,
    history: &[usize],
    mut roll: impl FnMut(usize) -> usize,
) -> StepPlan {
    if n == 0 {
        return StepPlan {
            candidates: Vec::new(),
            history_prefix: 0,
        };
    }
    let mut out = Vec::with_capacity(n);
    let mut history_prefix = 0usize;
    if mode == Mode::Shuffle && dir < 0 {
        for &h in history.iter().rev() {
            if h < n && !out.contains(&h) {
                out.push(h);
                history_prefix += 1;
            }
        }
    }
    match mode {
        Mode::Shuffle if dir >= 0 => {
            if n == 1 {
                out.push(0);
            } else {
                let first = shuffle_pick(cur, n, &mut roll);
                return StepPlan {
                    candidates: auto_candidates(Mode::Shuffle, cur, n, first, roll),
                    history_prefix: 0,
                };
            }
        }
        Mode::Back => {
            let sign = if dir >= 0 { -1 } else { 1 };
            for d in 1..n {
                let i = wrap_index(cur as i32, sign * (d as i32), n);
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
        _ => {
            let sign = if dir < 0 { -1 } else { 1 };
            for d in 1..n {
                let i = wrap_index(cur as i32, sign * (d as i32), n);
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
    }
    if !out.contains(&cur) {
        out.push(cur);
    }
    StepPlan {
        candidates: out,
        history_prefix,
    }
}

/// 随机上一首命中来路栈里的项后，把它连同其上方已跳过的坏项一起出栈。
fn consume_history(history: &mut Vec<usize>, played: usize) {
    if let Some(pos) = history.iter().rposition(|&x| x == played) {
        history.truncate(pos);
    }
}

/// 播放状态机诊断日志：`%LOCALAPPDATA%\DreamMusic\cache\playback.log`，不进项目目录。
pub(crate) fn playback_log(line: &str) {
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return;
    };
    let dir = base.join("DreamMusic").join("cache");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("playback.log"))
    {
        let _ = writeln!(
            f,
            "{} {line}",
            chrono::Local::now().format("%H:%M:%S%.3f")
        );
    }
}

const AUDIO_EXTS: [&str; 11] = [
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "ape", "aiff", "aif",
];

fn push(win: &WebviewWindow, v: Value) {
    let _ = win.emit("dm://msg", v);
}

pub(crate) fn toast(win: &WebviewWindow, text: &str) {
    push(win, json!({ "type": "toast", "text": text }));
}

/// 前端启动后的第一句 `ready`：把界面需要的初始状态一次性推回去。
pub fn ready(win: &WebviewWindow) {
    push(win, json!({ "type": "ver", "v": env!("CARGO_PKG_VERSION") }));
    // A-B / 睡眠定时的真实状态（DSP 四项仍为阶段 2 待接入，见 playfx 模块说明）。
    crate::playfx::push_fx(win);
    crate::prefs::push(win);
    crate::winassoc::push_state(win);
    crate::stats::push(win);
    push_library(win);
    push_queue(win);
    crate::audio::resync(win);
    mark("ready 回灌曲库完成");
    RESUME_READY.store(true, Ordering::SeqCst);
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
            // 用户是「打开这些文件来听」的：打开成功才替换队列，失败时旧队列与旧播放态保持一致。
            let _ = play_and_replace_queue(&w2, tracks, 0, false);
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

/// 取仍然新鲜的磁盘封面；音频文件没有比缓存新才可用。
fn fresh_cover_file(path: &str, size: u32) -> Option<String> {
    let f = cover_file(path, size)?;
    let fresh = match (std::fs::metadata(path), std::fs::metadata(&f)) {
        (Ok(src), Ok(cached)) => match (src.modified(), cached.modified()) {
            (Ok(a), Ok(b)) => b >= a,
            _ => false,
        },
        _ => false,
    };
    if !fresh {
        return None;
    }
    std::fs::read_to_string(&f).ok().filter(|url| !url.is_empty())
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
    if let Some(url) = fresh_cover_file(path, size) {
        let mut cache = COVERS.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(key, (url.clone(), cover_tick()));
        if size >= 256 {
            mark(&format!("封面 {size}px 命中磁盘"));
        }
        return url;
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
    if value < 0 {
        return;
    }
    let _ = goto(win, value as usize, false);
}

/// 换整队并从 target 起播：只有音频真正打开成功才提交队列，失败保持旧队列/旧下标/旧状态。
fn play_and_replace_queue(
    win: &WebviewWindow,
    items: Vec<Track>,
    target: usize,
    clear_history: bool,
) -> Result<(), PlayError> {
    let Some(track) = items.get(target).cloned() else {
        return Err(PlayError::Failed(format!("队列下标越界：{target}")));
    };
    if let Err(err) = play(win, target as i32, &track) {
        if !err.is_superseded() {
            playback_log(&format!("goto {target} failed: {err}"));
        }
        return Err(err);
    }
    if clear_history {
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.0 = items;
        q.1 = target as i32;
    }
    playback_log(&format!("goto {target} from_history=false"));
    push_queue(win);
    Ok(())
}

/// 切到队列第 target 首并起播。
/// `from_history=true` 表示随机模式「上一首」弹栈退回，本次不再压入来路栈。
fn goto(win: &WebviewWindow, target: usize, from_history: bool) -> Result<(), PlayError> {
    let (t, old) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = q.0.get(target).cloned() else {
            return Err(PlayError::Failed(format!("队列下标越界：{target}")));
        };
        (t, q.1)
    };
    match play(win, target as i32, &t) {
        Ok(()) => {
            {
                let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                if target < q.0.len() {
                    q.1 = target as i32;
                }
            }
            if current_mode() == Mode::Shuffle
                && !from_history
                && old >= 0
                && old as usize != target
            {
                HISTORY
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(old as usize);
            }
            playback_log(&format!("goto {target} from_history={from_history}"));
            push_queue(win);
            Ok(())
        }
        Err(err) => {
            if !err.is_superseded() {
                playback_log(&format!("goto {target} failed: {err}"));
            }
            Err(err)
        }
    }
}

/// `play-mode {mode}`：前端切换时发，启动也会重发；切模式清空随机来路栈。
pub fn set_mode(mode: i64) {
    let m = Mode::from_u8(mode.clamp(0, 4) as u8);
    let prev = MODE.swap(m as u8, Ordering::Relaxed);
    if prev != m as u8 {
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clear();
        playback_log(&format!(
            "play-mode {} -> {}",
            Mode::from_u8(prev) as u8,
            m as u8
        ));
    }
}

/// `play-lib {value}`：播放页点歌——队列按整库重建并从该首起播；失败保持旧队列不变。
pub fn play_lib(win: &WebviewWindow, index: i64) {
    let all = LIB.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if index < 0 || index as usize >= all.len() {
        return;
    }
    let _ = play_and_replace_queue(win, all, index as usize, true);
}

/// `queue-sort {field,dir}`：只重排队列，按路径把当前播放项指回来，不碰播放器。
pub fn sort_queue(win: &WebviewWindow, field: &str, descending: bool) {
    let lib_order: HashMap<String, usize> = LIB
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .enumerate()
        .map(|(i, t)| (t.path.clone(), i))
        .collect();

    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.0.len() < 2 {
        return;
    }
    let current_path = if q.1 >= 0 {
        q.0.get(q.1 as usize).map(|t| t.path.clone())
    } else {
        None
    };

    match field {
        "none" => q
            .0
            .sort_by_key(|t| lib_order.get(&t.path).copied().unwrap_or(usize::MAX)),
        "artist" => q
            .0
            .sort_by(|a, b| a.artist.to_lowercase().cmp(&b.artist.to_lowercase())),
        "album" => q
            .0
            .sort_by(|a, b| a.album.to_lowercase().cmp(&b.album.to_lowercase())),
        "duration" => q.0.sort_by_key(|t| t.duration_ms),
        "format" => q
            .0
            .sort_by(|a, b| a.format.to_lowercase().cmp(&b.format.to_lowercase())),
        // title 与未知字段都按标题排（C# 默认分支）
        _ => q
            .0
            .sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
    }
    if descending {
        q.0.reverse();
    }

    q.1 = current_path
        .and_then(|p| q.0.iter().position(|t| t.path == p))
        .map(|i| i as i32)
        .unwrap_or(-1);
    drop(q);
    playback_log(&format!("queue-sort {field} desc={descending}"));
    push_queue(win);
}

/// `queue-insert {index}`：把曲库该首插到当前曲之后；按路径去重；当前播放不被打乱。
pub fn queue_insert(win: &WebviewWindow, lib_index: usize) {
    let item = LIB
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(lib_index)
        .cloned();
    let Some(item) = item else { return };

    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let current_path = if q.1 >= 0 {
        q.0.get(q.1 as usize).map(|t| t.path.clone())
    } else {
        None
    };
    q.0.retain(|t| t.path != item.path);
    // 去重后按「当前曲路径」重新定位插入点，避免用过期下标。
    let at = insert_anchor(&q.0, current_path.as_deref());
    q.0.insert(at, item);
    q.1 = current_path
        .and_then(|p| q.0.iter().position(|t| t.path == p))
        .map(|i| i as i32)
        .unwrap_or(-1);
    drop(q);

    push_queue(win);
    toast(win, "已推荐到播放队列");
}

/// 装一首并开声（装载失败的提示由 audio 层发）
fn play(win: &WebviewWindow, index: i32, t: &Track) -> Result<(), PlayError> {
    crate::audio::play_index(win, index, t)
}

/// 播放当前选中的那首；还没选过就从头开始。打开失败时不推进队列下标。
pub fn play_current(win: &WebviewWindow) {
    let (items, index) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.clone(), q.1)
    };
    let idx = if index < 0 { 0 } else { index };
    if let Some(t) = items.get(idx as usize) {
        let t = t.clone();
        if play(win, idx, &t).is_ok() {
            {
                let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                if idx as usize >= q.0.len() {
                    return;
                }
                q.1 = idx;
            }
            push_queue(win);
        }
    }
}

/// 手动上一首 / 下一首。前端按钮、SMTC 媒体键、任务栏缩略图、托盘、桌面歌词都走这里。
pub fn step(win: &WebviewWindow, dir: i32) {
    let (items, index) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.clone(), q.1)
    };
    let n = items.len();
    if n == 0 {
        return;
    }
    let mode = current_mode();
    let history_snapshot = if mode == Mode::Shuffle {
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clone()
    } else {
        Vec::new()
    };

    // 还没选过任何一首：下一首从第一首起，上一首落到最后一首，沿同一方向最多一轮。
    let plan = if index < 0 {
        let candidates: Vec<usize> = if dir < 0 {
            (0..n).rev().collect()
        } else {
            (0..n).collect()
        };
        StepPlan {
            candidates,
            history_prefix: 0,
        }
    } else {
        manual_candidates(mode, index as usize, n, dir, &history_snapshot, fast_random)
    };
    if plan.candidates.is_empty() {
        return;
    }

    let summary = attempt_candidates(&plan.candidates, |i| {
        let from_history = dir < 0
            && mode == Mode::Shuffle
            && plan
                .candidates
                .iter()
                .take(plan.history_prefix)
                .any(|&h| h == i);
        goto(win, i, from_history).map_err(|err| {
            if !err.is_superseded() {
                playback_log(&format!("step dir={dir} skip bad {i}: {err}"));
            }
            err
        })
    });
    match summary.outcome {
        AttemptOutcome::Played(i) => {
            if dir < 0
                && mode == Mode::Shuffle
                && plan
                    .candidates
                    .iter()
                    .take(plan.history_prefix)
                    .any(|&h| h == i)
            {
                let mut h = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
                consume_history(&mut h, i);
            }
            playback_log(&format!(
                "step dir={dir} play {i} skipped={}",
                summary.skipped
            ));
        }
        AttemptOutcome::Superseded => return,
        AttemptOutcome::Exhausted => {
            playback_log(&format!(
                "step dir={dir} exhausted skipped={}",
                summary.skipped
            ));
        }
    }
    if summary.skipped > 0 {
        let text = if matches!(summary.outcome, AttemptOutcome::Exhausted) {
            format!(
                "已跳过 {} 首无法播放的曲目，队列中没有可播放的曲目",
                summary.skipped
            )
        } else {
            format!("已跳过 {} 首无法播放的曲目", summary.skipped)
        };
        toast(win, &text);
    }
}

/// 一首自然播完：由音频 tick 在「播放器从有声变空」的结束边沿调用。
/// 手动切歌不走这里，所以播完即停不会拦住用户手动下一首。
pub fn on_ended(win: &WebviewWindow) {
    // 睡眠「本曲结束后暂停」优先于一切续播模式（C# OnEnded 同优先级）。
    if crate::playfx::take_track_end() {
        playback_log("ended: sleep track-end");
        crate::audio::pause_and_rewind(win);
        crate::playfx::notify_sleep(win, "已按睡眠定时在本曲结束后暂停");
        return;
    }

    let (n, cur) = {
        let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.0.is_empty() {
            return;
        }
        (q.0.len(), q.1.max(0) as usize)
    };

    let mode = current_mode();
    match decide_auto(mode, cur, n, fast_random) {
        EndAction::Goto(first) => {
            let candidates = auto_candidates(mode, cur, n, first, fast_random);
            let summary = attempt_candidates(&candidates, |i| {
                goto(win, i, false).map_err(|err| {
                    if !err.is_superseded() {
                        playback_log(&format!("ended: skip bad {i}: {err}"));
                    }
                    err
                })
            });
            match summary.outcome {
                AttemptOutcome::Played(i) => {
                    playback_log(&format!("ended: auto goto {i} skipped={}", summary.skipped));
                }
                AttemptOutcome::Superseded => return,
                AttemptOutcome::Exhausted => {
                    playback_log(&format!(
                        "ended: stop and rewind skipped={}",
                        summary.skipped
                    ));
                    crate::audio::pause_and_rewind(win);
                }
            }
            if summary.skipped > 0 {
                let text = if matches!(summary.outcome, AttemptOutcome::Exhausted) {
                    format!(
                        "已跳过 {} 首无法播放的曲目，队列中没有可播放的曲目",
                        summary.skipped
                    )
                } else {
                    format!("已跳过 {} 首无法播放的曲目", summary.skipped)
                };
                toast(win, &text);
            }
        }
        EndAction::Replay => {
            playback_log("ended: replay one");
            crate::audio::replay(win);
        }
        EndAction::StopReset => {
            playback_log("ended: stop and rewind");
            crate::audio::pause_and_rewind(win);
        }
    }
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
    let _ = play_and_replace_queue(win, items, 0, false);
}

/// 曲库缓存只从磁盘读一次；`warm_cache` 在开窗前先跑，页面 ready 时数据已经就位。
static CACHE_LOADED: AtomicBool = AtomicBool::new(false);

/// 开窗前预热曲库缓存（几千首也秒开）。返回缓存里是否有歌。
pub fn warm_cache() -> bool {
    if CACHE_LOADED.load(Ordering::Acquire) {
        return true;
    }
    let cached = load_cache();
    if cached.is_empty() {
        return false;
    }
    mark(&format!("曲库缓存载入 {} 首", cached.len()));
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = (cached.clone(), 0);
    *LIB.lock().unwrap_or_else(|e| e.into_inner()) = cached;
    CACHE_LOADED.store(true, Ordering::Release);
    true
}

/// 开窗初始化脚本用的续播预览：上次那首的标题/封面先摆上，不等音频文件打开。
/// 只在开启启动续播、曲目仍在缓存中且文件还在时给，避免首屏显示一张播不了的假封面。
pub fn boot_preview() -> Option<Value> {
    if !crate::prefs::get().resume_on_start {
        return None;
    }
    let s = crate::session::load()?;
    if !Path::new(&s.path).is_file() {
        return None;
    }
    let (index, track) = {
        let lib = LIB.lock().unwrap_or_else(|e| e.into_inner());
        let i = lib.iter().position(|t| t.path == s.path)?;
        (i as i32, lib[i].clone())
    };
    let cover = fresh_cover_file(&track.path, 720).unwrap_or_else(|| track.thumb.clone());
    Some(json!({
        "index": index,
        "title": track.title,
        "artist": track.artist,
        "album": track.album,
        "path": track.path,
        "cover": cover,
    }))
}

/// 启动：先把上次的曲库缓存摆上（几千首也秒开），再按偏好决定要不要重扫、要不要续播。
pub fn startup(win: &WebviewWindow) {
    if warm_cache() {
        push_library(win);
        push_queue(win);
        resume(win);
    }

    let dirs = load_dirs();
    if !dirs.is_empty() && crate::prefs::get().scan_on_start {
        let paths: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
        scan_into(win, paths);
    }
}

/// 推荐入队的插入位置：当前曲之后；没有当前曲就追加到队尾。
fn insert_anchor(items: &[Track], current_path: Option<&str>) -> usize {
    current_path
        .and_then(|p| items.iter().position(|t| t.path == p))
        .map(|i| i + 1)
        .unwrap_or(items.len())
        .min(items.len())
}

/// `dupes`：先按文件大小分组，大小相同的再算「头 512KB + 尾 512KB + 大小」SHA256 指纹，
/// 后台线程执行，避免大库卡 UI；最多回 60 组（与 C# 一致）。
pub fn find_dupes(win: &WebviewWindow) {
    let snapshot: Vec<(String, String, String)> = LIB
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|t| (t.path.clone(), t.title.clone(), t.artist.clone()))
        .collect();
    let w = win.clone();
    std::thread::spawn(move || {
        let mut by_size: HashMap<u64, Vec<(String, String, String)>> = HashMap::new();
        for (path, title, artist) in snapshot {
            if let Ok(md) = std::fs::metadata(&path) {
                if md.len() > 0 {
                    by_size.entry(md.len()).or_default().push((path, title, artist));
                }
            }
        }

        let mut groups: Vec<Value> = Vec::new();
        for (size, files) in by_size {
            if files.len() < 2 {
                continue;
            }
            let mut by_hash: HashMap<String, Vec<Value>> = HashMap::new();
            for (path, title, artist) in files {
                let Some(hash) = quick_fingerprint(&path, size) else {
                    continue;
                };
                by_hash.entry(hash).or_default().push(json!({
                    "path": path, "title": title, "artist": artist, "size": size
                }));
            }
            for items in by_hash.into_values() {
                if items.len() >= 2 {
                    groups.push(json!(items));
                }
            }
        }
        groups.truncate(60);
        push(&w, json!({ "type": "dupes", "groups": groups }));
    });
}

/// 快速指纹：头/尾各 512KB 的 SHA256，再拼文件大小（C# `QuickHash` 同口径）。
fn quick_fingerprint(path: &str, size: u64) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    const CHUNK: u64 = 512 * 1024;

    let mut f = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();

    let head_len = CHUNK.min(size) as usize;
    let mut head = vec![0u8; head_len];
    let n = f.read(&mut head).ok()?;
    hasher.update(&head[..n]);

    if size > CHUNK {
        f.seek(SeekFrom::End(-(CHUNK as i64))).ok()?;
        let mut tail = vec![0u8; CHUNK as usize];
        let m = f.read(&mut tail).ok()?;
        hasher.update(&tail[..m]);
    }
    // sha2 0.11 的摘要数组不再直接实现 LowerHex，手动转小写十六进制。
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!("{hex}:{size}"))
}

/// 续播：把上次那一首摆回去、定位到那一秒，但保持暂停。
/// 必须等界面 `ready` 且曲库缓存已载入后再调用——`ready` 来自 IPC 线程，可能早于
/// 主线程 setup 里的 `startup`；两边各调一次，条件满足的那次才真正执行。
static RESUME_READY: AtomicBool = AtomicBool::new(false);
static RESUME_DONE: AtomicBool = AtomicBool::new(false);

fn resume(win: &WebviewWindow) {
    if RESUME_DONE.load(Ordering::SeqCst) || !RESUME_READY.load(Ordering::SeqCst) {
        return;
    }
    if !crate::prefs::get().resume_on_start {
        RESUME_DONE.store(true, Ordering::SeqCst);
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
    RESUME_DONE.store(true, Ordering::SeqCst);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str) -> Track {
        Track {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            path: path.to_string(),
            format: String::new(),
            thumb: String::new(),
        }
    }

    /// 固定随机序列：先返回当前下标（验证会重抽），再返回指定值。
    fn scripted_roll(first_bad: usize, then: usize) -> impl FnMut(usize) -> usize {
        let mut calls = 0;
        move |_| {
            calls += 1;
            if calls == 1 {
                first_bad
            } else {
                then
            }
        }
    }

    #[test]
    fn auto_seq_wraps_only_after_last() {
        assert_eq!(decide_auto(Mode::Seq, 0, 3, fast_random), EndAction::Goto(1));
        assert_eq!(decide_auto(Mode::Seq, 2, 3, fast_random), EndAction::Goto(0));
    }

    #[test]
    fn auto_one_replays_instead_of_advancing() {
        assert_eq!(decide_auto(Mode::One, 1, 3, fast_random), EndAction::Replay);
    }

    #[test]
    fn auto_stop_ends_and_rewinds() {
        assert_eq!(decide_auto(Mode::StopAtEnd, 0, 3, fast_random), EndAction::StopReset);
        assert_eq!(decide_auto(Mode::StopAtEnd, 2, 3, fast_random), EndAction::StopReset);
    }

    #[test]
    fn auto_back_descends_and_stops_at_first() {
        assert_eq!(decide_auto(Mode::Back, 2, 3, fast_random), EndAction::Goto(1));
        assert_eq!(decide_auto(Mode::Back, 0, 3, fast_random), EndAction::StopReset);
    }

    #[test]
    fn auto_shuffle_never_repeats_current() {
        // 随机源第一次故意返回当前下标 1，必须重抽。
        let action = decide_auto(Mode::Shuffle, 1, 4, scripted_roll(1, 3));
        assert_eq!(action, EndAction::Goto(3));
        for n in 1..8usize {
            for cur in 0..n {
                let a = decide_auto(Mode::Shuffle, cur, n, fast_random);
                if n > 1 {
                    assert_ne!(a, EndAction::Goto(cur), "n={n} cur={cur}");
                }
            }
        }
    }

    #[test]
    fn manual_step_directions_and_wrap() {
        assert_eq!(
            manual_candidates(Mode::Seq, 2, 3, 1, &[], fast_random).candidates,
            vec![0, 1, 2]
        );
        assert_eq!(
            manual_candidates(Mode::Back, 0, 3, 1, &[], fast_random).candidates,
            vec![2, 1, 0]
        );
        assert_eq!(
            manual_candidates(Mode::Back, 2, 3, -1, &[], fast_random).candidates,
            vec![0, 1, 2]
        );
        assert_eq!(
            manual_candidates(Mode::Seq, 0, 3, -1, &[], fast_random).candidates,
            vec![2, 1, 0]
        );
        assert_eq!(
            manual_candidates(Mode::Shuffle, 1, 4, 1, &[], scripted_roll(1, 3)).candidates[0],
            3
        );
    }

    #[test]
    fn wrap_index_handles_negative_and_overflow() {
        assert_eq!(wrap_index(-1, 1, 3), 0);
        assert_eq!(wrap_index(0, -1, 3), 2);
        assert_eq!(wrap_index(2, 1, 3), 0);
    }

    #[test]
    fn insert_anchor_after_current_or_tail() {
        let items = vec![track("a"), track("b"), track("c")];
        assert_eq!(insert_anchor(&items, Some("a")), 1);
        assert_eq!(insert_anchor(&items, Some("c")), 3);
        assert_eq!(insert_anchor(&items, Some("missing")), 3);
        assert_eq!(insert_anchor(&items, None), 3);
        assert_eq!(insert_anchor(&[], None), 0);
    }

    #[test]
    fn auto_candidates_cover_one_round_for_goto_modes() {
        // 顺序：从下一首起绕一圈，最后回到当前曲兜底。
        let seq = auto_candidates(Mode::Seq, 1, 4, 2, fast_random);
        assert_eq!(seq, vec![2, 3, 0, 1]);
        assert_eq!(auto_candidates(Mode::Seq, 0, 1, 0, fast_random), vec![0]);

        // 倒序：只往编号小的方向走，到 0 停，不绕回当前曲。
        let back = auto_candidates(Mode::Back, 2, 4, 1, fast_random);
        assert_eq!(back, vec![1, 0]);
        assert_eq!(
            auto_candidates(Mode::Back, 0, 4, 0, fast_random),
            Vec::<usize>::new()
        );

        // 随机：首项与 decide_auto 一致，整轮覆盖全部曲目且当前曲只在末尾兜底。
        let first = match decide_auto(Mode::Shuffle, 1, 4, scripted_roll(1, 3)) {
            EndAction::Goto(i) => i,
            _ => panic!("shuffle 应返回 Goto"),
        };
        assert_ne!(first, 1);
        let sh = auto_candidates(Mode::Shuffle, 1, 4, first, scripted_roll(1, 3));
        assert_eq!(sh.len(), 4);
        assert_eq!(sh[0], first);
        assert_eq!(*sh.last().unwrap(), 1);
        let mut sorted = sh.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3]);
        assert_eq!(
            auto_candidates(Mode::Shuffle, 0, 1, 0, fast_random),
            vec![0]
        );

        // 单曲循环/播完即停不走候选列表。
        assert!(auto_candidates(Mode::One, 0, 3, 1, fast_random).is_empty());
        assert!(auto_candidates(Mode::StopAtEnd, 0, 3, 1, fast_random).is_empty());
    }

    #[test]
    fn skip_bad_files_in_at_most_one_round() {
        let candidates = auto_candidates(Mode::Seq, 0, 5, 1, fast_random);
        let mut tried = Vec::new();
        let hit = attempt_candidates(&candidates, |i| {
            tried.push(i);
            if i == 4 {
                Ok(())
            } else {
                Err(PlayError::Failed("bad".into()))
            }
        });
        assert_eq!(hit.outcome, AttemptOutcome::Played(4));
        assert_eq!(hit.skipped, 3);
        assert_eq!(
            tried,
            vec![1, 2, 3, 4],
            "坏文件被跳过，命中原曲前的最后一首好歌"
        );
        assert!(tried.len() <= candidates.len());

        // 其他曲全坏时，顺序/随机模式在最后一轮回到当前曲兜底。
        let mut tried = Vec::new();
        let hit = attempt_candidates(&candidates, |i| {
            tried.push(i);
            if i == 0 {
                Ok(())
            } else {
                Err(PlayError::Failed("bad".into()))
            }
        });
        assert_eq!(hit.outcome, AttemptOutcome::Played(0));
        assert_eq!(hit.skipped, 4);
        assert_eq!(tried.len(), 5);
        assert_eq!(tried.last(), Some(&0));

        // 整队全坏：一轮内全部失败即停，不无限尝试。
        let mut tried_all = Vec::new();
        let none = attempt_candidates(&candidates, |i| {
            tried_all.push(i);
            Err(PlayError::Failed("bad".into()))
        });
        assert_eq!(none.outcome, AttemptOutcome::Exhausted);
        assert_eq!(none.skipped, 5);
        assert_eq!(tried_all.len(), candidates.len());
        assert_eq!(tried_all, vec![1, 2, 3, 4, 0]);

        let back = auto_candidates(Mode::Back, 3, 4, 2, fast_random);
        let mut tried_back = Vec::new();
        let none_back = attempt_candidates(&back, |i| {
            tried_back.push(i);
            Err(PlayError::Failed("bad".into()))
        });
        assert_eq!(none_back.outcome, AttemptOutcome::Exhausted);
        assert_eq!(none_back.skipped, 3);
        assert_eq!(tried_back, vec![2, 1, 0]);

        // 更新的 transport 动作已接管时必须立刻中止，不能再继续尝试别的曲目。
        let mut tried_superseded = Vec::new();
        let superseded = attempt_candidates(&candidates, |i| {
            tried_superseded.push(i);
            if i == 2 {
                Err(PlayError::Superseded)
            } else {
                Err(PlayError::Failed("bad".into()))
            }
        });
        assert_eq!(superseded.outcome, AttemptOutcome::Superseded);
        assert_eq!(superseded.skipped, 1);
        assert_eq!(tried_superseded, vec![1, 2]);
    }

    #[test]
    fn manual_step_skips_bad_files_all_modes_both_directions() {
        let modes = [
            Mode::Seq,
            Mode::One,
            Mode::Shuffle,
            Mode::Back,
            Mode::StopAtEnd,
        ];
        for mode in modes {
            for dir in [1, -1] {
                let cur = if dir > 0 { 0 } else { 2 };
                let mut roll_n = 0usize;
                let mut roll = move |_: usize| {
                    roll_n += 1;
                    if roll_n == 1 {
                        1
                    } else if roll_n == 2 {
                        2
                    } else {
                        0
                    }
                };
                let plan = manual_candidates(mode, cur, 3, dir, &[], &mut roll);
                assert_eq!(plan.candidates.len(), 3, "{mode:?} dir={dir}");
                let expected = if dir > 0 { 2 } else { 0 };
                let summary = attempt_candidates(&plan.candidates, |i| {
                    if i == 0 || i == 2 {
                        Ok(())
                    } else {
                        Err(PlayError::Failed("bad".into()))
                    }
                });
                assert_eq!(
                    summary.outcome,
                    AttemptOutcome::Played(expected),
                    "{mode:?} dir={dir} cand={:?}",
                    plan.candidates
                );
                let expect_skip = if mode == Mode::Back { 0 } else { 1 };
                assert_eq!(summary.skipped, expect_skip, "{mode:?} dir={dir}");
            }
        }
    }

    #[test]
    fn manual_step_exhausts_all_bad_queue_in_one_round() {
        for mode in [
            Mode::Seq,
            Mode::One,
            Mode::Shuffle,
            Mode::Back,
            Mode::StopAtEnd,
        ] {
            for dir in [1, -1] {
                let mut roll_n = 0usize;
                let mut roll = move |_: usize| {
                    roll_n += 1;
                    if roll_n == 1 {
                        1
                    } else if roll_n == 2 {
                        2
                    } else {
                        0
                    }
                };
                let plan = manual_candidates(mode, 1, 3, dir, &[1], &mut roll);
                let mut tried = Vec::new();
                let summary = attempt_candidates(&plan.candidates, |i| {
                    tried.push(i);
                    Err(PlayError::Failed("bad".into()))
                });
                assert_eq!(
                    summary.outcome,
                    AttemptOutcome::Exhausted,
                    "{mode:?} dir={dir}"
                );
                assert_eq!(summary.skipped, 3, "{mode:?} dir={dir}");
                assert_eq!(tried.len(), 3, "{mode:?} dir={dir}");
                let mut unique = tried.clone();
                unique.sort_unstable();
                unique.dedup();
                assert_eq!(unique.len(), 3, "{mode:?} dir={dir} 候选不能重复超过一轮");
            }
        }
    }

    #[test]
    fn shuffle_prev_failure_preserves_history_and_consumes_on_hit() {
        // 来路栈 [1]（栈顶 1 坏了）：候选先试 1，跳过坏项后走环形兜底试 0，来路历史 [1] 原样保留。
        let history = vec![1usize];
        let plan = manual_candidates(Mode::Shuffle, 2, 3, -1, &history, fast_random);
        assert_eq!(plan.history_prefix, 1);
        assert_eq!(plan.candidates, vec![1, 0, 2]);
        let summary = attempt_candidates(&plan.candidates, |i| {
            if i == 0 {
                Ok(())
            } else {
                Err(PlayError::Failed("bad".into()))
            }
        });
        assert_eq!(summary.outcome, AttemptOutcome::Played(0));
        assert_eq!(summary.skipped, 1);
        // 命中的 0 不在 history_prefix 内（是环形兜底），历史原样保留。
        assert_eq!(history, vec![1]);

        // 若命中栈内更靠下的项，则把它连同上方坏项一起出栈；不命中/整轮失败时不动历史。
        let mut hit_history = vec![0usize, 1];
        consume_history(&mut hit_history, 0);
        assert_eq!(hit_history, Vec::<usize>::new());

        // 栈内命中成功时消费该项；整轮全坏不调用 consume_history，来路历史不丢。
        let history = vec![0usize, 1];
        let plan_hit = manual_candidates(Mode::Shuffle, 2, 3, -1, &history, fast_random);
        assert_eq!(plan_hit.history_prefix, 2);
        assert_eq!(plan_hit.candidates, vec![1, 0, 2]);
        let summary_hit = attempt_candidates(&plan_hit.candidates, |i| {
            if i == 1 {
                Ok(())
            } else {
                Err(PlayError::Failed("bad".into()))
            }
        });
        assert_eq!(summary_hit.outcome, AttemptOutcome::Played(1));
        assert_eq!(summary_hit.skipped, 0);
        let mut after_hit = history.clone();
        consume_history(&mut after_hit, 1);
        assert_eq!(after_hit, vec![0]);

        // 整轮全坏：不调用消费逻辑，来路历史完整保留。
        let kept = history.clone();
        let all_bad = attempt_candidates(&plan_hit.candidates, |_| {
            Err(PlayError::Failed("bad".into()))
        });
        assert_eq!(all_bad.outcome, AttemptOutcome::Exhausted);
        assert_eq!(kept, vec![0, 1]);
    }
}
