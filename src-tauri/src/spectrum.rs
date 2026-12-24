//! 播放页频谱。
//!
//! 原 C# 版是 NAudio 采 32 段线性频点推给前端，段数不够、低频挤成一团，
//! 前端还得插值到 48/64 根柱子，越插越糊。这里改成：
//! 解码后的 PCM 按源写进各自的无锁环形缓冲，音频提交点整体发布当前 Feed →
//! 2048 点汉宁窗 + 实数 FFT → 幅度谱按
//! **对数频段** 合成 64 段（40Hz–16kHz）→ dB 归一 → 30fps 推给前端。
//!
//! 前端只负责画，段数自适应；窗口不可见就整段停掉，不做无用功。

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

use rodio::source::SeekError;
use rodio::{ChannelCount, Sample, SampleRate, Source};
use serde::Serialize;
use tauri::{Emitter, WebviewWindow};

const N: usize = 2048;
const BANDS: usize = 64;
const CAP: usize = 8192;
const F_LO: f32 = 40.0;
const F_HI: f32 = 16000.0;
/// 频谱底噪与满刻度（dB）：低于 FLOOR 的当静音，0dB 当满格
const DB_FLOOR: f32 = -72.0;
/// 读端复制期间写端推进达到 CAP − N 即作废本帧并重试；最多重试 3 次（含首次共 4 次）
const MAX_SNAPSHOT_RETRIES: usize = 3;

#[derive(Clone, Serialize)]
struct SpectrumMsg<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    on: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    bands: Option<&'a [f32]>,
}

/// 每个音源独立的一条采集环；音频线程只写自己的 Feed，提交点再整体发布给分析线程。
struct Feed {
    id: u64,
    rate: u32,
    data: Box<[AtomicU32]>,
    write: AtomicUsize,
}

impl Feed {
    fn new(rate: u32) -> Self {
        Feed {
            id: NEXT_FEED_ID.fetch_add(1, Ordering::Relaxed),
            rate,
            data: (0..CAP).map(|_| AtomicU32::new(0)).collect(),
            write: AtomicUsize::new(0),
        }
    }

    /// 单一生产者：先写样本，再 Release 发布写索引
    fn push_at(&self, pos: &mut usize, v: f32) {
        let i = *pos & (CAP - 1);
        self.data[i].store(v.to_bits(), Ordering::Relaxed);
        *pos = (*pos).wrapping_add(1);
        self.write.store(*pos, Ordering::Release);
    }

    fn written(&self) -> usize {
        self.write.load(Ordering::Acquire)
    }

    fn snapshot_still_valid(w1: usize, w2: usize) -> bool {
        w2.wrapping_sub(w1) < CAP - N
    }

    /// 复制最近 N 个采样后复查写索引；复制期间写入达到 CAP − N 时本帧作废
    fn snapshot_once_with<F: FnMut()>(&self, out: &mut [f32; N], hook: &mut F) -> bool {
        let w1 = self.write.load(Ordering::Acquire);
        let start = w1.wrapping_sub(N);
        for (k, o) in out.iter_mut().enumerate() {
            let g = start.wrapping_add(k);
            *o = f32::from_bits(self.data[g & (CAP - 1)].load(Ordering::Relaxed));
        }
        hook();
        let w2 = self.write.load(Ordering::Acquire);
        Self::snapshot_still_valid(w1, w2)
    }

    fn read_snapshot_with<F: FnMut()>(&self, out: &mut [f32; N], mut hook: F) -> bool {
        for _ in 0..=MAX_SNAPSHOT_RETRIES {
            if self.snapshot_once_with(out, &mut hook) {
                return true;
            }
        }
        false
    }

    fn read_snapshot(&self, out: &mut [f32; N]) -> bool {
        self.read_snapshot_with(out, || {})
    }
}

/// 当前已提交音源的快照槽：分析线程一帧只取一次 Arc，采样率与代号随同一份 Feed 绑定。
#[derive(Default)]
struct FeedSlot {
    active: RwLock<Option<Arc<Feed>>>,
}

impl FeedSlot {
    fn publish(&self, feed: &Arc<Feed>) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(feed));
    }

    fn current(&self) -> Option<Arc<Feed>> {
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

static NEXT_FEED_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE: LazyLock<FeedSlot> = LazyLock::new(FeedSlot::default);

/// 解码器外面套的这一层：原样出声，顺手把多声道均值写进本音源专属环形缓冲
pub struct Tap<S> {
    inner: S,
    feed: Arc<Feed>,
    pos: usize,
    ch: u16,
    acc: f32,
    k: u16,
}

impl<S: Source> Tap<S> {
    pub fn new(inner: S) -> Self {
        let rate = inner.sample_rate().get();
        let ch = inner.channels().get();
        Tap {
            inner,
            feed: Arc::new(Feed::new(rate)),
            pos: 0,
            ch,
            acc: 0.0,
            k: 0,
        }
    }

    /// 仅在提交点调用：旧源已 stop、新源尚未 append
    pub(crate) fn publish(&self) {
        ACTIVE.publish(&self.feed);
    }

    #[cfg(test)]
    pub(crate) fn feed_id(&self) -> u64 {
        self.feed.id
    }

    #[cfg(test)]
    pub(crate) fn snapshot_bands(&self) -> Option<[f32; BANDS]> {
        let mut buf = [0f32; N];
        if !self.feed.read_snapshot(&mut buf) {
            return None;
        }
        let window = hann_window();
        let edges = band_edges(self.feed.rate as f32);
        let mut re = [0f32; N];
        let mut im = [0f32; N];
        Some(compute_bands(&buf, &window, &edges, &mut re, &mut im))
    }
}

impl<S: Source> Iterator for Tap<S> {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        let s = self.inner.next()?;
        self.acc += s;
        self.k += 1;
        if self.k >= self.ch {
            self.feed.push_at(&mut self.pos, self.acc / self.ch as f32);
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
fn band_edges(rate: f32) -> [(usize, usize); BANDS] {
    let mut edges = [(0usize, 0usize); BANDS];
    for (i, edge) in edges.iter_mut().enumerate() {
        let a = F_LO * (F_HI / F_LO).powf(i as f32 / BANDS as f32);
        let b = F_LO * (F_HI / F_LO).powf((i + 1) as f32 / BANDS as f32);
        let lo = ((a * N as f32 / rate).floor() as usize)
            .max(1)
            .min(N / 2 - 1);
        let hi = ((b * N as f32 / rate).ceil() as usize)
            .max(lo + 1)
            .min(N / 2);
        *edge = (lo, hi);
    }
    edges
}

/// 汉宁窗只算一次，分析线程每帧复用
fn hann_window() -> [f32; N] {
    std::array::from_fn(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos())
}

/// 单帧分析：加窗、FFT、按固定 64 段合成；全程栈上数组，不分配堆内存
fn compute_bands(
    buf: &[f32; N],
    window: &[f32; N],
    edges: &[(usize, usize); BANDS],
    re: &mut [f32; N],
    im: &mut [f32; N],
) -> [f32; BANDS] {
    for i in 0..N {
        re[i] = buf[i] * window[i];
        im[i] = 0.0;
    }
    fft(re, im);

    let mut bands = [0f32; BANDS];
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
        bands[i] = (v * 1000.0).round() / 1000.0;
    }
    bands
}

/// 起一个 30fps 的分析线程。窗口藏起来/最小化时整段跳过（连 FFT 都不算）。
pub fn start(win: WebviewWindow) {
    std::thread::spawn(move || {
        let mut buf = [0f32; N];
        let mut re = [0f32; N];
        let mut im = [0f32; N];
        let window = hann_window();
        let mut last_w = 0usize;
        let mut active_id = 0u64;
        let mut last_bands: Option<[f32; BANDS]> = None;
        let mut quiet = true;
        let mut hidden = false;
        let mut edges = band_edges(44100.0);
        let mut edges_rate = 44100f32;
        loop {
            // 隐藏/最小化按 400ms 慢跑；可见但暂停（quiet）时降到 100ms 轮询，不空烧 30fps；
            // 恢复播放最多等 100ms，而不是把整段分析线程一直叫醒 30 次/秒。
            std::thread::sleep(if hidden {
                Duration::from_millis(400)
            } else if quiet {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(33)
            });

            let visible = win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false);
            if !visible {
                hidden = true;
                if !quiet {
                    quiet = true;
                    let _ = win.emit(
                        "dm://msg",
                        SpectrumMsg {
                            kind: "spectrum",
                            on: false,
                            bands: None,
                        },
                    );
                }
                continue;
            }
            hidden = false;

            let Some(feed) = ACTIVE.current() else {
                if !quiet {
                    quiet = true;
                    let _ = win.emit(
                        "dm://msg",
                        SpectrumMsg {
                            kind: "spectrum",
                            on: false,
                            bands: None,
                        },
                    );
                }
                continue;
            };
            // 换源即换代号：上一首的尾音、上一帧兜底数据都不得带进新源
            if feed.id != active_id {
                active_id = feed.id;
                last_w = 0;
                last_bands = None;
            }
            let w = feed.written();
            // 没声 / 暂停 / 窗口看不见：只回一次 on:false，然后把 rAF 交回去
            if w == last_w {
                if !quiet {
                    quiet = true;
                    let _ = win.emit(
                        "dm://msg",
                        SpectrumMsg {
                            kind: "spectrum",
                            on: false,
                            bands: None,
                        },
                    );
                }
                continue;
            }
            quiet = false;

            let rate = feed.rate as f32;
            if (rate - edges_rate).abs() > 0.5 {
                edges_rate = rate;
                edges = band_edges(rate);
            }

            let bands = if feed.read_snapshot(&mut buf) {
                let bands = compute_bands(&buf, &window, &edges, &mut re, &mut im);
                last_w = w;
                last_bands = Some(bands);
                bands
            } else if let Some(prev) = last_bands {
                // 读写追尾导致本帧作废且重试耗尽：沿用上一帧，不推残缺快照
                prev
            } else {
                continue;
            };
            let _ = win.emit(
                "dm://msg",
                SpectrumMsg {
                    kind: "spectrum",
                    on: true,
                    bands: Some(bands.as_slice()),
                },
            );
        }
    });
}

#[cfg(test)]
pub(crate) fn active_feed_id() -> Option<u64> {
    ACTIVE.current().map(|feed| feed.id)
}

#[cfg(test)]
pub(crate) fn band_for_freq(rate: f32, freq: f32) -> Option<usize> {
    let edges = band_edges(rate);
    let bin = (freq * N as f32 / rate).round() as usize;
    edges.iter().position(|&(lo, hi)| bin >= lo && bin < hi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    struct MemSource {
        data: Vec<f32>,
        pos: usize,
        channels: ChannelCount,
        rate: SampleRate,
    }

    impl MemSource {
        fn new(data: Vec<f32>, ch: u16, rate: u32) -> Self {
            MemSource {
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

    thread_local! {
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }

    struct CountingAlloc;

    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            ALLOCS.with(|c| c.set(c.get() + 1));
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            ALLOCS.with(|c| c.set(c.get() + 1));
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            ALLOCS.with(|c| c.set(c.get() + 1));
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    fn legacy_band_edges(rate: f32) -> Vec<(usize, usize)> {
        let mut v = Vec::with_capacity(BANDS);
        for i in 0..BANDS {
            let a = F_LO * (F_HI / F_LO).powf(i as f32 / BANDS as f32);
            let b = F_LO * (F_HI / F_LO).powf((i + 1) as f32 / BANDS as f32);
            let lo = ((a * N as f32 / rate).floor() as usize)
                .max(1)
                .min(N / 2 - 1);
            let hi = ((b * N as f32 / rate).ceil() as usize)
                .max(lo + 1)
                .min(N / 2);
            v.push((lo, hi));
        }
        v
    }

    #[test]
    fn band_edges_stay_on_64_band_layout() {
        for rate in [44100.0f32, 48000.0] {
            let edges = band_edges(rate);
            assert_eq!(edges.as_slice(), legacy_band_edges(rate).as_slice());
            assert!(edges
                .iter()
                .all(|&(lo, hi)| lo >= 1 && lo < hi && hi <= N / 2));
            assert!(edges.windows(2).all(|w| w[0].0 <= w[1].0));
        }
    }

    #[test]
    fn hann_window_is_precomputed_and_symmetric() {
        let w = hann_window();
        assert_eq!(w.len(), N);
        assert!(w[0].abs() < 1e-6);
        assert!((w[N / 2] - 1.0).abs() < 1e-6);
        for i in 1..N {
            assert!((w[i] - w[N - i]).abs() < 1e-6, "i={i}");
        }
    }

    #[test]
    fn compute_bands_frame_does_not_allocate() {
        let (allocs, bands) = std::thread::spawn(|| {
            let window = hann_window();
            let edges = band_edges(48000.0);
            let mut buf = [0f32; N];
            for (i, sample) in buf.iter_mut().enumerate() {
                let t = i as f32 / 48000.0;
                *sample = (2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 0.5;
            }
            let mut re = [0f32; N];
            let mut im = [0f32; N];
            ALLOCS.with(|c| c.set(0));
            let bands = compute_bands(&buf, &window, &edges, &mut re, &mut im);
            let allocs = ALLOCS.with(|c| c.get());
            (allocs, bands)
        })
        .join()
        .unwrap();
        assert_eq!(allocs, 0);
        assert!(bands.iter().any(|&v| v > 0.0));
    }

    #[test]
    fn spectrum_message_keeps_wire_protocol() {
        let bands = [0.125f32; BANDS];
        let on = serde_json::to_value(SpectrumMsg {
            kind: "spectrum",
            on: true,
            bands: Some(bands.as_slice()),
        })
        .unwrap();
        let obj = on.as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert_eq!(obj.get("type").and_then(|v| v.as_str()), Some("spectrum"));
        assert_eq!(obj.get("on").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            obj.get("bands").and_then(|v| v.as_array()).map(|v| v.len()),
            Some(BANDS)
        );
        let off = serde_json::to_string(&SpectrumMsg {
            kind: "spectrum",
            on: false,
            bands: None,
        })
        .unwrap();
        assert_eq!(off, r#"{"type":"spectrum","on":false}"#);
    }

    #[test]
    fn snapshot_rechecks_write_index_with_cap_n_margin_and_retry_limit() {
        let feed = Feed::new(48_000);
        let mut pos = 0usize;
        for i in 0..CAP as u32 {
            feed.push_at(&mut pos, i as f32);
        }
        let mut out = [0f32; N];
        let mut ok_pos = pos;
        let mut calls = 0usize;
        let ok = feed.read_snapshot_with(&mut out, || {
            calls += 1;
            for _ in 0..(CAP - N - 1) {
                feed.push_at(&mut ok_pos, 0.0);
            }
        });
        assert!(ok);
        assert_eq!(calls, 1);
        assert_eq!(out[0], (CAP - N) as f32);
        assert_eq!(out[N - 1], (CAP - 1) as f32);

        let feed = Feed::new(48_000);
        let mut pos = 0usize;
        for i in 0..CAP as u32 {
            feed.push_at(&mut pos, i as f32);
        }
        let mut out = [0f32; N];
        let mut hook_pos = pos;
        let mut attempts = 0usize;
        let ok = feed.read_snapshot_with(&mut out, || {
            attempts += 1;
            for _ in 0..(CAP - N) {
                feed.push_at(&mut hook_pos, 9999.0);
            }
        });
        assert!(!ok);
        assert_eq!(attempts, MAX_SNAPSHOT_RETRIES + 1);
    }

    #[test]
    fn concurrent_read_write_never_yields_torn_snapshot() {
        let feed = Arc::new(Feed::new(48_000));
        let stop = Arc::new(AtomicBool::new(false));
        let writer_feed = Arc::clone(&feed);
        let writer_stop = Arc::clone(&stop);
        let writer = thread::spawn(move || {
            let mut pos = 0usize;
            let mut val = 0u32;
            while !writer_stop.load(Ordering::Relaxed) {
                for _ in 0..32 {
                    if writer_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    writer_feed.push_at(&mut pos, (val % 1_000_000) as f32);
                    val = val.wrapping_add(1);
                }
                thread::yield_now();
            }
        });
        let mut out = [0f32; N];
        let mut ok = 0usize;
        for _ in 0..1_500 {
            if feed.read_snapshot(&mut out) {
                ok += 1;
                if out[N - 1] >= (N - 1) as f32 {
                    for k in 1..N {
                        let d = out[k] - out[k - 1];
                        assert!(
                            d == 1.0 || d == -999_999.0,
                            "窗口被写端追尾却未作废：k={k}, {} -> {}",
                            out[k - 1],
                            out[k]
                        );
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        assert!(ok > 0);
    }

    #[test]
    fn feed_slot_rapid_switch_keeps_only_latest_source() {
        let slot = FeedSlot::default();
        let old = Arc::new(Feed::new(44_100));
        let mut old_pos = 0usize;
        for i in 0..CAP as u32 {
            old.push_at(&mut old_pos, i as f32);
        }
        slot.publish(&old);
        let mut kept = vec![Arc::clone(&old)];
        let mut latest = old.id;
        for n in 0..24u32 {
            let rate = if n % 2 == 0 { 48_000 } else { 44_100 };
            let feed = Arc::new(Feed::new(rate));
            let base = 100_000.0 + n as f32 * 10_000.0;
            let mut pos = 0usize;
            for i in 0..CAP as u32 {
                feed.push_at(&mut pos, base + i as f32);
            }
            let id = feed.id;
            slot.publish(&feed);
            kept.push(feed);
            assert_ne!(id, latest);
            latest = id;
            // 旧源继续往自己的环里写满一圈：不得污染当前快照
            for i in 0..(CAP + 17) as u32 {
                old.push_at(&mut old_pos, -1.0 - i as f32);
            }
            let cur = slot.current().unwrap();
            assert_eq!(cur.id, latest);
            assert_eq!(cur.rate, rate);
            let mut out = [0f32; N];
            assert!(cur.read_snapshot(&mut out));
            assert!(out.iter().all(|&v| (base..base + CAP as f32).contains(&v)));
        }
        assert_eq!(slot.current().unwrap().id, latest);
    }

    #[test]
    fn tap_uses_per_source_feed_for_mono_and_six_channels() {
        let mut ids = Vec::new();
        for ch in [1u16, 6] {
            let frames = N + 37;
            let data: Vec<f32> = (0..frames)
                .flat_map(|f| (0..ch as usize).map(move |c| f as f32 * 0.01 + c as f32 * 0.001))
                .collect();
            let mut tap = Tap::new(MemSource::new(data.clone(), ch, 48_000));
            ids.push(tap.feed_id());
            assert_eq!(tap.channels().get(), ch);
            assert_eq!(tap.sample_rate().get(), 48_000);
            let mut out = Vec::with_capacity(data.len());
            while let Some(s) = tap.next() {
                out.push(s);
            }
            assert_eq!(out, data);
            assert_eq!(tap.feed.rate, 48_000);
            assert_eq!(tap.feed.written(), frames);
            let mut snap = [0f32; N];
            assert!(tap.feed.read_snapshot(&mut snap));
            let mean = (ch as f32 - 1.0) * 0.001 / 2.0;
            for (k, &v) in snap.iter().enumerate() {
                let f = (frames - N + k) as f32;
                let want = f * 0.01 + mean;
                assert!((v - want).abs() < 1e-5, "ch={ch} k={k}: {v} != {want}");
            }
        }
        assert_ne!(ids[0], ids[1]);
    }
}
