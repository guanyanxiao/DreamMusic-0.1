//! 10 段图形均衡器（SRC 之后、末端限幅器之前）。
//!
//! 参数与 C# 旧树 `AudioEqualizerPresets` / `GraphicEqualizerSampleProvider` 对齐：
//! 频段 31…16000 Hz、Q=1.41、增益 ±12 dB、前级按最大提升量 `10^(-maxBoost/20)` 预留余量。
//! 音频线程只读无锁快照（顺序锁发布），不取互斥锁、不做堆分配；EQ 关闭时逐采样原样直通。
//! 系数切换通过 5 ms 双 bank 交叉淡化完成；C# 末端的 `Clamp(-1,1)` 硬削波由后续
//! [`crate::limiter::OutputLimiter`] 接管，避免均衡提升先把波形削平。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rodio::{ChannelCount, Sample as RodioSample, SampleRate, Source};

/// 与 `AudioEqualizerPresets.FrequenciesHz` 一致（Hz）。
pub(crate) const FREQUENCIES_HZ: [f64; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// 与 C# `GraphicEqualizerSampleProvider.Q` 一致。
const Q: f64 = 1.41;
const MIN_GAIN_DB: f64 = -12.0;
const MAX_GAIN_DB: f64 = 12.0;
const ZERO_GAIN_EPSILON: f64 = 0.01;
/// 参数切换交叉淡化时长。
const FADE_MS: u32 = 5;

/// `(id, 中文名, 增益 dB)`，顺序与 C# `AudioEqualizerPresets.All` 一致。
pub(crate) const PRESETS: [(&str, &str, [f32; 10]); 8] = [
    ("Flat", "平直", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Bass", "低音增强", [4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Vocal", "人声清晰", [-2.0, -1.0, 0.0, 2.0, 3.0, 4.0, 3.0, 1.0, 0.0, -1.0]),
    ("Pop", "流行", [-1.0, 1.0, 2.0, 2.0, 0.0, -1.0, 1.0, 2.0, 2.0, 1.0]),
    ("Rock", "摇滚", [3.0, 2.0, 0.0, -1.0, -1.0, 1.0, 2.0, 3.0, 3.0, 2.0]),
    ("Classical", "古典", [3.0, 2.0, 1.0, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0]),
    ("Jazz", "爵士", [2.0, 1.0, 0.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0]),
    ("Custom", "自定义", [0.0; 10]),
];

#[derive(Clone)]
struct EqConfig {
    enabled: bool,
    preset: String,
    gains_db: [f32; 10],
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "Flat".to_string(),
            gains_db: [0.0; 10],
        }
    }
}

/// 回推给前端的真实 EQ 状态。
#[derive(Clone)]
pub struct EqUiState {
    pub enabled: bool,
    pub preset: String,
    pub gains_db: [f32; 10],
}

struct EqModel {
    config: EqConfig,
    published_rate: Option<u32>,
    dirty: bool,
}

struct GlobalEq {
    shared: Arc<EqShared>,
    model: Mutex<EqModel>,
}

static GLOBAL: OnceLock<GlobalEq> = OnceLock::new();

fn global() -> &'static GlobalEq {
    GLOBAL.get_or_init(|| GlobalEq {
        shared: Arc::new(EqShared::new()),
        model: Mutex::new(EqModel {
            config: EqConfig::default(),
            published_rate: None,
            dirty: true,
        }),
    })
}

fn normalize_gains(mut raw: [f64; 10]) -> [f32; 10] {
    for v in raw.iter_mut() {
        if !v.is_finite() {
            *v = 0.0;
        }
        *v = v.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
    }
    std::array::from_fn(|i| raw[i] as f32)
}

fn gains_from_slice(values: &[f64]) -> [f32; 10] {
    let mut raw = [0.0f64; 10];
    for (slot, &v) in raw.iter_mut().zip(values.iter()) {
        *slot = v;
    }
    normalize_gains(raw)
}

fn preset_entry(id: &str) -> Option<(&'static str, &'static str, [f32; 10])> {
    PRESETS.iter().find(|(pid, _, _)| *pid == id).copied()
}

/// 设置 EQ：命名预设的增益以 C# 预设表为准；自定义保留/采用传入的 10 段增益。
pub fn set_config(enabled: bool, preset: &str, gains: Option<&[f64]>) {
    let g = global();
    let mut model = g.model.lock().unwrap_or_else(|e| e.into_inner());
    let (preset_id, gains_db) = if preset == "Custom" {
        let gains = match gains {
            Some(values) => gains_from_slice(values),
            None => model.config.gains_db,
        };
        ("Custom", gains)
    } else {
        match preset_entry(preset) {
            Some((id, _, gains)) => (id, gains),
            None => ("Flat", [0.0; 10]),
        }
    };
    model.config = EqConfig {
        enabled,
        preset: preset_id.to_string(),
        gains_db,
    };
    model.dirty = true;
}

/// 当前给界面/回推读取的真实 EQ 设置。
pub fn ui_state() -> EqUiState {
    let g = global();
    let model = g.model.lock().unwrap_or_else(|e| e.into_inner());
    EqUiState {
        enabled: model.config.enabled,
        preset: model.config.preset.clone(),
        gains_db: model.config.gains_db,
    }
}

/// 按输出采样率发布最新系数（配置未变且采样率相同则复用当前快照），返回音频线程共享句柄。
pub fn sync_for_rate(rate: u32) -> Arc<EqShared> {
    let g = global();
    let mut model = g.model.lock().unwrap_or_else(|e| e.into_inner());
    if model.dirty || model.published_rate != Some(rate) {
        let spec = build_spec(rate.max(1), &model.config.gains_db, model.config.enabled);
        g.shared.publish(&spec);
        model.published_rate = Some(rate);
        model.dirty = false;
    }
    Arc::clone(&g.shared)
}

/// RBJ peaking biquad 系数：`[b0, b1, b2, a1, a2]`（a0 已归一）。
fn peaking_coeffs(frequency: f64, gain_db: f64, sample_rate: f64) -> [f64; 5] {
    let amplitude = 10f64.powf(gain_db / 40.0);
    let omega = 2.0 * std::f64::consts::PI * frequency / sample_rate;
    let cosine = omega.cos();
    let alpha = omega.sin() / (2.0 * Q);
    let a0 = 1.0 + alpha / amplitude;
    [
        (1.0 + alpha * amplitude) / a0,
        (-2.0 * cosine) / a0,
        (1.0 - alpha * amplitude) / a0,
        (-2.0 * cosine) / a0,
        (1.0 - alpha / amplitude) / a0,
    ]
}

#[derive(Clone)]
struct PublishSpec {
    enabled: bool,
    preamp: f64,
    mask: u32,
    coeffs: [[f64; 5]; 10],
}

fn build_spec(rate: u32, gains_db: &[f32; 10], enabled: bool) -> PublishSpec {
    let sample_rate = rate as f64;
    let mut max_boost = 0.0f64;
    let mut mask = 0u32;
    let mut coeffs = [[0.0f64; 5]; 10];
    for (band, &raw_gain) in gains_db.iter().enumerate() {
        let gain = (raw_gain as f64).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        if gain > max_boost {
            max_boost = gain;
        }
        let frequency = FREQUENCIES_HZ[band];
        if gain.abs() < ZERO_GAIN_EPSILON || frequency >= sample_rate / 2.0 {
            continue;
        }
        mask |= 1 << band;
        coeffs[band] = peaking_coeffs(frequency, gain, sample_rate);
    }
    PublishSpec {
        enabled,
        preamp: 10f64.powf(-max_boost / 20.0),
        mask,
        coeffs,
    }
}

#[cfg(test)]
pub(crate) fn test_shared(rate: u32, gains: [f32; 10], enabled: bool) -> Arc<EqShared> {
    let shared = Arc::new(EqShared::new());
    shared.test_publish(rate, gains, enabled);
    shared
}

/// 音频线程读取的无锁快照：顺序锁发布，所有字段均为原子标量。
pub struct EqShared {
    writer: Mutex<()>,
    version: AtomicU64,
    enabled: AtomicBool,
    preamp_bits: AtomicU64,
    mask: AtomicU32,
    coeff_bits: [[AtomicU64; 5]; 10],
}

impl EqShared {
    fn new() -> Self {
        Self {
            writer: Mutex::new(()),
            version: AtomicU64::new(0),
            enabled: AtomicBool::new(false),
            preamp_bits: AtomicU64::new(1.0f64.to_bits()),
            mask: AtomicU32::new(0),
            coeff_bits: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
        }
    }

    fn publish(&self, spec: &PublishSpec) {
        let _w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.version.fetch_add(1, Ordering::AcqRel);
        self.enabled.store(spec.enabled, Ordering::Relaxed);
        self.preamp_bits
            .store(spec.preamp.to_bits(), Ordering::Relaxed);
        self.mask.store(spec.mask, Ordering::Relaxed);
        for band in 0..10 {
            for k in 0..5 {
                self.coeff_bits[band][k].store(spec.coeffs[band][k].to_bits(), Ordering::Relaxed);
            }
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn test_publish(&self, rate: u32, gains: [f32; 10], enabled: bool) {
        self.publish(&build_spec(rate, &gains, enabled));
    }

    fn load_snapshot(&self) -> Option<Snapshot> {
        for _ in 0..4 {
            let v1 = self.version.load(Ordering::Acquire);
            if v1 & 1 != 0 {
                continue;
            }
            if v1 == 0 {
                return None;
            }
            let enabled = self.enabled.load(Ordering::Relaxed);
            let preamp = f64::from_bits(self.preamp_bits.load(Ordering::Relaxed));
            let mask = self.mask.load(Ordering::Relaxed);
            let mut coeffs = [[0.0f64; 5]; 10];
            for band in 0..10 {
                for k in 0..5 {
                    coeffs[band][k] =
                        f64::from_bits(self.coeff_bits[band][k].load(Ordering::Relaxed));
                }
            }
            if self.version.load(Ordering::Acquire) == v1 {
                return Some(Snapshot {
                    version: v1,
                    enabled,
                    preamp,
                    mask,
                    coeffs,
                });
            }
        }
        None
    }
}

struct Snapshot {
    version: u64,
    enabled: bool,
    preamp: f64,
    mask: u32,
    coeffs: [[f64; 5]; 10],
}

/// 单声道双银行之一的滤波状态（10 段 × 左右声道，转置直接 II，double 精度）。
#[derive(Clone, Copy)]
struct FilterBank {
    wet: bool,
    preamp: f64,
    mask: u32,
    coeffs: [[f64; 5]; 10],
    s1: [[f64; 2]; 10],
    s2: [[f64; 2]; 10],
}

impl FilterBank {
    fn from_snapshot(s: &Snapshot) -> Self {
        Self {
            wet: s.enabled,
            preamp: s.preamp,
            mask: s.mask,
            coeffs: s.coeffs,
            s1: [[0.0; 2]; 10],
            s2: [[0.0; 2]; 10],
        }
    }

    /// 参数热更新时沿用原本已启用频段的滤波历史；原本未启用的频段从零开始。
    fn from_snapshot_inheriting(s: &Snapshot, prev: &FilterBank) -> Self {
        let mut next = Self::from_snapshot(s);
        if prev.wet && s.enabled {
            let mut common = prev.mask & s.mask;
            while common != 0 {
                let band = common.trailing_zeros() as usize;
                common &= common - 1;
                if band < 10 {
                    next.s1[band] = prev.s1[band];
                    next.s2[band] = prev.s2[band];
                }
            }
        }
        next
    }

    fn reset_state(&mut self) {
        self.s1 = [[0.0; 2]; 10];
        self.s2 = [[0.0; 2]; 10];
    }

    /// 立体声帧处理：先乘前级，再按频段顺序过 biquad；返回 double 结果交由调用方转 f32。
    fn process(&mut self, left: f64, right: f64) -> (f64, f64) {
        if !self.wet {
            return (left, right);
        }
        let mut ch = [left * self.preamp, right * self.preamp];
        let mut mask = self.mask;
        while mask != 0 {
            let band = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if band >= 10 {
                break;
            }
            let [b0, b1, b2, a1, a2] = self.coeffs[band];
            for c in 0..2 {
                let x = ch[c];
                let y = b0 * x + self.s1[band][c];
                self.s1[band][c] = b1 * x - a1 * y + self.s2[band][c];
                self.s2[band][c] = b2 * x - a2 * y;
                ch[c] = y;
            }
        }
        (ch[0], ch[1])
    }
}

/// 均衡器音源：立体声（下混 + SRC 之后），参数热更新、不重开文件。
pub struct Equalizer<S> {
    inner: S,
    shared: Arc<EqShared>,
    sample_rate_rate: u32,
    out: [f32; 2],
    out_idx: usize,
    cur: FilterBank,
    from: FilterBank,
    target: FilterBank,
    fading: bool,
    from_wet: bool,
    to_wet: bool,
    fade_pos: usize,
    fade_len: usize,
    applied_version: u64,
}

impl<S: Source> Equalizer<S> {
    pub fn new(inner: S, shared: Arc<EqShared>) -> Self {
        let rate = inner.sample_rate().get();
        let (cur, applied_version) = match shared.load_snapshot() {
            Some(snap) => (FilterBank::from_snapshot(&snap), snap.version),
            None => (
                FilterBank {
                    wet: false,
                    preamp: 1.0,
                    mask: 0,
                    coeffs: [[0.0; 5]; 10],
                    s1: [[0.0; 2]; 10],
                    s2: [[0.0; 2]; 10],
                },
                0,
            ),
        };
        Self {
            inner,
            shared,
            sample_rate_rate: rate,
            out: [0.0; 2],
            out_idx: 2,
            cur,
            from: cur,
            target: cur,
            fading: false,
            from_wet: cur.wet,
            to_wet: cur.wet,
            fade_pos: 0,
            fade_len: fade_frames(rate),
            applied_version,
        }
    }

    fn begin_fade(&mut self, snap: &Snapshot) {
        self.from = self.cur;
        self.from_wet = self.cur.wet;
        self.target = FilterBank::from_snapshot_inheriting(snap, &self.cur);
        self.to_wet = snap.enabled;
        self.fade_pos = 0;
        self.fade_len = fade_frames(self.sample_rate_rate);
        self.fading = true;
        self.applied_version = snap.version;
    }

    fn render_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.fading && self.applied_version != self.shared.version.load(Ordering::Acquire) {
            if let Some(snap) = self.shared.load_snapshot() {
                if snap.version != self.applied_version {
                    if !self.cur.wet && !snap.enabled {
                        // 关闭状态改增益/预设：保持逐位直通，不进入无意义的干-干淡化。
                        self.cur = FilterBank::from_snapshot(&snap);
                        self.target = self.cur;
                        self.from = self.cur;
                        self.from_wet = false;
                        self.to_wet = false;
                        self.applied_version = snap.version;
                    } else {
                        self.begin_fade(&snap);
                    }
                }
            }
        }
        if !self.fading {
            if !self.cur.wet {
                return (l, r);
            }
            let (ol, or) = self.cur.process(f64::from(l), f64::from(r));
            return (ol as f32, or as f32);
        }
        let (old_l, old_r) = if self.from_wet {
            self.from.process(f64::from(l), f64::from(r))
        } else {
            (f64::from(l), f64::from(r))
        };
        let (new_l, new_r) = if self.to_wet {
            self.target.process(f64::from(l), f64::from(r))
        } else {
            (f64::from(l), f64::from(r))
        };
        self.fade_pos += 1;
        let t = (self.fade_pos as f64 / self.fade_len as f64).min(1.0);
        let inv = 1.0 - t;
        let out = (
            (old_l * inv + new_l * t) as f32,
            (old_r * inv + new_r * t) as f32,
        );
        if self.fade_pos >= self.fade_len {
            self.cur = self.target;
            self.cur.wet = self.to_wet;
            self.fading = false;
        }
        out
    }
}

fn fade_frames(rate: u32) -> usize {
    ((rate as u64 * FADE_MS as u64 / 1000) as usize).max(1)
}

impl<S: Source> Iterator for Equalizer<S> {
    type Item = RodioSample;

    fn next(&mut self) -> Option<RodioSample> {
        if self.out_idx < 2 {
            let v = self.out[self.out_idx];
            self.out_idx += 1;
            return Some(v);
        }
        let l = self.inner.next()?;
        let r = self.inner.next().unwrap_or(0.0);
        let (ol, or) = self.render_frame(l, r);
        self.out = [ol, or];
        self.out_idx = 1;
        Some(ol)
    }
}

impl<S: Source> Source for Equalizer<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)?;
        // 丢弃切点前已缓存、尚未读出的第二声道样本；下一拍必须从新位置重新取帧。
        self.out_idx = 2;
        self.fading = false;
        if let Some(snap) = self.shared.load_snapshot() {
            self.cur = FilterBank::from_snapshot(&snap);
            self.target = self.cur;
            self.from = self.cur;
            self.from_wet = snap.enabled;
            self.to_wet = snap.enabled;
            self.applied_version = snap.version;
        } else {
            self.cur.reset_state();
            self.target.reset_state();
            self.from.reset_state();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limiter::OutputLimiter;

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
        fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
            let frames = self.data.len() / self.channels.get() as usize;
            let target = ((pos.as_secs_f64() * self.rate.get() as f64).round() as usize).min(frames);
            self.pos = target * self.channels.get() as usize;
            Ok(())
        }
    }

    fn shared_with(rate: u32, gains: [f32; 10], enabled: bool) -> Arc<EqShared> {
        let shared = Arc::new(EqShared::new());
        let spec = build_spec(rate, &gains, enabled);
        shared.publish(&spec);
        shared
    }

    fn stereo_sine(freq: f64, rate: u32, frames: usize, amp: f64) -> Vec<f32> {
        let mut data = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let v = (amp * (2.0 * std::f64::consts::PI * freq * n as f64 / rate as f64).sin()) as f32;
            data.push(v);
            data.push(v);
        }
        data
    }

    fn rms_rms(samples: &[f32], start_frame: usize, frames: usize) -> f64 {
        let mut sum = 0.0f64;
        let base = start_frame * 2;
        for i in 0..frames * 2 {
            let v = samples[base + i] as f64;
            sum += v * v;
        }
        (sum / (frames * 2) as f64).sqrt()
    }

    #[test]
    fn presets_and_limits_match_csharp_table() {
        assert_eq!(FREQUENCIES_HZ.len(), 10);
        assert_eq!(Q, 1.41);
        assert_eq!(PRESETS.len(), 8);
        assert_eq!(preset_entry("Bass").unwrap().2, [4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(preset_entry("Jazz").unwrap().2, [2.0, 1.0, 0.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0]);
        assert!(preset_entry("Custom").is_some());
        assert!(preset_entry("Unknown").is_none());
        let clamped = normalize_gains([20.0, -30.0, 3.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, f64::NAN]);
        assert_eq!(clamped[0], 12.0);
        assert_eq!(clamped[1], -12.0);
        assert_eq!(clamped[2], 3.5);
        assert_eq!(clamped[9], 0.0);
    }

    #[test]
    fn preamp_uses_max_boost_even_for_inactive_high_band() {
        let mut gains = [0.0f32; 10];
        gains[9] = 12.0;
        let spec = build_spec(32_000, &gains, true);
        assert_eq!(spec.mask & (1 << 9), 0, "16 kHz 在 32 kHz 采样率下应跳过");
        assert!((spec.preamp - 10f64.powf(-12.0 / 20.0)).abs() < 1e-12);
        let spec_low = build_spec(48_000, &gains, true);
        assert_ne!(spec_low.mask & (1 << 9), 0);
    }

    #[test]
    fn disabled_and_zero_gain_pass_through_bit_exact() {
        let frames = 4096usize;
        let mut data = Vec::with_capacity(frames * 2);
        let mut seed = 0x1234_5678u32;
        for _ in 0..frames {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let l = ((seed >> 8) as f32 / 8_388_608.0) - 1.0;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = ((seed >> 8) as f32 / 8_388_608.0) - 1.0;
            data.push(l);
            data.push(r);
        }
        let off = shared_with(48_000, [6.0; 10], false);
        let mut eq_off = Equalizer::new(MemSource::new(data.clone(), 2, 48_000), off.clone());
        let mut out: Vec<f32> = Vec::with_capacity(data.len());
        for _ in 0..2048 {
            out.push(eq_off.next().unwrap());
        }
        // 关闭期间热更新增益/预设也不得改变输出位模式。
        off.publish(&build_spec(48_000, &[9.0; 10], false));
        while let Some(v) = eq_off.next() {
            out.push(v);
        }
        assert_eq!(out, data, "EQ 关闭必须逐采样逐位直通（含关闭期间改参数）");

        let zero = shared_with(48_000, [0.0; 10], true);
        let out_zero: Vec<f32> =
            Equalizer::new(MemSource::new(data.clone(), 2, 48_000), zero).collect();
        assert_eq!(out_zero, data, "全 0 增益且启用时不应改变采样");
    }

    #[test]
    fn each_band_sine_measured_gain_and_preamp_match() {
        let rate = 48_000u32;
        let frames = rate as usize; // 1 s
        let skip = 12_000usize;
        let measure = frames - skip;
        for band in 0..10 {
            let mut gains = [0.0f32; 10];
            gains[band] = 6.0;
            let shared = shared_with(rate, gains, true);
            let freq = FREQUENCIES_HZ[band];
            let input = stereo_sine(freq, rate, frames, 0.25);
            let out: Vec<f32> = Equalizer::new(MemSource::new(input.clone(), 2, rate), shared).collect();
            assert_eq!(out.len(), input.len(), "EQ 不增加延迟/帧数");
            let r_in = rms_rms(&input, skip, measure);
            let r_out = rms_rms(&out, skip, measure);
            let ratio_db = 20.0 * (r_out / r_in).log10();
            let preamp = 10f64.powf(-6.0 / 20.0);
            assert!((preamp - 0.501_187_233_627_272).abs() < 1e-9);
            let filter_gain_db = ratio_db - 20.0 * preamp.log10();
            assert!(
                (filter_gain_db - 6.0).abs() < 0.35,
                "band {band} @ {freq} Hz: measured filter gain {filter_gain_db:.3} dB (ratio {ratio_db:.3} dB)"
            );
        }
    }

    #[test]
    fn preamp_applies_to_unboosted_band() {
        let rate = 48_000u32;
        let mut gains = [0.0f32; 10];
        gains[0] = 12.0;
        let shared = shared_with(rate, gains, true);
        let frames = rate as usize;
        let skip = 12_000usize;
        let input = stereo_sine(1000.0, rate, frames, 0.25);
        let out: Vec<f32> = Equalizer::new(MemSource::new(input.clone(), 2, rate), shared).collect();
        let ratio_db = 20.0 * (rms_rms(&out, skip, frames - skip) / rms_rms(&input, skip, frames - skip)).log10();
        assert!((ratio_db + 12.0).abs() < 0.35, "1 kHz 未提升频段应只承受 -12 dB 前级，实测 {ratio_db:.3}");
    }

    #[test]
    fn max_boost_chain_stays_under_limiter_ceiling() {
        let rate = 48_000u32;
        let frames = rate as usize;
        let shared = shared_with(rate, [12.0; 10], true);
        let mut data = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let mut x = 0.0f64;
            for &f in &FREQUENCIES_HZ {
                x += 0.22 * (2.0 * std::f64::consts::PI * f * n as f64 / rate as f64).sin();
            }
            let v = x as f32;
            data.push(v);
            data.push(v);
        }
        let raw: Vec<f32> =
            Equalizer::new(MemSource::new(data.clone(), 2, rate), shared.clone()).collect();
        let raw_peak = raw.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        assert!(raw_peak > 1.05, "全频段 +12 dB 应让 EQ 原始输出超过 0 dBFS，实测 {raw_peak}");
        let limited: Vec<f32> =
            OutputLimiter::new(Equalizer::new(MemSource::new(data, 2, rate), shared)).collect();
        let peak = limited.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        assert!(
            peak <= crate::limiter::CEILING + 1e-5,
            "EQ 后限幅峰值 {peak} 超过目标 {}",
            crate::limiter::CEILING
        );
    }

    #[test]
    fn live_parameter_switch_crossfades_without_step() {
        let rate = 48_000u32;
        let frames = rate as usize + 4096;
        let freq = 997.0f64;
        let amp = 0.5f64;
        let shared = shared_with(rate, [0.0; 10], false);
        let raw_input = stereo_sine(freq, rate, frames, amp);
        let mut eq = Equalizer::new(MemSource::new(raw_input.clone(), 2, rate), shared.clone());
        let switch_frame = 24_017usize;
        let mut out = Vec::with_capacity(frames * 2);
        // 在非过零点（相位约 0.8）热切换成 1 kHz +6 dB（前级自动 -6 dB，稳态幅度不变）。
        for _ in 0..switch_frame * 2 {
            out.push(eq.next().unwrap());
        }
        let mut gains = [0.0f32; 10];
        gains[5] = 6.0;
        shared.publish(&build_spec(rate, &gains, true));
        let post_switch_frames = 300usize;
        for _ in 0..post_switch_frames * 2 {
            out.push(eq.next().unwrap());
        }
        let normal_step = amp * 2.0 * std::f64::consts::PI * freq / rate as f64;
        let start = (switch_frame - 8) * 2;
        let end = (switch_frame + 240) * 2;
        let max_step = out[start..end]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs() as f64)
            .fold(0.0f64, f64::max);
        assert!(
            max_step <= normal_step * 2.0,
            "热切换相邻采样跳变 {max_step:.4} 超过正常最大斜率 {normal_step:.4} 的 2 倍"
        );

        // 再切回关闭：5 ms 过渡后应恢复逐位直通。
        shared.publish(&build_spec(rate, &[0.0; 10], false));
        let before_len = out.len();
        while let Some(v) = eq.next() {
            out.push(v);
        }
        let skip_frames = 240 + 2;
        let consumed_before_fade = switch_frame + post_switch_frames;
        let eq_tail = &out[before_len + skip_frames * 2..];
        let raw_tail = &raw_input[(consumed_before_fade + skip_frames) * 2..];
        assert_eq!(eq_tail, raw_tail, "关闭交叉淡化结束后应逐位直通");
    }

    #[test]
    fn seek_discards_buffered_sample_and_resets_filter_state() {
        let rate = 48_000u32;
        let frames = rate as usize * 2;
        let mut data = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let l = (0.4 * (2.0 * std::f64::consts::PI * 1000.0 * n as f64 / rate as f64).sin()) as f32;
            let r = (0.4 * (2.0 * std::f64::consts::PI * 250.0 * n as f64 / rate as f64).sin()) as f32;
            data.push(l);
            data.push(r);
        }
        let mut gains = [0.0f32; 10];
        gains[0] = 12.0;
        gains[5] = 6.0;
        let shared = shared_with(rate, gains, true);
        let mut eq = Equalizer::new(MemSource::new(data.clone(), 2, rate), shared.clone());
        // 读奇数个采样：右声道第二样本仍在缓冲里，同时滤波器已进入非零状态。
        for _ in 0..203 {
            eq.next().unwrap();
        }
        eq.try_seek(Duration::from_millis(500)).unwrap();
        let mut fresh = Equalizer::new(MemSource::new(data, 2, rate), shared);
        fresh.try_seek(Duration::from_millis(500)).unwrap();
        for i in 0..64 {
            let a = eq.next().unwrap();
            let b = fresh.next().unwrap();
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "Seek 后第 {i} 个样本应来自新位置且滤器状态清零，不得吐出切点前缓存"
            );
        }
    }

    #[test]
    fn new_source_keeps_config_and_192k_to_48k_chain_applies_gain() {
        let src_rate = 192_000u32;
        let out_rate = 48_000u32;
        let mut gains = [0.0f32; 10];
        gains[5] = 6.0; // 1 kHz
        let spec = build_spec(out_rate, &gains, true);
        let shared = Arc::new(EqShared::new());
        shared.publish(&spec);

        let frames = src_rate as usize; // 1 s @ 192 kHz
        let input = stereo_sine(1000.0, src_rate, frames, 0.25);
        let resampled = crate::resample::HighQualitySrc::new(
            MemSource::new(input.clone(), 2, src_rate),
            out_rate,
        )
        .expect("192k->48k SRC 应初始化成功");
        let mut eq = Equalizer::new(resampled, shared.clone());
        let mut out = Vec::new();
        while let Some(v) = eq.next() {
            out.push(v);
        }
        let out_frames = out.len() / 2;
        assert!((out_frames as i64 - 48_000i64).abs() <= 8, "输出帧数 {out_frames}");
        let skip = 6000usize;
        let measure = out_frames - skip;
        let r_out = rms_rms(&out, skip, measure);
        // 192k 源 1 kHz 0.25 幅度，经 SRC→EQ 后仍应对应 6 dB 提升 + -6 dB 前级 ≈ 输入 0.25 RMS。
        let expected = 0.25 / 2f64.sqrt();
        assert!(
            (r_out / expected - 1.0).abs() < 0.08,
            "192k→48k 经防前级补偿的 1 kHz 提升后 RMS 应约 {expected}，实测 {r_out}"
        );

        // 新建同一把共享句柄的音源（重建/切歌）仍立即采用当前 EQ 设置。
        let input2 = stereo_sine(1000.0, src_rate, 48_000, 0.25);
        let resampled2 = crate::resample::HighQualitySrc::new(
            MemSource::new(input2, 2, src_rate),
            out_rate,
        )
        .unwrap();
        let out2: Vec<f32> = Equalizer::new(resampled2, shared).collect();
        let r2 = rms_rms(&out2, 1000, out2.len() / 2 - 1000);
        assert!((r2 / expected - 1.0).abs() < 0.1, "重建音源后 EQ 设置应保持：{r2}");
    }

    fn window_rms_trace(
        samples: &[f32],
        start_frame: usize,
        end_frame: usize,
        window_frames: usize,
        hop: usize,
    ) -> (f64, f64, f64, f64) {
        let frames = samples.len() / 2;
        let mut prefix = Vec::with_capacity(frames + 1);
        prefix.push(0.0f64);
        for f in 0..frames {
            let l = samples[f * 2] as f64;
            let r = samples[f * 2 + 1] as f64;
            prefix.push(prefix[f] + l * l + r * r);
        }
        let mut min = f64::INFINITY;
        let mut max = 0.0f64;
        let mut sum = 0.0f64;
        let mut count = 0usize;
        let mut f = start_frame;
        while f + window_frames <= end_frame {
            let energy = (prefix[f + window_frames] - prefix[f]) / (window_frames * 2) as f64;
            let rms = energy.sqrt();
            min = min.min(rms);
            max = max.max(rms);
            sum += rms;
            count += 1;
            f += hop;
        }
        let mean = sum / count.max(1) as f64;
        let var = {
            let mut f = start_frame;
            let mut acc = 0.0f64;
            let mut n = 0usize;
            while f + window_frames <= end_frame {
                let energy = (prefix[f + window_frames] - prefix[f]) / (window_frames * 2) as f64;
                let d = energy.sqrt() - mean;
                acc += d * d;
                n += 1;
                f += hop;
            }
            acc / n.max(1) as f64
        };
        (min, max, mean, var.sqrt() / mean.max(1e-12))
    }

    fn max_adjacent_step(samples: &[f32], start_frame: usize, end_frame: usize) -> f64 {
        let end = end_frame.min(samples.len() / 2);
        let mut max = 0.0f64;
        for f in (start_frame + 1)..end {
            let prev = samples[(f - 1) * 2] as f64;
            let cur = samples[f * 2] as f64;
            max = max.max((cur - prev).abs());
        }
        max
    }

    fn response_gain(spec: &PublishSpec, freq: f64, rate: u32) -> f64 {
        let omega = 2.0 * std::f64::consts::PI * freq / rate as f64;
        let (z1r, z1i) = (omega.cos(), -omega.sin());
        let (z2r, z2i) = ((2.0 * omega).cos(), -(2.0 * omega).sin());
        let mut mag = if spec.enabled { spec.preamp } else { 1.0 };
        if !spec.enabled {
            return mag;
        }
        let mut mask = spec.mask;
        while mask != 0 {
            let band = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let [b0, b1, b2, a1, a2] = spec.coeffs[band];
            let nr = b0 + b1 * z1r + b2 * z2r;
            let ni = b1 * z1i + b2 * z2i;
            let dr = 1.0 + a1 * z1r + a2 * z2r;
            let di = a1 * z1i + a2 * z2i;
            mag *= ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt();
        }
        mag
    }

    fn assert_drag_envelope(freq: f64, band: usize) {
        let rate = 48_000u32;
        let update_frames = 768usize; // 16 ms
        let segments = 125usize; // 2 s
        let amp = 0.25f64;
        let input = stereo_sine(freq, rate, segments * update_frames, amp);
        let mut gains = [0.0f32; 10];
        gains[band] = 3.0;
        let shared = shared_with(rate, gains, true);
        let mut eq = Equalizer::new(MemSource::new(input, 2, rate), shared.clone());
        let mut level = 3.0f32;
        let mut dir = 0.5f32;
        let mut out = Vec::with_capacity(segments * update_frames * 2);
        for seg in 0..segments {
            if seg > 0 {
                if level + dir > 12.0 || level + dir < 3.0 {
                    dir = -dir;
                }
                level += dir;
                gains[band] = level;
                shared.publish(&build_spec(rate, &gains, true));
            }
            for _ in 0..update_frames * 2 {
                out.push(eq.next().unwrap());
            }
        }
        let skip = 12_000usize; // 0.25 s 预热后开始统计
        let end = out.len() / 2;
        let period = (rate as f64 / freq).round() as usize;
        let (min, max, mean, cv) = window_rms_trace(&out, skip, end, period, 64);
        let step = max_adjacent_step(&out, skip, end);
        let ideal = amp / 2f64.sqrt();
        println!(
            "drag {freq}Hz band={band}: min={min:.5} max={max:.5} mean={mean:.5} cv={cv:.4} max_step={step:.6} ideal={ideal:.5}"
        );
        assert!(
            min > ideal * 0.94,
            "{freq} Hz 连续拖动包络谷值 {min:.5} 低于理想 {ideal:.5} 的 94%（min={min:.5} max={max:.5} mean={mean:.5} cv={cv:.4}）"
        );
        assert!(
            max < ideal * 1.06,
            "{freq} Hz 连续拖动包络峰值 {max:.5} 超过理想 {ideal:.5} 的 106%"
        );
        assert!(cv < 0.035, "{freq} Hz 连续拖动包络波动 cv={cv:.4}");
        let natural_step = amp * 2.0 * std::f64::consts::PI * freq / rate as f64;
        assert!(
            step < natural_step * 2.5,
            "{freq} Hz 连续拖动相邻样本跳变 {step:.6} 超过正常斜率 {natural_step:.6} 的 2.5 倍"
        );
    }

    #[test]
    fn continuous_gain_drag_keeps_31hz_filter_state_and_envelope() {
        assert_drag_envelope(31.0, 0);
    }

    #[test]
    fn continuous_gain_drag_keeps_62hz_filter_state_and_envelope() {
        assert_drag_envelope(62.0, 1);
    }

    #[test]
    fn rapid_preset_clicks_track_expected_envelope_and_step() {
        let rate = 48_000u32;
        let update_frames = 768usize; // 16 ms，预设连点约每帧一次
        let freq = 125.0f64; // 8 ms 一周期：淡化 5 ms 后的 8 ms 窗口为完整周期
        let seq = ["Bass", "Vocal", "Pop", "Rock", "Classical", "Jazz", "Flat"];
        let rounds = 10usize;
        let count = seq.len() * rounds;
        let amp = 0.2f64;
        let input = stereo_sine(freq, rate, count * update_frames, amp);
        let first = preset_entry(seq[0]).unwrap().2;
        let shared = shared_with(rate, first, true);
        let mut eq = Equalizer::new(MemSource::new(input, 2, rate), shared.clone());
        let mut out = Vec::with_capacity(count * update_frames * 2);
        let mut worst_step = 0.0f64;
        let mut worst_ratio_err = 0.0f64;
        let mut detail = String::new();
        for k in 0..count {
            let preset = seq[k % seq.len()];
            let gains = preset_entry(preset).unwrap().2;
            let spec = build_spec(rate, &gains, true);
            if k > 0 {
                shared.publish(&spec);
            }
            let before = out.len() / 2;
            for _ in 0..update_frames * 2 {
                out.push(eq.next().unwrap());
            }
            let step = max_adjacent_step(&out, before, before + update_frames);
            worst_step = worst_step.max(step);
            if k > 0 {
                // 跳过 5 ms 系数交叉淡化后取后 8 ms（125 Hz 完整周期），对比稳态解析增益。
                let measured = rms_rms(&out, before + 384, 384);
                let expected = amp / 2f64.sqrt() * response_gain(&spec, freq, rate);
                let rel_err = (measured / expected - 1.0).abs();
                if rel_err > worst_ratio_err {
                    worst_ratio_err = rel_err;
                    detail = format!(
                        "{preset} measured={measured:.5} expected={expected:.5} err={rel_err:.4}"
                    );
                }
            }
        }
        println!(
            "rapid presets @125Hz: worst_ratio_err={worst_ratio_err:.4} ({detail}) worst_step={worst_step:.6}"
        );
        assert!(
            worst_ratio_err < 0.10,
            "预设快速连点时包络偏离稳态滤波增益超过 10%：{detail}"
        );
        assert!(
            worst_step < 0.02,
            "预设快速连点相邻样本跳变过大：{worst_step:.6}"
        );
    }

    #[test]
    fn target_inherits_only_bands_active_before_and_after() {
        let prev_spec = build_spec(48_000, &[6.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], true);
        let mut prev = FilterBank::from_snapshot(&Snapshot {
            version: 1,
            enabled: prev_spec.enabled,
            preamp: prev_spec.preamp,
            mask: prev_spec.mask,
            coeffs: prev_spec.coeffs,
        });
        prev.s1[0] = [0.125, -0.25];
        prev.s2[0] = [0.5, -1.0];
        prev.s1[1] = [0.75, -0.5];
        prev.s2[1] = [1.5, -2.0];
        let next_spec = build_spec(48_000, &[9.0, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], true);
        let next = FilterBank::from_snapshot_inheriting(
            &Snapshot {
                version: 2,
                enabled: next_spec.enabled,
                preamp: next_spec.preamp,
                mask: next_spec.mask,
                coeffs: next_spec.coeffs,
            },
            &prev,
        );
        assert_eq!(next.s1[0], prev.s1[0], "仍启用频段应继承 s1");
        assert_eq!(next.s2[0], prev.s2[0], "仍启用频段应继承 s2");
        assert_eq!(next.s1[1], [0.0; 2], "刚关闭频段状态应清零");
        assert_eq!(next.s2[1], [0.0; 2], "刚关闭频段状态应清零");
        assert_eq!(next.s1[2], [0.0; 2], "原本未启用频段必须从零开始");
        assert_eq!(next.s2[2], [0.0; 2], "原本未启用频段必须从零开始");
    }

    #[test]
    fn rapid_on_off_switch_is_click_free_and_returns_bit_exact_dry() {
        let rate = 48_000u32;
        let update_frames = 768usize;
        let switches = 24usize;
        let input = stereo_sine(125.0, rate, switches * update_frames + 2048, 0.2);
        let mut gains = [0.0f32; 10];
        gains[0] = 4.0;
        gains[1] = 3.0;
        let enabled_spec = build_spec(rate, &gains, true);
        let disabled_spec = build_spec(rate, &gains, false);
        let shared = shared_with(rate, gains, true);
        let mut eq = Equalizer::new(MemSource::new(input.clone(), 2, rate), shared.clone());
        let mut out = Vec::with_capacity(input.len());
        for k in 0..switches {
            if k > 0 {
                shared.publish(if k % 2 == 0 { &enabled_spec } else { &disabled_spec });
            }
            for _ in 0..update_frames * 2 {
                out.push(eq.next().unwrap());
            }
        }
        // 最后停在关闭态，等 5 ms 淡化结束后必须逐位直通。
        shared.publish(&disabled_spec);
        let settle = 240 + 32;
        for _ in 0..settle * 2 {
            out.push(eq.next().unwrap());
        }
        let tail_from = out.len() / 2;
        while let Some(v) = eq.next() {
            out.push(v);
        }
        assert_eq!(&out[tail_from * 2..], &input[tail_from * 2..], "开关切换结束后关闭态应逐位直通");
        let step = max_adjacent_step(&out, 0, tail_from);
        println!("rapid on/off: max_step={step:.6}");
        assert!(step < 0.02, "开关快速切换相邻样本跳变过大：{step:.6}");
    }
}