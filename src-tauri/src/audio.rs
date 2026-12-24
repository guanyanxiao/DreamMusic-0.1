//! 播放链：audiodec 唯一解码（后台线程 + SPSC 环）→ 多声道下混 → 高质量 SRC/变速
//! → 10 段 EQ → 末端限幅（带 5 ms 前瞻）→ 频谱 Tap → rodio Mixer → CPAL。
//!
//! `AudiodecSource` 不离开解码线程；Mixer 消费的是只含环形缓冲读端与原子状态的 `PcmStream`。
//! SRC 把源统一到输出设备实际采样率，同采样率且 1.0× 时逐样本旁路；Mixer 不再触发 rodio 的线性插值转换。
//! 限幅器的固定前瞻延迟由 `pos_ms` 扣减，进度与歌词以实际听到的内容为准。
//! 对外所有位置都按「歌曲时间」报：实际输出时间积分倍速后再扣源域欠载；睡眠定时与听歌时长仍按墙钟。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};
use serde_json::{json, Value};
use tauri::{Emitter, WebviewWindow};

use crate::audiodec_stream::{open_stream, PcmStream, PlaybackError, SourceStatus, WorkerHandle};
use crate::eq::Equalizer;
use crate::library::Track;
use crate::limiter::OutputLimiter;
use crate::resample::{HighQualitySrc, ResampleStatus};

/// transport 代号分两路：select 管「选哪一首」（play_index/load_paused 的慢打开），
/// engine 管「当前音源怎么重建」（暂停/Seek/A-B 回跳/重建）。
/// 慢开新歌期间，旧歌的暂停/Seek/A-B 只推进 engine，不再把新歌的 select 代号顶掉。
#[derive(Debug, Default)]
struct GenState {
    select: u64,
    engine: u64,
    /// 选歌请求进行中：`(select 代号, 新歌打开后是否播放)`；旧歌暂停/继续可改播放意图。
    pending: Option<(u64, bool)>,
}

impl GenState {
    fn begin_select(&mut self, play: bool) -> u64 {
        self.select += 1;
        self.engine += 1;
        self.pending = Some((self.select, play));
        self.select
    }

    fn begin_engine(&mut self) -> u64 {
        self.engine += 1;
        self.engine
    }

    fn is_select_current(&self, gen: u64) -> bool {
        self.select == gen
    }

    fn is_engine_current(&self, gen: u64) -> bool {
        self.engine == gen
    }

    fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn set_pending_play(&mut self, play: bool) {
        if let Some((_, want)) = self.pending.as_mut() {
            *want = play;
        }
    }

    /// 选歌结果回锁提交：仍是当前 select 才成功，同时推进 engine 让慢开期间启动的旧歌重建作废。
    fn commit_select(&mut self, gen: u64) -> Option<bool> {
        if self.select != gen {
            return None;
        }
        self.engine += 1;
        let play = match self.pending.take() {
            Some((pending_gen, want)) if pending_gen == gen => want,
            _ => true,
        };
        Some(play)
    }

    /// 当前选歌请求失败（非被新请求取代）时清掉 pending，避免挡住后续旧歌控制。
    fn finish_select(&mut self, gen: u64) {
        if self
            .pending
            .is_some_and(|(pending_gen, _)| pending_gen == gen)
        {
            self.pending = None;
        }
    }
}

static GEN: Mutex<GenState> = Mutex::new(GenState {
    select: 0,
    engine: 0,
    pending: None,
});

fn begin_select(play: bool) -> u64 {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin_select(play)
}

fn begin_engine() -> u64 {
    GEN.lock().unwrap_or_else(|e| e.into_inner()).begin_engine()
}

fn is_select_current(gen: u64) -> bool {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_select_current(gen)
}

fn is_engine_current(gen: u64) -> bool {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_engine_current(gen)
}

fn pending_select() -> bool {
    GEN.lock().unwrap_or_else(|e| e.into_inner()).is_pending()
}

fn set_pending_play(play: bool) {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_pending_play(play);
}

fn commit_select(gen: u64) -> Option<bool> {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .commit_select(gen)
}

fn finish_select(gen: u64) {
    GEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish_select(gen);
}

/// `play_index` 的失败原因；`Superseded` 表示已被更新的 transport 动作取代，调用方应静默中止。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayError {
    Failed(String),
    Superseded,
}

impl PlayError {
    pub fn is_superseded(&self) -> bool {
        matches!(self, Self::Superseded)
    }
}

impl std::fmt::Display for PlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(msg) => write!(f, "{msg}"),
            Self::Superseded => write!(f, "已被更新的播放操作取代"),
        }
    }
}

impl std::error::Error for PlayError {}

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
    /// 歌内位置（歌曲时间毫秒）全部由锚点时钟算出，落点记录在 clock_anchor_song_ms。
    /// 歌曲时间时钟：在「实际输出时间减限幅前瞻」的锚点上记录歌曲位置与倍速。
    /// 改速时用旧倍速结算到当前时刻再换锚，保证位置连续、不随输出秒数误报。
    clock_anchor_out_ms: f64,
    clock_anchor_song_ms: f64,
    clock_rate: f64,
    /// 当前这首的解码流状态与后台线程；换源后先取消旧源，再 join 旧线程收尾。
    status: Option<Arc<SourceStatus>>,
    resample: Option<Arc<ResampleStatus>>,
    /// 当前源（解码器原始）采样率：把欠载静音帧换算为毫秒并记录日志。
    source_rate: u32,
    last_underruns: u64,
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

type Src = crate::spectrum::Tap<OutputLimiter<Equalizer<HighQualitySrc<Stereoize<PcmStream>>>>>;

struct OpenedSrc {
    src: Src,
    status: Arc<SourceStatus>,
    resample: Arc<ResampleStatus>,
    source_rate: u32,
    base_ms: u64,
    worker: WorkerHandle,
}

/// 正式解码入口：由 audiodec 打开并 Seek，真实 PCM 经下混、高质量 SRC 到设备采样率、
/// 末端限幅后进频谱链。每次重建都是全新 SPSC 环、解码线程、SRC 与限幅器实例，
/// 旧缓冲、滤波状态与增益包络随旧源丢弃，不会与新 PCM 混流。
fn open_src(path: &str, start_ms: u64, target_rate: u32) -> Result<OpenedSrc, PlaybackError> {
    let eq_shared = crate::eq::sync_for_rate(target_rate);
    open_src_with_eq(path, start_ms, target_rate, eq_shared)
}

fn open_src_with_eq(
    path: &str,
    start_ms: u64,
    target_rate: u32,
    eq_shared: Arc<crate::eq::EqShared>,
) -> Result<OpenedSrc, PlaybackError> {
    let opened = open_stream(path, start_ms)?;
    let base_ms = opened.info.start_ms;
    let source_rate = opened.info.sample_rate;
    let resampled = match HighQualitySrc::new(Stereoize::new(opened.stream), target_rate) {
        Ok(src) => src,
        Err(msg) => {
            opened.worker.join();
            return Err(PlaybackError::Resampler(msg));
        }
    };
    let resample = resampled.status();
    let src = crate::spectrum::Tap::new(OutputLimiter::new(Equalizer::new(resampled, eq_shared)));
    Ok(OpenedSrc {
        src,
        status: opened.status,
        resample,
        source_rate,
        base_ms,
        worker: opened.worker,
    })
}

/// 实时应用当前 EQ 设置：有输出引擎时按它的实际采样率发布新系数，否则留给下次开源。
pub fn apply_eq_config() {
    let rate = {
        let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .map(|e| e._sink.config().sample_rate().get())
    };
    if let Some(rate) = rate {
        let _ = crate::eq::sync_for_rate(rate);
    }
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
        clock_anchor_out_ms: 0.0,
        clock_anchor_song_ms: base_ms as f64,
        clock_rate: crate::resample::speed(),
        status: None,
        resample: None,
        source_rate: 0,
        last_underruns: 0,
        worker: None,
        last_tick: now,
        last_stats_save: now,
        last_session_save: now,
        ended: false,
    });
    Ok((rate, true))
}

/// 欠载静音帧数换算为毫秒（解码器原始采样率），用 u128 防大数乘法截断。
fn underrun_silence_ms(frames: u64, source_rate: u32) -> u64 {
    if source_rate == 0 {
        0
    } else {
        (u128::from(frames) * 1000 / u128::from(source_rate)) as u64
    }
}

/// 实际输出内容时间（毫秒，已扣掉末端限幅器的固定 5 ms 前瞻）。暂停时 player 位置冻结。
fn content_out_ms(e: &Eng) -> f64 {
    (e.player.get_pos().as_secs_f64() * 1000.0 - crate::limiter::LOOKAHEAD_MS as f64).max(0.0)
}

/// 锚点时钟：从锚点起按倍速把实际输出时间折算成歌曲时间（未扣欠载）。
fn clock_song_ms(anchor_song_ms: f64, anchor_out_ms: f64, rate: f64, out_ms: f64) -> f64 {
    anchor_song_ms + (out_ms - anchor_out_ms).max(0.0) * rate
}

/// 对外报的位置 = 歌曲时钟 − 欠载静音对应的歌曲时间。
/// 欠载零帧插在解码器原始时间轴（PcmStream 源域），所以歌曲时间扣减为
/// `帧数 / source_rate`，与倍速无关（1×/0.5×/2× 下都扣同一段歌曲时长）。
fn pos_ms(e: &Eng) -> u64 {
    let song = clock_song_ms(
        e.clock_anchor_song_ms,
        e.clock_anchor_out_ms,
        e.clock_rate,
        content_out_ms(e),
    );
    let underruns = e.status.as_ref().map_or(0, |s| s.underruns());
    let underrun_song_ms = underrun_silence_ms(underruns, e.source_rate) as f64;
    (song - underrun_song_ms).max(0.0).round() as u64
}

/// 在整首源重建/装载时把歌曲时间锚到落点，并按当前全局倍速开始累计。
fn reset_clock(e: &mut Eng, base_ms: u64) {
    e.clock_anchor_out_ms = 0.0;
    e.clock_anchor_song_ms = base_ms as f64;
    e.clock_rate = crate::resample::speed();
}

/// 播放中热改倍速：先把旧倍速累计到当前时刻，再以新倍速换锚，位置不跳变。
fn rebase_clock(e: &mut Eng, new_rate: f64) {
    let t = content_out_ms(e);
    let song = clock_song_ms(
        e.clock_anchor_song_ms,
        e.clock_anchor_out_ms,
        e.clock_rate,
        t,
    );
    e.clock_anchor_out_ms = t;
    e.clock_anchor_song_ms = song;
    e.clock_rate = new_rate;
}

/// 热切倍速：全局共享状态（音频线程只读原子快照）与引擎时钟锚同步更新，不重开文件。
pub fn set_playback_speed(win: &WebviewWindow, rate: f64) -> f64 {
    let rate = crate::resample::set_speed(rate);
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = guard.as_mut() else {
        return rate;
    };
    rebase_clock(e, rate);
    let v = state_json(e);
    drop(guard);
    push(win, v);
    rate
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
        // 解码/重采样中途错误：与 EOF 分开，只上报一次；停住播放，绝不当成自然结束去自动切歌。
        let status_error = e.status.as_ref().and_then(|s| s.take_error());
        let resample_error = e.resample.as_ref().and_then(|r| r.take_error());
        let decode_error = status_error.or(resample_error).map(|message| {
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
        let total_underruns = e.status.as_ref().map_or(0, |s| s.underruns());
        let underrun_log = if total_underruns > e.last_underruns {
            let delta = total_underruns - e.last_underruns;
            e.last_underruns = total_underruns;
            Some((total_underruns, delta, e.source_rate, e.track.title.clone()))
        } else {
            None
        };
        let position_ms = pos_ms(e);
        let duration_ms = e.track.duration_ms;
        let mut pos = json!({
            "type": "pos",
            "positionMs": position_ms,
            "durationMs": duration_ms,
            "playing": e.playing,
            "underruns": total_underruns,
            "rate": e.clock_rate,
        });
        if let Some(sid) = e.sid {
            pos["sid"] = json!(sid);
        }
        push(win, pos);
        crate::sysmedia::set_playback(e.playing, position_ms, duration_ms as u64);
        crate::thumbar::set_playing(e.playing);
        // 结束只认「真实 EOF + 环内 PCM 消费完 + 从有声变空」的边沿，欠载/异常不算结束；
        // 选歌慢开期间旧歌就算放空也不再自动续播，避免顶掉用户刚点的新歌。
        let pending = pending_select();
        let status_eof = e.status.as_ref().is_some_and(|s| s.is_eof());
        let ended_now = e.playing && e.player.empty() && status_eof && !pending;
        let end_edge = ended_now && !e.ended;
        if ended_now {
            e.ended = true;
        }
        // A-B 循环：播放位置越过 B 点就锁外重建回 A（seek 要重新打开文件，不能持锁做）。
        let ab_seek = if e.playing && !pending {
            crate::playfx::ab_cross(position_ms)
        } else {
            None
        };
        (end_edge, save_stats, ab_seek, decode_error, underrun_log)
    };
    if let Some((state, message)) = tick_out.3 {
        push(win, state);
        push(win, json!({ "type": "error", "message": message }));
    }
    if let Some((total, delta, rate, title)) = tick_out.4 {
        // tick 在宿主线程运行，不在音频线程写日志。
        crate::library::playback_log(&format!(
            "underrun total={total} delta={delta} source_rate={rate} track={title}"
        ));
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

/// 桌面歌词用：一次加锁取齐歌名、播放态、进度、路径，避免每 40ms 两次锁 ENG。
pub fn lyric_snapshot() -> Option<(String, bool, u64, String)> {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|e| {
        (
            e.track.title.clone(),
            e.playing,
            pos_ms(e),
            e.track.path.clone(),
        )
    })
}

/// 当前是不是真在出声（防睡眠要用）
pub fn is_playing() -> bool {
    let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|e| e.playing)
}

/// 整页重载（设置复位 / 导入预设）后把当前曲目和播放态补回前端。
pub fn resync(win: &WebviewWindow) {
    if let Some(e) = ENG.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        push_track(win, e);
        push(win, state_json(e));
    }
}

fn state_json(e: &Eng) -> Value {
    json!({
        "type": "state",
        "playing": e.playing,
        "durationMs": e.track.duration_ms,
        "volume": e.volume,
        "index": e.index,
        "positionMs": pos_ms(e),
        "rate": e.clock_rate,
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

/// 已有的旧音源遇到点播/打开失败：停掉仍在出的声，并把旧曲暂停在一致状态（调用方持 ENG 锁）。
/// 若旧曲本来就自然放空（player 为空），停回 0 并结束边沿置 true，避免留下假的播放态。
fn pause_after_failed_open(e: &mut Eng) -> Option<Value> {
    let was_playing = e.playing;
    if e.player.empty() {
        if was_playing || e.ended {
            e.player.stop();
            reset_clock(e, 0);
            e.ended = true;
        }
    } else if was_playing {
        e.player.pause();
    }
    e.playing = false;
    was_playing.then(|| state_json(e))
}

fn cleanup_opened(opened: Result<OpenedSrc, PlaybackError>) {
    if let Ok(OpenedSrc { src, worker, .. }) = opened {
        drop(src);
        worker.join();
    }
}

/// 装载并立刻播放队列里的第 index 首。失败时不改队列下标，旧音源暂停/停住，返回错误给调用方决定是否跳过。
pub fn play_index(win: &WebviewWindow, index: i32, track: &Track) -> Result<(), PlayError> {
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    let my_gen = begin_select(true);
    let (target_rate, created) = match ensure_engine(&mut guard, track, index, true, 0) {
        Ok(v) => v,
        Err(message) => {
            drop(guard);
            if !is_select_current(my_gen) {
                return Err(PlayError::Superseded);
            }
            finish_select(my_gen);
            push(win, json!({ "type": "error", "message": message }));
            return Err(PlayError::Failed(message));
        }
    };
    if !is_select_current(my_gen) {
        if created {
            *guard = None;
        }
        return Err(PlayError::Superseded);
    }
    drop(guard);
    let OpenedSrc {
        src,
        status,
        resample,
        source_rate,
        base_ms: _,
        worker,
    } = match open_src(&track.path, 0, target_rate) {
        Ok(s) => s,
        Err(err) => {
            let message = err.to_string();
            let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
            if !is_select_current(my_gen) {
                return Err(PlayError::Superseded);
            }
            finish_select(my_gen);
            let state = if created {
                if guard.as_ref().is_some_and(|e| e.status.is_none()) {
                    *guard = None;
                }
                None
            } else {
                guard.as_mut().and_then(pause_after_failed_open)
            };
            if let Some(state) = state {
                push(win, state);
            }
            push(win, json!({ "type": "error", "message": message }));
            drop(guard);
            return Err(PlayError::Failed(message));
        }
    };

    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if !is_select_current(my_gen) {
        drop(guard);
        drop(src);
        worker.join();
        return Err(PlayError::Superseded);
    }
    let Some(e) = guard.as_mut() else {
        finish_select(my_gen);
        drop(guard);
        drop(src);
        worker.join();
        return Err(PlayError::Failed("播放引擎已关闭".into()));
    };
    let should_play = commit_select(my_gen).unwrap_or(true);
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    src.publish();
    e.player.set_volume(e.volume as f32 / 100.0);
    e.player.append(src);
    if should_play {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.track = track.clone();
    e.index = index;
    e.playing = should_play;
    reset_clock(e, 0);
    e.status = Some(status);
    e.resample = Some(resample);
    e.source_rate = source_rate;
    e.last_underruns = 0;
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
    let my_gen = begin_select(false);
    let (target_rate, created) = match ensure_engine(&mut guard, track, index, false, ms) {
        Ok(v) => v,
        Err(message) => {
            drop(guard);
            if is_select_current(my_gen) {
                finish_select(my_gen);
                push(win, json!({ "type": "error", "message": message }));
            }
            return;
        }
    };
    if !is_select_current(my_gen) {
        if created {
            *guard = None;
        }
        return;
    }
    drop(guard);
    let opened = open_src(&track.path, ms, target_rate);
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if !is_select_current(my_gen) {
        drop(guard);
        cleanup_opened(opened);
        return;
    }
    let OpenedSrc {
        src,
        status,
        resample,
        source_rate,
        base_ms,
        worker,
    } = match opened {
        Ok(s) => s,
        Err(err) => {
            finish_select(my_gen);
            if created && guard.as_ref().is_some_and(|e| e.status.is_none()) {
                *guard = None;
            }
            push(win, json!({ "type": "error", "message": err.to_string() }));
            drop(guard);
            return;
        }
    };

    let Some(e) = guard.as_mut() else {
        finish_select(my_gen);
        drop(guard);
        drop(src);
        worker.join();
        return;
    };
    let should_play = commit_select(my_gen).unwrap_or(false);
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    src.publish();
    e.player.append(src);
    if should_play {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.track = track.clone();
    e.index = index;
    e.playing = should_play;
    reset_clock(e, base_ms);
    e.status = Some(status);
    e.resample = Some(resample);
    e.source_rate = source_rate;
    e.last_underruns = 0;
    e.ended = false;
    push_track(win, e);
    push(win, state_json(e));
    drop(guard);
    if let Some(w) = old_worker {
        w.join();
    }
}

/// 当前音源是否已经不能继续出声（错误/取消/重采样失败/空播放器），按播放前必须重建而不是直接 play。
fn source_needs_rebuild(e: &Eng) -> bool {
    e.player.empty()
        || e.status
            .as_ref()
            .map_or(true, |s| s.is_error() || s.is_cancelled())
        || e.resample.as_ref().is_some_and(|r| r.is_error())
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
    if pending_select() {
        if e.playing {
            let _ = begin_engine();
            e.player.pause();
            e.playing = false;
            set_pending_play(false);
            let v = state_json(e);
            drop(guard);
            push(win, v);
            crate::prefs::apply_sleep_block();
        } else {
            set_pending_play(true);
        }
        return;
    }
    if e.playing {
        begin_engine();
        e.player.pause();
        e.playing = false;
    } else if source_needs_rebuild(e) {
        let ms = rebuild_position(e);
        let gen = begin_engine();
        drop(guard);
        rebuild_at_gen(win, ms, None, Some(true), gen);
        return;
    } else {
        begin_engine();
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
    if pending_select() {
        set_pending_play(on);
        if !on && e.playing {
            begin_engine();
            e.player.pause();
            e.playing = false;
            e.last_tick = Instant::now();
            let v = state_json(e);
            drop(guard);
            push(win, v);
            crate::prefs::apply_sleep_block();
        }
        return;
    }
    if on == e.playing {
        return;
    }
    if on && source_needs_rebuild(e) {
        let ms = rebuild_position(e);
        let gen = begin_engine();
        drop(guard);
        rebuild_at_gen(win, ms, None, Some(true), gen);
        return;
    }
    begin_engine();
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
    // 代号在 ENG 锁内推进：与 play_index / load_paused / toggle / rebuild_at 串行，
    // 正在提交的旧结果不会跨过已排队的新请求。
    let my_gen = {
        let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return;
        }
        begin_engine()
    };
    rebuild_at_gen(win, ms, sid, force_play, my_gen);
}

/// 重建只在锁内取快照，open_src 在锁外执行；回锁时代号已变（更新的播放/暂停/跳转已发生）
/// 就丢弃新源并回收 worker，不覆盖新状态。这样慢文件/网盘路径不会卡住声卡与 UI 命令。
fn rebuild_at_gen(
    win: &WebviewWindow,
    ms: u64,
    sid: Option<i64>,
    force_play: Option<bool>,
    my_gen: u64,
) {
    let (path, target_rate) = {
        let guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
        if !is_engine_current(my_gen) {
            return;
        }
        let Some(e) = guard.as_ref() else { return };
        (e.track.path.clone(), e._sink.config().sample_rate().get())
    };
    /* 不走 Player::try_seek：它把单子塞进音频线程的周期钩子，暂停时钩子不跑，
       回执通道就一直不来；而且失败时它什么都不留，界面停在落点再也收不到位置帧。
       这里直接按落点重建输出链，位置、声音、歌词三者必然同一处起算。 */
    let opened = open_src(&path, ms, target_rate);
    let mut guard = ENG.lock().unwrap_or_else(|e| e.into_inner());
    if !is_engine_current(my_gen) {
        drop(guard);
        cleanup_opened(opened);
        return;
    }
    let Some(e) = guard.as_mut() else {
        drop(guard);
        cleanup_opened(opened);
        return;
    };
    let OpenedSrc {
        src,
        status,
        resample,
        source_rate,
        base_ms,
        worker,
    } = match opened {
        Ok(s) => s,
        Err(err) => {
            let state = if e.playing && e.player.empty() {
                e.player.stop();
                reset_clock(e, 0);
                e.playing = false;
                e.ended = true;
                Some(state_json(e))
            } else {
                None
            };
            if let Some(state) = state {
                push(win, state);
            }
            push(win, json!({ "type": "error", "message": err.to_string() }));
            drop(guard);
            return;
        }
    };
    let old_worker = e.worker.replace(worker);
    e.player.stop();
    src.publish();
    e.player.append(src);
    let should_play = force_play.unwrap_or(e.playing);
    if should_play {
        e.player.play();
    } else {
        e.player.pause();
    }
    e.playing = should_play;
    reset_clock(e, base_ms);
    e.status = Some(status);
    e.resample = Some(resample);
    e.source_rate = source_rate;
    e.last_underruns = 0;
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

    fn write_tone_wav(path: &std::path::Path, rate: u32, freq: f32, amp: f32, frames: usize) {
        let mut pcm = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let v = (amp * (std::f32::consts::TAU * freq * n as f32 / rate as f32).sin() * 32768.0)
                .round() as i16;
            pcm.push(v);
            pcm.push(v);
        }
        write_wav(path, rate, 2, &pcm);
    }

    fn drain_frames(src: &mut Src, frames: usize) {
        for _ in 0..frames * 2 {
            assert!(src.next().is_some(), "播放链提前耗尽");
        }
    }

    #[test]
    fn pending_open_survives_old_engine_actions_and_keeps_pause_intent() {
        let mut g = GenState::default();
        // 新歌 play_index 已拿到 select 代号并在锁外慢速 open_src。
        let pending = g.begin_select(true);
        // 旧歌此时暂停/Seek/A-B 回跳只推进 engine，不得顶掉新歌。
        let old_seek = g.begin_engine();
        let _old_ab = g.begin_engine();
        assert!(g.is_select_current(pending));
        assert!(!g.is_engine_current(old_seek));
        // 旧歌还在播时用户按暂停：记录关闭播放意图，但不丢弃新歌。
        g.set_pending_play(false);
        assert!(g.is_select_current(pending));
        let during_open = g.begin_engine();
        assert!(g.is_engine_current(during_open));
        assert_eq!(g.commit_select(pending), Some(false));
        assert!(!g.is_engine_current(during_open));
        assert!(!g.is_pending());
    }

    #[test]
    fn newer_selection_supersedes_old_open_and_invalidates_old_rebuild() {
        let mut g = GenState::default();
        let old_select = g.begin_select(true);
        let old_rebuild = g.begin_engine();
        let new_select = g.begin_select(true);
        assert!(!g.is_select_current(old_select));
        assert!(!g.is_engine_current(old_rebuild));
        assert_eq!(g.commit_select(old_select), None);
        assert!(g.is_select_current(new_select));
        assert_eq!(g.commit_select(new_select), Some(true));
        // 失败清理只清自己的 pending，不会误清新请求。
        let a = g.begin_select(true);
        let b = g.begin_select(true);
        g.finish_select(a);
        assert!(g.is_pending());
        assert!(g.is_select_current(b));
    }

    #[test]
    fn spectrum_feed_publishes_only_at_commit_and_latest_open_wins() {
        let dir = TempDir::new("spectrum-publish");
        let mono = dir.path.join("mono.wav");
        write_wav(&mono, 44_100, 1, &vec![16_384i16; 4_410]);
        let six = dir.path.join("six.wav");
        let vals = [3_277i16, 6_554, 9_830, 13_107, 16_384, 19_661];
        let mut six_pcm = Vec::new();
        for _ in 0..2_000 {
            six_pcm.extend_from_slice(&vals);
        }
        write_wav(&six, 44_100, 6, &six_pcm);

        let before = crate::spectrum::active_feed_id();
        let missing = dir.path.join("missing.wav");
        assert!(open_src(missing.to_str().unwrap(), 0, 44_100).is_err());
        assert_eq!(crate::spectrum::active_feed_id(), before);

        // 打开成功但还没到提交点（或被更新请求取代而丢弃）：不得发布到频谱
        let pending = open_src(mono.to_str().unwrap(), 0, 44_100).unwrap();
        let pending_id = pending.src.feed_id();
        assert_eq!(crate::spectrum::active_feed_id(), before);
        cleanup_opened(Ok(pending));
        assert_eq!(crate::spectrum::active_feed_id(), before);

        // 快速连续 Seek/切歌：每次提交只发布最新源，旧源还活着也不能覆盖当前源
        let first = open_src(mono.to_str().unwrap(), 0, 44_100).unwrap();
        let first_id = first.src.feed_id();
        assert_ne!(pending_id, first_id);
        assert_eq!(crate::spectrum::active_feed_id(), before);
        first.src.publish();
        assert_eq!(crate::spectrum::active_feed_id(), Some(first_id));
        let mut latest_id = first_id;
        let mut held = Some(first);

        for (path, ms) in [(&six, 100u64), (&mono, 200), (&six, 300)] {
            let opened = open_src(path.to_str().unwrap(), ms, 44_100).unwrap();
            let id = opened.src.feed_id();
            assert_ne!(id, latest_id);
            assert_eq!(crate::spectrum::active_feed_id(), Some(latest_id));
            opened.src.publish();
            assert_eq!(crate::spectrum::active_feed_id(), Some(id));
            latest_id = id;
            if let Some(old) = held.take() {
                cleanup_opened(Ok(old));
            }
            held = Some(opened);
            assert_eq!(crate::spectrum::active_feed_id(), Some(latest_id));
        }

        // 被取代的慢 open 与失败 open 一样不得发布
        let superseded = open_src(mono.to_str().unwrap(), 400, 44_100).unwrap();
        assert_ne!(superseded.src.feed_id(), latest_id);
        cleanup_opened(Ok(superseded));
        assert_eq!(crate::spectrum::active_feed_id(), Some(latest_id));
        if let Some(old) = held.take() {
            cleanup_opened(Ok(old));
        }
        assert_eq!(crate::spectrum::active_feed_id(), Some(latest_id));
        assert!(open_src(missing.to_str().unwrap(), 0, 44_100).is_err());
        assert_eq!(crate::spectrum::active_feed_id(), Some(latest_id));
    }

    #[test]
    fn eq_spectrum_boost_and_cut_follow_real_chain() {
        let dir = TempDir::new("eq-spectrum-gain");
        let rate = 48_000u32;
        let path = dir.path.join("tone1k.wav");
        write_tone_wav(&path, rate, 1000.0, 0.03, 40_000);
        let shared = crate::eq::test_shared(rate, [0.0; 10], false);
        let OpenedSrc {
            mut src, worker, ..
        } = open_src_with_eq(path.to_str().unwrap(), 0, rate, shared.clone()).unwrap();
        let band = crate::spectrum::band_for_freq(rate as f32, 1000.0).expect("1k 频段");
        drain_frames(&mut src, 4096);
        let flat = src.snapshot_bands().unwrap()[band];

        let mut gains = [0.0f32; 10];
        gains[5] = 12.0;
        shared.test_publish(rate, gains, true);
        drain_frames(&mut src, 4096);
        let plus = src.snapshot_bands().unwrap()[band];

        gains[5] = -12.0;
        shared.test_publish(rate, gains, true);
        drain_frames(&mut src, 4096);
        let minus = src.snapshot_bands().unwrap()[band];

        // 低电平 1 kHz 音：+12 dB 被 -12 dB 前级抵消后应约等于平直；-12 dB 明显更低。
        println!("eq spectrum 1k band: flat={flat:.4} plus={plus:.4} minus={minus:.4}");
        assert!(
            plus > minus + 0.10,
            "+12 dB 应高于 -12 dB：plus={plus:.4} minus={minus:.4}"
        );
        assert!(
            flat > minus + 0.10,
            "平直应高于 -12 dB：flat={flat:.4} minus={minus:.4}"
        );
        assert!(
            (plus - flat).abs() < 0.04,
            "+12 dB 经前级抵消应接近平直：flat={flat:.4} plus={plus:.4}"
        );
        drop(src);
        worker.join();
    }

    #[test]
    fn eq_spectrum_switch_recovers_within_one_window() {
        const WINDOW: usize = 2048;
        let dir = TempDir::new("eq-spectrum-switch");
        let rate = 48_000u32;
        let path = dir.path.join("tone1k.wav");
        write_tone_wav(&path, rate, 1000.0, 0.03, 120_000);
        let shared = crate::eq::test_shared(rate, [0.0; 10], false);
        let OpenedSrc {
            mut src, worker, ..
        } = open_src_with_eq(path.to_str().unwrap(), 0, rate, shared.clone()).unwrap();
        let band = crate::spectrum::band_for_freq(rate as f32, 1000.0).expect("1k 频段");
        drain_frames(&mut src, 4096);
        let flat = src.snapshot_bands().unwrap()[band];

        // 开关：关闭 → 启用 1 kHz -12 dB；一个 2048 点输出窗后检查恢复比例。
        let mut cut = [0.0f32; 10];
        cut[5] = -12.0;
        shared.test_publish(rate, cut, true);
        drain_frames(&mut src, WINDOW);
        let cut_first = src.snapshot_bands().unwrap()[band];
        drain_frames(&mut src, 4096);
        let cut_steady = src.snapshot_bands().unwrap()[band];
        let total_drop = flat - cut_steady;
        let recovered = (flat - cut_first) / total_drop;
        println!(
            "eq switch off->cut: flat={flat:.4} oneWindow={cut_first:.4} steady={cut_steady:.4} recovered={:.1}%",
            recovered * 100.0
        );
        assert!(
            total_drop > 0.10,
            "1 kHz -12 dB 稳态落差不足：{total_drop:.4}"
        );
        assert!(
            recovered > 0.60,
            "一个 2048 点窗内应完成主要方向切换：{:.1}%",
            recovered * 100.0
        );

        // 预设切换：Bass → Vocal（1 kHz 理论约 +4 dB）
        let bass = crate::eq::PRESETS
            .iter()
            .find(|(id, _, _)| *id == "Bass")
            .unwrap()
            .2;
        let vocal = crate::eq::PRESETS
            .iter()
            .find(|(id, _, _)| *id == "Vocal")
            .unwrap()
            .2;
        shared.test_publish(rate, bass, true);
        drain_frames(&mut src, 4096);
        let bass_band = src.snapshot_bands().unwrap()[band];
        shared.test_publish(rate, vocal, true);
        drain_frames(&mut src, WINDOW);
        let vocal_first = src.snapshot_bands().unwrap()[band];
        drain_frames(&mut src, 4096);
        let vocal_steady = src.snapshot_bands().unwrap()[band];
        let preset_delta = vocal_steady - bass_band;
        let preset_recovered = (vocal_first - bass_band) / preset_delta;
        println!(
            "eq switch preset Bass->Vocal: bass={bass_band:.4} oneWindow={vocal_first:.4} steady={vocal_steady:.4} recovered={:.1}%",
            preset_recovered * 100.0
        );
        assert!(
            preset_delta > 0.02,
            "Bass→Vocal 1 kHz 稳态落差不足：{preset_delta:.4}"
        );
        assert!(
            preset_recovered > 0.50,
            "预设切换一个 2048 点窗内应完成主要方向切换：{:.1}%",
            preset_recovered * 100.0
        );
        drop(src);
        worker.join();
    }

    #[test]
    fn eq_spectrum_seek_and_track_switch_show_no_old_source() {
        let dir = TempDir::new("eq-spectrum-seek");
        let rate = 48_000u32;
        let seg = dir.path.join("segments.wav");
        let mut pcm = Vec::new();
        for (freq, frames) in [
            (1000.0f32, 2 * rate as usize),
            (250.0, 2 * rate as usize),
            (1000.0, 2 * rate as usize),
        ] {
            for n in 0..frames {
                let v = (0.03
                    * (std::f32::consts::TAU * freq * n as f32 / rate as f32).sin()
                    * 32768.0)
                    .round() as i16;
                pcm.push(v);
                pcm.push(v);
            }
        }
        write_wav(&seg, rate, 2, &pcm);
        let other = dir.path.join("tone250.wav");
        write_tone_wav(&other, rate, 250.0, 0.03, 4 * rate as usize);
        let shared = crate::eq::test_shared(rate, [0.0; 10], true);
        let b1k = crate::spectrum::band_for_freq(rate as f32, 1000.0).expect("1k 频段");
        let b250 = crate::spectrum::band_for_freq(rate as f32, 250.0).expect("250 频段");

        for (path, ms, want_hi, want_lo, label) in [
            (&seg, 0u64, b1k, b250, "1k 段"),
            (&seg, 2500, b250, b1k, "Seek→250 段"),
            (&seg, 4200, b1k, b250, "Seek→1k 段"),
            (&other, 0, b250, b1k, "切歌→250"),
        ] {
            let OpenedSrc {
                mut src, worker, ..
            } = open_src_with_eq(path.to_str().unwrap(), ms, rate, shared.clone()).unwrap();
            drain_frames(&mut src, 4096);
            let bands = src.snapshot_bands().unwrap();
            println!("{label}: hi={:.4} lo={:.4}", bands[want_hi], bands[want_lo]);
            assert!(
                bands[want_hi] > bands[want_lo] + 0.15,
                "{label}: 新源频段应占优，hi={:.4} lo={:.4}",
                bands[want_hi],
                bands[want_lo]
            );
            drop(src);
            worker.join();
        }
    }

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
            ..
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
    fn position_subtracts_underrun_silence_at_source_rate() {
        assert_eq!(underrun_silence_ms(0, 48_000), 0);
        assert_eq!(underrun_silence_ms(48, 48_000), 1);
        assert_eq!(underrun_silence_ms(1_920, 192_000), 10);
        assert_eq!(underrun_silence_ms(100, 0), 0, "未知源采样率不扣时基");

        // 与 pos_ms 同口径：base 500 + elapsed 1005 − 前瞻 5 − 欠载静音 10 = 1490。
        let elapsed_after_lookahead = 1_005u64.saturating_sub(crate::limiter::LOOKAHEAD_MS);
        let music_ms = elapsed_after_lookahead.saturating_sub(underrun_silence_ms(1_920, 192_000));
        assert_eq!(500 + music_ms, 1_490);
    }

    #[test]
    fn clock_integrates_speed_and_subtracts_source_domain_underruns() {
        // 1×：输出内容 1000ms = 歌曲 1000ms；扣源域欠载 1920 帧/192k = 10ms。
        let song = clock_song_ms(500.0, 0.0, 1.0, 1_000.0);
        assert!((song - 500.0 - 1_000.0).abs() < 1e-9);
        let pos_1x = song - underrun_silence_ms(1_920, 192_000) as f64;
        assert!((pos_1x - 1_490.0).abs() < 1e-9);

        // 2×：同样实际出声 1000ms 对应歌曲 2000ms；欠载仍扣同一段歌曲 10ms，不乘倍速。
        let song = clock_song_ms(500.0, 0.0, 2.0, 1_000.0);
        let pos_2x = song - underrun_silence_ms(1_920, 192_000) as f64;
        assert!((pos_2x - 2_490.0).abs() < 1e-9);

        // 0.5×：实际出声 1000ms 只走 500ms 歌曲时间。
        let song = clock_song_ms(0.0, 0.0, 0.5, 1_000.0);
        assert!((song - 500.0).abs() < 1e-9);

        // 播放中 1×→2×：换锚后位置连续，不因旧累计被新倍速重算而跳变。
        let t_switch = 600.0;
        let anchored = clock_song_ms(500.0, 0.0, 1.0, t_switch); // 1100ms
        let after = clock_song_ms(anchored, t_switch, 2.0, 900.0); // +300ms 输出 = +600ms 歌曲
        assert!((after - 1_700.0).abs() < 1e-9);
        // 换锚后立即读（t=600）仍为 1100ms，暂停时位置也不漂。
        let same = clock_song_ms(anchored, t_switch, 2.0, t_switch);
        assert!((same - 1_100.0).abs() < 1e-9);

        // 2×→0.5× 反向同理。
        let anchored2 = clock_song_ms(anchored, t_switch, 2.0, 900.0); // 1700
        let after2 = clock_song_ms(anchored2, 900.0, 0.5, 1_300.0); // +400ms 输出 = +200ms 歌曲
        assert!((after2 - 1_900.0).abs() < 1e-9);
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
