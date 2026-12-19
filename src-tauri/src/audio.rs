//! 播放链：rodio（symphonia 解码 + cpal 输出）。
//!
//! 只用默认特性里的 mp3 / flac / mp4(aac) / vorbis / wav —— 正好覆盖曲库扫的那几种。
//! 设备采样率、声道数、重采样都交给 rodio 的 mixer，这里不自己写转换。

use std::fs::File;
use std::io::BufReader;
use std::sync::Mutex;
use std::time::Duration;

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
}

static ENG: Mutex<Option<Eng>> = Mutex::new(None);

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
        let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        let Some(e) = guard.as_ref() else { return };
        if e.track.path.is_empty() {
            return;
        }
        let mut pos = json!({
            "type": "pos",
            "positionMs": e.player.get_pos().as_millis() as u64,
            "durationMs": e.track.duration_ms,
            "playing": e.playing,
        });
        if let Some(sid) = e.sid {
            pos["sid"] = json!(sid);
        }
        push(win, pos);
        e.playing && e.player.empty()
    };
    if ended {
        crate::library::step(win, 1);
    }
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

fn push_state(win: &WebviewWindow) {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = guard.as_ref() {
        push(win, state_json(e));
    }
}

fn push_track(win: &WebviewWindow, e: &Eng) {
    push(
        win,
        json!({ "type": "track", "index": e.index, "title": e.track.title,
                "artist": e.track.artist, "album": e.track.album,
                "path": e.track.path, "cover": e.track.thumb }),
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
        Ok(d) => d,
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
        *guard = Some(Eng {
            _sink: sink,
            player,
            track: track.clone(),
            index,
            playing: true,
            volume: 80,
            sid: None,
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
    let v = state_json(e);
    drop(guard);
    push(win, v);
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

pub fn set_volume(win: &WebviewWindow, v: u8) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    e.volume = v.min(100);
    e.player.set_volume(e.volume as f32 / 100.0);
    let s = state_json(e);
    drop(guard);
    push(win, s);
}
