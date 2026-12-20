//! 播放页频谱。
//!
//! 原 C# 版是 NAudio 采 32 段线性频点推给前端，段数不够、低频挤成一团，
//! 前端还得插值到 48/64 根柱子，越插越糊。这里改成：
//! 解码后的 PCM 进无锁环形缓冲 → 2048 点汉宁窗 + 实数 FFT → 幅度谱按
//! **对数频段** 合成 64 段（40Hz–16kHz）→ dB 归一 → 30fps 推给前端。
//!
//! 前端只负责画，段数自适应；窗口不可见就整段停掉，不做无用功。

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use rodio::source::SeekError;
use rodio::{ChannelCount, Sample, SampleRate, Source};
use serde_json::json;
use tauri::{Emitter, WebviewWindow};

const N: usize = 2048;
const BANDS: usize = 64;
const CAP: usize = 8192;
const F_LO: f32 = 40.0;
const F_HI: f32 = 16000.0;
/// 频谱底噪与满刻度（dB）：低于 FLOOR 的当静音，0dB 当满格
const DB_FLOOR: f32 = -72.0;

struct Ring {
    data: Box<[AtomicU32]>,
    w: AtomicUsize,
    rate: AtomicUsize,
}

impl Ring {
    fn new() -> Self {
        Ring {
            data: (0..CAP).map(|_| AtomicU32::new(0)).collect(),
            w: AtomicUsize::new(0),
            rate: AtomicUsize::new(44100),
        }
    }

    fn push(&self, v: f32) {
        let i = self.w.fetch_add(1, Ordering::Relaxed) & (CAP - 1);
        self.data[i].store(v.to_bits(), Ordering::Relaxed);
    }

    fn written(&self) -> usize {
        self.w.load(Ordering::Relaxed)
    }

    /// 最近 N 个采样（还没写到的位置是 0，开头自然淡入）
    fn take(&self, out: &mut [f32]) {
        let n = out.len();
        let w = self.w.load(Ordering::Relaxed);
        let start = w.wrapping_sub(n);
        for (k, o) in out.iter_mut().enumerate() {
            let g = start.wrapping_add(k);
            *o = f32::from_bits(self.data[g & (CAP - 1)].load(Ordering::Relaxed));
        }
    }
}

static RING: LazyLock<Arc<Ring>> = LazyLock::new(|| Arc::new(Ring::new()));

/// 解码器外面套的这一层：原样出声，顺手把单声道混音丢进环形缓冲
pub struct Tap<S> {
    inner: S,
    ring: Arc<Ring>,
    ch: u16,
    acc: f32,
    k: u16,
}

impl<S: Source> Tap<S> {
    pub fn new(inner: S) -> Self {
        let ch = inner.channels().get();
        let ring = RING.clone();
        ring.rate.store(inner.sample_rate().get() as usize, Ordering::Relaxed);
        Tap { inner, ring, ch, acc: 0.0, k: 0 }
    }
}

impl<S: Source> Iterator for Tap<S> {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        let s = self.inner.next()?;
        self.acc += s;
        self.k += 1;
        if self.k >= self.ch {
            self.ring.push(self.acc / self.ch as f32);
            self.acc = 0.0;
            self.k = 0;
        }
        Some(s)
    }
}

impl<S: Source> Source for Tap<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

/// 原地基 2 FFT（这里只要 2048 点，自己写比拉一个 crate 省事）
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        let half = len / 2;
        let mut i = 0;
        while i < n {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..half {
                let (ur, ui) = (re[i + k], im[i + k]);
                let (xr, xi) = (re[i + k + half], im[i + k + half]);
                let vr = xr * cr - xi * ci;
                let vi = xr * ci + xi * cr;
                re[i + k] = ur + vr;
                im[i + k] = ui + vi;
                re[i + k + half] = ur - vr;
                im[i + k + half] = ui - vi;
                let ncr = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = ncr;
            }
            i += len;
        }
        len <<= 1;
    }
}

/// 每个频段对应的 bin 区间（对数切分，按 44.1k 算，别的采样率按比例缩放）
fn band_edges(rate: f32) -> Vec<(usize, usize)> {
    let mut v = Vec::with_capacity(BANDS);
    for i in 0..BANDS {
        let a = F_LO * (F_HI / F_LO).powf(i as f32 / BANDS as f32);
        let b = F_LO * (F_HI / F_LO).powf((i + 1) as f32 / BANDS as f32);
        let lo = ((a * N as f32 / rate).floor() as usize).max(1).min(N / 2 - 1);
        let hi = ((b * N as f32 / rate).ceil() as usize).max(lo + 1).min(N / 2);
        v.push((lo, hi));
    }
    v
}

/// 起一个 30fps 的分析线程。窗口藏起来/最小化时整段跳过（连 FFT 都不算）。
pub fn start(win: WebviewWindow) {
    std::thread::spawn(move || {
        let ring = RING.clone();
        let mut buf = vec![0f32; N];
        let mut re = vec![0f32; N];
        let mut im = vec![0f32; N];
        let mut last_w = 0usize;
        let mut quiet = true;
        let mut edges = band_edges(44100.0);
        let mut edges_rate = 44100f32;
        loop {
            // 没声/藏起来时按 400ms 慢跑（只做两次 is_visible 判断，不算 FFT），
            // 一有数据立刻回到 30fps —— 最小化不再按 30fps 空转。
            std::thread::sleep(if quiet { Duration::from_millis(400) } else { Duration::from_millis(33) });

            let visible =
                win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false);
            let w = ring.written();
            // 没声 / 暂停 / 窗口看不见：只回一次 on:false，然后把 rAF 交回去
            if !visible || w == last_w {
                if !quiet {
                    quiet = true;
                    let _ = win.emit("dm://msg", json!({ "type": "spectrum", "on": false }));
                }
                last_w = w;
                continue;
            }
            last_w = w;
            quiet = false;

            let rate = ring.rate.load(Ordering::Relaxed) as f32;
            if (rate - edges_rate).abs() > 0.5 {
                edges_rate = rate;
                edges = band_edges(rate);
            }

            ring.take(&mut buf);
            // 汉宁窗：不做窗的话谱线会拖着 -13dB 的旁瓣，低频糊成一片
            for i in 0..N {
                let wnd = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos();
                re[i] = buf[i] * wnd;
                im[i] = 0.0;
            }
            fft(&mut re, &mut im);

            let mut bands = Vec::with_capacity(BANDS);
            for (i, &(lo, hi)) in edges.iter().enumerate() {
                let mut p = 0f32;
                for k in lo..hi {
                    p += re[k] * re[k] + im[k] * im[k];
                }
                let p = p / (hi - lo) as f32;
                // 幅度归一：汉宁窗相干增益 N/4，这样满刻度正弦约等于 0dB
                let mag = p.sqrt() / (N as f32 * 0.25);
                let mut db = 20.0 * (mag + 1e-9).log10();
                // 高频倾斜：粉红噪声下不补这一下，右半边柱子永远是趴着的
                db += 9.0 * (i as f32 / BANDS as f32);
                let v = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
                bands.push((v * 1000.0).round() / 1000.0);
            }
            let _ = win.emit(
                "dm://msg",
                json!({ "type": "spectrum", "on": true, "bands": bands }),
            );
        }
    });
}
