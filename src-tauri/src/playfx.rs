//! 播放辅助效果：A-B 循环、睡眠定时。
//!
//! 注意：均衡器 / 变速 / 变调 / keep-pitch 属于 DSP 音频链，排在阶段 2。
//! 在真实处理链接入前，commands 里这四条只记日志、不改变音频状态，
//! 这里也不回推伪造的 eq/rate 生效回执（前端会保留用户选择并在启动时重发）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

/// (A 点 ms, B 点 ms)，-1 表示未设置。
static AB: Mutex<(i64, i64)> = Mutex::new((-1, -1));
/// 绝对时间睡眠倒计时；None 表示没有分钟定时。
static SLEEP_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// 「本曲结束后暂停」标志。
static TRACK_END: AtomicBool = AtomicBool::new(false);

fn emit(win: &WebviewWindow, v: Value) {
    let _ = win.emit("dm://msg", v);
}

/// 回推 fx 面板状态。rate/eq 等 DSP 字段给的是「引擎尚未接入」的出厂占位，
/// 前端首次收到后会用 localStorage 存档覆盖显示——但不会有任何音频效果，直到阶段 2。
pub fn push_fx(win: &WebviewWindow) {
    let (a, b) = *AB.lock().unwrap_or_else(|e| e.into_inner());
    let track_end = TRACK_END.load(Ordering::Relaxed);
    let left_ms = SLEEP_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|t| {
            t.saturating_duration_since(Instant::now())
                .as_millis() as i64
        })
        .unwrap_or(-1);

    emit(
        win,
        json!({
            "type": "fx",
            "rate": 1.0,
            "keepPitch": true,
            "semitones": 0,
            "eqEnabled": false,
            "eqPreset": "Flat",
            "abA": a,
            "abB": b,
            "sleepTrackEnd": track_end,
            "sleepLeftMs": left_ms,
        }),
    );
}

/// 切歌作废 A-B（睡眠定时与本曲结束标志保留，与 C# `PlayAt` 一致）。
pub fn on_track_changed(win: &WebviewWindow) {
    *AB.lock().unwrap_or_else(|e| e.into_inner()) = (-1, -1);
    push_fx(win);
}

/// `ab-loop {action}`：a / b / clear。位置取音频引擎当前真实进度。
pub fn set_ab(win: &WebviewWindow, action: &str) {
    let pos_ms = crate::audio::current_pos()
        .map(|(_, p)| p as i64)
        .unwrap_or(0);

    {
        let mut ab = AB.lock().unwrap_or_else(|e| e.into_inner());
        match action {
            "a" => {
                ab.0 = pos_ms;
                // A 移到 B 之后时，旧 B 失效，等用户重新设。
                if ab.1 >= 0 && ab.1 <= ab.0 + 500 {
                    ab.1 = -1;
                }
            }
            "b" => {
                ab.1 = pos_ms;
                // B 必须在 A 之后至少 500ms，否则整组清空（C# SetAbLoop 同规则）。
                if ab.0 < 0 || ab.1 <= ab.0 + 500 {
                    *ab = (-1, -1);
                    drop(ab);
                    crate::library::toast(win, "B 点要在 A 点之后至少 0.5 秒");
                    push_fx(win);
                    return;
                }
            }
            "clear" => *ab = (-1, -1),
            _ => {}
        }
    }
    push_fx(win);
}

/// 播放 tick 调用：当前位置越过 B 点时返回 A 点毫秒，由音频层在锁外 seek 回去。
pub fn ab_cross(position_ms: u64) -> Option<u64> {
    let (a, b) = *AB.lock().unwrap_or_else(|e| e.into_inner());
    if a >= 0 && b > a && position_ms as i64 >= b {
        Some(a as u64)
    } else {
        None
    }
}

/// `sleep`：`{minutes}` 分钟定时，或 `{mode:"track-end"|"cancel"}`。
pub fn sleep(win: &WebviewWindow, msg: &Value) {
    match msg.get("mode").and_then(Value::as_str) {
        Some("cancel") => {
            *SLEEP_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            TRACK_END.store(false, Ordering::Relaxed);
            crate::library::toast(win, "已取消睡眠定时");
        }
        Some("track-end") => {
            *SLEEP_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            TRACK_END.store(true, Ordering::Relaxed);
            crate::library::toast(win, "将在本曲结束后暂停");
        }
        _ => {
            let minutes = msg.get("minutes").and_then(Value::as_i64).unwrap_or(0);
            if minutes <= 0 {
                return;
            }
            *SLEEP_AT.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Instant::now() + Duration::from_secs((minutes * 60) as u64));
            TRACK_END.store(false, Ordering::Relaxed);
            crate::library::toast(win, &format!("{minutes} 分钟后暂停播放"));
        }
    }
    push_fx(win);
}

/// 自然结束时由播放状态机取走「本曲结束暂停」标志（一次性）。
pub fn take_track_end() -> bool {
    TRACK_END.swap(false, Ordering::SeqCst)
}

/// 分钟定时是否到点；到点同时清掉 deadline，保证只触发一次。
pub fn deadline_due() -> bool {
    let mut at = SLEEP_AT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = *at {
        if Instant::now() >= t {
            *at = None;
            return true;
        }
    }
    false
}

/// 分钟定时到点：强制暂停并通知前端。
pub fn fire_timer(win: &WebviewWindow) {
    crate::audio::set_playing(win, false);
    push_fx(win);
    emit(
        win,
        json!({ "type": "sleep", "text": "睡眠定时已到，已暂停播放" }),
    );
}

/// 「本曲结束暂停」触发后的前端通知（标志已由状态机取走）。
pub fn notify_sleep(win: &WebviewWindow, text: &str) {
    push_fx(win);
    emit(win, json!({ "type": "sleep", "text": text }));
}
