//! 听歌时长账本：`%APPDATA%\DreamMusic\stats.json`
//!
//! 只算「真在出声」的时间：暂停、切歌、挂着窗口不说话都不进账。
//! 日表只留最近 400 天，单曲表只留最常听的 600 首，文件不会无限长。

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use chrono::{Datelike, Local};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

#[derive(Serialize, Deserialize, Clone, Default)]
struct TrackStat {
    #[serde(default, alias = "Title")]
    title: String,
    #[serde(default, alias = "Artist")]
    artist: String,
    #[serde(default, alias = "Seconds")]
    seconds: f64,
    #[serde(default, alias = "Plays")]
    plays: u32,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Book {
    #[serde(default, alias = "TotalSeconds")]
    total_seconds: f64,
    /// 日期（yyyy-MM-dd）→ 当天秒数
    #[serde(default, alias = "Days")]
    days: BTreeMap<String, f64>,
    /// 小写全路径 → 单曲数据
    #[serde(default, alias = "Tracks")]
    tracks: HashMap<String, TrackStat>,
    #[serde(default, alias = "UpdatedAt")]
    updated_at: Option<String>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Book) -> T) -> T {
    let mut guard = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let path = crate::library::app_dir().map(|d| d.join("stats.json"));
        let book = match path.clone().and_then(|p| std::fs::read_to_string(p).ok()) {
            Some(txt) => match serde_json::from_str::<Book>(&txt) {
                Ok(b) => b,
                // 认不出来的账本先改名留底，绝不当成空账本覆盖掉
                Err(_) => {
                    if let Some(p) = path {
                        let _ = std::fs::rename(&p, p.with_extension("json.bak"));
                    }
                    Book::default()
                }
            },
            None => Book::default(),
        };
        *guard = Some(book);
    }
    f(guard.as_mut().unwrap())
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

/// 累加一段播放时长（秒）。`path` 为空时只记总量和日表。
pub fn add(path: Option<&str>, seconds: f64) {
    if seconds <= 0.0 || seconds > 30.0 {
        // 超过 30 秒的间隔多半是休眠/卡住，别把它算成听歌
        return;
    }
    with(|b| {
        b.total_seconds += seconds;
        *b.days.entry(today()).or_insert(0.0) += seconds;
        if let Some(p) = path {
            b.tracks.entry(p.to_lowercase()).or_default().seconds += seconds;
        }
    });
}

/// 一首歌开始播：次数 +1，顺手把标题艺人刷新一遍（标签可能改过）。
pub fn touch(path: &str, title: &str, artist: &str) {
    with(|b| {
        let t = b.tracks.entry(path.to_lowercase()).or_default();
        t.title = title.to_string();
        t.artist = artist.to_string();
        t.plays += 1;
        if b.days.len() > 400 {
            let drop: Vec<String> = b.days.keys().take(b.days.len() - 400).cloned().collect();
            drop.iter().for_each(|k| {
                b.days.remove(k);
            });
        }
        if b.tracks.len() > 600 {
            let mut all: Vec<(String, f64)> =
                b.tracks.iter().map(|(k, v)| (k.clone(), v.seconds)).collect();
            all.sort_by(|a, b| a.1.total_cmp(&b.1));
            let drop = all.len() - 600;
            all.into_iter().take(drop).for_each(|(k, _)| {
                b.tracks.remove(&k);
            });
        }
    });
}

pub fn save() {
    let snap = with(|b| {
        b.updated_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        b.clone()
    });
    let Some(dir) = crate::library::app_dir() else { return };
    let _ = std::fs::write(dir.join("stats.json"), serde_json::to_string(&snap).unwrap_or_default());
}

/// 给页面用的一份快照：今日 / 近 7 天 / 累计 / 常听艺人 / 常听单曲。
fn snapshot() -> Value {
    with(|b| {
        let now = Local::now();
        let mut days = Vec::new();
        let mut week = 0.0;
        for i in (0..7).rev() {
            let d = now - chrono::Duration::days(i as i64);
            let key = d.format("%Y-%m-%d").to_string();
            let sec = *b.days.get(&key).unwrap_or(&0.0);
            week += sec;
            days.push(json!({
                "date": key,
                "weekday": weekday_cn(d.weekday().num_days_from_monday()),
                "seconds": sec.round() as i64,
            }));
        }

        let mut artists: HashMap<&str, f64> = HashMap::new();
        for t in b.tracks.values() {
            let name = if t.artist.trim().is_empty() { "未知艺人" } else { t.artist.as_str() };
            *artists.entry(name).or_insert(0.0) += t.seconds;
        }
        let mut artists: Vec<(&str, f64)> = artists.into_iter().collect();
        artists.sort_by(|a, b| b.1.total_cmp(&a.1));

        let mut tracks: Vec<&TrackStat> = b.tracks.values().collect();
        tracks.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));

        json!({
            "type": "stats",
            "totalSeconds": b.total_seconds.round() as i64,
            "todaySeconds": b.days.get(&today()).unwrap_or(&0.0).round() as i64,
            "weekSeconds": week.round() as i64,
            // 听够 20 秒才算「听过一首」，避免点到就切走也被算进曲目数
            "trackCount": b.tracks.values().filter(|t| t.seconds >= 20.0).count(),
            "days": days,
            "artists": artists.iter().take(6).map(|(a, s)| {
                json!({ "artist": a, "seconds": s.round() as i64 })
            }).collect::<Vec<Value>>(),
            "tracks": tracks.iter().rev().take(8).map(|t| {
                json!({ "title": t.title, "artist": t.artist, "seconds": t.seconds.round() as i64 })
            }).collect::<Vec<Value>>(),
        })
    })
}

fn weekday_cn(idx: u32) -> &'static str {
    ["一", "二", "三", "四", "五", "六", "日"][idx as usize % 7]
}

pub fn push(win: &WebviewWindow) {
    let _ = win.emit("dm://msg", snapshot());
}
