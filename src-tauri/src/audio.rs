//! 播放链：audiodec 唯一解码（后台线程 + SPSC 环）→ 多声道下混 → 高质量 SRC
//! → 末端限幅（带 5 ms 前瞻）→ 频谱 Tap → rodio Mixer → CPAL。
//!
//! `AudiodecSource` 不离开解码线程；Mixer 消费的是只含环形缓冲读端与原子状态的 `PcmStream`。
//! SRC 把源统一到输出设备实际采样率，同采样率旁路；Mixer 不再触发 rodio 的线性插值转换。
//! 限幅器的固定前瞻延迟由 `pos_ms` 扣减，进度与歌词以实际听到的内容为准。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

use crate::audiodec_stream::{open_stream, PcmStream, PlaybackError, SourceStatus, WorkerHandle};
use crate::library::Track;
use crate::limiter::OutputLimiter;
use crate::resample::HighQualitySrc;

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
    /// 当前这首的解码流状态与后台线程；换源后先取消旧源，再 join 旧线程收尾。
    status: Option<Arc<SourceStatus>>,
    worker: Option<WorkerHandle>,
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

type Src = crate::spectrum::Tap<OutputLimiter<HighQualitySrc<Stereoize<PcmStream>>>>;

struct OpenedSrc {
    src: Src,
    status: Arc<SourceStatus>,
    base_ms: u64,
    worker: WorkerHandle,
}

/// 正式解码入口：由 audiodec 打开并 Seek，真实 PCM 经下混、高质量 SRC 到设备采样率、
/// 末端限幅后进频谱链。每次重建都是全新 SPSC 环、解码线程、SRC 与限幅器实例，
/// 旧缓冲、滤波状态与增益包络随旧源丢弃，不会与新 PCM 混流。
fn open_src(path: &str, start_ms: u64, target_rate: u32) -> Result<OpenedSrc, PlaybackError> {
    let opened = open_stream(path, start_ms)?;
    let base_ms = opened.info.start_ms;
    let resampled = match HighQualitySrc::new(Stereoize::new(opened.stream), target_rate) {
        Ok(src) => src,
        Err(msg) => {
            opened.worker.join();
            return Err(PlaybackError::Resampler(msg));
        }
    };
    let src = crate::spectrum::Tap::new(OutputLimiter::new(resampled));
    Ok(OpenedSrc {
        src,
        status: opened.status,
        base_ms,
        worker: opened.worker,
    })
}

/// 确保输出设备已经打开并返回它的**实际**采样率（sink 配置，而不是猜测的默认值）。
/// `created` 表示本次新建引擎，源打开失败时调用方据此回滚，避免留下没有源的半成品引擎。
fn ensure_engine(
    guard: &mut Option<Eng>,
    track: &Track,
    index: i32,
    playing: bool,
    base_ms: u64,
) -> Result<(u32, bool), String> {
    if let Some(e) = guard.as_ref() {
        return Ok((e._sink.config().sample_rate().get(), false));
    }
    let sink =
        DeviceSinkBuilder::open_default_sink().map_err(|err| format!("音频设备打不开：{err}"))?;
    let rate = sink.config().sample_rate().get();
    let player = Player::connect_new(sink.mixer());
    player.set_volume(0.8);
    let now = Instant::now();
    *guard = Some(Eng {
        _sink: sink,
        player,
        track: track.clone(),
        index,
        playing,
        volume: 80,
        sid: None,
        base_ms,
        status: None,
        worker: None,
        last_tick: now,
        last_stats_save: now,
        last_session_save: now,
        ended: false,
    });
    Ok((rate, true))
}

/// 对外报的位置 = 落点偏移 + 当前源内的实际出声位置；扣掉末端限幅器的固定前瞻延迟。
fn pos_ms(e: &Eng) -> u64 {
    let elapsed_ms = e.player.get_pos().as_millis() as u64;
    e.base_ms + elapsed_ms.saturating_sub(crate::limiter::LOOKAHEAD_MS)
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
        // 解码中途错误：与 EOF 分开，只上报一次；停住播放，绝不当成自然结束去自动切歌。
        let decode_error = e
            .status
            .as_ref()
            .and_then(|s| s.take_error())
            .map(|message| {
                e.player.stop();
                e.playing = false;
                e.ended = true;
                (state_json(e), message)
            });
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
        // 结束只认「真实 EOF + 环内 PCM 消费完 + 从有声变空」的边沿，欠载/异常不算结束。
        let status_eof = e.status.as_ref().is_some_and(|s| s.is_eof());
        let ended_now = e.playing && e.player.empty() && status_eof;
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
        (end_edge, save_stats, ab_seek, decode_error)
    };
    if let Some((state, message)) = tick_out.3 {
        push(win, state);
        push(win, json!({ "type": "error", "message": message }));
    }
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

/// 已有的旧音源遇到点播/打开失败：停掉仍在出的声，并把旧曲暂停在一致状态。
/// 若旧曲本来就自然放空（player 为空），停回 0 并结束边沿置 true，避免留下假的播放态。
fn pause_after_failed_open(win: &WebviewWindow) {
    let state = {
        let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        let Some(e) = guard.as_mut() else { return };
        let was_playing = e.playing;
        if e.player.empty() {
            if was_playing || e.ended {
                e.player.stop();
                e.base_ms = 0;
                e.ended = true;
            }
        } else if was_playing {
            e.player.pause();
        }
        e.playing = false;
        was_playing.then(|| state_json(e))
    };
    if let Some(state) = state {
        push(win, state);
    }
}

/// 装载并立刻播放队列里的第 index 首。失败时不改队列下标，旧音源暂停/停住，返回错误给调用方决定是否跳过。
pub fn play_index(win: &WebviewWindow, index: i32, track: &Track) -> Result<(), String> {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let (target_rate, created) = match ensure_engine(&mut guard, track, index, true, 0) {
        Ok(v) => v,
        Err(message) => {
            drop(guard);
            push(win, json!({ "type": "error", "message": message }));
            return Err(message);
        }
    };
    drop(guard);
    let OpenedSrc {
        src,
        status,
        base_ms: _,
        worker,
    } = match open_src(&track.path, 0, target_rate) {
        Ok(s) => s,
        Err(err) => {
            let message = err.to_string();
            if created {
                let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|e| e.status.is_none()) {
                    *guard = None;
                }
                drop(guard);
            } else {
                pause_after_failed_open(win);
            }
            push(win, json!({ "type": "error", "message": message }));
            return Err(message);
        }
    };

    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else {
        drop(guard);
        drop(src);
        worker.join();
        return Err("播放引擎已关闭".into());
    };
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    e.player.set_volume(e.volume as f32 / 100.0);
    e.player.append(src);
    e.player.play();
    e.track = track.clone();
    e.index = index;
    e.playing = true;
    e.base_ms = 0;
    e.status = Some(status);
    e.ended = false;
    e.last_tick = Instant::now();
    crate::stats::touch(&track.path, &track.title, &track.artist);
    crate::session::save(&track.path, 0);
    push_track(win, e);
    push(win, state_json(e));
    drop(guard);
    if let Some(w) = old_worker {
        w.join();
    }
    // 切歌清 A-B（睡眠定时/本曲结束标志保留，C# PlayAt 同行为）。
    crate::playfx::on_track_changed(win);
    crate::prefs::apply_sleep_block();
    Ok(())
}

/// 续播：把上次那一首摆上去，定位到上次那一秒，但保持暂停（用户按播放才出声）。
pub fn load_paused(win: &WebviewWindow, index: i32, track: &Track, ms: u64) {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let (target_rate, created) = match ensure_engine(&mut guard, track, index, false, ms) {
        Ok(v) => v,
        Err(message) => {
            drop(guard);
            push(win, json!({ "type": "error", "message": message }));
            return;
        }
    };
    drop(guard);
    let OpenedSrc {
        src,
        status,
        base_ms,
        worker,
    } = match open_src(&track.path, ms, target_rate) {
        Ok(s) => s,
        Err(err) => {
            if created {
                let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|e| e.status.is_none()) {
                    *guard = None;
                }
            }
            push(win, json!({ "type": "error", "message": err.to_string() }));
            return;
        }
    };

    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else {
        drop(guard);
        drop(src);
        worker.join();
        return;
    };
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    e.player.append(src);
    e.player.pause();
    e.track = track.clone();
    e.index = index;
    e.playing = false;
    e.base_ms = base_ms;
    e.status = Some(status);
    e.ended = false;
    push_track(win, e);
    push(win, state_json(e));
    drop(guard);
    if let Some(w) = old_worker {
        w.join();
    }
}

/// 当前音源是否已经不能继续出声（错误/取消/空播放器），按播放前必须重建而不是直接 play。
fn source_needs_rebuild(e: &Eng) -> bool {
    e.player.empty()
        || e.status
            .as_ref()
            .map_or(true, |s| s.is_error() || s.is_cancelled())
}

/// 按播放遇到坏源时的重建落点：自然放空从 0 重来，中途出错从当前位置续接；
/// 打不开会走 rebuild_at 的错误上报，绝不把空播放器直接置成播放态。
fn rebuild_position(e: &Eng) -> u64 {
    if e.status.as_ref().is_some_and(|s| s.is_eof()) {
        0
    } else {
        pos_ms(e)
    }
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
    } else if source_needs_rebuild(e) {
        let ms = rebuild_position(e);
        drop(guard);
        rebuild_at(win, ms, None, Some(true));
        return;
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
        if source_needs_rebuild(e) {
            let ms = rebuild_position(e);
            drop(guard);
            rebuild_at(win, ms, None, Some(true));
            return;
        }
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
    let target_rate = e._sink.config().sample_rate().get();
    let OpenedSrc {
        src,
        status,
        base_ms,
        worker,
    } = match open_src(&e.track.path, ms, target_rate) {
        Ok(s) => s,
        Err(err) => {
            let state = if e.playing && e.player.empty() {
                e.player.stop();
                e.base_ms = 0;
                e.playing = false;
                e.ended = true;
                Some(state_json(e))
            } else {
                None
            };
            drop(guard);
            if let Some(state) = state {
                push(win, state);
            }
            push(win, json!({ "type": "error", "message": err.to_string() }));
            return;
        }
    };
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    e.player.append(src);
    let should_play = force_play.unwrap_or(e.playing);
    if should_play {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.playing = should_play;
    e.base_ms = base_ms;
    e.status = Some(status);
    e.sid = sid;
    e.ended = false;
    e.last_tick = Instant::now();
    let mut v = state_json(e);
    // 回执用 AudiodecSource::seek() 的真实落点换算，不拿请求的 ms 冒充。
    v["positionMs"] = json!(base_ms);
    v["sid"] = json!(sid);
    drop(guard);
    if let Some(w) = old_worker {
        w.join();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audiodec_stream::fixtures::{ramp_pcm, write_wav, TempDir};
    use rodio::Source;

    #[test]
    fn formal_chain_downmixes_each_format_once_and_taps_pcm_unchanged() {
        let dir = TempDir::new("chain");

        // 单声道：每个输入采样只复制成一对 L/R，不重复下混。
        let mono = dir.path.join("mono.wav");
        write_wav(&mono, 44_100, 1, &vec![16_384i16; 4_410]);
        let lat = crate::limiter::latency_frames(44_100);
        let opened = open_src(mono.to_str().unwrap(), 0, 44_100).unwrap();
        assert_eq!(opened.src.channels().get(), 2);
        assert_eq!(opened.src.sample_rate().get(), 44_100);
        let mono_out: Vec<f32> = opened.src.collect();
        assert_eq!(mono_out.len(), (4_410 + lat) * 2);
        assert!(mono_out[..lat * 2].iter().all(|&s| s == 0.0));
        assert!(mono_out[lat * 2..].iter().all(|&s| (s - 0.5).abs() < 1e-7));
        opened.worker.join();

        // 立体声：保持左/右原值，不能再被 Stereoize 二次下混。
        let stereo = dir.path.join("stereo.wav");
        let mut stereo_pcm = Vec::new();
        for _ in 0..4_096 {
            stereo_pcm.extend_from_slice(&[8_192i16, -16_384i16]);
        }
        write_wav(&stereo, 44_100, 2, &stereo_pcm);
        let opened = open_src(stereo.to_str().unwrap(), 0, 44_100).unwrap();
        let stereo_out: Vec<f32> = opened.src.collect();
        assert_eq!(stereo_out.len(), (4_096 + lat) * 2);
        assert!(stereo_out[..lat * 2].iter().all(|&s| s == 0.0));
        for (i, pair) in stereo_out[lat * 2..].chunks_exact(2).enumerate() {
            assert!((pair[0] - 0.25).abs() < 1e-7, "frame {i}");
            assert!((pair[1] + 0.5).abs() < 1e-7, "frame {i}");
        }
        opened.worker.join();

        // 6 声道（FL FR FC LFE BL BR）：按 BS.775 只下混一次，LFE 不参与。
        let six = dir.path.join("six.wav");
        let vals = [3_277i16, 6_554, 9_830, 13_107, 16_384, 19_661];
        let mut six_pcm = Vec::new();
        for _ in 0..2_000 {
            six_pcm.extend_from_slice(&vals);
        }
        write_wav(&six, 44_100, 6, &six_pcm);
        let v: Vec<f32> = vals.iter().map(|&s| f32::from(s) / 32768.0).collect();
        let c = C;
        let (want_l, want_r) = (v[0] + v[2] * c + v[4] * c, v[1] + v[2] * c + v[5] * c);
        let opened = open_src(six.to_str().unwrap(), 0, 44_100).unwrap();
        assert_eq!(opened.src.channels().get(), 2);
        let six_out: Vec<f32> = opened.src.collect();
        assert_eq!(six_out.len(), (2_000 + lat) * 2);
        assert!(six_out[..lat * 2].iter().all(|&s| s == 0.0));
        for (i, pair) in six_out[lat * 2..].chunks_exact(2).enumerate() {
            assert!((pair[0] - want_l).abs() < 1e-6, "frame {i} L");
            assert!((pair[1] - want_r).abs() < 1e-6, "frame {i} R");
        }
        opened.worker.join();
    }

    #[test]
    fn formal_seek_base_uses_actual_decoder_frame() {
        let dir = TempDir::new("chain-seek");
        let path = dir.path.join("ramp.wav");
        let expected = write_wav(&path, 44_100, 2, &ramp_pcm(88_200, 2));
        let OpenedSrc {
            mut src,
            status,
            base_ms,
            worker,
        } = open_src(path.to_str().unwrap(), 500, 44_100).unwrap();
        assert_eq!(base_ms, 500);
        assert_eq!(src.channels().get(), 2);
        assert_eq!(src.sample_rate().get(), 44_100);
        let start = 500usize * 44_100 / 1000;
        let lat = crate::limiter::latency_frames(44_100);
        let lead: Vec<f32> = (0..lat * 2).map(|_| src.next().unwrap()).collect();
        assert!(lead.iter().all(|&s| s == 0.0), "限幅器前瞻延迟应落在源开头");
        let head: Vec<f32> = (0..8).map(|_| src.next().unwrap()).collect();
        assert_eq!(head, expected[start * 2..start * 2 + 8]);
        let status_clone = status.clone();
        drop(src);
        worker.join();
        assert!(status_clone.is_cancelled() || status_clone.is_eof());
    }

    #[test]
    fn formal_chain_resamples_to_device_rate_and_seek_restarts_src_clean() {
        let dir = TempDir::new("chain-src");
        let path = dir.path.join("sine-44k1.wav");
        let total = 44_100usize; // 1 s stereo：左 1 kHz、右 500 Hz
        let mut pcm = Vec::with_capacity(total * 2);
        for i in 0..total {
            let t = std::f32::consts::TAU * i as f32 / 44_100.0;
            pcm.push(((1_000.0 * t).sin() * 0.5 * 32_767.0) as i16);
            pcm.push(((500.0 * t).sin() * 0.25 * 32_767.0) as i16);
        }
        write_wav(&path, 44_100, 2, &pcm);

        // 44.1 kHz 源进入 48 kHz 目标：输出必须真的按目标采样率换算，而不是原率透传。
        let lat = crate::limiter::latency_frames(48_000);
        let opened = open_src(path.to_str().unwrap(), 0, 48_000).unwrap();
        assert_eq!(opened.src.sample_rate().get(), 48_000);
        assert_eq!(opened.src.channels().get(), 2);
        let out: Vec<f32> = opened.src.collect();
        assert_eq!(out.len() / 2, 48_000 + lat);
        opened.worker.join();

        // Seek 到 0.5 s：新源只含后半段，帧数与目标采样率匹配，滤波器相位与 0.5 s 处对齐。
        // 若 SRC 状态/延迟未随重建复位，这里会出现帧数偏移或与理想波形明显的相位错位。
        let opened = open_src(path.to_str().unwrap(), 500, 48_000).unwrap();
        assert_eq!(opened.base_ms, 500);
        assert_eq!(opened.src.sample_rate().get(), 48_000);
        let out: Vec<f32> = opened.src.collect();
        assert_eq!(out.len() / 2, 24_000 + lat);
        assert!(out[..lat * 2].iter().all(|&s| s == 0.0));
        let (mut dot, mut got_e, mut want_e) = (0.0f64, 0.0f64, 0.0f64);
        for n in 200..2_200 {
            let want = (std::f32::consts::TAU * 1_000.0 * n as f32 / 48_000.0).sin();
            let got = out[(lat + n) * 2];
            dot += f64::from(got) * f64::from(want);
            got_e += f64::from(got).powi(2);
            want_e += f64::from(want).powi(2);
        }
        let corr = dot / (got_e * want_e).sqrt();
        assert!(corr > 0.999, "Seek 后 SRC 输出与目标相位相关度不足：{corr}");
        opened.worker.join();
    }

    #[test]
    fn formal_chain_limits_over_0dbfs_downmix_and_seek_resets_limiter_clean() {
        let dir = TempDir::new("chain-limiter");
        let path = dir.path.join("six-loud-quiet.wav");
        let rate = 48_000u32;
        let frames = 9_600usize; // 0.2 s；总样本 57,600 < 环容量，整首可预填避免测试欠载
        let half = frames / 2;
        let loud = 29_491i16; // ≈0.9：6 声道下混后峰值≈2.17 > 0 dBFS
        let quiet = 2_621i16; // ≈0.08：下混后≈0.193，正常电平
        let mut pcm = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let v = if i < half { loud } else { quiet };
            for _ in 0..6 {
                pcm.push(v);
            }
        }
        write_wav(&path, rate, 6, &pcm);
        let lat = crate::limiter::latency_frames(rate);
        let loud_f = f32::from(loud) / 32768.0;
        let loud_mix = loud_f * (1.0 + 2.0 * C);
        assert!(loud_mix > 2.0);

        let opened = open_src(path.to_str().unwrap(), 0, rate).unwrap();
        assert_eq!(opened.src.sample_rate().get(), rate);
        let out: Vec<f32> = opened.src.collect();
        assert_eq!(out.len(), (frames + lat) * 2);
        assert!(out[..lat * 2].iter().all(|&s| s == 0.0));
        assert!(
            out.iter()
                .all(|v| v.is_finite() && v.abs() <= crate::limiter::CEILING + 2e-5),
            "多声道叠加超 0 dBFS 后限幅峰值 {}",
            out.iter().fold(0.0f32, |m, &v| m.max(v.abs()))
        );
        let max_l = (0..half)
            .map(|i| out[(lat + i) * 2].abs())
            .fold(0.0f32, f32::max);
        assert!(
            (max_l - crate::limiter::CEILING).abs() < 2e-4,
            "超限段峰值 {max_l} 应贴近上限 {}",
            crate::limiter::CEILING
        );
        opened.worker.join();

        // Seek 到安静段（0.14 s）：新 SRC 与新限幅器从零状态起算，正常电平逐采样直通。
        let opened = open_src(path.to_str().unwrap(), 140, rate).unwrap();
        assert!(
            (130..=150).contains(&opened.base_ms),
            "seek base_ms={}",
            opened.base_ms
        );
        let out: Vec<f32> = opened.src.collect();
        assert!(out.len() > (lat + 100) * 2);
        assert!(out[..lat * 2].iter().all(|&s| s == 0.0));
        let quiet_f = f32::from(quiet) / 32768.0;
        let want = quiet_f * (1.0 + 2.0 * C);
        for i in 0..100 {
            let l = out[(lat + i) * 2];
            let r = out[(lat + i) * 2 + 1];
            assert!((l - want).abs() < 1e-4, "frame {i} L={l} want={want}");
            assert!((r - want).abs() < 1e-4, "frame {i} R={r} want={want}");
        }
        opened.worker.join();
    }

    #[test]
    #[ignore = "需要真实 MP3：DM_LIMITER_MP3 指向文件，DM_LIMITER_REPORT 指定 JSON 输出"]
    fn real_mp3_peak_is_controlled_by_limiter() {
        let path = std::env::var("DM_LIMITER_MP3").expect("缺少 DM_LIMITER_MP3");
        let report = std::env::var("DM_LIMITER_REPORT").expect("缺少 DM_LIMITER_REPORT");
        let target_rate = 48_000u32;
        let ceiling = crate::limiter::CEILING;
        let lat = crate::limiter::latency_frames(target_rate);

        let mut raw = open_stream(&path, 0).expect("原始解码打开失败");
        let mut raw_peak = 0.0f32;
        while let Some(v) = raw.stream.next() {
            if v.is_finite() && v.abs() > raw_peak {
                raw_peak = v.abs();
            }
        }
        let raw_error = raw.status.take_error();
        drop(raw.stream);
        raw.worker.join();
        assert!(raw_error.is_none(), "原始解码错误：{raw_error:?}");

        let opened = open_src(&path, 0, target_rate).expect("正式链打开失败");
        let mut limited_peak = 0.0f32;
        let mut limited_elems = 0u64;
        let mut nonfinite = 0u64;
        for v in opened.src {
            limited_elems += 1;
            if !v.is_finite() {
                nonfinite += 1;
            } else if v.abs() > limited_peak {
                limited_peak = v.abs();
            }
        }
        opened.worker.join();

        let reduction_db = 20.0 * (limited_peak / raw_peak).log10();
        let result = json!({
            "file": path,
            "target_rate": target_rate,
            "raw_peak": raw_peak,
            "limited_peak": limited_peak,
            "ceiling": ceiling,
            "reduction_db": reduction_db,
            "latency_frames": lat,
            "output_frames": limited_elems / 2,
            "nonfinite": nonfinite,
        });
        std::fs::write(
            &report,
            serde_json::to_string_pretty(&result).unwrap() + "\n",
        )
        .expect("无法写入限幅探针报告");
        println!("MP3 限幅探针：{result}");

        assert_eq!(nonfinite, 0);
        assert!(raw_peak > 1.0, "目标 MP3 原始峰值应超 0 dBFS：{raw_peak}");
        assert!(
            limited_peak <= ceiling + 2e-5,
            "限幅后峰值 {limited_peak} 超过上限 {ceiling}"
        );
        assert!(
            limited_peak >= ceiling - 0.02,
            "限幅后峰值 {limited_peak} 过低，未贴近上限 {ceiling}"
        );
    }
}
