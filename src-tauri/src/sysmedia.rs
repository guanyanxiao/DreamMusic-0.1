//! Windows 系统媒体会话（SMTC）。
//!
//! 接上之后系统这边就认得「梦之音乐」在放什么：键盘媒体键、音量键弹出的媒体卡片、
//! 锁屏、蓝牙耳机/车机的 AVRCP、Win11 任务栏的媒体预览，都走这一条通道。
//!
//! 这里只"播报状态 + 收按键"，解码与出声仍然在 `audio`，不换播放引擎。
//! 所有 WinRT 对象都活在本模块自己的线程里（WinRT 对象不是 Send），
//! 外面只通过 channel 递消息，出错一律静默降级——系统集成坏掉不能影响放歌。

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine;
use tauri::{AppHandle, Manager};
use windows::core::{factory, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

/// 系统媒体键触发的动作，跟界面按钮走同一套函数，不另开一份逻辑
fn dispatch(app: &AppHandle, cmd: &str, value: Option<u64>) {
    let Some(win) = app.get_webview_window("main") else { return };
    match cmd {
        "play" => crate::audio::set_playing(&win, true),
        "pause" => crate::audio::set_playing(&win, false),
        "next" => crate::library::step(&win, 1),
        "prev" => crate::library::step(&win, -1),
        "seek" => {
            if let Some(ms) = value {
                crate::audio::seek(&win, ms, None);
            }
        }
        _ => {}
    }
}

/// 给系统的封面：页面里那份是 data URL，解成原始字节直接写进内存流。
/// 早先是写临时文件再用 `CreateFromUri(file://…)`，桌面进程里这条路经常被系统判成
/// 越权（没有 broadFileSystemAccess），`SetThumbnail` 静默失败，媒体弹窗就退回应用图标
/// ——那张白色纸飞机，看着像"读不到封面"。内存流不碰文件系统，也不再需要 URI 转义。
fn thumbnail(data_url: &str) -> Option<RandomAccessStreamReference> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_url.split_once(',')?.1)
        .ok()?;
    let stream = InMemoryRandomAccessStream::new().ok()?;
    let writer = DataWriter::CreateDataWriter(&stream).ok()?;
    writer.WriteBytes(&bytes).ok()?;
    writer.StoreAsync().ok()?.join().ok()?;
    writer.DetachStream().ok()?;
    stream.Seek(0).ok()?;
    RandomAccessStreamReference::CreateFromStream(&stream).ok()
}

/// 系统媒体封面留痕：`%LOCALAPPDATA%\DreamMusic\cache\smtc.log`，只用来排查
/// "媒体弹窗里没有封面"，不参与逻辑。
fn trace(text: &str) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = std::path::PathBuf::from(base).join("DreamMusic").join("cache");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("smtc.log"))
    {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = f.write_all(format!("{stamp}  {text}\n").as_bytes());
    }
}

enum Cmd {
    Track {
        title: String,
        artist: String,
        album: String,
        thumb: Option<String>,
    },
    Playback {
        playing: bool,
        pos_ms: u64,
        dur_ms: u64,
    },
}

static TX: OnceLock<Sender<Cmd>> = OnceLock::new();
/// 是否已经向系统媒体会话推送过曲目（供「系统集成」设置页显示状态）。
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_active() -> bool {
    ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_track(title: &str, artist: &str, album: &str, thumb: &str) {
    if let Some(tx) = TX.get() {
        ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = tx.send(Cmd::Track {
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            thumb: if thumb.is_empty() { None } else { Some(thumb.to_string()) },
        });
    }
}

pub fn set_playback(playing: bool, pos_ms: u64, dur_ms: u64) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Cmd::Playback { playing, pos_ms, dur_ms });
    }
}

pub fn init(app: &AppHandle, hwnd: isize) {
    let (tx, rx) = channel::<Cmd>();
    if TX.set(tx).is_err() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || run(app, hwnd, rx));
}

fn run(app: AppHandle, hwnd: isize, rx: Receiver<Cmd>) {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    let Ok(interop) = factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()
    else {
        return;
    };
    let Ok(smtc) = (unsafe { interop.GetForWindow::<SystemMediaTransportControls>(hwnd) }) else {
        return;
    };
    if smtc.SetIsEnabled(true).is_err() {
        return;
    }
    let _ = smtc.SetIsPlayEnabled(true);
    let _ = smtc.SetIsPauseEnabled(true);
    let _ = smtc.SetIsStopEnabled(true);
    let _ = smtc.SetIsNextEnabled(true);
    let _ = smtc.SetIsPreviousEnabled(true);
    let _ = smtc.SetShuffleEnabled(false);
    let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
    if let Ok(up) = smtc.DisplayUpdater() {
        let _ = up.SetType(MediaPlaybackType::Music);
        let _ = up.SetAppMediaId(&HSTRING::from("DreamMusic"));
        let _ = up.Update();
    }

    // 两个回调必须一直拿着，否则监听就断了
    let app1 = app.clone();
    let on_button = TypedEventHandler::<
        SystemMediaTransportControls,
        SystemMediaTransportControlsButtonPressedEventArgs,
    >::new(move |_, args| {
        if let Some(a) = args.as_ref() {
            if let Ok(b) = a.Button() {
                let cmd = match b {
                    SystemMediaTransportControlsButton::Play => "play",
                    SystemMediaTransportControlsButton::Pause => "pause",
                    SystemMediaTransportControlsButton::Stop => "pause",
                    SystemMediaTransportControlsButton::Next => "next",
                    SystemMediaTransportControlsButton::Previous => "prev",
                    _ => "",
                };
                if !cmd.is_empty() {
                    dispatch(&app1, cmd, None);
                }
            }
        }
        Ok(())
    });
    let app2 = app.clone();
    let on_seek = TypedEventHandler::<
        SystemMediaTransportControls,
        PlaybackPositionChangeRequestedEventArgs,
    >::new(move |_, args| {
        if let Some(a) = args.as_ref() {
            if let Ok(t) = a.RequestedPlaybackPosition() {
                // TimeSpan 是 100ns 计数
                let ms = (t.Duration / 10_000).max(0) as u64;
                dispatch(&app2, "seek", Some(ms));
            }
        }
        Ok(())
    });
    if smtc.ButtonPressed(&on_button).is_err() || smtc.PlaybackPositionChangeRequested(&on_seek).is_err() {
        return;
    }

    // 进度最多每秒刷一次，刷太勤系统面板会跟着抖；暂停/播放切换不等节拍，立刻刷
    let mut last_tick = Instant::now().checked_sub(Duration::from_secs(5)).unwrap_or_else(Instant::now);
    let mut last_playing: Option<bool> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Track { title, artist, album, thumb } => {
                let Ok(up) = smtc.DisplayUpdater() else { continue };
                let _ = up.SetType(MediaPlaybackType::Music);
                if let Ok(m) = up.MusicProperties() {
                    let _ = m.SetTitle(&HSTRING::from(title));
                    let _ = m.SetArtist(&HSTRING::from(artist));
                    let _ = m.SetAlbumTitle(&HSTRING::from(album));
                }
                match thumb.as_deref().and_then(thumbnail) {
                    Some(t) => {
                        let r = up.SetThumbnail(&t);
                        trace(if r.is_ok() {
                            "封面已下发"
                        } else {
                            "SetThumbnail 失败"
                        });
                    }
                    None => {
                        let _ = up.SetThumbnail(None::<&RandomAccessStreamReference>);
                        trace("没有封面可用（data URL 空或解码失败）");
                    }
                }
                let _ = up.Update();
            }
            Cmd::Playback { playing, pos_ms, dur_ms } => {
                let _ = smtc.SetPlaybackStatus(if playing {
                    MediaPlaybackStatus::Playing
                } else {
                    MediaPlaybackStatus::Paused
                });
                let _ = smtc.SetIsPlayEnabled(!playing);
                let _ = smtc.SetIsPauseEnabled(playing);

                let changed = last_playing != Some(playing);
                last_playing = Some(playing);
                if !changed && last_tick.elapsed() < Duration::from_secs(1) {
                    continue;
                }
                last_tick = Instant::now();
                if dur_ms == 0 {
                    continue;
                }
                if let Ok(t) = SystemMediaTransportControlsTimelineProperties::new() {
                    let d = TimeSpan { Duration: (dur_ms * 10_000) as i64 };
                    let p = TimeSpan { Duration: (pos_ms.min(dur_ms) * 10_000) as i64 };
                    let _ = t.SetStartTime(TimeSpan { Duration: 0 });
                    let _ = t.SetMinSeekTime(TimeSpan { Duration: 0 });
                    let _ = t.SetPosition(p);
                    let _ = t.SetMaxSeekTime(d);
                    let _ = t.SetEndTime(d);
                    let _ = smtc.UpdateTimelineProperties(&t);
                }
            }
        }
    }
}
