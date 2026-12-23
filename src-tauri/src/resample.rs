//! 高质量采样率转换 + 可变倍速（audiodec → 下混 → SRC/变速 → EQ → Limiter → 频谱 Tap → Mixer）。
//!
//! 1.0 倍速且源/输出采样率一致时逐样本直通；需要异采样率或非 1.0 倍速时使用 rubato
//! `Async` sinc 重采样，把采样率转换与倍速合并为一次可变比率重采样，不串两级。
//! 输出固定块长，按需从上游拉帧；实时路径只复用预分配缓冲，不分配、不做 I/O、不拿锁。
//! 每次 Seek 由宿主重建整条源链，SRC/倍速状态随新实例归零，不会混入旧曲残留样本。
//!
//! 倍速口径与 C# 旧树一致：0.5–2.0，默认 1.0，音高随速度变化；改变速度通过
//! `SpeedShared` 原子快照发布，音频线程只读快照，不重开文件。为避免高倍速时混叠，
//! 开启时并行维护两组滤波器尖峰（≤1.0 倍用全频带自动截止，>1.0 倍用 0.6 相对截止），
//! 跨 1.0 倍时在两组输出间平滑交叉淡化。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rodio::{ChannelCount, Sample as RodioSample, SampleRate, Source};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters};

/// 固定输出块（帧）：256 帧 ≈ 5.3 ms@48 kHz，倍速指令生效与比率爬坡延迟足够小，
/// 也让进度时钟与真正听到的内容偏差保持在几毫秒内。
const OUTPUT_CHUNK_FRAMES: usize = 256;
/// sinc 插值滤波器长度（BlackmanHarris2 窗），兼顾质量与实时 CPU。
const SINC_LEN: usize = 256;
/// 高倍速滤波器组的相对截止频率：三组滤波器在创建时各自固定截止，
/// 按倍速分档交叉淡化，避免一组滤波器为覆盖 2× 而把 1.1× 的高频也削掉。
/// 0.62 组可无混叠工作到约 1.6×，0.48 组可无混叠工作到约 2.0×。
const MID_CUTOFF: f32 = 0.62;
const FAST_CUTOFF: f32 = 0.48;
/// 跨 1.0× 时两组滤波器的交叉淡化时长。
const BANK_FADE_MS: u32 = 20;
/// 直通 ↔ 重采样切换时的交叉淡化时长，避免相位/幅度跳变产生爆音。
const BYPASS_FADE_MS: u32 = 5;

/// C# `NAudioPlayer.SetPlaybackRate` / `PlayerBridge.SetSpeed` 的夹取范围。
pub(crate) const MIN_SPEED: f64 = 0.5;
pub(crate) const MAX_SPEED: f64 = 2.0;
/// C# `_rate = 1f` 默认值；前端滑块步进 0.05（C# 旧树没有独立倍速步进控件）。
pub(crate) const DEFAULT_SPEED: f64 = 1.0;
/// `Async` 可变比率：原始比率取标称采样率比，相对比率即 `1 / speed`，范围 [0.5, 2.0]。
const MAX_RELATIVE_RATIO: f64 = 1.0 / MIN_SPEED;
const SPEED_EPS: f64 = 1e-9;

const RESAMPLE_OK: u8 = 0;
const RESAMPLE_ERR_BUFFER: u8 = 1;
const RESAMPLE_ERR_PROCESS: u8 = 2;
const RESAMPLE_ERR_EMPTY: u8 = 3;
const RESAMPLE_ERR_DESYNC: u8 = 4;
const RESAMPLE_ERR_RATIO: u8 = 5;

fn clamp_speed(rate: f64) -> f64 {
    if rate.is_finite() {
        rate.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        DEFAULT_SPEED
    }
}

/// 实时倍速共享状态（顺序锁发布）：宿主命令线程写，音频线程只读。
pub(crate) struct SpeedShared {
    writer: Mutex<()>,
    version: AtomicU64,
    rate_bits: AtomicU64,
}

impl SpeedShared {
    pub(crate) fn new(rate: f64) -> Self {
        Self {
            writer: Mutex::new(()),
            version: AtomicU64::new(0),
            rate_bits: AtomicU64::new(clamp_speed(rate).to_bits()),
        }
    }

    fn snapshot(&self) -> (u64, f64) {
        loop {
            let v1 = self.version.load(Ordering::Acquire);
            if v1 & 1 != 0 {
                continue;
            }
            let rate = f64::from_bits(self.rate_bits.load(Ordering::Relaxed));
            if self.version.load(Ordering::Acquire) == v1 {
                return (v1, rate);
            }
        }
    }

    fn rate(&self) -> f64 {
        f64::from_bits(self.rate_bits.load(Ordering::Acquire))
    }

    fn set_rate(&self, rate: f64) {
        let rate = clamp_speed(rate);
        let _w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.version.fetch_add(1, Ordering::AcqRel);
        self.rate_bits.store(rate.to_bits(), Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::Release);
    }
}

struct GlobalSpeed {
    shared: Arc<SpeedShared>,
    model: Mutex<f64>,
}

static GLOBAL_SPEED: OnceLock<GlobalSpeed> = OnceLock::new();

fn global_speed() -> &'static GlobalSpeed {
    GLOBAL_SPEED.get_or_init(|| GlobalSpeed {
        shared: Arc::new(SpeedShared::new(DEFAULT_SPEED)),
        model: Mutex::new(DEFAULT_SPEED),
    })
}

fn speed_shared() -> Arc<SpeedShared> {
    Arc::clone(&global_speed().shared)
}

/// 设置真实倍速（夹到 0.5–2.0）；返回夹取后的值。
pub fn set_speed(rate: f64) -> f64 {
    let rate = clamp_speed(rate);
    let g = global_speed();
    let mut cur = g.model.lock().unwrap_or_else(|e| e.into_inner());
    if (*cur - rate).abs() > SPEED_EPS {
        *cur = rate;
        g.shared.set_rate(rate);
    }
    rate
}

/// 当前真实倍速（给 push_fx / 新源初始化用）。
pub fn speed() -> f64 {
    global_speed().shared.rate()
}

/// 重采样运行期错误的无锁上报标记：实时回调只做原子写，不打日志、不分配、不拿锁；
/// 宿主 tick 线程读取 `take_error` 后走与解码错误相同的上报与停机路径。
pub struct ResampleStatus {
    code: AtomicU8,
    taken: AtomicBool,
}

impl ResampleStatus {
    fn new() -> Self {
        Self {
            code: AtomicU8::new(RESAMPLE_OK),
            taken: AtomicBool::new(false),
        }
    }

    fn set_error(&self, code: u8) {
        let _ = self
            .code
            .compare_exchange(RESAMPLE_OK, code, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn is_error(&self) -> bool {
        self.code.load(Ordering::Acquire) != RESAMPLE_OK
    }

    pub fn take_error(&self) -> Option<String> {
        let code = self.code.load(Ordering::Acquire);
        if code == RESAMPLE_OK || self.taken.swap(true, Ordering::AcqRel) {
            return None;
        }
        let reason = match code {
            RESAMPLE_ERR_BUFFER => "重采样输入/输出缓冲配置无效",
            RESAMPLE_ERR_PROCESS => "rubato 处理返回错误",
            RESAMPLE_ERR_EMPTY => "非 EOF 状态下未输出有效帧",
            RESAMPLE_ERR_DESYNC => "变速滤波器组块长不同步",
            RESAMPLE_ERR_RATIO => "变速比率超出支持范围",
            _ => "未知重采样错误",
        };
        Some(format!("采样率转换失败：{reason}"))
    }
}

/// 单声道/立体声/多声道通用重采样+变速源；1.0× 且同采样率时逐样本直通。
pub struct HighQualitySrc<S> {
    inner: S,
    channels: ChannelCount,
    out_rate: SampleRate,
    same_rate: bool,
    speed: Arc<SpeedShared>,
    applied_version: u64,
    active: bool,
    failed: bool,
    bank: ResampleState,
    status: Arc<ResampleStatus>,
    /// 预分配输出暂存（重采样块或直通切换淡化块）。
    pending: Vec<f32>,
    pend_index: usize,
    pend_end: usize,
    /// 当前帧下一个待输出的声道号，同时用于维护 `last_frame`。
    frame_pos: usize,
    last_frame: Vec<f32>,
    /// 直通 → 重采样的短淡化起点（构造时分配，实时路径不分配）。
    engage_pos: usize,
    engage_len: usize,
    engage_from: Vec<f32>,
}

impl<S: Source> HighQualitySrc<S> {
    /// 把上游源转换到目标设备采样率，并按全局倍速播放；`1.0× + 同采样率` 时旁路。
    pub fn new(inner: S, target_rate: u32) -> Result<Self, String> {
        Self::with_speed(inner, target_rate, speed_shared())
    }

    fn with_speed(inner: S, target_rate: u32, speed: Arc<SpeedShared>) -> Result<Self, String> {
        let channels = inner.channels();
        let in_rate = inner.sample_rate();
        if target_rate == 0 {
            return Err("目标采样率不能为 0".to_string());
        }
        let out_rate = SampleRate::new(target_rate).ok_or("目标采样率不能为 0")?;
        let ch = channels.get() as usize;
        let same_rate = out_rate == in_rate;
        let status = Arc::new(ResampleStatus::new());
        let mut bank = ResampleState::new(in_rate.get(), target_rate, ch)?;
        let (version, rate) = speed.snapshot();
        let active = !(same_rate && (rate - 1.0).abs() < SPEED_EPS);
        if active && !bank.activate(rate, &status) {
            return Err("无法初始化可变倍速重采样器".to_string());
        }
        let fade_cap_frames = OUTPUT_CHUNK_FRAMES.max(fade_frames(target_rate, BYPASS_FADE_MS));
        Ok(Self {
            inner,
            channels,
            out_rate,
            same_rate,
            speed,
            applied_version: version,
            active,
            failed: false,
            bank,
            status,
            pending: vec![0.0; fade_cap_frames * ch],
            pend_index: 0,
            pend_end: 0,
            frame_pos: 0,
            last_frame: vec![0.0; ch],
            engage_pos: 0,
            engage_len: 0,
            engage_from: vec![0.0; ch],
        })
    }

    /// 取共享的错误状态给宿主 tick 检查。
    pub fn status(&self) -> Arc<ResampleStatus> {
        self.status.clone()
    }

    fn note_output(&mut self, v: f32) {
        let ch = self.channels.get() as usize;
        self.last_frame[self.frame_pos] = v;
        self.frame_pos += 1;
        if self.frame_pos >= ch {
            self.frame_pos = 0;
        }
    }

    /// 直通 → 重采样/重采样 → 直通，以及运行中倍速变化；只在整帧边界且暂存为空时调用。
    fn refresh_speed(&mut self) {
        let (version, rate) = self.speed.snapshot();
        if version == self.applied_version {
            return;
        }
        self.applied_version = version;
        if self.active {
            if self.same_rate && (rate - 1.0).abs() < SPEED_EPS {
                self.active = false;
                self.engage_len = 0;
                self.fill_bypass_fade();
            } else if !self.bank.set_speed(rate, &self.status) {
                self.failed = true;
            }
        } else if !(self.same_rate && (rate - 1.0).abs() < SPEED_EPS) {
            if self.bank.activate(rate, &self.status) {
                self.active = true;
                self.engage_pos = 0;
                self.engage_len = fade_frames(self.out_rate.get(), BYPASS_FADE_MS);
                self.engage_from.copy_from_slice(&self.last_frame);
            } else {
                self.failed = true;
            }
        }
    }

    /// 重采样切回逐样本直通时，从上一帧平滑过渡到当前上游原始样本，再恢复直通。
    fn fill_bypass_fade(&mut self) {
        let ch = self.channels.get() as usize;
        let want = fade_frames(self.out_rate.get(), BYPASS_FADE_MS);
        let cap_frames = self.pending.len() / ch;
        let len = want.min(cap_frames);
        let mut frames = 0usize;
        'outer: for f in 0..len {
            for c in 0..ch {
                match self.inner.next() {
                    Some(v) => self.pending[f * ch + c] = v,
                    None => break 'outer,
                }
            }
            let t = (f + 1) as f32 / len as f32;
            let inv = 1.0 - t;
            for c in 0..ch {
                self.pending[f * ch + c] =
                    self.last_frame[c] * inv + self.pending[f * ch + c] * t;
            }
            frames += 1;
        }
        self.pend_index = 0;
        self.pend_end = frames * ch;
    }
}

impl<S: Source> Iterator for HighQualitySrc<S> {
    type Item = RodioSample;

    fn next(&mut self) -> Option<RodioSample> {
        let ch = self.channels.get() as usize;
        loop {
            if self.failed {
                return None;
            }
            if self.pend_index < self.pend_end {
                let v = self.pending[self.pend_index];
                self.pend_index += 1;
                self.note_output(v);
                return Some(v);
            }
            if self.frame_pos != 0 {
                // 只可能发生在非整帧结束的直通读取后的下一拍；等该帧余下声道取完再切换。
                if !self.active {
                    let v = self.inner.next()?;
                    self.note_output(v);
                    return Some(v);
                }
            }

            self.refresh_speed();
            if self.failed {
                return None;
            }
            if self.pend_index < self.pend_end {
                continue;
            }
            if !self.active {
                let v = self.inner.next()?;
                self.note_output(v);
                return Some(v);
            }

            if !self.bank.fill(&mut self.inner, &self.status) {
                return None;
            }
            let n_elems = self.bank.out_end.saturating_sub(self.bank.out_index);
            if n_elems == 0 {
                return None;
            }
            if n_elems > self.pending.len() {
                self.status.set_error(RESAMPLE_ERR_BUFFER);
                self.failed = true;
                return None;
            }
            if self.engage_len > 0 {
                let frames = n_elems / ch;
                let mut pos = self.engage_pos;
                for f in 0..frames {
                    let t = ((pos + 1) as f32 / self.engage_len as f32).min(1.0);
                    let inv = 1.0 - t;
                    for c in 0..ch {
                        let new = self.bank.out_buf[self.bank.out_index + f * ch + c];
                        self.pending[f * ch + c] = self.engage_from[c] * inv + new * t;
                    }
                    pos += 1;
                }
                self.engage_pos = pos;
                if self.engage_pos >= self.engage_len {
                    self.engage_len = 0;
                }
            } else {
                self.pending[..n_elems]
                    .copy_from_slice(&self.bank.out_buf[self.bank.out_index..self.bank.out_end]);
            }
            self.bank.out_index = self.bank.out_end;
            self.pend_index = 0;
            self.pend_end = n_elems;
        }
    }
}

impl<S: Source> Source for HighQualitySrc<S> {
    fn current_span_len(&self) -> Option<usize> {
        // 重采样跨块输出，不再保留上游 span 边界。
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.out_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        // 音源时长不变；倍速只改变实际播放时长（歌曲时间始终按源时间轴）。
        self.inner.total_duration()
    }

    fn try_seek(&mut self, _pos: Duration) -> Result<(), rodio::source::SeekError> {
        // 宿主 Seek 统一重建整条源链并调用解码器 Seek，这里不做就地跳转。
        Err(rodio::source::SeekError::NotSupported {
            underlying_source: std::any::type_name::<Self>(),
        })
    }
}

fn fade_frames(rate: u32, ms: u32) -> usize {
    ((rate as u64 * ms as u64 / 1000) as usize).max(1)
}

/// 由 `Async` 内部索引推进公式反推：一个输出块从第 `start` 帧起输出 `count` 帧，
/// 消耗多少输入帧（输入帧为单位）。`r1/r2` 为该块起止重采样比率（输出帧/输入帧）。
fn advance_range(count: usize, start: usize, chunk: usize, r1: f64, r2: f64) -> f64 {
    let t1 = 1.0 / r1;
    let inc = (1.0 / r2 - t1) / chunk as f64;
    let at = |n: usize| {
        let n = n as f64;
        n * t1 + inc * n * (n + 1.0) / 2.0
    };
    at(start + count) - at(start)
}

/// EOF 后本块最多还能输出多少帧：按 `ceil(剩余输入 / 每帧输入步长)` 口径，
/// 与旧静态 SRC 的 `ceil(输入帧数 × 比率)` 保持一致。
fn allowed_eof_frames(
    remaining_in: f64,
    start: usize,
    chunk: usize,
    r1: f64,
    r2: f64,
) -> usize {
    if remaining_in <= 0.0 {
        return 0;
    }
    let avail = chunk - start;
    let eps = 1e-6;
    let mut lo = 0usize;
    let mut hi = avail;
    // 找满足 advance <= remaining 的最大帧数
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if advance_range(mid, start, chunk, r1, r2) <= remaining_in + eps {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut n = lo;
    if n < avail && advance_range(n, start, chunk, r1, r2) < remaining_in - eps {
        // 剩余不足一整帧时按 ceil 再取一帧，保证末尾时长不少于源时长。
        n += 1;
    }
    n
}

struct ResampleState {
    nominal_ratio: f64,
    channels: usize,
    slow: Async<f32>,
    mid: Async<f32>,
    fast: Async<f32>,
    /// 交错输入/输出复用缓冲；只在构造时分配一次。
    in_buf: Vec<f32>,
    out_slow: Vec<f32>,
    out_mid: Vec<f32>,
    out_fast: Vec<f32>,
    pub(crate) out_buf: Vec<f32>,
    /// 当前输出块可读区间 `[out_index, out_end)`（按 f32 元素计）。
    pub(crate) out_index: usize,
    pub(crate) out_end: usize,
    /// 启动群延迟：只裁启动段，输出帧与源时间轴对齐。
    frames_left_to_trim: usize,
    eof: bool,
    /// 本次重采样启用后累计从上游取得的完整输入帧数。
    active_in: u64,
    /// 已输出帧对应的输入源位置（输入帧，浮点）。
    source_pos: f64,
    finished: bool,
    /// 当前目标倍速与目标比率（nominal / speed）。
    speed: f64,
    target_ratio: f64,
    /// 三组滤波器输出的混合位置：0 = 慢速全频带组，1 = 中速组，2 = 高速组。
    bank_pos: f32,
    bank_target: f32,
    bank_step: f32,
}

fn bank_index_for_speed(speed: f64) -> f32 {
    if speed <= 1.25 {
        0.0
    } else if speed <= 1.60 {
        1.0
    } else {
        2.0
    }
}

impl ResampleState {
    fn new(in_rate: u32, out_rate: u32, ch: usize) -> Result<Self, String> {
        let nominal_ratio = out_rate as f64 / in_rate as f64;
        let make = |cutoff: Option<f32>| {
            let params = SincInterpolationParameters {
                sinc_len: SINC_LEN,
                f_cutoff: cutoff,
                ..Default::default()
            };
            Async::<f32>::new_sinc(
                nominal_ratio,
                MAX_RELATIVE_RATIO,
                &params,
                OUTPUT_CHUNK_FRAMES,
                ch,
                FixedAsync::Output,
            )
            .map_err(|err| format!("无法建立 {in_rate}→{out_rate} Hz 重采样器：{err}"))
        };
        let slow = make(None)?;
        let mid = make(Some(MID_CUTOFF))?;
        let fast = make(Some(FAST_CUTOFF))?;
        let in_cap = slow
            .input_frames_max()
            .max(mid.input_frames_max())
            .max(fast.input_frames_max());
        let out_cap = OUTPUT_CHUNK_FRAMES;
        let bank_step = 1.0 / fade_frames(out_rate, BANK_FADE_MS) as f32;
        Ok(Self {
            nominal_ratio,
            channels: ch,
            slow,
            mid,
            fast,
            in_buf: vec![0.0; in_cap * ch],
            out_slow: vec![0.0; out_cap * ch],
            out_mid: vec![0.0; out_cap * ch],
            out_fast: vec![0.0; out_cap * ch],
            out_buf: vec![0.0; out_cap * ch],
            out_index: 0,
            out_end: 0,
            frames_left_to_trim: 0,
            eof: false,
            active_in: 0,
            source_pos: 0.0,
            finished: false,
            speed: 1.0,
            target_ratio: nominal_ratio,
            bank_pos: 0.0,
            bank_target: 0.0,
            bank_step,
        })
    }

    /// 从直通/新曲启动重采样：滤波器历史和源输入位置全部归零，裁掉启动群延迟。
    fn activate(&mut self, speed: f64, status: &ResampleStatus) -> bool {
        self.slow.reset();
        self.mid.reset();
        self.fast.reset();
        let rel = (1.0 / speed).clamp(1.0 / MAX_RELATIVE_RATIO, MAX_RELATIVE_RATIO);
        if self.slow.set_resample_ratio_relative(rel, false).is_err()
            || self.mid.set_resample_ratio_relative(rel, false).is_err()
            || self.fast.set_resample_ratio_relative(rel, false).is_err()
        {
            status.set_error(RESAMPLE_ERR_RATIO);
            self.finished = true;
            return false;
        }
        // 实测群延迟是 (SINC_LEN−1)/2 个输入帧折算到输出帧；rubato 的 output_delay 按
// SINC_LEN/2 计算并向下取整，44.1→48 kHz 会多裁约 1 帧导致相位提前。
        self.frames_left_to_trim =
            ((SINC_LEN as f64 - 1.0) * self.slow.resample_ratio() / 2.0) as usize;
        self.eof = false;
        self.active_in = 0;
        self.source_pos = 0.0;
        self.finished = false;
        self.speed = speed;
        self.target_ratio = self.nominal_ratio / speed;
        self.bank_target = bank_index_for_speed(speed);
        self.bank_pos = self.bank_target;
        self.out_index = 0;
        self.out_end = 0;
        true
    }

    /// 播放中实时改倍速：不重置滤波器/缓冲，rubato 在下一输出块内平滑爬坡。
    fn set_speed(&mut self, speed: f64, status: &ResampleStatus) -> bool {
        if (speed - self.speed).abs() < SPEED_EPS {
            return true;
        }
        let rel = (1.0 / speed).clamp(1.0 / MAX_RELATIVE_RATIO, MAX_RELATIVE_RATIO);
        if self.slow.set_resample_ratio_relative(rel, true).is_err()
            || self.mid.set_resample_ratio_relative(rel, true).is_err()
            || self.fast.set_resample_ratio_relative(rel, true).is_err()
        {
            status.set_error(RESAMPLE_ERR_RATIO);
            self.finished = true;
            return false;
        }
        self.speed = speed;
        self.target_ratio = self.nominal_ratio / speed;
        self.bank_target = bank_index_for_speed(speed);
        true
    }

    /// 拉取上游并产出一块输出；返回 false 表示整条源已经结束或出错（错误另记入 status）。
    fn fill(&mut self, inner: &mut impl Source, status: &ResampleStatus) -> bool {
        if self.out_index < self.out_end {
            return true;
        }
        if self.finished {
            return false;
        }
        let ch = self.channels;
        loop {
            if self.finished {
                return false;
            }
            if self.slow.input_frames_next() != self.fast.input_frames_next()
                || self.slow.input_frames_next() != self.mid.input_frames_next()
            {
                status.set_error(RESAMPLE_ERR_DESYNC);
                self.finished = true;
                return false;
            }
            let need = self.slow.input_frames_next();
            if need * ch > self.in_buf.len() {
                status.set_error(RESAMPLE_ERR_BUFFER);
                self.finished = true;
                return false;
            }
            if !self.eof {
                let mut got = 0usize;
                for i in 0..need {
                    let mut complete = true;
                    for c in 0..ch {
                        match inner.next() {
                            Some(v) => self.in_buf[i * ch + c] = v,
                            None => {
                                complete = false;
                                break;
                            }
                        }
                    }
                    if !complete {
                        self.eof = true;
                        break;
                    }
                    got += 1;
                }
                self.active_in += got as u64;
                if self.eof {
                    self.in_buf[got * ch..need * ch].fill(0.0);
                    if self.active_in == 0 {
                        self.finished = true;
                        return false;
                    }
                }
            } else {
                self.in_buf[..need * ch].fill(0.0);
            }

            let r_start = self.slow.resample_ratio();
            let r_end = self.target_ratio;
            let frames_s = {
                let Ok(input_adapter) = InterleavedSlice::new(&self.in_buf[..need * ch], ch, need)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let Some(out_cap_frames) = self.out_slow.len().checked_div(ch) else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let Ok(mut output_adapter) =
                    InterleavedSlice::new_mut(&mut self.out_slow, ch, out_cap_frames)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let result = self.slow.process_into_buffer(&input_adapter, &mut output_adapter, None);
                match result {
                    Ok((_, frames_out)) => Some(frames_out),
                    Err(_) => {
                        status.set_error(RESAMPLE_ERR_PROCESS);
                        self.finished = true;
                        return false;
                    }
                }
            };
            let frames_s = frames_s.unwrap_or(0);
            let frames_f = {
                let Ok(input_adapter) = InterleavedSlice::new(&self.in_buf[..need * ch], ch, need)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let out_cap_frames = self.out_fast.len() / ch;
                let Ok(mut output_adapter) =
                    InterleavedSlice::new_mut(&mut self.out_fast, ch, out_cap_frames)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let result = self.fast.process_into_buffer(&input_adapter, &mut output_adapter, None);
                match result {
                    Ok((_, frames_out)) => frames_out,
                    Err(_) => {
                        status.set_error(RESAMPLE_ERR_PROCESS);
                        self.finished = true;
                        return false;
                    }
                }
            };
            let frames_m = {
                let Ok(input_adapter) = InterleavedSlice::new(&self.in_buf[..need * ch], ch, need)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let out_cap_frames = self.out_mid.len() / ch;
                let Ok(mut output_adapter) =
                    InterleavedSlice::new_mut(&mut self.out_mid, ch, out_cap_frames)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let result = self.mid.process_into_buffer(&input_adapter, &mut output_adapter, None);
                match result {
                    Ok((_, frames_out)) => frames_out,
                    Err(_) => {
                        status.set_error(RESAMPLE_ERR_PROCESS);
                        self.finished = true;
                        return false;
                    }
                }
            };
            let frames_out = frames_s.min(frames_f).min(frames_m);
            if frames_out == 0 {
                self.finished = true;
                if !self.eof {
                    status.set_error(RESAMPLE_ERR_EMPTY);
                }
                return false;
            }

            // 裁掉重采样器启动群延迟；全部被裁掉的块继续处理下一块。
            let mut start = 0usize;
            if self.frames_left_to_trim > 0 {
                let skip = self.frames_left_to_trim.min(frames_out);
                self.frames_left_to_trim -= skip;
                start = skip;
            }
            if start >= frames_out {
                continue;
            }

            let avail = frames_out - start;
            let mut take = avail;
            let mut hit_eof = false;
            if self.eof {
                let remaining = (self.active_in as f64) - self.source_pos;
                if remaining <= 0.0 {
                    self.finished = true;
                    return false;
                }
                let allowed = allowed_eof_frames(remaining, start, frames_out, r_start, r_end);
                let allowed = allowed.min(avail);
                if allowed == 0 {
                    self.finished = true;
                    return false;
                }
                if allowed < avail {
                    take = allowed;
                    hit_eof = true;
                }
            }

            // 三组抗混叠档位按位置平滑交叉；权重每帧向目标档位推进。
            let mut pos = self.bank_pos;
            let target = self.bank_target;
            let step = self.bank_step;
            for f in 0..take {
                let src = (start + f) * ch;
                let dst = f * ch;
                if pos <= 0.0 {
                    self.out_buf[dst..dst + ch]
                        .copy_from_slice(&self.out_slow[src..src + ch]);
                } else if pos >= 2.0 {
                    self.out_buf[dst..dst + ch]
                        .copy_from_slice(&self.out_fast[src..src + ch]);
                } else if pos < 1.0 {
                    let t = pos;
                    let inv = 1.0 - t;
                    for c in 0..ch {
                        self.out_buf[dst + c] =
                            self.out_slow[src + c] * inv + self.out_mid[src + c] * t;
                    }
                } else {
                    let t = pos - 1.0;
                    let inv = 1.0 - t;
                    for c in 0..ch {
                        self.out_buf[dst + c] =
                            self.out_mid[src + c] * inv + self.out_fast[src + c] * t;
                    }
                }
                if (pos - target).abs() <= step {
                    pos = target;
                } else if pos < target {
                    pos += step;
                } else {
                    pos -= step;
                }
            }
            self.bank_pos = pos;
            let advanced = advance_range(take, start, frames_out, r_start, r_end);
            self.source_pos += advanced;

            self.out_index = 0;
            self.out_end = take * ch;
            if self.eof {
                let remaining_after = (self.active_in as f64) - self.source_pos;
                if hit_eof || take < avail || remaining_after <= 1e-6 {
                    self.finished = true;
                }
            }
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::Source;

    struct MemSource {
        data: Vec<f32>,
        pos: usize,
        channels: ChannelCount,
        rate: SampleRate,
    }

    impl MemSource {
        fn new(data: Vec<f32>, ch: u16, rate: u32) -> Self {
            Self {
                data,
                pos: 0,
                channels: ChannelCount::new(ch).unwrap(),
                rate: SampleRate::new(rate).unwrap(),
            }
        }
    }

    impl Iterator for MemSource {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            let v = self.data.get(self.pos).copied()?;
            self.pos += 1;
            Some(v)
        }
    }

    impl Source for MemSource {
        fn current_span_len(&self) -> Option<usize> {
            None
        }
        fn channels(&self) -> ChannelCount {
            self.channels
        }
        fn sample_rate(&self) -> SampleRate {
            self.rate
        }
        fn total_duration(&self) -> Option<Duration> {
            Some(Duration::from_secs_f64(
                (self.data.len() / self.channels.get() as usize) as f64 / self.rate.get() as f64,
            ))
        }
    }

    fn sine_frames(rate: u32, frames: usize, freq: f32, amp: f32, ch: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let v = amp * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin();
            out.extend(std::iter::repeat_n(v, ch));
        }
        out
    }

    fn channel_rms(
        samples: &[f32],
        ch: usize,
        c: usize,
        start_frame: usize,
        end_frame: usize,
    ) -> f32 {
        let mut sum = 0.0f64;
        let mut n = 0usize;
        for f in start_frame..end_frame {
            sum += f64::from(samples[f * ch + c]).powi(2);
            n += 1;
        }
        (sum / n as f64).sqrt() as f32
    }

    fn zero_crossings_channel(
        samples: &[f32],
        ch: usize,
        c: usize,
        start_frame: usize,
        end_frame: usize,
    ) -> usize {
        let mut count = 0usize;
        let mut prev = samples[start_frame * ch + c];
        for f in start_frame + 1..end_frame {
            let cur = samples[f * ch + c];
            if (prev <= 0.0 && cur > 0.0) || (prev >= 0.0 && cur < 0.0) {
                count += 1;
            }
            prev = cur;
        }
        count
    }

    fn resampled(rate_in: u32, rate_out: u32, data: Vec<f32>, ch: u16) -> Vec<f32> {
        let src = HighQualitySrc::new(MemSource::new(data, ch, rate_in), rate_out).unwrap();
        assert_eq!(src.sample_rate().get(), rate_out);
        assert_eq!(src.channels().get(), ch);
        src.collect()
    }

    fn resampled_at(
        rate_in: u32,
        rate_out: u32,
        data: Vec<f32>,
        ch: u16,
        speed: f64,
    ) -> Vec<f32> {
        let shared = Arc::new(SpeedShared::new(speed));
        let src = HighQualitySrc::with_speed(
            MemSource::new(data, ch, rate_in),
            rate_out,
            shared,
        )
        .unwrap();
        src.collect()
    }

    #[test]
    fn same_rate_bypasses_bit_exact() {
        let mut data = sine_frames(48_000, 512, 1_000.0, 0.4, 2);
        for (i, v) in data.iter_mut().enumerate() {
            *v += (i as f32) * 1.0e-5;
        }
        let input = data.clone();
        let src = HighQualitySrc::new(MemSource::new(data, 2, 48_000), 48_000).unwrap();
        assert!(!src.active, "同采样率 + 1.0× 必须直通，不能启用重采样");
        assert_eq!(src.sample_rate().get(), 48_000);
        let output: Vec<f32> = src.collect();
        assert_eq!(output, input);
    }

    #[test]
    fn resample_process_error_is_reported_and_taken_once() {
        let data = sine_frames(44_100, 4_410, 1_000.0, 0.5, 2);
        let mut src = HighQualitySrc::new(MemSource::new(data, 2, 44_100), 48_000).unwrap();
        let status = src.status();
        // 故障注入：把输出缓冲缩到 0 帧，rubato 处理会因输出缓冲不足返回 Err。
        src.bank.out_slow.clear();
        assert!(src.next().is_none(), "处理失败必须结束该源，不能继续吐旧块");
        assert!(status.is_error());
        let msg = status.take_error().unwrap();
        assert!(msg.contains("采样率转换失败"), "{msg}");
        assert_eq!(status.take_error(), None, "错误只上报一次");
        assert!(status.is_error(), "失败态保留，宿主据此重建音源");
    }

    #[test]
    fn resamples_192k_to_48k_preserves_tone_and_rejects_alias() {
        let rate_in = 192_000;
        let frames = 48_000; // 0.25 s
        let input = sine_frames(rate_in, frames, 1_000.0, 0.5, 2);
        let output = resampled(rate_in, 48_000, input, 2);
        let out_frames = output.len() / 2;
        assert_eq!(out_frames, 12_000);

        let start = out_frames / 10;
        let end = out_frames - start;
        let rms = channel_rms(&output, 2, 0, start, end);
        assert!(
            (rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.005,
            "RMS={rms}"
        );
        let crossings = zero_crossings_channel(&output, 2, 0, start, end);
        let expected_crossings = 2.0 * 1_000.0 * 0.25 * (end - start) as f32 / out_frames as f32;
        assert!(
            (crossings as f32 - expected_crossings).abs() <= 2.0,
            " crossings={crossings}"
        );

        // 30 kHz 高于 48 kHz 设备的 24 kHz 奈奎斯特；若退回线性插值/抽点会混叠成 18 kHz 可闻音。
        let alias_in = sine_frames(rate_in, frames, 30_000.0, 0.5, 2);
        let alias_out = resampled(rate_in, 48_000, alias_in, 2);
        let alias_rms = channel_rms(&alias_out, 2, 0, start, end);
        assert!(alias_rms < 0.005, "30 kHz 抗混叠不足：RMS={alias_rms}");
    }

    #[test]
    fn resamples_192k_to_44_1k() {
        let frames = 48_000; // 0.25 s
        let input = sine_frames(192_000, frames, 1_000.0, 0.5, 2);
        let output = resampled(192_000, 44_100, input, 2);
        let out_frames = output.len() / 2;
        assert_eq!(out_frames, 11_025);
        let start = out_frames / 10;
        let end = out_frames - start;
        let rms = channel_rms(&output, 2, 0, start, end);
        assert!(
            (rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.005,
            "RMS={rms}"
        );
        let crossings = zero_crossings_channel(&output, 2, 0, start, end);
        let expected_crossings = 2.0 * 1_000.0 * 0.25 * (end - start) as f32 / out_frames as f32;
        assert!(
            (crossings as f32 - expected_crossings).abs() <= 2.0,
            " crossings={crossings}"
        );
    }

    #[test]
    fn resamples_44_1k_to_48k() {
        let frames = 11_025; // 0.25 s
        let input = sine_frames(44_100, frames, 1_000.0, 0.5, 2);
        let output = resampled(44_100, 48_000, input, 2);
        let out_frames = output.len() / 2;
        assert_eq!(out_frames, 12_000);
        let start = out_frames / 10;
        let end = out_frames - start;
        let rms = channel_rms(&output, 2, 0, start, end);
        assert!(
            (rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.005,
            "RMS={rms}"
        );
        let crossings = zero_crossings_channel(&output, 2, 0, start, end);
        let expected_crossings = 2.0 * 1_000.0 * 0.25 * (end - start) as f32 / out_frames as f32;
        assert!(
            (crossings as f32 - expected_crossings).abs() <= 2.0,
            " crossings={crossings}"
        );
    }

    #[test]
    fn keeps_mono_stereo_and_multichannel_layouts() {
        // 单声道：输出不含第二声道，帧数按比例换算。
        let mono_in = sine_frames(44_100, 4_410, 1_000.0, 0.5, 1);
        let mono = resampled(44_100, 48_000, mono_in, 1);
        assert_eq!(mono.len(), 4_800);
        let mono_rms = channel_rms(&mono, 1, 0, 480, 4_320);
        assert!(
            (mono_rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.01,
            "RMS={mono_rms}"
        );

        // 双声道：左右内容、相位各自保留。
        let mut stereo_in = Vec::with_capacity(38_400 * 2);
        for i in 0..38_400 {
            let t = std::f32::consts::TAU * i as f32 / 192_000.0;
            stereo_in.push(0.5 * (1_000.0 * t).sin());
            stereo_in.push(-0.25 * (500.0 * t).sin());
        }
        let stereo = resampled(192_000, 48_000, stereo_in, 2);
        assert_eq!(stereo.len(), 9_600 * 2);
        let l = channel_rms(&stereo, 2, 0, 960, 8_640);
        let r = channel_rms(&stereo, 2, 1, 960, 8_640);
        assert!(
            (l - 0.5 / std::f32::consts::SQRT_2).abs() < 0.005,
            "L RMS={l}"
        );
        assert!(
            (r - 0.25 / std::f32::consts::SQRT_2).abs() < 0.005,
            "R RMS={r}"
        );

        // 多声道（6 声道）：通道数与各通道电平逐路保留，不串道。
        let ch = 6usize;
        let frames_in = 22_050; // 0.5 s @44.1k
        let mut six_in = Vec::with_capacity(frames_in * ch);
        for _ in 0..frames_in {
            for c in 0..ch {
                six_in.push((c as f32 + 1.0) * 0.07);
            }
        }
        let six = resampled(44_100, 48_000, six_in, 6);
        let frames_out = six.len() / ch;
        assert_eq!(frames_out, 24_000);
        for c in 0..ch {
            let want = (c as f32 + 1.0) * 0.07;
            for f in 2_000..22_000 {
                let got = six[f * ch + c];
                assert!(
                    (got - want).abs() < 0.002,
                    "ch {c} frame {f}: got {got}, want {want}"
                );
            }
        }
    }

    #[test]
    fn fresh_instance_after_seek_has_no_old_state_or_delay() {
        // 第一段：+0.4 的直流，先消费到中途（内部滤波状态非零）。
        let first =
            HighQualitySrc::new(MemSource::new(vec![0.4; 9_600 * 2], 2, 192_000), 48_000).unwrap();
        let first_out: Vec<f32> = first.take(1_200 * 2).collect();
        assert!((first_out[1_000 * 2] - 0.4).abs() < 0.002);

        // Seek 后宿主重建新源（源从新的解码帧开始，内容是 -0.25）。
        // 新实例必须自己裁掉启动延迟，且不能混入上一段的 +0.4 残留。
        let second =
            HighQualitySrc::new(MemSource::new(vec![-0.25; 9_600 * 2], 2, 192_000), 48_000)
                .unwrap();
        let second_out: Vec<f32> = second.collect();
        assert_eq!(second_out.len(), 2_400 * 2);
        // 开头不是旧状态 + 群延迟产生的一串静音：中段值精确落到 -0.25。
        for f in 300..2_100 {
            assert!(
                (second_out[f * 2] + 0.25).abs() < 0.002,
                "frame {f}: {}",
                second_out[f * 2]
            );
        }
        // 首帧已经离开群延迟裁剪后的对齐起点：立即朝新电平起步，既无前导静音，
        // 也不带上一段 +0.4 的正向残留。
        assert!(second_out[0] < -0.1, "first sample={}", second_out[0]);
    }

    fn max_adjacent_diff(samples: &[f32], ch: usize, c: usize) -> f32 {
        let mut m = 0.0f32;
        let n = samples.len() / ch;
        for f in 1..n {
            let d = (samples[f * ch + c] - samples[(f - 1) * ch + c]).abs();
            if d > m {
                m = d;
            }
        }
        m
    }

    #[test]
    fn variable_speed_duration_pitch_and_progress() {
        let rate = 48_000u32;
        let frames = 48_000usize; // 1.0 s 源
        let input = sine_frames(rate, frames, 1_000.0, 0.5, 2);
        let cases = [(0.5, 96_000usize, 500.0f32), (1.0, 48_000, 1_000.0), (1.5, 32_000, 1_500.0), (2.0, 24_000, 2_000.0)];
        for (speed, want_frames, want_freq) in cases {
            let out = resampled_at(rate, rate, input.clone(), 2, speed);
            let out_frames = out.len() / 2;
            eprintln!(
                "speed={speed} frames={out_frames} want={want_frames} first={} mid={}",
                out[0],
                out[(out_frames / 2) * 2]
            );
            assert_eq!(out_frames, want_frames, "speed={speed}");
            let start = out_frames / 8;
            let end = out_frames - start;
            let rms = channel_rms(&out, 2, 0, start, end);
            assert!(
                (rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.01,
                "speed={speed} RMS={rms}"
            );
            let crossings = zero_crossings_channel(&out, 2, 0, start, end);
            let expected = 2.0 * want_freq * (end - start) as f32 / rate as f32;
            assert!(
                (crossings as f32 - expected).abs() <= 3.0,
                "speed={speed} crossings={crossings} expected={expected}"
            );
            // 歌曲时间 = 实际输出时长 × 倍速，应回到源时长 1.0 s。
            let song_s = out_frames as f64 / rate as f64 * speed;
            assert!((song_s - 1.0).abs() < 0.002, "speed={speed} song_s={song_s}");
        }
    }

    #[test]
    fn variable_speed_192k_to_48k_duration_and_pitch() {
        let in_rate = 192_000u32;
        let out_rate = 48_000u32;
        let frames = 192_000usize; // 1.0 s @192k
        let input = sine_frames(in_rate, frames, 1_000.0, 0.5, 2);
        let cases = [(0.5, 96_000usize, 500.0f32), (1.0, 48_000, 1_000.0), (1.5, 32_000, 1_500.0), (2.0, 24_000, 2_000.0)];
        for (speed, want_frames, want_freq) in cases {
            let out = resampled_at(in_rate, out_rate, input.clone(), 2, speed);
            let out_frames = out.len() / 2;
            eprintln!("192k speed={speed} frames={out_frames} want={want_frames}");
            assert_eq!(out_frames, want_frames, "speed={speed}");
            let start = out_frames / 8;
            let end = out_frames - start;
            let rms = channel_rms(&out, 2, 0, start, end);
            assert!(
                (rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.01,
                "speed={speed} RMS={rms}"
            );
            let crossings = zero_crossings_channel(&out, 2, 0, start, end);
            let expected = 2.0 * want_freq * (end - start) as f32 / out_rate as f32;
            assert!(
                (crossings as f32 - expected).abs() <= 3.0,
                "speed={speed} crossings={crossings} expected={expected}"
            );
        }
    }

    #[test]
    fn live_speed_change_keeps_stream_and_is_click_free() {
        let rate = 48_000u32;
        let input = sine_frames(rate, rate as usize * 3, 1_000.0, 0.5, 2);
        let shared = Arc::new(SpeedShared::new(1.0));
        let mut src = HighQualitySrc::with_speed(
            MemSource::new(input, 2, rate),
            rate,
            shared.clone(),
        )
        .unwrap();
        assert!(!src.active);
        let mut out = Vec::new();
        for _ in 0..4_800 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        shared.set_rate(2.0);
        for _ in 0..24_000 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        shared.set_rate(0.5);
        for _ in 0..24_000 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        let before: Vec<f32> = out.clone();
        for _ in 0..20_000 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        let _ = before;
        // 各段主频随倍速变化：1k → 2k → 500 Hz。
        let first = &out[0..4_800 * 2];
        let second = &out[(4_800 + 2_000) * 2..(4_800 + 10_000) * 2];
        let third = &out[(4_800 + 24_000 + 4_000) * 2..(4_800 + 24_000 + 16_000) * 2];
        let c1 = zero_crossings_channel(first, 2, 0, 100, 4_700) as f32 / 2.0 * rate as f32 / 4_600.0;
        let c2 = zero_crossings_channel(second, 2, 0, 0, 8_000) as f32 / 2.0 * rate as f32 / 8_000.0;
        let c3 = zero_crossings_channel(third, 2, 0, 0, 12_000) as f32 / 2.0 * rate as f32 / 12_000.0;
        eprintln!("freqs: {c1:.1} {c2:.1} {c3:.1}");
        assert!((c1 - 1_000.0).abs() < 30.0, "c1={c1}");
        assert!((c2 - 2_000.0).abs() < 60.0, "c2={c2}");
        assert!((c3 - 500.0).abs() < 20.0, "c3={c3}");
        let max_step = max_adjacent_diff(&out, 2, 0);
        eprintln!("max_step={max_step} out_frames={}", out.len() / 2);
        assert!(max_step < 0.14, "切换产生跳变：max_step={max_step}");
    }

    #[test]
    fn high_speed_filters_before_output_nyquist() {
        // 48k→48k 2×：5 kHz 变 10 kHz 保留；13 kHz 若不过滤会折返成 22 kHz。
        let rate = 48_000u32;
        let frames = 24_000usize; // 0.5 s 源，2× 输出 0.25 s
        let pass = resampled_at(
            rate,
            rate,
            sine_frames(rate, frames, 5_000.0, 0.5, 2),
            2,
            2.0,
        );
        let pass_rms = channel_rms(&pass, 2, 0, 1_000, 5_000);
        let stop = resampled_at(
            rate,
            rate,
            sine_frames(rate, frames, 13_000.0, 0.5, 2),
            2,
            2.0,
        );
        let stop_rms = channel_rms(&stop, 2, 0, 1_000, 5_000);
        eprintln!("48k 2x pass_rms={pass_rms} stop_rms={stop_rms}");
        assert!(
            (pass_rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.02,
            "pass_rms={pass_rms}"
        );
        assert!(stop_rms < 0.02, "13 kHz 未在输出奈奎斯特前滤除：RMS={stop_rms}");

        // 192k→48k 2×：4 kHz 变 8 kHz 保留；14 kHz 会变 28 kHz 折叠，必须滤除。
        let in_rate = 192_000u32;
        let out_rate = 48_000u32;
        let pass = resampled_at(
            in_rate,
            out_rate,
            sine_frames(in_rate, 48_000, 4_000.0, 0.5, 2),
            2,
            2.0,
        );
        let pass_rms = channel_rms(&pass, 2, 0, 1_000, 5_000);
        let stop = resampled_at(
            in_rate,
            out_rate,
            sine_frames(in_rate, 48_000, 14_000.0, 0.5, 2),
            2,
            2.0,
        );
        let stop_rms = channel_rms(&stop, 2, 0, 1_000, 5_000);
        eprintln!("192k 2x pass_rms={pass_rms} stop_rms={stop_rms}");
        assert!(
            (pass_rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.02,
            "pass_rms={pass_rms}"
        );
        assert!(stop_rms < 0.02, "14 kHz 未滤除：RMS={stop_rms}");
    }

    #[test]
    fn resampling_keeps_phase_alignment_after_group_delay_trim() {
        // 44.1→48 kHz 群延迟取整后，1 kHz 正弦与理想输出相位相关度应 > 0.999
        // （rubato 自带 output_delay 向下取整会早约 1 帧，相关度只剩 0.996）。
        for (in_rate, out_rate, min_corr) in [
            (44_100u32, 48_000u32, 0.999),
            (192_000, 48_000, 0.9999),
        ] {
            let frames = in_rate as usize / 2;
            let input = sine_frames(in_rate, frames, 1_000.0, 0.5, 2);
            let out = resampled(in_rate, out_rate, input, 2);
            let (mut dot, mut got_e, mut want_e) = (0.0f64, 0.0f64, 0.0f64);
            let start = 1_000usize;
            let end = (out.len() / 2).saturating_sub(1_000);
            for n in start..end {
                let want =
                    (std::f32::consts::TAU * 1_000.0 * n as f32 / out_rate as f32).sin() as f64;
                let got = out[n * 2] as f64;
                dot += got * want;
                got_e += got * got;
                want_e += want * want;
            }
            let corr = dot / (got_e * want_e).sqrt();
            assert!(
                corr > min_corr,
                "{in_rate}→{out_rate} 相位相关度 {corr} 低于 {min_corr}"
            );
        }
    }

    #[test]
    fn switching_across_unity_returns_to_bit_exact_bypass_without_click() {
        let rate = 48_000u32;
        let input = sine_frames(rate, rate as usize * 4, 1_000.0, 0.5, 2);
        let shared = Arc::new(SpeedShared::new(1.0));
        let mut src = HighQualitySrc::with_speed(
            MemSource::new(input, 2, rate),
            rate,
            shared.clone(),
        )
        .unwrap();
        assert!(!src.active);
        let mut out = Vec::new();
        for _ in 0..4_800 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        shared.set_rate(1.5);
        for _ in 0..24_000 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        assert!(src.active);
        shared.set_rate(1.0);
        for _ in 0..24_000 {
            out.push(src.next().unwrap());
            out.push(src.next().unwrap());
        }
        assert!(!src.active, "1.0× + 同采样率应回到直通");
        let max_step = max_adjacent_diff(&out, 2, 0);
        eprintln!("unity max_step={max_step}");
        assert!(max_step < 0.14, "切回直通产生跳变：max_step={max_step}");
        // 过渡排空后，直通输出逐样本等于上游剩余数据（不经过任何浮点混合）。
        if src.frame_pos == 0 && src.pend_index >= src.pend_end {
            let pos = src.inner.pos;
            let expect = src.inner.data[pos..pos + 16].to_vec();
            let got: Vec<f32> = (0..16).map(|_| src.next().unwrap()).collect();
            assert_eq!(got, expect);
        }
    }
}