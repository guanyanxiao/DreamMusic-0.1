//! 播放链：rodio（symphonia 解码 + cpal 输出）。
//!
//! 只用默认特性里的 mp3 / flac / mp4(aac) / vorbis / wav —— 正好覆盖曲库扫的那几种。
//! 设备采样率、声道数、重采样都交给 rodio 的 mixer，这里不自己写转换。

use std::fs::File;
use std::io::BufReader;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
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
    /// 重建输出链时落点相对「这条源从 0 起算」的偏移：跳转后新源的 get_pos 从 0 起，
    /// 对外报的播放位置 = base_ms + get_pos
    base_ms: u64,
    /// 账本的三个节拍：累加、落盘、落续播位置
    last_tick: Instant,
    last_stats_save: Instant,
    last_session_save: Instant,
    /// 自然结束边沿：player 排空的那一拍置 true，换源/跳转/重播时清 false，
    /// 防止空源间隙每个 tick 重复触发切歌。
    ended: bool,
}

static ENG: Mutex<Option<Eng>> = Mutex::new(None);

/// 多声道下混成立体声。rodio 自带的声道转换对 6→2 是"只留前两个声道、其余丢掉"，
/// 5.1 里人声几乎全在中置，结果就是上一首正常、5.1 的曲子人声发虚、整体小 10dB。
/// 这里按 ITU-R BS.775 矩阵先混成 2.0 再交给 rodio：L=FL+.7071·FC+.7071·SL，R=FR+.7071·FC+.7071·SR，LFE 丢弃。
/// 系数与 `ffmpeg -ac 2` 的默认下混一致（实测两声道相关系数 1.0）。
struct Stereoize<S> {
    inner: S,
    ch: usize,
    /// 每个输入声道往左/右各加多少（ITU-R BS.775 口径，见 `mix_coefs`）
    cl: Vec<f32>,
    cr: Vec<f32>,
    frame: Vec<f32>,
    buf: [f32; 2],
    idx: usize,
}

impl<S: rodio::Source> Stereoize<S> {
    fn new(inner: S) -> Self {
        let ch = inner.channels().get() as usize;
        let (cl, cr) = mix_coefs(ch);
        Stereoize { inner, ch, cl, cr, frame: vec![0.0; ch], buf: [0.0, 0.0], idx: 0 }
    }
}

impl<S: rodio::Source> Iterator for Stereoize<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        if self.ch == 2 {
            return self.inner.next();
        }
        if self.idx == 0 {
            for v in self.frame.iter_mut() {
                *v = self.inner.next()?;
            }
            let (mut l, mut r) = (0f32, 0f32);
            for (i, &v) in self.frame.iter().enumerate() {
                l += v * self.cl[i];
                r += v * self.cr[i];
            }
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

type Src = crate::spectrum::Tap<Stereoize<Decoder<BufReader<File>>>>;

/// 按起始毫秒建一条解码链。
///
/// `byte_len` 必须给：rodio 默认把输入当「不可 seek」的来源，symphonia 的 FLAC 只肯前向找帧，
/// 往回定位一律报 ForwardOnly（rodio 翻成 RandomAccessNotSupported）——这就是「只能往前拖、
/// 往回拖声音和歌词都不跟回来」的根因。给出字节长度后 symphonia 改为二分定位，前后都能跳，
/// 且是采样级精确（已用 1:37 那首 6 声道 FLAC 对拍：20s/40s/80s 来回跳，能量与顺序解码逐段一致）。
fn open_src(path: &str, start_ms: u64) -> Result<Src, String> {
    let file = File::open(path).map_err(|e| format!("打不开文件：{e}"))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut b = Decoder::builder().with_data(BufReader::new(file));
    if len > 0 {
        b = b.with_byte_len(len);
    }
    let mut d = b.build().map_err(|e| format!("解不了这个格式：{e}"))?;
    if start_ms > 0 && d.try_seek(Duration::from_millis(start_ms)).is_err() {
        // 退路：顺序解码丢到落点，慢一点但位置一定对
        let n = start_ms * d.sample_rate().get() as u64 / 1000 * d.channels().get() as u64;
        for _ in 0..n {
            if d.next().is_none() {
                break;
            }
        }
    }
    Ok(crate::spectrum::Tap::new(Stereoize::new(d)))
}

/// 对外报的位置 = 落点偏移 + 当前源内的位置
fn pos_ms(e: &Eng) -> u64 {
    e.base_ms + e.player.get_pos().as_millis() as u64
}

/// 中置/环绕的混入系数（-3dB）
const C: f32 = 0.707_106_78;

/// 任意声道数 → 双声道的下混矩阵（ITU-R BS.775 / ATSC A/52 口径）。
///
/// 规矩：FL/FR 原样进左右；FC 和所有环绕一律 −3dB 加进两路；LFE 不进下混
/// （标准做法，`ffmpeg -ac 2` 默认也是丢它）；**认不出的声道数也不许整条丢**——
/// 多出来的声道逐个 −3dB 平摊进左右，宁可略响也不能少内容。
fn mix_coefs(ch: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = vec![0.0; ch];
    let mut r = vec![0.0; ch];
    match ch {
        0 => return (l, r),
        1 => {
            l[0] = 1.0;
            r[0] = 1.0;
            return (l, r);
        }
        _ => {}
    }
    l[0] = 1.0;
    r[1] = 1.0;
    match ch {
        3 => {
            // FL FR FC
            l[2] += C;
            r[2] += C;
        }
        4 => {
            // FL FR BL BR（四声道）
            l[2] += C;
            r[3] += C;
        }
        5 => {
            // FL FR FC BL BR（5.0）
            l[2] += C;
            r[2] += C;
            l[3] += C;
            r[4] += C;
        }
        6 => {
            // FL FR FC LFE BL BR（5.1，LFE 不参与）
            l[2] += C;
            r[2] += C;
            l[4] += C;
            r[5] += C;
        }
        7 => {
            // FL FR FC LFE BC SL SR（6.1）
            l[2] += C;
            r[2] += C;
            l[4] += C;
            r[4] += C;
            l[5] += C;
            r[6] += C;
        }
        8 => {
            // FL FR FC LFE BL BR SL SR（7.1）
            l[2] += C;
            r[2] += C;
            l[4] += C;
            l[6] += C;
            r[5] += C;
            r[7] += C;
        }
        _ => {
            for i in 2..ch {
                l[i] += C;
                r[i] += C;
            }
        }
    }
    (l, r)
}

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
    let tick_out = {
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
            crate::session::save(&e.track.path, pos_ms(e));
        }
        let save_stats = now.duration_since(e.last_stats_save) >= Duration::from_secs(15);
        if save_stats {
            e.last_stats_save = now;
        }
        let position_ms = pos_ms(e);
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
        // 结束只认「从有声变空」的边沿：换源失败/空源间隙不会每拍重复触发。
        let ended_now = e.playing && e.player.empty();
        let end_edge = ended_now && !e.ended;
        if ended_now {
            e.ended = true;
        }
        // A-B 循环：播放位置越过 B 点就锁外重建回 A（seek 要重新打开文件，不能持锁做）。
        let ab_seek = if e.playing {
            crate::playfx::ab_cross(position_ms)
        } else {
            None
        };
        (end_edge, save_stats, ab_seek)
    };
    if let Some(ms) = tick_out.2 {
        seek(win, ms, None);
    } else if tick_out.0 {
        crate::library::on_ended(win);
    }
    // 睡眠定时（绝对时间到点）与结束边沿相互独立，暂停后本拍不再重复。
    if crate::playfx::deadline_due() {
        crate::playfx::fire_timer(win);
    }
    if tick_out.1 {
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
        .map(|e| (e.track.path.clone(), pos_ms(e)))
}

/// 迷你条用：歌名、歌手、是否在出声、进度、总长。没有曲目就返回 None。
pub fn snapshot() -> Option<(String, String, bool, u64, u64)> {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|e| {
        (
            e.track.title.clone(),
            e.track.artist.clone(),
            e.playing,
            pos_ms(e),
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
        "positionMs": pos_ms(e),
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
                // 播放条/沉浸页用的是这张：720 见方，内嵌 480 的大图在 144DPI 播放页要铺到
                // 650 物理像素，原图直出会被浏览器拉糊，所以让宿主先做高质量放大再送过来
                "cover": crate::library::cover_for(&e.track.path, 720) }),
    );
    // 切歌顺手把歌词递过去，前端不用再多跑一个来回
    crate::lyric::push(win, &e.track.path);
    crate::sysmedia::set_track(
        &e.track.title,
        &e.track.artist,
        &e.track.album,
        // 系统媒体弹窗里那张是大图，256 在这个尺寸下也发虚
        &crate::library::cover_for(&e.track.path, 512),
    );
}

/// 装载并立刻播放队列里的第 index 首。
pub fn play_index(win: &WebviewWindow, index: i32, track: &Track) {
    let src = match open_src(&track.path, 0) {
        Ok(s) => s,
        Err(err) => {
            push(win, json!({ "type": "error", "message": err }));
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
            base_ms: 0,
            last_tick: now,
            last_stats_save: now,
            last_session_save: now,
            ended: false,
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
    e.base_ms = 0;
    e.ended = false;
    e.last_tick = Instant::now();
    crate::stats::touch(&track.path, &track.title, &track.artist);
    crate::session::save(&track.path, 0);
    push_track(win, e);
    push(win, state_json(e));
    drop(guard);
    // 切歌清 A-B（睡眠定时/本曲结束标志保留，C# PlayAt 同行为）。
    crate::playfx::on_track_changed(win);
    crate::prefs::apply_sleep_block();
}

/// 续播：把上次那一首摆上去，定位到上次那一秒，但保持暂停（用户按播放才出声）。
pub fn load_paused(win: &WebviewWindow, index: i32, track: &Track, ms: u64) {
    let Ok(src) = open_src(&track.path, ms) else { return };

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
            base_ms: ms,
            last_tick: now,
            last_stats_save: now,
            last_session_save: now,
            ended: false,
        });
    }
    let Some(e) = guard.as_mut() else { return };
    e.player.stop();
    e.player.append(src);
    e.player.pause();
    e.track = track.clone();
    e.index = index;
    e.playing = false;
    e.base_ms = ms;
    e.ended = false;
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
    rebuild_at(win, ms, sid, None);
}

/// 单曲循环自然结束：源已排空，回到 0 继续播放（保持播放态）。
pub fn replay(win: &WebviewWindow) {
    rebuild_at(win, 0, None, Some(true));
}

/// 播完即停 / 倒序到首 / 睡眠本曲结束：回到 0 并强制暂停。
pub fn pause_and_rewind(win: &WebviewWindow) {
    let path = current_path();
    rebuild_at(win, 0, None, Some(false));
    if let Some(path) = path {
        crate::session::save(&path, 0);
    }
}

/// 按落点重建输出链。`force_play=None` 沿用当前播放/暂停态，`Some` 强制指定。
fn rebuild_at(win: &WebviewWindow, ms: u64, sid: Option<i64>, force_play: Option<bool>) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else { return };
    /* 不走 Player::try_seek：它把单子塞进音频线程的周期钩子，暂停时钩子不跑，
       回执通道就一直不来；而且失败时它什么都不留，界面停在落点再也收不到位置帧。
       这里直接按落点重建输出链，位置、声音、歌词三者必然同一处起算。 */
    let src = match open_src(&e.track.path, ms) {
        Ok(s) => s,
        Err(err) => {
            push(win, json!({ "type": "error", "message": err }));
            return;
        }
    };
    e.player.stop();
    e.player.append(src);
    let should_play = force_play.unwrap_or(e.playing);
    if should_play {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.playing = should_play;
    e.base_ms = ms;
    e.sid = sid;
    e.ended = false;
    e.last_tick = Instant::now();
    let mut v = state_json(e);
    v["positionMs"] = json!(ms);
    v["sid"] = json!(sid);
    drop(guard);
    push(win, v);
    crate::prefs::apply_sleep_block();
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
