//! 播放辅助效果：A-B 循环、睡眠定时，以及 EQ/变速命令入口与 fx 状态回推。
//!
//! 均衡器与变速已接入真实音频链（状态分别由 `eq` / `resample` 模块持有）；
//! 半音移调与保音高仍排在后续阶段，前端可保留选择但当前不改变音频。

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

/// 回推 fx 面板状态：EQ 与倍速给真实生效值；移调仍为占位，保音高未实现固定关闭。
pub fn push_fx(win: &WebviewWindow) {
    // 若用户在首源慢开期间改过 EQ，这里补一次按实际采样率发布，避免新设置滞留到下次重建。
    crate::audio::apply_eq_config();
    let (a, b) = *AB.lock().unwrap_or_else(|e| e.into_inner());
    let track_end = TRACK_END.load(Ordering::Relaxed);
    let eq = crate::eq::ui_state();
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
            "rate": crate::resample::speed(),
            "keepPitch": false,
            "semitones": 0,
            "eqEnabled": eq.enabled,
            "eqPreset": eq.preset,
            "eqGains": eq.gains_db,
            "abA": a,
            "abB": b,
            "sleepTrackEnd": track_end,
            "sleepLeftMs": left_ms,
        }),
    );
}

/// `speed` 命令：0.5–2.0 倍速热更新，音高随速度变化（rubato 可变比率，不重开文件）。
pub fn set_speed(win: &WebviewWindow, msg: &Value) {
    let rate = msg
        .get("value")
        .and_then(Value::as_f64)
        .unwrap_or_else(crate::resample::speed);
    crate::audio::set_playback_speed(win, rate);
    push_fx(win);
}

/// `eq` 命令：把开关、预设和 10 段增益接到真实音频链，参数热更新不重开文件。
pub fn set_eq(_win: &WebviewWindow, msg: &Value) {
    let enabled = match msg.get("enabled") {
        Some(Value::Bool(v)) => *v,
        Some(v) => v.as_i64().unwrap_or(0) != 0,
        None => false,
    };
    let preset = msg.get("preset").and_then(Value::as_str).unwrap_or("Flat");
    let gains: Option<Vec<f64>> = msg.get("gains").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .map(|v| v.as_f64().unwrap_or(0.0))
            .collect::<Vec<_>>()
    });
    crate::eq::set_config(enabled, preset, gains.as_deref());
    crate::audio::apply_eq_config();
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
