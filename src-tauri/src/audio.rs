//! 播放链：rodio（symphonia 解码 + cpal 输出）。
//!
//! 只用默认特性里的 mp3 / flac / mp4(aac) / vorbis / wav —— 正好覆盖曲库扫的那几种。
//! 设备采样率、声道数、重采样都交给 rodio 的 mixer，这里不自己写转换。

use std::fs::File;
use std::io::BufReader;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

use crate::library::Track;

struct Eng {
    /// 输出设备句柄，丢了声音就停，必须一直拿着
    _sink: MixerDeviceSink,
    player: Player,
    track: Track,
    index: i32,
    playing: bool,
    volume: u8,
    /// 上一次 seek 带的号，原样回灌给界面（前端靠它对回执）
    sid: Option<i64>,
    /// 账本的三个节拍：累加、落盘、落续播位置
    last_tick: Instant,
    last_stats_save: Instant,
    last_session_save: Instant,
}

static ENG: Mutex<Option<Eng>> = Mutex::new(None);

/// 多声道下混成立体声。rodio 自带的声道转换对 6→2 是"只留前两个声道、其余丢掉"，
/// 5.1 里人声几乎全在中置，结果就是上一首正常、5.1 的曲子人声发虚、整体小 10dB。
/// 这里按 ITU-R BS.775 矩阵先混成 2.0 再交给 rodio：L=FL+.7071·FC+.7071·SL，R=FR+.7071·FC+.7071·SR，LFE 丢弃。
/// 系数与 `ffmpeg -ac 2` 的默认下混一致（实测两声道相关系数 1.0）。
struct Stereoize<S> {
    inner: S,
    ch: usize,
    buf: [f32; 2],
    idx: usize,
}

impl<S: rodio::Source> Stereoize<S> {
    fn new(inner: S) -> Self {
        let ch = inner.channels().get() as usize;
        Stereoize { inner, ch, buf: [0.0, 0.0], idx: 0 }
    }
}

impl<S: rodio::Source> Iterator for Stereoize<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        match self.ch {
            2 => return self.inner.next(),
            1 => {
                // 单声道：两个声道都放原样
                if self.idx == 0 {
                    let s = self.inner.next()?;
                    self.buf = [s, s];
                } else {
                    self.idx = 0;
                    return Some(self.buf[1]);
                }
                self.idx = 1;
                return Some(self.buf[0]);
            }
            _ => {}
        }
        if self.idx == 0 {
            let (l, r) = if self.ch == 6 {
                let mut s = [0f32; 6];
                for v in s.iter_mut() {
                    *v = self.inner.next()?;
                }
                (s[0] + C * s[2] + C * s[4], s[1] + C * s[2] + C * s[5])
            } else {
                // 其它非 2.0 布局：只认前后两组，其余照旧丢（不比原来更差）
                let l = self.inner.next()?;
                let mut r = 0.0;
                for _ in 1..self.ch {
                    if let Some(v) = self.inner.next() {
                        r = v;
                    }
                }
                (l, r)
            };
            self.buf = [l, r];
        }
        self.idx ^= 1;
        Some(self.buf[self.idx ^ 1])
    }
}

impl<S: rodio::Source> rodio::Source for Stereoize<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        rodio::ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.idx = 0;
        self.inner.try_seek(pos)
    }
}

/// 中置/环绕的混入系数（-3dB）
const C: f32 = 0.707_106_78;

fn push(win: &WebviewWindow, v: Value) {
    let _ = win.emit("dm://msg", v);
}

/// 每 250ms 推一次进度，顺带处理“这一首放完了”。
pub fn start_ticker(win: WebviewWindow) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(250));
        tick(&win);
    });
}

fn tick(win: &WebviewWindow) {
    let ended = {
        let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        let Some(e) = guard.as_mut() else { return };
        if e.track.path.is_empty() {
            return;
        }
        let now = Instant::now();
        let delta = now.duration_since(e.last_tick).as_secs_f64();
        e.last_tick = now;
        // 听歌时长：只累加「真在出声」的这段，delta 异常大说明机器睡过去了，跨过它
        if e.playing && delta > 0.0 && delta < 5.0 {
            crate::stats::add(Some(&e.track.path), delta);
        }
        if e.playing && now.duration_since(e.last_session_save) >= Duration::from_secs(3) {
            e.last_session_save = now;
            crate::session::save(&e.track.path, e.player.get_pos().as_millis() as u64);
        }
        let save_stats = now.duration_since(e.last_stats_save) >= Duration::from_secs(15);
        if save_stats {
            e.last_stats_save = now;
        }
        let position_ms = e.player.get_pos().as_millis() as u64;
        let duration_ms = e.track.duration_ms;
        let mut pos = json!({
            "type": "pos",
            "positionMs": position_ms,
            "durationMs": duration_ms,
            "playing": e.playing,
        });
        if let Some(sid) = e.sid {
            pos["sid"] = json!(sid);
        }
        push(win, pos);
        crate::sysmedia::set_playback(e.playing, position_ms, duration_ms as u64);
        crate::thumbar::set_playing(e.playing);
        let ended = e.playing && e.player.empty();
        (ended, save_stats)
    };
    if ended.0 {
        crate::library::step(win, 1);
    }
    if ended.1 {
        crate::stats::save();
        crate::stats::push(win);
    }
}

/// 正在（或暂停着）的这一首的路径：扫盘结束时用来把队列索引对回来。
pub fn current_path() -> Option<String> {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|e| e.track.path.clone())
}

/// 退出前落续播位置：路径 + 当前毫秒
pub fn current_pos() -> Option<(String, u64)> {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(|e| (e.track.path.clone(), e.player.get_pos().as_millis() as u64))
}

/// 迷你条用：歌名、歌手、是否在出声、进度、总长。没有曲目就返回 None。
pub fn snapshot() -> Option<(String, String, bool, u64, u64)> {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|e| {
        (
            e.track.title.clone(),
            e.track.artist.clone(),
            e.playing,
            e.player.get_pos().as_millis() as u64,
            e.track.duration_ms,
        )
    })
}

/// 当前是不是真在出声（防睡眠要用）
pub fn is_playing() -> bool {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|e| e.playing)
}

fn state_json(e: &Eng) -> Value {
    json!({
        "type": "state",
        "playing": e.playing,
        "durationMs": e.track.duration_ms,
        "volume": e.volume,
        "index": e.index,
        "positionMs": e.player.get_pos().as_millis() as u64,
        "track": {
            "title": e.track.title, "artist": e.track.artist,
            "album": e.track.album, "path": e.track.path,
        },
    })
}

fn push_track(win: &WebviewWindow, e: &Eng) {
    push(
        win,
        json!({ "type": "track", "index": e.index, "title": e.track.title,
                "artist": e.track.artist, "album": e.track.album,
                "path": e.track.path,
                // 播放条/沉浸页用的是这张：原图直出，不再拿 96px 缩略图硬撑大图位
                "cover": crate::library::cover_for(&e.track.path, 0) }),
    );
    // 切歌顺手把歌词递过去，前端不用再多跑一个来回
    crate::lyric::push(win, &e.track.path);
    crate::sysmedia::set_track(
        &e.track.title,
        &e.track.artist,
        &e.track.album,
        &crate::library::cover_for(&e.track.path, 256),
    );
}

/// 装载并立刻播放队列里的第 index 首。
pub fn play_index(win: &WebviewWindow, index: i32, track: &Track) {
    let file = match File::open(&track.path) {
        Ok(f) => f,
        Err(err) => {
            push(win, json!({ "type": "error", "message": format!("打不开文件：{err}") }));
            return;
        }
    };
    let src = match Decoder::new(BufReader::new(file)) {
        // 套一层频谱采样，原样出声
        Ok(d) => crate::spectrum::Tap::new(Stereoize::new(d)),
        Err(err) => {
            push(win, json!({ "type": "error", "message": format!("解不了这个格式：{err}") }));
            return;
        }
    };

    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let sink = match DeviceSinkBuilder::open_default_sink() {
            Ok(s) => s,
            Err(err) => {
                push(win, json!({ "type": "error", "message": format!("音频设备打不开：{err}") }));
                return;
            }
        };
        let player = Player::connect_new(sink.mixer());
        player.set_volume(0.8);
        let now = Instant::now();
        *guard = Some(Eng {
            _sink: sink,
            player,
            track: track.clone(),
            index,
            playing: true,
            volume: 80,
            sid: None,
            last_tick: now,
            last_stats_save: now,
            last_session_save: now,
        });
    }
    let Some(e) = guard.as_mut() else { return };
    e.player.stop();
    e.player.set_volume(e.volume as f32 / 100.0);
    e.player.append(src);
    e.player.play();
    e.track = track.clone();
    e.index = index;
    e.playing = true;
    e.last_tick = Instant::now();
    crate::stats::touch(&track.path, &track.title, &track.artist);
    crate::session::save(&track.path, 0);
    push_track(win, e);
    push(win, state_json(e));
    drop(guard);
    crate::prefs::apply_sleep_block();
}

/// 续播：把上次那一首摆上去，定位到上次那一秒，但保持暂停（用户按播放才出声）。
pub fn load_paused(win: &WebviewWindow, index: i32, track: &Track, ms: u64) {
    let Ok(file) = File::open(&track.path) else { return };
    let Ok(d) = Decoder::new(BufReader::new(file)) else { return };
    let src = crate::spectrum::Tap::new(Stereoize::new(d));

    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let Ok(sink) = DeviceSinkBuilder::open_default_sink() else { return };
        let player = Player::connect_new(sink.mixer());
        player.set_volume(0.8);
        let now = Instant::now();
        *guard = Some(Eng {
            _sink: sink,
            player,
            track: track.clone(),
            index,
            playing: false,
            volume: 80,
            sid: None,
            last_tick: now,
            last_stats_save: now,
            last_session_save: now,
        });
    }
    let Some(e) = guard.as_mut() else { return };
    e.player.stop();
    e.player.append(src);
    let _ = e.player.try_seek(Duration::from_millis(ms));
    e.player.pause();
    e.track = track.clone();
    e.index = index;
    e.playing = false;
    push_track(win, e);
    push(win, state_json(e));
}

pub fn toggle(win: &WebviewWindow) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else {
        drop(guard);
        crate::library::play_current(win);
        return;
    };
    if e.playing {
        e.player.pause();
        e.playing = false;
    } else {
        e.player.play();
        e.playing = true;
    }
    let v = state_json(e);
    drop(guard);
    push(win, v);
    crate::prefs::apply_sleep_block();
}

pub fn set_playing(win: &WebviewWindow, on: bool) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    if on == e.playing {
        return;
    }
    if on {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.playing = on;
    e.last_tick = Instant::now();
    let v = state_json(e);
    drop(guard);
    push(win, v);
    crate::prefs::apply_sleep_block();
}

pub fn seek(win: &WebviewWindow, ms: u64, sid: Option<i64>) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    if e.player.try_seek(Duration::from_millis(ms)).is_err() {
        return;
    }
    e.sid = sid;
    let mut v = state_json(e);
    v["sid"] = json!(sid);
    drop(guard);
    push(win, v);
}

/// 滚轮一格 ±4：桌面歌词条上滚音量用（C# 版同一个行为）
pub fn bump_volume(win: &WebviewWindow, d: i32) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    e.volume = (e.volume as i32 + d).clamp(0, 100) as u8;
    e.player.set_volume(e.volume as f32 / 100.0);
    let s = state_json(e);
    drop(guard);
    push(win, s);
}

pub fn set_volume(win: &WebviewWindow, v: u8) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    e.volume = v.min(100);
    e.player.set_volume(e.volume as f32 / 100.0);
    let s = state_json(e);
    drop(guard);
    push(win, s);
}
