//! 高质量采样率转换（audiodec → 下混 → SRC → DSP 插槽 → Limiter → 频谱 Tap → Mixer）。
//!
//! 同采样率直接旁路；异采样率使用 rubato FFT 重采样（BlackmanHarris2 抗混叠窗），
//! 输出固定块长，按需从上游拉帧。实时路径只复用预分配缓冲，不分配、不做 I/O、不拿锁。
//! 每次 Seek 由宿主重建整条源链，SRC 状态随新实例归零，不会混入旧曲残留样本。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rodio::{ChannelCount, Sample as RodioSample, SampleRate, Source};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

/// 固定输出块（帧）。4 个子块 → 内部 FFT 输出块约 256 帧，启动延迟约 128 个输出帧。
const OUTPUT_CHUNK_FRAMES: usize = 1024;

const RESAMPLE_OK: u8 = 0;
const RESAMPLE_ERR_PROCESS: u8 = 1;
const RESAMPLE_ERR_BUFFER: u8 = 2;
const RESAMPLE_ERR_EMPTY: u8 = 3;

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
            RESAMPLE_ERR_PROCESS => "rubato 处理返回错误",
            RESAMPLE_ERR_BUFFER => "重采样输入/输出缓冲配置无效",
            RESAMPLE_ERR_EMPTY => "非 EOF 状态下未输出有效帧",
            _ => "未知重采样错误",
        };
        Some(format!("采样率转换失败：{reason}"))
    }
}

/// 单声道/立体声/多声道通用重采样源；采样率一致时零开销透传。
pub struct HighQualitySrc<S> {
    inner: S,
    channels: ChannelCount,
    out_rate: SampleRate,
    state: Option<ResampleState>,
    status: Arc<ResampleStatus>,
}

impl<S: Source> HighQualitySrc<S> {
    /// 把上游源转换到目标设备采样率；`target_rate == 上游采样率` 时旁路。
    pub fn new(inner: S, target_rate: u32) -> Result<Self, String> {
        let channels = inner.channels();
        let in_rate = inner.sample_rate();
        if target_rate == 0 {
            return Err("目标采样率不能为 0".to_string());
        }
        let out_rate = SampleRate::new(target_rate).ok_or("目标采样率不能为 0")?;
        let status = Arc::new(ResampleStatus::new());
        if out_rate == in_rate {
            return Ok(Self {
                inner,
                channels,
                out_rate,
                state: None,
                status,
            });
        }

        let ch = channels.get() as usize;
        let resampler = Fft::<f32>::new(
            in_rate.get() as usize,
            target_rate as usize,
            OUTPUT_CHUNK_FRAMES,
            ch,
            FixedSync::Output,
        )
        .map_err(|err| {
            format!(
                "无法建立 {}→{} Hz 重采样器：{err}",
                in_rate.get(),
                target_rate
            )
        })?;
        let in_cap = resampler.input_frames_max();
        let out_cap = resampler.output_frames_max();
        let trim = resampler.output_delay();
        let state = ResampleState {
            in_rate: in_rate.get(),
            out_rate: target_rate,
            resampler,
            in_buf: vec![0.0; in_cap * ch],
            out_buf: vec![0.0; out_cap * ch],
            out_index: 0,
            out_end: 0,
            frames_left_to_trim: trim,
            eof: false,
            total_in: 0,
            expected_out: None,
            served: 0,
            finished: false,
        };
        Ok(Self {
            inner,
            channels,
            out_rate,
            state: Some(state),
            status,
        })
    }

    /// 取共享的错误状态给宿主 tick 检查。
    pub fn status(&self) -> Arc<ResampleStatus> {
        self.status.clone()
    }
}

impl<S: Source> Iterator for HighQualitySrc<S> {
    type Item = RodioSample;

    fn next(&mut self) -> Option<RodioSample> {
        let Self {
            inner,
            channels,
            state,
            status,
            ..
        } = self;
        let Some(st) = state.as_mut() else {
            return inner.next();
        };
        if st.out_index >= st.out_end && !st.fill(inner, status) {
            return None;
        }
        let sample = st.out_buf[st.out_index];
        st.out_index += 1;
        if st.out_index % channels.get() as usize == 0 {
            st.served += 1;
        }
        Some(sample)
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
        // 音源时长不变；输出只按目标采样率取整到帧，时长误差 < 1 帧。
        self.inner.total_duration()
    }

    fn try_seek(&mut self, _pos: Duration) -> Result<(), rodio::source::SeekError> {
        // 宿主 Seek 统一重建整条源链并调用解码器 Seek，这里不做就地跳转。
        Err(rodio::source::SeekError::NotSupported {
            underlying_source: std::any::type_name::<Self>(),
        })
    }
}

struct ResampleState {
    in_rate: u32,
    out_rate: u32,
    resampler: Fft<f32>,
    /// 交错输入/输出复用缓冲；只在构造时分配一次。
    in_buf: Vec<f32>,
    out_buf: Vec<f32>,
    /// 当前输出块可读区间 `[out_index, out_end)`（按 f32 元素计）。
    out_index: usize,
    out_end: usize,
    /// rubato FFT 的群延迟：只裁启动段，输出帧与源时间轴对齐。
    frames_left_to_trim: usize,
    eof: bool,
    total_in: u64,
    expected_out: Option<u64>,
    served: u64,
    finished: bool,
}

impl ResampleState {
    /// 拉取上游并产出一块输出；返回 false 表示整条源已经结束或出错（错误另记入 status）。
    fn fill(&mut self, inner: &mut impl Source, status: &ResampleStatus) -> bool {
        if self.out_index < self.out_end {
            return true;
        }
        if self.finished {
            return false;
        }
        let ch = self.resampler.nbr_channels();
        loop {
            if let Some(expected) = self.expected_out {
                if self.served >= expected {
                    self.finished = true;
                    return false;
                }
            }
            let need = self.resampler.input_frames_next();
            let mut got = 0usize;
            if !self.eof {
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
                self.total_in += got as u64;
                if self.eof {
                    let total = self.total_in;
                    self.expected_out =
                        Some(expected_output_frames(total, self.in_rate, self.out_rate));
                    self.in_buf[got * ch..need * ch].fill(0.0);
                }
                if self.total_in == 0 && got == 0 {
                    self.finished = true;
                    return false;
                }
            }
            let partial = self.eof.then_some(got);
            let out_cap = self.out_buf.len() / ch;
            let result = {
                let Ok(input_adapter) = InterleavedSlice::new(&self.in_buf[..need * ch], ch, need)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let Ok(mut output_adapter) =
                    InterleavedSlice::new_mut(&mut self.out_buf, ch, out_cap)
                else {
                    status.set_error(RESAMPLE_ERR_BUFFER);
                    self.finished = true;
                    return false;
                };
                let mut indexing = Indexing::new();
                indexing.partial_len = partial;
                self.resampler.process_into_buffer(
                    &input_adapter,
                    &mut output_adapter,
                    Some(&indexing),
                )
            };
            let Ok((_frames_in, frames_out)) = result else {
                status.set_error(RESAMPLE_ERR_PROCESS);
                self.finished = true;
                return false;
            };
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
            let mut end = frames_out;
            if let Some(expected) = self.expected_out {
                let remaining = expected.saturating_sub(self.served);
                if remaining == 0 {
                    self.finished = true;
                    return false;
                }
                let available = (frames_out - start) as u64;
                if available > remaining {
                    end = start + remaining as usize;
                }
            }
            self.out_index = start * ch;
            self.out_end = end * ch;
            return true;
        }
    }
}

/// 与 rubato `process_all_into_buffer` 同口径：`ceil(输入帧数 × 输出率 / 输入率)`。
fn expected_output_frames(total_in: u64, in_rate: u32, out_rate: u32) -> u64 {
    if total_in == 0 {
        return 0;
    }
    let num = u128::from(total_in) * u128::from(out_rate);
    let den = u128::from(in_rate);
    num.div_ceil(den) as u64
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

    #[test]
    fn same_rate_bypasses_bit_exact() {
        let mut data = sine_frames(48_000, 512, 1_000.0, 0.4, 2);
        for (i, v) in data.iter_mut().enumerate() {
            *v += (i as f32) * 1.0e-5;
        }
        let input = data.clone();
        let src = HighQualitySrc::new(MemSource::new(data, 2, 48_000), 48_000).unwrap();
        assert!(src.state.is_none(), "同采样率必须旁路，不能进重采样器");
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
        src.state.as_mut().unwrap().out_buf.clear();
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
        // 首帧已经离开群延迟裁剪后的对齐起点：立即朝新电平起步，既无 128 帧前导静音，
        // 也不带上一段 +0.4 的正向残留。
        assert!(second_out[0] < -0.1, "first sample={}", second_out[0]);
    }
}
