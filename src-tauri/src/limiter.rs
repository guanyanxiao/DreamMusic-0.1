//! 末端安全限幅器（SRC 之后、频谱 Tap 之前、Mixer/CPAL 输出之前）。
//!
//! 采用 5 ms 前瞻的峰值限幅：每帧按多声道最大绝对值计算所需增益，前瞻窗口内
//! 线性铺开衰减（Attack），峰值离开窗口后按指数包络恢复（Release），不做
//! `clamp(-1.0, 1.0)` 硬削波。所有状态与缓冲在构造时一次性分配，实时路径零 I/O、
//! 零锁等待、零堆分配；每次 Seek 由宿主重建整条源链，新实例的增益与延迟状态归零。
//!
//! 前瞻固定引入 [`LOOKAHEAD_MS`] 毫秒延迟（48 kHz 为 240 帧），宿主 `pos_ms` 按同一
//! 常量扣减播放器位置，使进度条、歌词与睡眠/A-B 基准对准实际听到的内容，不产生累积漂移。

use std::collections::VecDeque;
use std::time::Duration;

use rodio::{ChannelCount, Sample as RodioSample, SampleRate, Source};

/// 输出上限：-0.1 dBFS（10^(-0.1/20)），比 0 dBFS 留出少量安全余量。
pub(crate) const CEILING: f32 = 0.988_553_1;

/// 前瞻窗口 = Attack 时间（毫秒）。与 [`crate::audio::pos_ms`] 的延迟扣减共用此值。
pub(crate) const LOOKAHEAD_MS: u64 = 5;

/// Release 一阶指数时间常数（毫秒）。
const RELEASE_MS: f32 = 80.0;

/// 给定采样率下的前瞻帧数（至少 1 帧）；与 [`OutputLimiter::new`] 使用同一口径。
pub(crate) fn latency_frames(rate: u32) -> usize {
    ((f64::from(rate) * LOOKAHEAD_MS as f64 / 1000.0).round() as usize).max(1)
}

/// 带 Attack/Release 的峰值限幅源；支持单声道、立体声与任意多声道（按帧联调）。
pub struct OutputLimiter<S> {
    inner: S,
    channels: ChannelCount,
    ch: usize,
    sample_rate: SampleRate,
    /// 前瞻帧数：也是延迟线长度。
    latency: usize,
    inv_latency: f32,
    /// 交错延迟线，构造时一次分配；第 n 步写入输入帧，输出第 n - latency 帧。
    delay: Box<[f32]>,
    delay_index: usize,
    /// 超过上限的输入帧 `(帧号, 所需增益)`；只保留仍在前瞻窗口内的帧。
    active: VecDeque<(u64, f32)>,
    release_coeff: f32,
    gain: f32,
    frame_index: u64,
    input_done: bool,
    flush_left: usize,
    saw_input: bool,
    done: bool,
    out_frame: Box<[f32]>,
    out_pos: usize,
}

impl<S: Source> OutputLimiter<S> {
    pub fn new(inner: S) -> Self {
        let channels = inner.channels();
        let ch = channels.get() as usize;
        let sample_rate = inner.sample_rate();
        let latency = latency_frames(sample_rate.get());
        let release_coeff = 1.0 - (-1.0 / (RELEASE_MS / 1000.0 * sample_rate.get() as f32)).exp();
        Self {
            inner,
            channels,
            ch,
            sample_rate,
            latency,
            inv_latency: 1.0 / latency as f32,
            delay: vec![0.0; latency * ch].into_boxed_slice(),
            delay_index: 0,
            // 窗口最多同时容纳 latency + 1 个超标帧；多留一格保证 push 不扩容。
            active: VecDeque::with_capacity(latency + 2),
            release_coeff,
            gain: 1.0,
            frame_index: 0,
            input_done: false,
            flush_left: 0,
            saw_input: false,
            done: false,
            out_frame: vec![0.0; ch].into_boxed_slice(),
            out_pos: ch,
        }
    }

    fn process_frame(&mut self) -> bool {
        if self.input_done && self.flush_left == 0 {
            return false;
        }
        let n = self.frame_index;
        let slot = self.delay_index;
        let base = slot * self.ch;
        // 先把延迟线里最老的帧搬到输出缓冲，再把本步输入写进同一槽位。
        self.out_frame
            .copy_from_slice(&self.delay[base..base + self.ch]);

        if !self.input_done {
            let mut got = 0usize;
            while got < self.ch {
                match self.inner.next() {
                    Some(v) => {
                        self.delay[base + got] = v;
                        got += 1;
                    }
                    None => break,
                }
            }
            if got == self.ch {
                self.saw_input = true;
                let mut peak = 0.0f32;
                for &v in &self.delay[base..base + self.ch] {
                    let a = v.abs();
                    if a > peak {
                        peak = a;
                    }
                }
                if peak > CEILING {
                    // 同一帧所有声道共用这一增益，保持左右/多声道画面不被拆散。
                    self.active.push_back((n, CEILING / peak));
                }
            } else {
                // 到 EOF：清掉半帧残留，按延迟线长度冲刷剩余帧；空源不输出前导静音。
                self.delay[base..base + self.ch].fill(0.0);
                if !self.saw_input {
                    return false;
                }
                self.input_done = true;
                self.flush_left = self.latency;
            }
        } else {
            self.delay[base..base + self.ch].fill(0.0);
        }

        // 第 n 步输出的是第 n - latency 帧；超过窗口的限幅记录已经完成使命。
        while let Some(&(idx, _)) = self.active.front() {
            if idx + (self.latency as u64) < n {
                self.active.pop_front();
            } else {
                break;
            }
        }
        // Attack：每个超标帧贡献一条从 1 线性降到所需增益的曲线，在其输出前恰好铺满
        // latency 帧；取所有曲线的最小值，新峰值到来时衰减连续、不产生阶跃。
        let mut target = 1.0f32;
        for &(idx, req) in &self.active {
            let age = (n - idx) as f32;
            let curve = 1.0 - (1.0 - req) * age * self.inv_latency;
            if curve < target {
                target = curve;
            }
        }
        if target < self.gain {
            self.gain = target;
        } else {
            // Release：峰值离开窗口后向允许的增益平滑回升，不瞬间拉满。
            self.gain += (target - self.gain) * self.release_coeff;
            if self.gain > target {
                self.gain = target;
            }
        }
        for v in self.out_frame.iter_mut() {
            *v *= self.gain;
        }

        self.delay_index = if self.delay_index + 1 == self.latency {
            0
        } else {
            self.delay_index + 1
        };
        self.frame_index += 1;
        if self.input_done {
            self.flush_left -= 1;
        }
        true
    }
}

impl<S: Source> Iterator for OutputLimiter<S> {
    type Item = RodioSample;

    fn next(&mut self) -> Option<RodioSample> {
        if self.out_pos < self.ch {
            let v = self.out_frame[self.out_pos];
            self.out_pos += 1;
            return Some(v);
        }
        if self.done || !self.process_frame() {
            self.done = true;
            return None;
        }
        self.out_pos = 1;
        Some(self.out_frame[0])
    }
}

impl<S: Source> Source for OutputLimiter<S> {
    fn current_span_len(&self) -> Option<usize> {
        // 前瞻延迟改变了帧边界，保留源时间轴由 total_duration 与宿主位置基准负责。
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        // 对外仍报曲目本身时长；固定 5 ms 前瞻延迟由宿主 `pos_ms` 扣减。
        self.inner.total_duration()
    }

    fn try_seek(&mut self, _pos: Duration) -> Result<(), rodio::source::SeekError> {
        // 宿主 Seek 统一重建整条源链并调用解码器 Seek，新实例的限幅状态从零开始。
        Err(rodio::source::SeekError::NotSupported {
            underlying_source: std::any::type_name::<Self>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn max_abs(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |m, &v| m.max(v.abs()))
    }

    #[test]
    fn unity_passthrough_for_silence_and_normal_level() {
        let mut data = vec![0.0f32; 500 * 2];
        for _ in 0..1_500 {
            data.extend_from_slice(&[0.6, -0.5]);
        }
        let frames_in = data.len() / 2;
        let src = OutputLimiter::new(MemSource::new(data.clone(), 2, 48_000));
        assert_eq!(src.channels().get(), 2);
        assert_eq!(src.sample_rate().get(), 48_000);
        assert_eq!(
            src.total_duration(),
            Some(Duration::from_secs_f64(frames_in as f64 / 48_000.0))
        );
        let d = latency_frames(48_000);
        assert_eq!(d, 240);
        let out: Vec<f32> = src.collect();
        assert_eq!(out.len(), (frames_in + d) * 2);
        assert!(
            out[..d * 2].iter().all(|&v| v == 0.0),
            "前导应为前瞻延迟静音"
        );
        assert_eq!(&out[d * 2..], &data[..], "正常电平与静音应逐采样直通");
    }

    #[test]
    fn limits_over_0dbfs_peak_with_smooth_attack_and_release() {
        let rate = 48_000u32;
        let d = latency_frames(rate);
        let (pre, loud, post) = (800usize, 800usize, 12_000usize);
        let peak = 1.105_908f32;
        let quiet = 0.5f32;
        let mut data = Vec::with_capacity((pre + loud + post) * 2);
        for _ in 0..pre {
            data.extend_from_slice(&[quiet, quiet]);
        }
        for _ in 0..loud {
            data.extend_from_slice(&[peak, peak]);
        }
        for _ in 0..post {
            data.extend_from_slice(&[quiet, quiet]);
        }
        let out: Vec<f32> = OutputLimiter::new(MemSource::new(data, 2, rate)).collect();
        assert_eq!(out.len(), (pre + loud + post + d) * 2);
        assert!(
            out.iter().all(|v| v.abs() <= CEILING + 1e-5),
            "限幅后峰值 {} 超过上限 {CEILING}",
            max_abs(&out)
        );
        let left = |frame: usize| out[frame * 2];
        let req = CEILING / peak;

        // 正常段尚未触发限幅，输出与输入对齐（延迟 d 帧）。
        assert!((left(700) - quiet).abs() < 1e-6);
        assert!((left(pre) - quiet).abs() < 1e-6);

        // Attack：峰值到达前 5 ms 内逐帧线性压低，而不是硬削波或一帧跳变。
        let attack_start = pre + 1;
        let peak_start = d + pre;
        let attack: Vec<f32> = (attack_start..peak_start).map(left).collect();
        let mut dec_steps = 0usize;
        let mut max_jump = 0.0f32;
        for pair in attack.windows(2) {
            assert!(pair[1] <= pair[0] + 1e-7, "attack 应单调下降");
            let jump = pair[0] - pair[1];
            if jump > 1e-6 {
                dec_steps += 1;
            }
            max_jump = max_jump.max(jump);
        }
        assert!(attack[0] < quiet - 1e-6, "attack 应在峰值到达前提前压低");
        assert!(dec_steps > 100, "attack 应跨多帧平滑下降，实际 {dec_steps}");
        assert!(max_jump < 0.002, "attack 单帧跳变过大：{max_jump}");

        // 稳态限幅段：1.105908 的峰值被连续压到 CEILING，低于 1.0，不存在硬削平平顶。
        let peak_end = d + pre + loud;
        let peak_max = (peak_start..peak_end)
            .map(|f| left(f).abs())
            .fold(0.0f32, f32::max);
        assert!(
            peak_max <= CEILING + 1e-5 && peak_max >= CEILING - 2e-4,
            "稳态峰值 {peak_max} 应贴近上限 {CEILING}"
        );
        assert!(peak_max < 0.999, "不能用 1.0 硬削波假装限幅");

        // Release：峰值离开前瞻窗口后，安静段增益按时间常数平滑回升。
        let release_start = peak_end;
        let amp = |frame: usize| left(frame).abs();
        let a0 = amp(release_start);
        let a50 = amp(release_start + 2_400); // 50 ms
        let a200 = amp(release_start + 9_600); // 200 ms
        assert!((a0 - quiet * req).abs() < 0.001, "release 起点 {a0}");
        assert!(
            a50 > a0 + 0.015 && a50 < quiet,
            "50 ms 后应明显回升但未恢复：{a50}"
        );
        assert!(
            a200 > 0.49 && a200 < quiet,
            "200 ms 后接近但未瞬间拉满：{a200}"
        );
        let mut inc_steps = 0usize;
        let mut release_jump = 0.0f32;
        let mut prev = a0;
        for f in release_start + 1..release_start + 4_800 {
            let cur = amp(f);
            assert!(cur >= prev - 1e-7, "release 应单调回升");
            let step = cur - prev;
            if step > 1e-7 {
                inc_steps += 1;
            }
            release_jump = release_jump.max(step);
            prev = cur;
        }
        assert!(
            inc_steps > 1_000,
            "release 应跨多帧平滑回升，实际 {inc_steps}"
        );
        assert!(release_jump < 5e-4, "release 单帧跳变过大：{release_jump}");
    }

    #[test]
    fn limits_overloaded_stereo_and_multichannel_linkedly() {
        let rate = 48_000u32;
        let d = latency_frames(rate);
        let frames = 1_600usize;

        // 立体声两路都超限且幅度不同：按帧最大峰值联动压低，保持左右比例。
        let mut stereo = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            stereo.extend_from_slice(&[1.5, -1.105_908]);
        }
        let out: Vec<f32> = OutputLimiter::new(MemSource::new(stereo, 2, rate)).collect();
        assert_eq!(out.len(), (frames + d) * 2);
        assert!(out.iter().all(|v| v.abs() <= CEILING + 1e-5));
        let base = (frames - 600 + d) * 2;
        let l = out[base].abs();
        let r = out[base + 1].abs();
        assert!((l - CEILING).abs() < 2e-4, "L={l}");
        assert!(
            (r - CEILING * 1.105_908 / 1.5).abs() < 2e-4,
            "R 应按比例联动：R={r}"
        );
        assert!((l / r - 1.5 / 1.105_908).abs() < 1e-3);

        // 单声道也要能限幅并保持帧数。
        let mono: Vec<f32> =
            OutputLimiter::new(MemSource::new(vec![1.105_908; 1_000], 1, rate)).collect();
        assert_eq!(mono.len(), 1_000 + d);
        assert!(mono.iter().all(|v| v.abs() <= CEILING + 1e-5));
        assert!((max_abs(&mono) - CEILING).abs() < 2e-4);

        // 6 声道各有不同电平：任一通道超限即整帧联动，不串道也不丢通道。
        let ch = 6usize;
        let vals = [1.6f32, -1.105_908, 0.5, -0.25, 0.9, 0.0];
        let mut six = Vec::with_capacity(frames * ch);
        for _ in 0..frames {
            six.extend_from_slice(&vals);
        }
        let six_out: Vec<f32> = OutputLimiter::new(MemSource::new(six, 6, rate)).collect();
        assert_eq!(six_out.len(), (frames + d) * ch);
        assert!(six_out.iter().all(|v| v.abs() <= CEILING + 1e-5));
        let req = CEILING / 1.6;
        let base = (frames - 400 + d) * ch;
        for (c, &v) in vals.iter().enumerate() {
            let got = six_out[base + c];
            let want = v * req;
            assert!((got - want).abs() < 2e-4, "ch {c}: got {got}, want {want}");
        }
    }

    #[test]
    fn fresh_instance_after_seek_resets_gain_and_delay() {
        let rate = 48_000u32;
        let d = latency_frames(rate);
        let peak = 1.105_908f32;

        // 旧段：持续超限信号把增益压到下限附近，并保留未冲刷的前瞻缓冲。
        let mut first = OutputLimiter::new(MemSource::new(vec![peak; 3_000 * 2], 2, rate));
        let taken: Vec<f32> = (&mut first).take(1_600 * 2).collect();
        assert_eq!(taken.len(), 1_600 * 2);
        assert!((taken[(1_500) * 2].abs() - CEILING).abs() < 2e-4);

        // Seek 后宿主新建限幅器：新段从零增益与零延迟状态起算，正常电平逐采样直通。
        let normal = 0.6f32;
        let mut data = Vec::with_capacity(600 * 2);
        for _ in 0..600 {
            data.extend_from_slice(&[normal, -normal]);
        }
        let second = OutputLimiter::new(MemSource::new(data.clone(), 2, rate));
        let out: Vec<f32> = second.collect();
        assert_eq!(out.len(), (600 + d) * 2);
        assert!(out[..d * 2].iter().all(|&v| v == 0.0));
        assert_eq!(&out[d * 2..], &data[..], "新实例不应残留旧段增益衰减");
    }
}
