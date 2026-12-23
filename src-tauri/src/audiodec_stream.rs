//! audiodec 正式播放流：后台解码线程 + 有界 SPSC 环形缓冲 + rodio Source 适配器。
//!
//! `AudiodecSource` 是 `!Send + !Sync`，而 rodio 的 Mixer 在输出线程上消费 `Source`，
//! 所以句柄只在线程内部创建、读取、Seek、关闭和销毁。跨线程只传 f32 PCM 与原子状态：
//! 解码线程写 `rtrb::Producer`，Mixer 线程的 `PcmStream` 读 `rtrb::Consumer`。
//! 实时消费端不做文件 I/O、不拿 Mutex、不等解码完成；缓冲暂时为空时输出静音并记欠载，
//! 只有 `read_f32() == Ok(0)` 且缓冲消费完才返回 `None`（真实 EOF）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rodio::source::SeekError;
use rodio::{ChannelCount, SampleRate, Source};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audiodec::{AudiodecSource, Error, ErrorCode};

/// 缓冲目标源时长：1.2 s，2.0× 时满环约 600 ms 墙钟、预填一半约 300 ms。
const RING_SOURCE_MS: u64 = 1_200;
const READ_FRAMES: usize = 2048;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

/// 按源采样率 × 声道 × 1.2 s 计算解码环元素数（完整帧对齐）。
fn ring_capacity_elements(sample_rate: u32, channels: u8) -> usize {
    let frames = (u64::from(sample_rate) * RING_SOURCE_MS).div_ceil(1000);
    frames as usize * usize::from(channels)
}

const STATE_RUNNING: u8 = 0;
const STATE_EOF: u8 = 1;
const STATE_ERROR: u8 = 2;
const STATE_CANCELLED: u8 = 3;

/// 文件头/容器特征识别出的正式支持格式。最终仍以 audiodec 打开结果为准。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    Wav,
    Flac,
    Mp3,
    AacLcAdts,
}

/// 播放装载/解码错误。不支持格式与损坏文件分开，上层直接显示 `to_string()`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    Io(String),
    UnsupportedFormat(String),
    InvalidData(String),
    Decoder(String),
    Worker(String),
    Resampler(String),
}

impl std::fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "音频文件打开失败：{msg}"),
            Self::UnsupportedFormat(msg) => write!(f, "不支持的音频格式：{msg}"),
            Self::InvalidData(msg) => write!(f, "音频文件无效或损坏：{msg}"),
            Self::Decoder(msg) => write!(f, "解码失败：{msg}"),
            Self::Worker(msg) => write!(f, "解码线程异常：{msg}"),
            Self::Resampler(msg) => write!(f, "采样率转换失败：{msg}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// 打开并定位完成后的真实落点，供宿主更新进度基准与测试核对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenInfo {
    pub format: ContainerFormat,
    pub sample_rate: u32,
    pub channels: u8,
    pub total_frames: Option<u64>,
    /// `AudiodecSource::seek()` 返回的实际帧位置（未 Seek 时为 0）。
    pub start_frame: u64,
    /// 按实际采样率换算的起始毫秒（四舍五入到最近毫秒，用于 `base_ms`）。
    pub start_ms: u64,
}

/// 解码线程与消费端共享的状态；实时端只读原子量。
pub struct SourceStatus {
    state: AtomicU8,
    error: Mutex<Option<String>>,
    error_taken: AtomicBool,
    underruns: AtomicU64,
}

impl SourceStatus {
    fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_RUNNING),
            error: Mutex::new(None),
            error_taken: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        }
    }

    fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    fn set_eof(&self) {
        let _ = self.state.compare_exchange(
            STATE_RUNNING,
            STATE_EOF,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn set_cancelled(&self) {
        let _ = self.state.compare_exchange(
            STATE_RUNNING,
            STATE_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn set_error(&self, message: impl Into<String>) {
        if self.state() != STATE_RUNNING {
            return;
        }
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.into());
        let _ = self.state.compare_exchange(
            STATE_RUNNING,
            STATE_ERROR,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    pub fn is_eof(&self) -> bool {
        self.state() == STATE_EOF
    }

    pub fn is_error(&self) -> bool {
        self.state() == STATE_ERROR
    }

    pub fn is_cancelled(&self) -> bool {
        self.state() == STATE_CANCELLED
    }

    /// 累计欠载静音帧数（每输出一整帧 0.0 记 1），宿主据此换算静音时长并记录日志。
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// 只在第一次取到错误文本；宿主 tick 用它保证错误只上报一次。
    pub fn take_error(&self) -> Option<String> {
        if !self.is_error() {
            return None;
        }
        if self.error_taken.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| Some("未知解码错误".into()))
    }
}

/// 句柄在线程内解码、写环；句柄因任何原因离开作用域都不会直接碰 FFI 以外的线程约束。
struct ExitGuard {
    status: Arc<SourceStatus>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if self.status.state() == STATE_RUNNING {
            self.status.set_error("解码线程异常退出");
        }
    }
}

/// Mixer 线程持有的 PCM 消费端。它只含 `rtrb::Consumer` 与原子状态，因此是 Send。
pub struct PcmStream {
    consumer: Consumer<f32>,
    status: Arc<SourceStatus>,
    cancel: Arc<AtomicBool>,
    sample_rate: SampleRate,
    channels: ChannelCount,
    total_frames: Option<u64>,
    /// 欠载/当前真实帧已锁定整帧后，尚未吐完的采样数。
    silence_left: usize,
    frame_left: usize,
}

impl Iterator for PcmStream {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        // 实时端唯一的热路径：原子槽位 + 无锁 pop，不拿锁、不做 I/O。
        if self.silence_left > 0 {
            self.silence_left -= 1;
            return Some(0.0);
        }
        if self.frame_left > 0 {
            self.frame_left -= 1;
            return self.consumer.pop().ok();
        }
        // 先读状态再查余量：终态仍要吃完环里最后完整帧，不能提前 None 丢尾；
        // 同时只有凑满一整帧才允许开始消费，避免半帧被当成新帧开头导致声道永久错位。
        let state = self.status.state();
        let ch = self.channels.get() as usize;
        if self.consumer.slots() >= ch {
            self.frame_left = ch - 1;
            return self.consumer.pop().ok();
        }
        match state {
            STATE_EOF | STATE_ERROR | STATE_CANCELLED => None,
            _ => {
                // Underrun：还没确认终态，不能提前结束；输出整帧中性采样等解码线程补货。
                self.status.underruns.fetch_add(1, Ordering::Relaxed);
                self.silence_left = ch - 1;
                Some(0.0)
            }
        }
    }
}

impl Source for PcmStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_frames
            .map(|f| Duration::from_secs_f64(f as f64 / self.sample_rate.get() as f64))
    }

    fn try_seek(&mut self, _pos: Duration) -> Result<(), SeekError> {
        // 宿主 Seek 统一重建输出链并调用 AudiodecSource::seek()；这里不支持播放中就地跳转。
        Err(SeekError::NotSupported {
            underlying_source: std::any::type_name::<Self>(),
        })
    }
}

impl Drop for PcmStream {
    fn drop(&mut self) {
        // 只置原子标记；真正的 close/Drop(AudiodecSource) 由解码线程完成。
        self.cancel.store(true, Ordering::Release);
    }
}

/// 可等待收尾的后台解码线程句柄；句柄本身是 Send。
pub struct WorkerHandle {
    handle: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    pub fn join(mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 正式播放入口：打开、按需 Seek、预填缓冲，并交回 Send 的 PCM 流与状态。
pub struct OpenedStream {
    pub stream: PcmStream,
    pub status: Arc<SourceStatus>,
    pub info: OpenInfo,
    pub worker: WorkerHandle,
}

/// 解码线程打开源后回报的预填结果：元信息与同一代解码环的消费端。
struct ReadyStream {
    info: OpenInfo,
    consumer: Consumer<f32>,
}

pub fn open_stream(path: &str, start_ms: u64) -> Result<OpenedStream, PlaybackError> {
    let status = Arc::new(SourceStatus::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<ReadyStream, PlaybackError>>();

    let worker_path = path.to_owned();
    let worker_status = status.clone();
    let worker_cancel = cancel.clone();
    let handle = thread::Builder::new()
        .name("dm-audiodec".into())
        .spawn(move || {
            decoder_worker(
                worker_path,
                start_ms,
                worker_status,
                worker_cancel,
                ready_tx,
            );
        })
        .map_err(|e| PlaybackError::Worker(format!("无法创建解码线程：{e}")))?;

    match ready_rx.recv_timeout(OPEN_TIMEOUT) {
        Ok(Ok(ready)) => {
            let ReadyStream { info, consumer } = ready;
            let channels = ChannelCount::new(u16::from(info.channels))
                .ok_or_else(|| PlaybackError::InvalidData("声道数为 0".into()))?;
            let sample_rate = SampleRate::new(info.sample_rate)
                .ok_or_else(|| PlaybackError::InvalidData("采样率为 0".into()))?;
            Ok(OpenedStream {
                stream: PcmStream {
                    consumer,
                    status: status.clone(),
                    cancel,
                    sample_rate,
                    channels,
                    total_frames: info.total_frames,
                    silence_left: 0,
                    frame_left: 0,
                },
                status,
                info,
                worker: WorkerHandle {
                    handle: Some(handle),
                },
            })
        }
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.store(true, Ordering::Release);
            Err(PlaybackError::Worker("打开音频超时".into()))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = handle.join();
            Err(PlaybackError::Worker("解码线程在报告打开结果前退出".into()))
        }
    }
}

fn decoder_worker(
    path: String,
    start_ms: u64,
    status: Arc<SourceStatus>,
    cancel: Arc<AtomicBool>,
    ready_tx: mpsc::Sender<Result<ReadyStream, PlaybackError>>,
) {
    let guard = ExitGuard {
        status: status.clone(),
    };
    let mut ready_sent = false;

    let format = match detect_format(&path) {
        Ok(f) => f,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            status.set_cancelled();
            return;
        }
    };
    if cancel.load(Ordering::Acquire) {
        status.set_cancelled();
        return;
    }

    let mut source = match AudiodecSource::open(&path) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(open_error(&path, e)));
            status.set_cancelled();
            return;
        }
    };

    let sample_rate = source.sample_rate();
    let channels = source.channels();
    let total_frames = source.total_frames();
    let mut start_frame = 0u64;
    if start_ms > 0 {
        let target = ((start_ms as u128 * sample_rate as u128) / 1000) as u64;
        match source.seek(target) {
            Ok(actual) => start_frame = actual,
            Err(e) => {
                let _ = ready_tx.send(Err(api_error("定位失败", e)));
                status.set_cancelled();
                return;
            }
        }
    }
    let info = OpenInfo {
        format,
        sample_rate,
        channels,
        total_frames,
        start_frame,
        start_ms: frames_to_ms(start_frame, sample_rate),
    };

    let ch = usize::from(channels);
    let capacity = ring_capacity_elements(sample_rate, channels);
    let prefill = capacity / 2;
    let (mut producer, consumer) = RingBuffer::new(capacity);
    let mut pending_consumer = Some(consumer);
    let mut buf = vec![0f32; READ_FRAMES * ch];
    loop {
        if cancel.load(Ordering::Acquire) || producer.is_abandoned() {
            status.set_cancelled();
            return;
        }
        match source.read_f32(&mut buf) {
            Ok(0) => {
                status.set_eof();
                let _ = source.close();
                if !ready_sent {
                    let ready = ReadyStream {
                        info: info.clone(),
                        consumer: pending_consumer.take().unwrap(),
                    };
                    let _ = ready_tx.send(Ok(ready));
                }
                drop(guard);
                return;
            }
            Ok(n) => {
                if !push_samples(&mut producer, &buf[..n], &cancel, &status) {
                    if !ready_sent {
                        let _ = ready_tx.send(Err(PlaybackError::Worker("解码已取消".into())));
                    }
                    return;
                }
                if !ready_sent
                    && (producer.slots() <= capacity - prefill || producer.slots() < ch)
                {
                    let ready = ReadyStream {
                        info: info.clone(),
                        consumer: pending_consumer.take().unwrap(),
                    };
                    if ready_tx.send(Ok(ready)).is_err() {
                        status.set_cancelled();
                        return;
                    }
                    ready_sent = true;
                }
            }
            Err(e) => {
                let err = api_error("读取 PCM 失败", e);
                if !ready_sent {
                    let _ = ready_tx.send(Err(err));
                    status.set_cancelled();
                } else {
                    // 已解码进环的 PCM 仍可被消费；错误状态由 tick 单独上报并停止，不当 EOF。
                    status.set_error(err.to_string());
                }
                return;
            }
        }
    }
}

/// 把完整帧写入有界 SPSC 环；满时短暂让出，检查取消/消费者已丢弃。
fn push_samples(
    producer: &mut Producer<f32>,
    data: &[f32],
    cancel: &AtomicBool,
    status: &SourceStatus,
) -> bool {
    let mut i = 0usize;
    while i < data.len() {
        if cancel.load(Ordering::Acquire) || producer.is_abandoned() {
            status.set_cancelled();
            return false;
        }
        match producer.push(data[i]) {
            Ok(()) => i += 1,
            Err(_) => thread::sleep(Duration::from_millis(1)),
        }
    }
    true
}

fn frames_to_ms(frame: u64, sample_rate: u32) -> u64 {
    let sr = u128::from(sample_rate.max(1));
    ((u128::from(frame) * 1000 + sr / 2) / sr) as u64
}

fn open_error(path: &str, err: Error) -> PlaybackError {
    match err.code() {
        Some(ErrorCode::Unsupported) => PlaybackError::UnsupportedFormat(err.to_string()),
        Some(ErrorCode::InvalidData) => PlaybackError::InvalidData(err.to_string()),
        Some(ErrorCode::IoError) => PlaybackError::Io(format!("{path}：{err}")),
        _ => PlaybackError::Decoder(err.to_string()),
    }
}

fn api_error(action: &str, err: Error) -> PlaybackError {
    match err.code() {
        Some(ErrorCode::Unsupported) => PlaybackError::UnsupportedFormat(err.to_string()),
        Some(ErrorCode::InvalidData) => PlaybackError::InvalidData(err.to_string()),
        Some(ErrorCode::IoError) => PlaybackError::Io(err.to_string()),
        _ => PlaybackError::Decoder(format!("{action}：{err}")),
    }
}

/// 读文件头/容器特征；支持格式返回候选，不支持格式直接返回明确分类，其余按无效处理。
fn detect_format(path: &str) -> Result<ContainerFormat, PlaybackError> {
    let mut file = File::open(path).map_err(|e| PlaybackError::Io(format!("{path}：{e}")))?;
    let len = file
        .metadata()
        .map_err(|e| PlaybackError::Io(format!("{path}：{e}")))?
        .len();
    if len == 0 {
        return Err(PlaybackError::InvalidData("文件为空".into()));
    }

    let mut probe = read_prefix(&mut file, len.min(65_536) as usize)?;
    if probe.len() >= 10 && &probe[..3] == b"ID3" {
        if probe[6..10].iter().any(|b| b & 0x80 != 0) {
            return Err(PlaybackError::InvalidData("ID3v2 标签长度非法".into()));
        }
        let tag_size = ((usize::from(probe[6]) << 21)
            | (usize::from(probe[7]) << 14)
            | (usize::from(probe[8]) << 7)
            | usize::from(probe[9])) as u64;
        let footer = if probe[5] & 0x10 != 0 { 10 } else { 0 };
        let skip = 10u64 + tag_size + footer;
        if skip >= len {
            return Err(PlaybackError::InvalidData("只有标签，没有音频数据".into()));
        }
        file.seek(SeekFrom::Start(skip))
            .map_err(|e| PlaybackError::Io(e.to_string()))?;
        probe = read_prefix(&mut file, (len - skip).min(65_536) as usize)?;
    }
    classify_bytes(&probe)
}

fn read_prefix(file: &mut File, want: usize) -> Result<Vec<u8>, PlaybackError> {
    let mut buf = vec![0u8; want];
    let mut filled = 0usize;
    while filled < want {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) => return Err(PlaybackError::Io(e.to_string())),
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

fn classify_bytes(s: &[u8]) -> Result<ContainerFormat, PlaybackError> {
    if s.len() >= 4 && &s[..4] == b"fLaC" {
        return Ok(ContainerFormat::Flac);
    }
    if s.len() >= 12 && (&s[..4] == b"RIFF" || &s[..4] == b"RF64") && &s[8..12] == b"WAVE" {
        return Ok(ContainerFormat::Wav);
    }
    if s.len() >= 12 && &s[4..8] == b"ftyp" {
        return Err(PlaybackError::UnsupportedFormat(
            "MP4/M4A 容器（含其中的 AAC 等编码）；当前只支持 AAC-LC 裸 ADTS 流".into(),
        ));
    }
    if s.len() >= 4 && (&s[..4] == b"OggS" || &s[..4] == b"wvpk" || &s[..4] == b"TTA1") {
        return Err(PlaybackError::UnsupportedFormat(
            "OGG/Opus/WavPack/TrueAudio 容器".into(),
        ));
    }
    if s.len() >= 16
        && s[..16]
            == [
                0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62,
                0xCE, 0x6C,
            ]
    {
        return Err(PlaybackError::UnsupportedFormat("WMA/ASF 容器".into()));
    }
    if s.len() >= 4 && &s[..4] == b"MAC " {
        return Err(PlaybackError::UnsupportedFormat(
            "APE（Monkey's Audio）".into(),
        ));
    }
    if s.len() >= 12 && &s[..4] == b"FORM" && (&s[8..12] == b"AIFF" || &s[8..12] == b"AIFC") {
        return Err(PlaybackError::UnsupportedFormat("AIFF/AIFF-C".into()));
    }
    if s.len() >= 4 && &s[..4] == b"ADIF" {
        return Err(PlaybackError::UnsupportedFormat(
            "ADIF AAC；当前只支持 AAC-LC ADTS 流".into(),
        ));
    }
    if s.len() >= 4 && [0x1A, 0x45, 0xDF, 0xA3] == s[..4] {
        return Err(PlaybackError::UnsupportedFormat(
            "Matroska/WebM 容器".into(),
        ));
    }
    if s.len() >= 7 && s[0] == 0xFF && (s[1] & 0xF6) == 0xF0 {
        let profile = (s[2] >> 6) & 0x03;
        if profile != 1 {
            return Err(PlaybackError::UnsupportedFormat(format!(
                "ADTS profile={profile}；当前只支持 AAC-LC（profile=1）"
            )));
        }
        return Ok(ContainerFormat::AacLcAdts);
    }
    if s.len() >= 4 && s[0] == 0xFF && (s[1] & 0xE0) == 0xE0 {
        let version = (s[1] >> 3) & 0x03;
        let layer = (s[1] >> 1) & 0x03;
        let bitrate = (s[2] >> 4) & 0x0F;
        let rate = (s[2] >> 2) & 0x03;
        if version != 1 && layer != 0 && bitrate != 0 && bitrate != 15 && rate != 3 {
            return if layer == 1 {
                Ok(ContainerFormat::Mp3)
            } else {
                Err(PlaybackError::UnsupportedFormat(
                    "MPEG Audio Layer I/II；当前只支持 MP3（Layer III）".into(),
                ))
            };
        }
    }
    // ID3 后或裸流里可能带少量填充；前 64 KiB 扫首个合法 Layer III 帧头。
    let scan_len = s.len().min(65_536);
    for i in 0..scan_len.saturating_sub(3) {
        if s[i] != 0xFF || (s[i + 1] & 0xE0) != 0xE0 {
            continue;
        }
        let version = (s[i + 1] >> 3) & 0x03;
        let layer = (s[i + 1] >> 1) & 0x03;
        let bitrate = (s[i + 2] >> 4) & 0x0F;
        let rate = (s[i + 2] >> 2) & 0x03;
        if version == 1 || layer == 0 || bitrate == 0 || bitrate == 15 || rate == 3 {
            continue;
        }
        return if layer == 1 {
            Ok(ContainerFormat::Mp3)
        } else {
            Err(PlaybackError::UnsupportedFormat(
                "MPEG Audio Layer I/II；当前只支持 MP3（Layer III）".into(),
            ))
        };
    }
    Err(PlaybackError::InvalidData(
        "文件头不是受支持的 WAV/FLAC/MP3 Layer III/AAC-LC ADTS".into(),
    ))
}

/// 供文件头和错误分类测试使用；正式播放内部也会调用同一函数。
#[cfg(test)]
fn sniff_format(path: &str) -> Result<ContainerFormat, PlaybackError> {
    detect_format(path)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    pub struct TempDir {
        pub path: PathBuf,
    }

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "dm-audiodec-stream-{tag}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    pub fn write_bytes(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
    }

    pub fn normalized(pcm: &[i16]) -> Vec<f32> {
        pcm.iter().map(|&s| f32::from(s) / 32768.0).collect()
    }

    pub fn ramp_pcm(frames: usize, channels: usize) -> Vec<i16> {
        let mut pcm = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            for c in 0..channels {
                let h = i
                    .wrapping_mul(2_654_435_761usize)
                    .wrapping_add(c.wrapping_mul(97_531));
                let v = ((h >> 16) & 0x7FFF) as i32 - 16_384;
                pcm.push(v as i16);
            }
        }
        pcm
    }

    pub fn write_wav(path: &Path, sr: u32, channels: u16, pcm: &[i16]) -> Vec<f32> {
        assert_eq!(pcm.len() % usize::from(channels), 0);
        let data_len = (pcm.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + pcm.len() * 2);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sr.to_le_bytes());
        out.extend_from_slice(&(sr * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, out).unwrap();
        normalized(pcm)
    }

    fn flac_crc8(bytes: &[u8]) -> u8 {
        let mut crc = 0u8;
        for &b in bytes {
            crc ^= b;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 {
                    (crc << 1) ^ 0x07
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    fn flac_crc16(bytes: &[u8]) -> u16 {
        let mut crc = 0u16;
        for &b in bytes {
            crc ^= u16::from(b) << 8;
            for _ in 0..8 {
                crc = if crc & 0x8000 != 0 {
                    (crc << 1) ^ 0x8005
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    /// 手写最小合法 FLAC（44.1k/16-bit/2ch，VERBATIM 帧），frames 必须是 1000 的倍数。
    pub fn write_flac(path: &Path, frames: usize) -> Vec<f32> {
        const SR: u32 = 44_100;
        const BLOCK: usize = 1000;
        assert!(frames > 0 && frames % BLOCK == 0 && frames / BLOCK < 120);
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / SR as f64;
            let l = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.25 * 32767.0;
            let r = (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.10 * 32767.0;
            pcm.push(l.round() as i16);
            pcm.push(r.round() as i16);
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        out.extend_from_slice(&[0x80, 0, 0, 34]);
        out.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let packed = (u64::from(SR) << 44) | (1u64 << 41) | (15u64 << 36) | (frames as u64);
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0u8; 16]);
        for frame_idx in 0..(frames / BLOCK) {
            let mut hdr = vec![0xFF, 0xF8, 0x79, 0x18, frame_idx as u8, 0x03, 0xE7];
            hdr.push(flac_crc8(&hdr));
            let mut frame = hdr;
            let start = frame_idx * BLOCK;
            for ch in 0..2 {
                frame.push(0x02);
                for i in 0..BLOCK {
                    frame.extend_from_slice(&pcm[(start + i) * 2 + ch].to_be_bytes());
                }
            }
            let crc16 = flac_crc16(&frame);
            frame.extend_from_slice(&crc16.to_be_bytes());
            out.extend_from_slice(&frame);
        }
        fs::write(path, out).unwrap();
        normalized(&pcm)
    }

    pub fn mp3_bytes() -> &'static [u8] {
        include_bytes!("../tests/fixtures/audiodec/sample_44100_stereo.mp3")
    }

    pub fn aac_bytes() -> &'static [u8] {
        include_bytes!("../tests/fixtures/audiodec/sample_44100_stereo.aac")
    }

    /// 与 `sample_44100_stereo.aac` 同源：合法 AAC-LC 流中段被 0xFF 破坏，
    /// audiodec 先成功输出 65536 个 f32，再在读取阶段报 `AAC:read:invalid_data`。
    pub fn midstream_corrupt_aac_bytes() -> &'static [u8] {
        include_bytes!("../tests/fixtures/audiodec/sample_midstream_corrupt.aac")
    }

    /// 合法 ADTS 头 + 全零负载：audiodec 打开成功，但读取阶段报 invalid_data。
    pub fn write_bad_aac(path: &Path) {
        let mut frame = vec![0xFF, 0xF1, 0x50, 0x80, 0x03, 0x7F, 0xFC];
        frame.extend_from_slice(&[0u8; 20]);
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&frame);
        }
        fs::write(path, data).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::limiter::{OutputLimiter, CEILING, LOOKAHEAD_MS};
    use crate::resample::HighQualitySrc;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    fn pop_waiting(stream: &mut PcmStream) -> Option<f32> {
        loop {
            if let Ok(v) = stream.consumer.pop() {
                return Some(v);
            }
            match stream.status.state() {
                STATE_EOF | STATE_ERROR | STATE_CANCELLED => return None,
                _ => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn read_n(stream: &mut PcmStream, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| pop_waiting(stream).unwrap_or_else(|| panic!("第 {i} 个采样未等到")))
            .collect()
    }

    fn collect_rest(stream: &mut PcmStream) -> Vec<f32> {
        let mut out = Vec::new();
        while let Some(v) = pop_waiting(stream) {
            out.push(v);
        }
        out
    }

    /// 曲库回归专用适配器：阻塞等待解码器供样，避免把瞬时欠载的中性 0 混入峰值/限幅统计。
    struct BlockingPcm {
        stream: PcmStream,
        channels: rodio::ChannelCount,
        rate: rodio::SampleRate,
    }

    impl Iterator for BlockingPcm {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            pop_waiting(&mut self.stream)
        }
    }

    impl rodio::Source for BlockingPcm {
        fn current_span_len(&self) -> Option<usize> {
            None
        }
        fn channels(&self) -> rodio::ChannelCount {
            self.channels
        }
        fn sample_rate(&self) -> rodio::SampleRate {
            self.rate
        }
        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    fn frame_to_ms(frame: u64) -> u64 {
        (frame * 1000 + 22_050) / 44_100
    }

    #[test]
    fn wav_flac_mp3_aac_decode_through_formal_stream() {
        let dir = TempDir::new("formats");
        let wav = dir.path.join("tone.wav");
        let wav_pcm = ramp_pcm(4410, 2);
        let wav_expected = write_wav(&wav, 44_100, 2, &wav_pcm);
        let flac = dir.path.join("tone.flac");
        let flac_expected = write_flac(&flac, 2000);
        let mp3 = dir.path.join("tone.mp3");
        write_bytes(&mp3, mp3_bytes());
        let aac = dir.path.join("tone.aac");
        write_bytes(&aac, aac_bytes());

        for (path, format, exact) in [
            (&wav, ContainerFormat::Wav, Some(wav_expected.as_slice())),
            (&flac, ContainerFormat::Flac, Some(flac_expected.as_slice())),
            (&mp3, ContainerFormat::Mp3, None),
            (&aac, ContainerFormat::AacLcAdts, None),
        ] {
            let mut opened = open_stream(path.to_str().unwrap(), 0).unwrap();
            assert_eq!(opened.info.format, format, "{}", path.display());
            assert_eq!(opened.info.sample_rate, 44_100);
            assert_eq!(opened.info.channels, 2);
            assert_eq!(opened.info.start_frame, 0);
            assert_eq!(opened.info.start_ms, 0);
            if let Some(expected_frames) = opened.info.total_frames {
                let total = opened.stream.total_duration().unwrap_or_default();
                assert!(total.as_millis() > 0, "total_frames={expected_frames}");
            } else if format == ContainerFormat::Mp3 || format == ContainerFormat::AacLcAdts {
                assert!(opened.stream.total_duration().is_none());
            }
            let data = collect_rest(&mut opened.stream);
            assert!(!data.is_empty(), "{}", path.display());
            assert!(data.iter().all(|s| s.is_finite() && s.abs() <= 1.5));
            assert!(
                data.iter().any(|s| s.abs() > 1e-4),
                "解出来的 PCM 不应全零：{}",
                path.display()
            );
            if let Some(expected) = exact {
                assert_eq!(data, expected, "{}", path.display());
            }
            assert_eq!(opened.status.underruns(), 0);
            assert!(opened.status.is_eof());
            assert!(opened.status.take_error().is_none());
            opened.worker.join();
            assert!(opened.status.is_eof());
        }
    }

    #[test]
    fn format_sniff_and_errors_are_explicit() {
        let dir = TempDir::new("classify");
        let wav = dir.path.join("a.wav");
        write_wav(&wav, 44_100, 2, &ramp_pcm(100, 2));
        let flac = dir.path.join("a.flac");
        write_flac(&flac, 1000);
        let mp3 = dir.path.join("a.mp3");
        write_bytes(&mp3, mp3_bytes());
        let aac = dir.path.join("a.aac");
        write_bytes(&aac, aac_bytes());
        assert_eq!(
            sniff_format(wav.to_str().unwrap()).unwrap(),
            ContainerFormat::Wav
        );
        assert_eq!(
            sniff_format(flac.to_str().unwrap()).unwrap(),
            ContainerFormat::Flac
        );
        assert_eq!(
            sniff_format(mp3.to_str().unwrap()).unwrap(),
            ContainerFormat::Mp3
        );
        assert_eq!(
            sniff_format(aac.to_str().unwrap()).unwrap(),
            ContainerFormat::AacLcAdts
        );

        // 只在扩展名上伪装，必须被文件头/容器特征拒绝。
        let disguised_mp4 = dir.path.join("renamed.mp3");
        write_bytes(
            &disguised_mp4,
            b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00M4A ",
        );
        let disguised_ogg = dir.path.join("renamed.flac");
        write_bytes(
            &disguised_ogg,
            b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00",
        );
        let adif = dir.path.join("adif.aac");
        write_bytes(&adif, b"ADIF\x00\x00\x00\x00");
        let adts_main = dir.path.join("main.aac");
        write_bytes(&adts_main, &[0xFF, 0xF1, 0x00, 0x80, 0, 0, 0]);
        let layer2 = dir.path.join("layer2.mp3");
        write_bytes(&layer2, &[0xFF, 0xFD, 0x90, 0x00, 0, 0, 0, 0]);
        for (path, needle) in [
            (&disguised_mp4, "MP4/M4A"),
            (&disguised_ogg, "OGG"),
            (&adif, "ADIF"),
            (&adts_main, "AAC-LC"),
            (&layer2, "Layer"),
        ] {
            let err = open_stream(path.to_str().unwrap(), 0).err().unwrap();
            assert!(
                matches!(err, PlaybackError::UnsupportedFormat(_)),
                "{} -> {err:?}",
                path.display()
            );
            assert!(err.to_string().starts_with("不支持的音频格式："), "{err}");
            assert!(err.to_string().contains(needle), "{err}");
        }

        let random = dir.path.join("random.dat");
        write_bytes(&random, &[0x5Au8; 1024]);
        let err = open_stream(random.to_str().unwrap(), 0).err().unwrap();
        assert!(matches!(err, PlaybackError::InvalidData(_)), "{err:?}");
        assert!(!err.to_string().contains("不支持的音频格式"), "{err}");

        let empty = dir.path.join("empty.wav");
        write_bytes(&empty, &[]);
        let err = open_stream(empty.to_str().unwrap(), 0).err().unwrap();
        assert!(matches!(err, PlaybackError::InvalidData(_)), "{err:?}");
        assert!(err.to_string().contains("为空"), "{err}");

        let missing = dir.path.join("missing.wav");
        let err = open_stream(missing.to_str().unwrap(), 0).err().unwrap();
        assert!(matches!(err, PlaybackError::Io(_)), "{err:?}");
        assert!(err.to_string().contains("打开失败"), "{err}");

        // 有合法 WAV 魔数但容器内容坏：由 audiodec 打开阶段明确报错，不能归成“不支持格式”。
        let bad_wav = dir.path.join("bad.wav");
        write_bytes(&bad_wav, b"RIFF\x24\x00\x00\x00WAVEjunkjunkjunkjunk");
        let err = open_stream(bad_wav.to_str().unwrap(), 0).err().unwrap();
        assert!(
            matches!(
                err,
                PlaybackError::InvalidData(_) | PlaybackError::Decoder(_) | PlaybackError::Io(_)
            ),
            "{err:?}"
        );
        assert!(!err.to_string().contains("不支持的音频格式"), "{err}");

        // 扩展名不参与放行：AAC-LC ADTS 内容换成 .bin 仍可打开。
        let raw_adts = dir.path.join("raw.bin");
        write_bytes(&raw_adts, aac_bytes());
        let opened = open_stream(raw_adts.to_str().unwrap(), 0).unwrap();
        assert_eq!(opened.info.format, ContainerFormat::AacLcAdts);
        drop(opened.stream);
        opened.worker.join();
    }

    #[test]
    fn bad_aac_read_error_is_real_and_not_silent() {
        let dir = TempDir::new("bad-aac");
        let path = dir.path.join("bad.aac");
        write_bad_aac(&path);
        let err = open_stream(path.to_str().unwrap(), 0).err().unwrap();
        assert!(
            matches!(
                err,
                PlaybackError::InvalidData(_) | PlaybackError::Decoder(_)
            ),
            "{err:?}"
        );
        assert!(
            err.to_string().contains("读取 PCM 失败") || err.to_string().contains("无效或损坏"),
            "{err}"
        );
    }

    #[test]
    fn midstream_decode_error_is_reported_after_buffered_pcm_drains() {
        let dir = TempDir::new("midstream");
        let path = dir.path.join("midstream_corrupt.aac");
        write_bytes(&path, midstream_corrupt_aac_bytes());
        let mut opened = open_stream(path.to_str().unwrap(), 0).unwrap();
        assert_eq!(opened.info.format, ContainerFormat::AacLcAdts);
        let data = collect_rest(&mut opened.stream);
        // 前 65536 个元素是 audiodec 真解出来的；中途错误不能被伪装成 EOF，也不能补静音凑数。
        assert_eq!(data.len(), 65_536);
        assert!(data.iter().all(|s| s.is_finite()));
        assert_eq!(opened.status.underruns(), 0);
        assert!(opened.status.is_error());
        assert!(!opened.status.is_eof());
        let err = opened.status.take_error().unwrap();
        assert!(
            err.contains("读取 PCM 失败") || err.contains("无效或损坏"),
            "{err}"
        );
        assert_eq!(opened.status.take_error(), None);
        // 错误态下消费者不再无限输出中性 0.0，而是明确结束消费（宿主据状态报错并停止）。
        assert_eq!(opened.stream.next(), None);
        opened.worker.join();
        assert!(opened.status.is_error());
    }

    #[test]
    fn ring_capacity_scales_with_source_rate_channels_and_duration() {
        for &(sr, ch) in &[
            (44_100u32, 2u8),
            (48_000, 2),
            (192_000, 2),
            (192_000, 6),
        ] {
            let cap = ring_capacity_elements(sr, ch);
            let frames = cap / usize::from(ch);
            let source_ms = frames as f64 / sr as f64 * 1000.0;
            assert!((source_ms - 1_200.0).abs() < 1.0, "sr={sr} ch={ch} {source_ms}ms");
            let wall_full_ms = source_ms / 2.0;
            let wall_prefill_ms = wall_full_ms / 2.0;
            assert!(wall_full_ms >= 500.0, "2.0× 满环墙钟不足 500ms：{wall_full_ms}");
            assert!((wall_prefill_ms - 300.0).abs() < 1.0, "预填应约半环：{wall_prefill_ms}");
        }
        assert_eq!(ring_capacity_elements(192_000, 2), 460_800);
        assert_eq!(ring_capacity_elements(192_000, 6), 1_382_400);
        eprintln!(
            "ring capacity 192k/2ch={} elems ({} bytes, 2x wall {} ms, prefill {} ms); 192k/6ch={} elems ({} bytes)",
            ring_capacity_elements(192_000, 2),
            ring_capacity_elements(192_000, 2) * 4,
            RING_SOURCE_MS / 2,
            RING_SOURCE_MS / 4,
            ring_capacity_elements(192_000, 6),
            ring_capacity_elements(192_000, 6) * 4,
        );
    }

    #[test]
    fn open_stream_allocates_ring_by_source_format_for_two_and_six_channels() {
        let dir = TempDir::new("ring-size");
        for &(sr, ch) in &[(192_000u32, 2u16), (192_000, 6)] {
            let path = dir.path.join(format!("ring-{ch}ch.wav"));
            let frames = sr as usize * 3 / 2; // 1.5 s，足以填满 1.2 s 解码环
            write_wav(&path, sr, ch, &ramp_pcm(frames, usize::from(ch)));
            let mut opened = open_stream(path.to_str().unwrap(), 0).unwrap();
            let cap = ring_capacity_elements(sr, ch as u8);
            assert_eq!(cap % usize::from(ch), 0);
            assert!(
                opened.stream.consumer.slots() >= cap / 2,
                "打开放行时至少预填半环：{} / {cap}",
                opened.stream.consumer.slots()
            );
            let deadline = Instant::now() + Duration::from_secs(3);
            while opened.stream.consumer.slots() < cap && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(
                opened.stream.consumer.slots(),
                cap,
                "sr={sr} ch={ch} 解码环容量应为源采样率×声道×1.2s"
            );
            let head = read_n(&mut opened.stream, 12);
            assert!(head.iter().all(|s| s.is_finite()));
            eprintln!("open_stream sr={sr} ch={ch} ring={cap} elems ({} bytes)", cap * 4);
            drop(opened.stream);
            opened.worker.join();
        }
    }

    #[test]
    fn decoder_stall_100_and_200ms_at_double_speed_does_not_underrun() {
        let sr = 192_000u32;
        for channels in [2u8, 6u8] {
            for stall_ms in [100u64, 200u64] {
                let ch = usize::from(channels);
                let cap = ring_capacity_elements(sr, channels);
                let (mut producer, consumer) = RingBuffer::<f32>::new(cap);
                let status = Arc::new(SourceStatus::new());
                let stop = Arc::new(AtomicBool::new(false));
                let (ready_tx, ready_rx) = mpsc::channel();
                let stop_worker = stop.clone();
                let handle = thread::spawn(move || {
                    let prefill = cap / 2;
                    let mut pushed = 0usize;
                    while pushed < prefill {
                        match producer.push(0.25) {
                            Ok(()) => pushed += 1,
                            Err(_) => thread::sleep(Duration::from_millis(1)),
                        }
                    }
                    ready_tx.send(()).unwrap();
                    // 模拟解码线程在预填完成后停顿，播放端按 2.0× 墙钟速度消费。
                    thread::sleep(Duration::from_millis(stall_ms));
                    while !stop_worker.load(Ordering::Acquire) {
                        if producer.push(0.25).is_err() {
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                });
                ready_rx
                    .recv_timeout(Duration::from_secs(3))
                    .expect("解码线程预填超时");
                let mut stream = PcmStream {
                    consumer,
                    status: status.clone(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    sample_rate: SampleRate::new(sr).unwrap(),
                    channels: ChannelCount::new(u16::from(channels)).unwrap(),
                    total_frames: None,
                    silence_left: 0,
                    frame_left: 0,
                };
                let start = Instant::now();
                let total = Duration::from_millis(stall_ms + 120);
                let mut consumed = 0u64;
                while start.elapsed() < total {
                    // 192 kHz 源、2.0× 倍速：每墙钟秒消费 384000 个源帧。
                    let target = (start.elapsed().as_secs_f64() * 2.0 * sr as f64) as u64;
                    while consumed < target {
                        for _ in 0..ch {
                            let v = stream.next().expect("播放中不应提前 EOF");
                            assert_eq!(
                                v, 0.25,
                                "停顿 {stall_ms}ms / {channels}ch 在已消费 {consumed} 帧时出现欠载或错位"
                            );
                        }
                        consumed += 1;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                let underruns = status.underruns();
                assert_eq!(
                    underruns, 0,
                    "停顿 {stall_ms}ms / {channels}ch / 2.0× 发生欠载"
                );
                eprintln!(
                    "stall ch={channels} stall={stall_ms}ms speed=2.0 consumedFrames={consumed} underruns={underruns}"
                );
                stop.store(true, Ordering::Release);
                drop(stream);
                handle.join().unwrap();
            }
        }
    }

    #[test]
    #[ignore]
    fn bench_open_seek_switch_latency() {
        let flac = std::env::var("DM_BENCH_FLAC").expect("需要 DM_BENCH_FLAC 指向 192k FLAC");
        let wav = std::env::var("DM_BENCH_WAV").expect("需要 DM_BENCH_WAV 指向对照音轨");
        fn median(mut v: Vec<f64>) -> f64 {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        }
        let mut starts = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let mut opened = open_stream(&flac, 0).unwrap();
            starts.push(t.elapsed().as_secs_f64() * 1000.0);
            drop(opened.stream);
            opened.worker.join();
        }
        let mut seeks = Vec::new();
        for pos in [5_000u64, 15_000, 30_000, 45_000, 60_000, 5_000, 30_000] {
            let t = Instant::now();
            let mut opened = open_stream(&flac, pos).unwrap();
            seeks.push((t.elapsed().as_secs_f64() * 1000.0, opened.info.start_ms));
            drop(opened.stream);
            opened.worker.join();
        }
        let mut switches = Vec::new();
        let mut cur = open_stream(&flac, 0).unwrap();
        let _ = cur.stream.next();
        for (label, path) in [("wav", &wav), ("flac", &flac), ("wav", &wav), ("flac", &flac)] {
            let t = Instant::now();
            let mut next = open_stream(path, 0).unwrap();
            let ready_ms = t.elapsed().as_secs_f64() * 1000.0;
            let _ = next.stream.next();
            drop(cur.stream);
            cur.worker.join();
            cur = next;
            switches.push((label, ready_ms));
        }
        drop(cur.stream);
        cur.worker.join();
        eprintln!(
            "bench open median={:.2}ms samples={:?}",
            median(starts.clone()),
            starts.iter().map(|x| (x * 100.0).round() / 100.0).collect::<Vec<_>>()
        );
        eprintln!(
            "bench seek median={:.2}ms samples={:?}",
            median(seeks.iter().map(|x| x.0).collect()),
            seeks.iter().map(|x| ((x.0 * 100.0).round() / 100.0, x.1)).collect::<Vec<_>>()
        );
        eprintln!(
            "bench switch median={:.2}ms samples={:?}",
            median(switches.iter().map(|x| x.1).collect()),
            switches.iter().map(|x| (x.0, (x.1 * 100.0).round() / 100.0)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn underrun_eof_error_and_worker_exit_are_distinct() {
        fn make_stream(
            status: Arc<SourceStatus>,
            consumer: Consumer<f32>,
            cancel: Arc<AtomicBool>,
            total_frames: Option<u64>,
        ) -> PcmStream {
            PcmStream {
                consumer,
                status,
                cancel,
                sample_rate: SampleRate::new(44_100).unwrap(),
                channels: ChannelCount::new(2).unwrap(),
                total_frames,
                silence_left: 0,
                frame_left: 0,
            }
        }

        let (mut producer, consumer) = RingBuffer::<f32>::new(8);
        let status = Arc::new(SourceStatus::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut stream = make_stream(status.clone(), consumer, cancel.clone(), None);

        // total_frames=None 不代表 0 或立即 EOF；无 PCM 且未 EOF 时按整帧输出静音并记一次欠载。
        assert_eq!(stream.current_span_len(), None);
        assert_eq!(stream.total_duration(), None);
        assert!(!stream.status.is_eof());
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(status.underruns(), 1);
        assert!(!stream.status.is_eof());

        producer.push(0.25).unwrap();
        producer.push(-0.25).unwrap();
        assert_eq!(stream.next(), Some(0.25));
        assert_eq!(stream.next(), Some(-0.25));
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(status.underruns(), 2);
        producer.push(0.5).unwrap();
        producer.push(-0.5).unwrap();
        assert_eq!(stream.next(), Some(0.5));
        assert_eq!(stream.next(), Some(-0.5));

        // 真实 EOF：缓冲里还有完整帧就不提前结束；消费完才 None，且重复调用保持 None。
        producer.push(0.75).unwrap();
        producer.push(-0.75).unwrap();
        status.set_eof();
        assert_eq!(stream.next(), Some(0.75));
        assert_eq!(stream.next(), Some(-0.75));
        assert_eq!(stream.next(), None);
        assert_eq!(stream.next(), None);
        assert_eq!(status.underruns(), 2);
        assert!(status.is_eof());
        assert!(!status.is_error());

        // 错误与 EOF 分开：已缓冲的完整帧可消费，排空后返回 None；错误只取一次。
        let (mut producer2, consumer2) = RingBuffer::<f32>::new(8);
        let status2 = Arc::new(SourceStatus::new());
        let cancel2 = Arc::new(AtomicBool::new(false));
        let mut stream2 = make_stream(status2.clone(), consumer2, cancel2.clone(), None);
        producer2.push(0.75).unwrap();
        producer2.push(-0.75).unwrap();
        status2.set_error("real decoder error");
        assert!(status2.is_error());
        assert_eq!(stream2.next(), Some(0.75));
        assert_eq!(stream2.next(), Some(-0.75));
        assert_eq!(stream2.next(), None);
        assert_eq!(stream2.next(), None);
        assert_eq!(status2.take_error().as_deref(), Some("real decoder error"));
        assert_eq!(status2.take_error(), None);

        // 解码线程异常退出（ExitGuard 生效）→ ERROR，不是 EOF，也不是静默欠载。
        let status3 = Arc::new(SourceStatus::new());
        {
            let _guard = ExitGuard {
                status: status3.clone(),
            };
        }
        assert!(status3.is_error());
        assert!(!status3.is_eof());
        let msg = status3.take_error().unwrap();
        assert!(msg.contains("解码线程异常退出"), "{msg}");

        // Drop 只发取消标记，不碰 FFI。
        drop(stream2);
        assert!(cancel2.load(Ordering::Acquire));
        drop(stream);
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn underrun_mid_frame_keeps_two_channel_order() {
        let (mut producer, consumer) = RingBuffer::<f32>::new(16);
        let status = Arc::new(SourceStatus::new());
        let mut stream = PcmStream {
            consumer,
            status: status.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            sample_rate: SampleRate::new(48_000).unwrap(),
            channels: ChannelCount::new(2).unwrap(),
            total_frames: None,
            silence_left: 0,
            frame_left: 0,
        };
        // 一整帧 + 下一帧只写进 L 声道，模拟解码线程写到半帧时被消费端追上。
        producer.push(0.1).unwrap();
        producer.push(-0.1).unwrap();
        producer.push(0.2).unwrap();
        assert_eq!(stream.next(), Some(0.1));
        assert_eq!(stream.next(), Some(-0.1));
        // 不足一帧不能把 0.2 当成新帧的 L 提前弹走，而是输出整帧静音并记一次欠载。
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(stream.next(), Some(0.0));
        assert_eq!(status.underruns(), 1);
        // 解码线程补齐 R 后，恢复帧仍必须从 L=0.2、R=-0.2 开始。
        producer.push(-0.2).unwrap();
        producer.push(0.3).unwrap();
        producer.push(-0.3).unwrap();
        assert_eq!(stream.next(), Some(0.2));
        assert_eq!(stream.next(), Some(-0.2));
        assert_eq!(stream.next(), Some(0.3));
        assert_eq!(stream.next(), Some(-0.3));
        assert_eq!(status.underruns(), 1);
    }

    #[test]
    fn underrun_mid_frame_keeps_six_channel_order() {
        let (mut producer, consumer) = RingBuffer::<f32>::new(32);
        let status = Arc::new(SourceStatus::new());
        let mut stream = PcmStream {
            consumer,
            status: status.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            sample_rate: SampleRate::new(48_000).unwrap(),
            channels: ChannelCount::new(6).unwrap(),
            total_frames: None,
            silence_left: 0,
            frame_left: 0,
        };
        let frame0 = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        for s in frame0 {
            producer.push(s).unwrap();
        }
        // 第二帧只写完前 3 个声道（半帧）。
        for s in [10.0, 20.0, 30.0] {
            producer.push(s).unwrap();
        }
        for s in frame0 {
            assert_eq!(stream.next(), Some(s));
        }
        for _ in 0..6 {
            assert_eq!(stream.next(), Some(0.0));
        }
        assert_eq!(status.underruns(), 1);
        for s in [40.0, 50.0, 60.0] {
            producer.push(s).unwrap();
        }
        for s in [10.0, 20.0, 30.0, 40.0, 50.0, 60.0] {
            assert_eq!(stream.next(), Some(s));
        }
        assert_eq!(status.underruns(), 1);
    }

    #[test]
    fn terminal_state_drains_complete_frames_and_drops_only_partial_tail() {
        let (mut producer, consumer) = RingBuffer::<f32>::new(16);
        let status = Arc::new(SourceStatus::new());
        let mut stream = PcmStream {
            consumer,
            status: status.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            sample_rate: SampleRate::new(48_000).unwrap(),
            channels: ChannelCount::new(2).unwrap(),
            total_frames: None,
            silence_left: 0,
            frame_left: 0,
        };
        // EOF 之后已经写进环的一整帧必须照常消费，不能因先看到 EOF 就丢尾。
        producer.push(0.75).unwrap();
        producer.push(-0.75).unwrap();
        producer.push(0.5).unwrap(); // 不完整的尾帧：不能错位拼成样本输出
        status.set_eof();
        assert_eq!(stream.next(), Some(0.75));
        assert_eq!(stream.next(), Some(-0.75));
        assert_eq!(stream.next(), None);
        assert_eq!(stream.next(), None);
        assert_eq!(status.underruns(), 0);
    }

    #[test]
    fn seek_uses_actual_frame_and_fresh_ring_discards_old_pcm() {
        let dir = TempDir::new("seek-wav");
        let path = dir.path.join("ramp.wav");
        let frames = 88_200usize; // 2.0 s @ 44.1k stereo，远大于环形缓冲容量
        let expected = write_wav(&path, 44_100, 2, &ramp_pcm(frames, 2));
        let p = path.to_str().unwrap();

        let mut old = open_stream(p, 0).unwrap();
        let old_head = read_n(&mut old.stream, 64);
        assert_eq!(old_head, expected[..64]);
        let old_status = old.status.clone();
        drop(old.stream);
        old.worker.join();
        assert!(old_status.is_cancelled(), "丢弃中的解码线程应以取消收尾");
        assert!(!old_status.is_eof());

        // 500 ms → 22050 帧，新环从 0 开始，新源的第一块必须是 22050 帧处，不能夹带旧 PCM。
        let seek_ms = 500u64;
        let start_frame = seek_ms * 44_100 / 1000;
        let mut fresh = open_stream(p, seek_ms).unwrap();
        assert_eq!(fresh.info.start_frame, start_frame);
        assert_eq!(fresh.info.start_ms, seek_ms);
        let head = read_n(&mut fresh.stream, 64);
        assert_eq!(
            head,
            expected[start_frame as usize * 2..start_frame as usize * 2 + 64]
        );
        assert_ne!(head, old_head);
        let rest = collect_rest(&mut fresh.stream);
        let mut all = head;
        all.extend_from_slice(&rest);
        assert_eq!(all, expected[start_frame as usize * 2..]);
        assert_eq!(fresh.status.underruns(), 0);
        assert!(fresh.status.is_eof());
        fresh.worker.join();

        // 连续多次 Seek（含往回跳）：每次都是独立代次，缓冲边界绕回且 PCM 与期望一致。
        for ms in [1000u64, 250, 750, 0, 333, 1500] {
            let sf = ms * 44_100 / 1000;
            let mut opened = open_stream(p, ms).unwrap();
            assert_eq!(opened.info.start_frame, sf, "ms={ms}");
            assert_eq!(opened.info.start_ms, ms, "ms={ms}");
            let got = read_n(&mut opened.stream, 48);
            assert_eq!(
                got,
                expected[sf as usize * 2..sf as usize * 2 + 48],
                "ms={ms}"
            );
            drop(opened.stream);
            opened.worker.join();
        }
    }

    #[test]
    fn seek_across_formats_reports_actual_position() {
        let dir = TempDir::new("seek-formats");
        let flac = dir.path.join("tone.flac");
        let flac_expected = write_flac(&flac, 12_000); // 12000 帧，约 272 ms
        for ms in [0u64, 100, 40, 200] {
            let mut opened = open_stream(flac.to_str().unwrap(), ms).unwrap();
            let info = opened.info.clone();
            assert_eq!(info.format, ContainerFormat::Flac);
            assert_eq!(info.start_ms, frame_to_ms(info.start_frame), "ms={ms}");
            let target = ms * 44_100 / 1000;
            assert!(
                info.start_frame <= target && target - info.start_frame < 1000,
                "{info:?}"
            );
            let got = read_n(&mut opened.stream, 24);
            assert_eq!(
                got,
                flac_expected[info.start_frame as usize * 2..info.start_frame as usize * 2 + 24],
                "ms={ms}"
            );
            drop(opened.stream);
            opened.worker.join();
        }

        let mp3 = dir.path.join("tone.mp3");
        write_bytes(&mp3, mp3_bytes());
        for ms in [0u64, 40, 15, 70] {
            let mut opened = open_stream(mp3.to_str().unwrap(), ms).unwrap();
            let info = opened.info.clone();
            assert_eq!(info.format, ContainerFormat::Mp3);
            assert_eq!(
                info.start_ms,
                frame_to_ms(info.start_frame),
                "ms={ms} {info:?}"
            );
            assert!(info.total_frames.is_none());
            let got = read_n(&mut opened.stream, 24);
            assert!(got.iter().all(|s| s.is_finite()), "{info:?}");
            drop(opened.stream);
            opened.worker.join();
        }

        let aac = dir.path.join("tone.aac");
        write_bytes(&aac, aac_bytes());
        for ms in [0u64, 20, 40] {
            let mut opened = open_stream(aac.to_str().unwrap(), ms).unwrap();
            let info = opened.info.clone();
            assert_eq!(info.format, ContainerFormat::AacLcAdts);
            assert_eq!(
                info.start_ms,
                frame_to_ms(info.start_frame),
                "ms={ms} {info:?}"
            );
            assert!(info.total_frames.is_none() || info.total_frames.unwrap() > 0);
            let got = read_n(&mut opened.stream, 24);
            assert!(got.iter().all(|s| s.is_finite()), "{info:?}");
            drop(opened.stream);
            opened.worker.join();
        }
    }

    #[test]
    fn rapid_seek_and_track_switching_keep_new_pcm_and_release_threads() {
        let dir = TempDir::new("rapid");
        let wav = dir.path.join("ramp.wav");
        let frames = 88_200usize;
        let expected = write_wav(&wav, 44_100, 2, &ramp_pcm(frames, 2));
        let mp3 = dir.path.join("tone.mp3");
        write_bytes(&mp3, mp3_bytes());

        // 新 Seek 先装好、旧源还活着时切走：新源不能被旧 PCM 污染，旧源取消后仍可播放新源。
        let mut old = open_stream(wav.to_str().unwrap(), 0).unwrap();
        let _ = read_n(&mut old.stream, 32);
        let mut fresh = open_stream(wav.to_str().unwrap(), 500).unwrap();
        let sf = fresh.info.start_frame as usize;
        let first = read_n(&mut fresh.stream, 32);
        assert_eq!(first, expected[sf * 2..sf * 2 + 32]);
        drop(old.stream);
        old.worker.join();
        let next32 = read_n(&mut fresh.stream, 32);
        assert_eq!(next32, expected[sf * 2 + 32..sf * 2 + 64]);
        drop(fresh.stream);
        fresh.worker.join();

        let before = process_handle_count();
        for i in 0..32usize {
            if i % 2 == 0 {
                let ms = [0u64, 123, 45, 321][i % 4];
                let mut opened = open_stream(wav.to_str().unwrap(), ms).unwrap();
                let sf = opened.info.start_frame as usize;
                let got = read_n(&mut opened.stream, 16);
                assert_eq!(got, expected[sf * 2..sf * 2 + 16], "i={i} ms={ms}");
                drop(opened.stream);
                opened.worker.join();
            } else {
                let mut opened = open_stream(mp3.to_str().unwrap(), 20).unwrap();
                let got = read_n(&mut opened.stream, 16);
                assert!(got.iter().all(|s| s.is_finite()), "i={i}");
                drop(opened.stream);
                opened.worker.join();
            }
        }
        let after = process_handle_count();
        let delta = after.saturating_sub(before);
        eprintln!("快速 Seek/切歌句柄数：{before} -> {after}（+{delta}）");
        assert!(delta <= 16, "句柄数增长 {delta}，疑似线程/文件句柄泄漏");
    }

    #[test]
    fn continuous_switch_does_not_leak_handles() {
        let dir = TempDir::new("handles");
        let wav = dir.path.join("ramp.wav");
        write_wav(&wav, 44_100, 2, &ramp_pcm(88_200, 2));
        let p = wav.to_str().unwrap();
        // 预热：线程池/加载器的一次性资源不计入泄漏。
        for _ in 0..3 {
            let mut opened = open_stream(p, 333).unwrap();
            let _ = read_n(&mut opened.stream, 8);
            drop(opened.stream);
            opened.worker.join();
        }
        let before = process_handle_count();
        for i in 0..80usize {
            let ms = [0u64, 100, 250, 500][i % 4];
            let mut opened = open_stream(p, ms).unwrap();
            let _ = read_n(&mut opened.stream, 8);
            drop(opened.stream);
            opened.worker.join();
        }
        let after = process_handle_count();
        let delta = after.saturating_sub(before);
        eprintln!("连续切歌 80 次句柄数：{before} -> {after}（+{delta}）");
        assert!(delta <= 16, "连续切歌后句柄数增长 {delta}");
    }

    fn collect_audio_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        use std::fs;
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_audio_files(&path, out);
            } else if matches!(
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .as_deref(),
                Some("flac" | "wav" | "mp3" | "aac" | "m4a")
            ) {
                out.push(path);
            }
        }
    }

    #[test]
    #[ignore = "需要只读曲库：DM_LIBRARY_DIR 指向音频目录，DM_LIBRARY_REPORT 指定逐曲 JSONL 输出"]
    fn library_corpus_formal_chain_regression() {
        use std::fs;
        use std::io::Write;
        use std::path::Path;
        use std::time::Instant;

        let dir = std::env::var("DM_LIBRARY_DIR").expect("缺少 DM_LIBRARY_DIR");
        let report = std::env::var("DM_LIBRARY_REPORT").expect("缺少 DM_LIBRARY_REPORT");
        let root = Path::new(&dir);
        assert!(root.is_dir(), "曲库目录不存在：{dir}");
        let mut files = Vec::new();
        collect_audio_files(root, &mut files);
        files.sort();
        assert!(!files.is_empty(), "曲库内没有受支持音频");
        let mut out = fs::File::create(&report).expect("无法创建回归报告");
        let mut failures = 0usize;
        let started = Instant::now();
        for (index, path) in files.iter().enumerate() {
            let file = path.to_str().unwrap();
            let mut line = serde_json::json!({
                "index": index + 1,
                "file": file,
                "bytes": fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            });
            let mut bad: Vec<String> = Vec::new();
            let t0 = Instant::now();
            match open_stream(file, 0) {
                Err(err) => {
                    bad.push(format!("open: {err:?}"));
                    line["open_error"] = serde_json::json!(format!("{err:?}"));
                }
                Ok(mut opened) => {
                    let format = format!("{:?}", opened.info.format);
                    let sample_rate = opened.info.sample_rate;
                    let channels = opened.info.channels.max(1) as usize;
                    let total_frames = opened.info.total_frames;
                    let mut head_elems = 0u64;
                    let mut head_peak = 0.0f32;
                    let mut head_rms_sum = 0.0f64;
                    let mut head_nonfinite = 0u64;
                    for _ in 0..65_536 {
                        let Some(v) = pop_waiting(&mut opened.stream) else {
                            break;
                        };
                        if !v.is_finite() {
                            head_nonfinite += 1;
                            continue;
                        }
                        head_elems += 1;
                        head_peak = head_peak.max(v.abs());
                        head_rms_sum += (v as f64) * (v as f64);
                    }
                    let head_error = opened.status.take_error();
                    let head_underruns = opened.status.underruns();
                    drop(opened.stream);
                    opened.worker.join();
                    line["format"] = serde_json::json!(format);
                    line["sample_rate"] = serde_json::json!(sample_rate);
                    line["channels"] = serde_json::json!(channels);
                    line["total_frames"] = serde_json::json!(total_frames);
                    line["head_open_ms"] = serde_json::json!(t0.elapsed().as_millis() as u64);
                    line["head_elems"] = serde_json::json!(head_elems);
                    line["head_peak"] = serde_json::json!(head_peak);
                    line["head_rms"] = serde_json::json!(if head_elems > 0 {
                        (head_rms_sum / head_elems as f64).sqrt()
                    } else {
                        0.0
                    });
                    line["head_underruns"] = serde_json::json!(head_underruns);
                    if let Some(e) = head_error.clone() {
                        bad.push(format!("head decode: {e}"));
                        line["head_error"] = serde_json::json!(e);
                    }
                    if head_elems < 1024 || head_nonfinite > 0 {
                        bad.push(format!(
                            "head elems={head_elems} nonfinite={head_nonfinite}"
                        ));
                    }

                    let dur_ms = total_frames
                        .map(|f| f.saturating_mul(1000) / u64::from(sample_rate.max(1)))
                        .unwrap_or(0);
                    let targets: Vec<u64> = if dur_ms > 2000 {
                        vec![dur_ms / 2, dur_ms * 9 / 10]
                    } else if dur_ms > 0 {
                        vec![dur_ms / 3]
                    } else {
                        Vec::new()
                    };
                    let last_target = targets.len().saturating_sub(1);
                    let mut seeks = Vec::new();
                    let mut eof_detail = serde_json::json!(null);
                    for (ti, target) in targets.iter().copied().enumerate() {
                        let ts = Instant::now();
                        let is_last = ti == last_target;
                        match open_stream(file, target) {
                            Err(e) => {
                                bad.push(format!("seek@{target}: {e:?}"));
                                seeks.push(serde_json::json!({"target_ms": target, "error": format!("{e:?}")}));
                            }
                            Ok(mut so) => {
                                let start_ms = so.info.start_ms;
                                let start_frame = so.info.start_frame;
                                let mut seek_elems = 0u64;
                                let mut seek_peak = 0.0f32;
                                let mut seek_bad = 0u64;
                                let want = 1024 * channels;
                                for _ in 0..want {
                                    let Some(v) = pop_waiting(&mut so.stream) else {
                                        break;
                                    };
                                    if !v.is_finite() {
                                        seek_bad += 1;
                                        continue;
                                    }
                                    seek_elems += 1;
                                    seek_peak = seek_peak.max(v.abs());
                                }
                                let mut tail_elems = 0u64;
                                let mut tail_peak = 0.0f32;
                                let mut tail_bad = 0u64;
                                let mut eof_ok = false;
                                if is_last {
                                    while let Some(v) = pop_waiting(&mut so.stream) {
                                        if !v.is_finite() {
                                            tail_bad += 1;
                                            continue;
                                        }
                                        tail_elems += 1;
                                        tail_peak = tail_peak.max(v.abs());
                                    }
                                    eof_ok = so.status.is_eof();
                                }
                                let seek_error = so.status.take_error();
                                drop(so.stream);
                                so.worker.join();
                                let delta = start_ms.abs_diff(target);
                                let tolerance = if format == "Flac" { 5 } else { 2000 };
                                if delta > tolerance {
                                    bad.push(format!(
                                        "seek@{target} start_ms={start_ms} delta={delta}"
                                    ));
                                }
                                if seek_elems == 0 || seek_bad > 0 || seek_error.is_some() {
                                    bad.push(format!(
                                        "seek@{target} head={seek_elems} bad={seek_bad} err={seek_error:?}"
                                    ));
                                }
                                let mut seek_row = serde_json::json!({
                                    "target_ms": target,
                                    "start_ms": start_ms,
                                    "start_frame": start_frame,
                                    "delta_ms": delta,
                                    "head_elems": seek_elems,
                                    "head_peak": seek_peak,
                                    "error": seek_error,
                                    "elapsed_ms": ts.elapsed().as_millis() as u64,
                                });
                                if is_last {
                                    let decoded_total = start_frame
                                        .saturating_add(seek_elems / channels as u64)
                                        .saturating_add(tail_elems / channels as u64);
                                    let total_delta =
                                        total_frames.map(|t| decoded_total as i128 - t as i128);
                                    if !eof_ok || seek_error.is_some() || tail_bad > 0 {
                                        bad.push(format!(
                                            "seek@{target} eof_ok={eof_ok} tail_bad={tail_bad} err={seek_error:?}"
                                        ));
                                    }
                                    if format == "Flac" && total_delta != Some(0) {
                                        bad.push(format!(
                                            "FLAC seek→EOF frame count mismatch: {total_delta:?}"
                                        ));
                                    }
                                    seek_row["eof"] = serde_json::json!({
                                        "eof_ok": eof_ok,
                                        "tail_elems": tail_elems,
                                        "tail_peak": tail_peak,
                                        "tail_bad": tail_bad,
                                        "decoded_total_frames": decoded_total,
                                        "total_delta": total_delta,
                                    });
                                    eof_detail = serde_json::json!({
                                        "seek_target_ms": target,
                                        "eof_ok": eof_ok,
                                        "tail_frames": tail_elems / channels as u64,
                                        "total_delta": total_delta,
                                    });
                                }
                                seeks.push(seek_row);
                            }
                        }
                    }
                    line["seeks"] = serde_json::json!(seeks);
                    line["eof"] = eof_detail;

                    if index == 0 {
                        let tf = Instant::now();
                        match open_stream(file, 0) {
                            Err(e) => bad.push(format!("full open: {e:?}")),
                            Ok(mut full) => {
                                let mut full_elems = 0u64;
                                let mut full_peak = 0.0f32;
                                let mut full_bad = 0u64;
                                while let Some(v) = pop_waiting(&mut full.stream) {
                                    if !v.is_finite() {
                                        full_bad += 1;
                                        continue;
                                    }
                                    full_elems += 1;
                                    full_peak = full_peak.max(v.abs());
                                }
                                let full_eof = full.status.is_eof();
                                let full_err = full.status.take_error();
                                drop(full.stream);
                                full.worker.join();
                                let full_frames = full_elems / channels as u64;
                                let full_delta =
                                    total_frames.map(|t| full_frames as i128 - t as i128);
                                if !full_eof
                                    || full_err.is_some()
                                    || full_bad > 0
                                    || full_elems == 0
                                {
                                    bad.push(format!(
                                        "full decode eof={full_eof} bad={full_bad} elems={full_elems} err={full_err:?}"
                                    ));
                                }
                                if format == "Flac" && full_delta != Some(0) {
                                    bad.push(format!(
                                        "FLAC full decode frame count mismatch: {full_delta:?}"
                                    ));
                                }
                                line["full_decode"] = serde_json::json!({
                                    "eof_ok": full_eof,
                                    "frames": full_frames,
                                    "frames_delta": full_delta,
                                    "peak": full_peak,
                                    "bad": full_bad,
                                    "error": full_err,
                                    "elapsed_ms": tf.elapsed().as_millis() as u64,
                                });
                            }
                        }
                    }

                    // MP3 专项：原始解码全曲峰值 vs 正式 SRC + 末端限幅后峰值（逐曲 JSONL 内记录）。
                    if format == "Mp3" {
                        let tl = Instant::now();
                        let mut raw_peak = 0.0f32;
                        let mut raw_bad = 0u64;
                        let raw_err: Option<String> = match open_stream(file, 0) {
                            Ok(mut raw) => {
                                while let Some(v) = pop_waiting(&mut raw.stream) {
                                    if v.is_finite() {
                                        raw_peak = raw_peak.max(v.abs());
                                    } else {
                                        raw_bad += 1;
                                    }
                                }
                                let err = raw.status.take_error();
                                drop(raw.stream);
                                raw.worker.join();
                                err
                            }
                            Err(e) => Some(format!("{e:?}")),
                        };
                        let mut lim_peak = 0.0f32;
                        let mut lim_nonfinite = 0u64;
                        let mut lim_elems = 0u64;
                        let mut lim_err: Option<String> = None;
                        match open_stream(file, 0) {
                            Ok(opened) => {
                                let ch = opened.info.channels.max(1) as usize;
                                let rate = opened.info.sample_rate;
                                let blocking = BlockingPcm {
                                    stream: opened.stream,
                                    channels: rodio::ChannelCount::new(ch as u16).unwrap(),
                                    rate: rodio::SampleRate::new(rate).unwrap(),
                                };
                                match HighQualitySrc::new(blocking, 48_000) {
                                    Ok(resampled) => {
                                        for v in OutputLimiter::new(resampled) {
                                            lim_elems += 1;
                                            if !v.is_finite() {
                                                lim_nonfinite += 1;
                                            } else {
                                                lim_peak = lim_peak.max(v.abs());
                                            }
                                        }
                                    }
                                    Err(e) => lim_err = Some(e),
                                }
                                opened.worker.join();
                            }
                            Err(e) => lim_err = Some(format!("{e:?}")),
                        }
                        let reduction_db = if lim_peak > 0.0 {
                            20.0 * (lim_peak / raw_peak).log10()
                        } else {
                            0.0
                        };
                        line["limiter"] = serde_json::json!({
                            "target_rate": 48_000,
                            "ceiling": CEILING,
                            "lookahead_ms": LOOKAHEAD_MS,
                            "raw_full_peak": raw_peak,
                            "raw_nonfinite": raw_bad,
                            "raw_error": raw_err,
                            "limited_peak": lim_peak,
                            "reduction_db": reduction_db,
                            "nonfinite": lim_nonfinite,
                            "output_elems": lim_elems,
                            "output_frames": lim_elems / channels as u64,
                            "error": lim_err,
                            "elapsed_ms": tl.elapsed().as_millis() as u64,
                        });
                        let expected_peak = raw_peak.min(CEILING);
                        if raw_err.is_some() || raw_bad > 0 || raw_peak <= 0.0 {
                            bad.push(format!(
                                "mp3 raw peak={raw_peak} bad={raw_bad} err={raw_err:?}"
                            ));
                        }
                        if lim_err.is_some()
                            || lim_nonfinite > 0
                            || lim_elems == 0
                            || lim_peak > CEILING + 2e-5
                            || lim_peak + 0.02 < expected_peak
                        {
                            bad.push(format!(
                                "mp3 limiter peak={lim_peak} expected>={expected_peak} elems={lim_elems} nonfinite={lim_nonfinite} err={lim_err:?}"
                            ));
                        }
                    }
                }
            }
            line["elapsed_ms"] = serde_json::json!(t0.elapsed().as_millis() as u64);
            line["ok"] = serde_json::json!(bad.is_empty());
            if !bad.is_empty() {
                failures += 1;
                line["failures"] = serde_json::json!(bad);
            }
            writeln!(out, "{line}").unwrap();
            out.flush().unwrap();
            eprintln!(
                "[{:3}/{}] {} {}ms {}",
                index + 1,
                files.len(),
                if bad.is_empty() { "OK  " } else { "FAIL" },
                t0.elapsed().as_millis(),
                path.file_name().and_then(|n| n.to_str()).unwrap_or("")
            );
            if !bad.is_empty() {
                eprintln!("    {}", bad.join(" | "));
            }
        }
        eprintln!(
            "曲库正式链回归：共 {} 首，失败 {} 首，总耗时 {:.1}s，报告 {report}",
            files.len(),
            failures,
            started.elapsed().as_secs_f64()
        );
        assert_eq!(failures, 0, "曲库正式链回归有 {failures} 首失败");
    }

    #[test]
    fn stream_types_are_send_for_rodio_without_unsafe_impl() {
        fn assert_send<T: Send>() {}
        assert_send::<PcmStream>();
        assert_send::<WorkerHandle>();
        assert_send::<Arc<SourceStatus>>();
        assert_send::<OpenedStream>();
    }

    #[cfg(windows)]
    fn process_handle_count() -> u32 {
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessHandleCount(process: *mut std::ffi::c_void, count: *mut u32) -> i32;
        }
        let mut count = 0u32;
        let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert!(ok != 0, "GetProcessHandleCount 调用失败");
        count
    }

    #[cfg(not(windows))]
    fn process_handle_count() -> u32 {
        0
    }
}
