//! audiodec v1.8.0（ABI 1）安全封装。
//!
//! 提交 2 只提供独立的 `AudiodecSource`，尚未接入正式播放链。输出是源生采样率、
//! 源生声道数的 f32 交织元素；不做重采样、EQ、变速、移调或末端限幅。
#![cfg_attr(not(test), allow(dead_code))]

mod ffi;

use std::ffi::{CStr, CString};
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;
use std::ptr::NonNull;

/// `audio_decoder_get_pcm_format` 返回的样本格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// `AUDIO_DECODER_SAMPLE_FORMAT_INT`
    Int,
    /// `AUDIO_DECODER_SAMPLE_FORMAT_FLOAT`
    Float,
}

/// 打开后保持不变的源原生 PCM 格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    pub valid_bits: u8,
    pub sample_format: SampleFormat,
    pub channel_mask: u32,
}

/// `audio_decoder_get_state` 返回的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderState {
    Closed,
    Opened,
    Poisoned,
}

/// ABI 错误码（0 = OK 不在此枚举内）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidData,
    Unsupported,
    IoError,
    OutOfMemory,
    NullPtr,
    NotOpen,
    InvalidArg,
    LimitExceeded,
    Internal,
    Unknown(i32),
}

impl ErrorCode {
    fn from_raw(code: i32) -> Option<Self> {
        match code {
            ffi::OK => None,
            ffi::INVALID_DATA => Some(Self::InvalidData),
            ffi::UNSUPPORTED => Some(Self::Unsupported),
            ffi::IO_ERROR => Some(Self::IoError),
            ffi::OUT_OF_MEMORY => Some(Self::OutOfMemory),
            ffi::NULL_PTR => Some(Self::NullPtr),
            ffi::NOT_OPEN => Some(Self::NotOpen),
            ffi::INVALID_ARG => Some(Self::InvalidArg),
            ffi::LIMIT_EXCEEDED => Some(Self::LimitExceeded),
            ffi::INTERNAL => Some(Self::Internal),
            other => Some(Self::Unknown(other)),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidData => f.write_str("AUDIO_DECODER_INVALID_DATA"),
            Self::Unsupported => f.write_str("AUDIO_DECODER_UNSUPPORTED"),
            Self::IoError => f.write_str("AUDIO_DECODER_IO_ERROR"),
            Self::OutOfMemory => f.write_str("AUDIO_DECODER_OUT_OF_MEMORY"),
            Self::NullPtr => f.write_str("AUDIO_DECODER_NULL_PTR"),
            Self::NotOpen => f.write_str("AUDIO_DECODER_NOT_OPEN"),
            Self::InvalidArg => f.write_str("AUDIO_DECODER_INVALID_ARG"),
            Self::LimitExceeded => f.write_str("AUDIO_DECODER_LIMIT_EXCEEDED"),
            Self::Internal => f.write_str("AUDIO_DECODER_INTERNAL"),
            Self::Unknown(raw) => write!(f, "AUDIO_DECODER_UNKNOWN({raw})"),
        }
    }
}

/// 安全封装返回的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 运行时 DLL 的 ABI 版本不是本封装编译时对应的版本。
    AbiMismatch { expected: i32, actual: i32 },
    /// `audio_decoder_new` 返回 NULL。
    NullContext,
    /// 路径不是 UTF-8，或内部含 NUL，无法传给 `open_file`。
    InvalidPath(String),
    /// 输出缓冲区不足一个采样帧；未跨 FFI。
    BufferTooSmall { capacity: usize, channels: u8 },
    /// DLL 返回的格式字段不合法。
    InvalidFormat(String),
    /// DLL 违反头文件声明的契约（例如写出数超过容量）。
    Unexpected(&'static str),
    /// DLL 返回非零错误码；`message` 是失败当刻 `last_error` 的拷贝。
    Api { code: ErrorCode, message: String },
}

impl Error {
    /// 若错误来自 DLL，返回对应的 ABI 错误码。
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::Api { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbiMismatch { expected, actual } => {
                write!(f, "audiodec ABI 版本不匹配：期望 {expected}，实际 {actual}")
            }
            Self::NullContext => f.write_str("audio_decoder_new 返回空指针"),
            Self::InvalidPath(path) => write!(f, "无效的 UTF-8 路径：{path}"),
            Self::BufferTooSmall { capacity, channels } => write!(
                f,
                "输出缓冲区太小：容量 {capacity} 个元素，少于一个采样帧所需的 {channels} 个元素"
            ),
            Self::InvalidFormat(reason) => write!(f, "audiodec 返回了非法格式：{reason}"),
            Self::Unexpected(reason) => write!(f, "audiodec 违反 ABI 约定：{reason}"),
            Self::Api { code, message } => {
                if message.is_empty() {
                    write!(f, "audiodec 错误 {code}")
                } else {
                    write!(f, "audiodec 错误 {code}：{message}")
                }
            }
        }
    }
}

impl std::error::Error for Error {}

/// 读取 DLL 的运行时 ABI 版本。
pub fn runtime_abi_version() -> i32 {
    unsafe { ffi::audio_decoder_abi_version() }
}

fn check(ctx: NonNull<ffi::AudioDecoderContext>, rc: i32) -> Result<(), Error> {
    if rc == ffi::OK {
        Ok(())
    } else {
        Err(api_error(ctx, rc))
    }
}

/// 把失败调用转成错误：必须在失败调用之后、任何其他 ctx 调用之前取 last_error。
fn api_error(ctx: NonNull<ffi::AudioDecoderContext>, rc: i32) -> Error {
    let code = ErrorCode::from_raw(rc).unwrap_or(ErrorCode::Unknown(rc));
    // last_error 指向库内缓冲，下一次对同一 ctx 调用后失效；这里立刻复制成 String。
    let message = unsafe {
        let ptr = ffi::audio_decoder_last_error(ctx.as_ptr());
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    Error::Api { code, message }
}

/// 只负责“创建后无论成功失败都 free 一次”的打开期守卫；打开完成后把句柄交给 AudiodecSource。
struct OpenGuard(Option<NonNull<ffi::AudioDecoderContext>>);

impl OpenGuard {
    fn new() -> Result<Self, Error> {
        NonNull::new(unsafe { ffi::audio_decoder_new() })
            .map(|ptr| Self(Some(ptr)))
            .ok_or(Error::NullContext)
    }

    fn ptr(&self) -> NonNull<ffi::AudioDecoderContext> {
        self.0.expect("打开期守卫的句柄已被取走")
    }

    fn into_inner(mut self) -> NonNull<ffi::AudioDecoderContext> {
        self.0.take().expect("打开期守卫的句柄已被取走")
    }

    fn pcm_format(&self) -> Result<PcmFormat, Error> {
        let ctx = self.ptr();
        let mut sample_rate = 0u32;
        let mut channels = 0u8;
        let mut bits_per_sample = 0u8;
        let mut valid_bits = 0u8;
        let mut sample_format_raw = 0u8;
        let mut channel_mask = 0u32;
        let rc = unsafe {
            ffi::audio_decoder_get_pcm_format(
                ctx.as_ptr(),
                &mut sample_rate,
                &mut channels,
                &mut bits_per_sample,
                &mut valid_bits,
                &mut sample_format_raw,
                &mut channel_mask,
            )
        };
        check(ctx, rc)?;
        let sample_format = match sample_format_raw {
            ffi::SAMPLE_FORMAT_INT => SampleFormat::Int,
            ffi::SAMPLE_FORMAT_FLOAT => SampleFormat::Float,
            other => return Err(Error::InvalidFormat(format!("未知 sample_format={other}"))),
        };
        if sample_rate == 0 || channels == 0 {
            return Err(Error::InvalidFormat(format!(
                "采样率或声道数无效：{sample_rate} Hz / {channels} 声道"
            )));
        }
        Ok(PcmFormat {
            sample_rate,
            channels,
            bits_per_sample,
            valid_bits,
            sample_format,
            channel_mask,
        })
    }

    fn total_frames(&self) -> Result<Option<u64>, Error> {
        let ctx = self.ptr();
        let mut frames = 0u64;
        let mut known = 0i32;
        let rc =
            unsafe { ffi::audio_decoder_get_total_frames(ctx.as_ptr(), &mut frames, &mut known) };
        check(ctx, rc)?;
        // known == 0 时 frames 未定义，不能读取；只有 known == 1 才返回值。
        match known {
            0 => Ok(None),
            1 => Ok(Some(frames)),
            other => Err(Error::InvalidFormat(format!(
                "unknown total_frames known={other}"
            ))),
        }
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        if let Some(ptr) = self.0.take() {
            // audio_decoder_free 内部会先 close，且对 NULL 免疫；这里句柄非空且只释放一次。
            unsafe { ffi::audio_decoder_free(ptr.as_ptr()) };
        }
    }
}

/// audiodec 解码源的安全句柄。
///
/// 保守线程策略：头文件明确要求“同一 ctx 不得并发使用，也不得跨线程迁移”，
/// 因此本类型是 `!Send + !Sync`（由 `PhantomData<*mut ()>` 强制），所有读写都要求 `&mut self`。
pub struct AudiodecSource {
    ctx: NonNull<ffi::AudioDecoderContext>,
    format: PcmFormat,
    total_frames: Option<u64>,
    eof: bool,
    _not_send_sync: PhantomData<*mut ()>,
}

impl AudiodecSource {
    /// 打开本地文件。路径按头文件要求编码为 UTF-8 C 字符串；失败时不会泄漏上下文。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let abi = runtime_abi_version();
        if abi != ffi::ABI_VERSION {
            return Err(Error::AbiMismatch {
                expected: ffi::ABI_VERSION,
                actual: abi,
            });
        }
        let path = path.as_ref();
        let Some(path_str) = path.to_str() else {
            return Err(Error::InvalidPath(path.display().to_string()));
        };
        let c_path = CString::new(path_str).map_err(|_| Error::InvalidPath(path_str.to_owned()))?;

        let guard = OpenGuard::new()?;
        let rc = unsafe { ffi::audio_decoder_open_file(guard.ptr().as_ptr(), c_path.as_ptr()) };
        check(guard.ptr(), rc)?;
        let format = guard.pcm_format()?;
        let total_frames = guard.total_frames()?;
        Ok(Self {
            ctx: guard.into_inner(),
            format,
            total_frames,
            eof: false,
            _not_send_sync: PhantomData,
        })
    }

    pub fn format(&self) -> PcmFormat {
        self.format
    }

    pub fn sample_rate(&self) -> u32 {
        self.format.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.format.channels
    }

    /// 总采样帧数；ABI 报告长度未知（known == 0）时为 `None`。
    pub fn total_frames(&self) -> Option<u64> {
        self.total_frames
    }

    /// 最近一次读取是否已经读到 EOF（返回 0 个元素）。
    pub fn is_eof(&self) -> bool {
        self.eof
    }

    pub fn state(&self) -> Result<DecoderState, Error> {
        let rc = unsafe { ffi::audio_decoder_get_state(self.ctx.as_ptr()) };
        match rc {
            ffi::STATE_CLOSED => Ok(DecoderState::Closed),
            ffi::STATE_OPENED => Ok(DecoderState::Opened),
            ffi::STATE_POISONED => Ok(DecoderState::Poisoned),
            other if other < 0 => Err(api_error(self.ctx, other)),
            _ => Err(Error::Unexpected("get_state 返回了未知状态码")),
        }
    }

    /// 读取 f32 交织元素；容量与返回值都以“元素”为单位（不是字节、不是帧）。
    /// EOF 返回 `Ok(0)` 并置 `is_eof()`；正常数据返回声道数的整数倍。
    pub fn read_f32(&mut self, out: &mut [f32]) -> Result<usize, Error> {
        let channels = self.format.channels;
        if out.len() < usize::from(channels) {
            return Err(Error::BufferTooSmall {
                capacity: out.len(),
                channels,
            });
        }
        let mut written = 0usize;
        let rc = unsafe {
            ffi::audio_decoder_read_f32(
                self.ctx.as_ptr(),
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            )
        };
        check(self.ctx, rc)?;
        if written > out.len() {
            return Err(Error::Unexpected("read_f32 写出的元素数超过缓冲区容量"));
        }
        if written % usize::from(channels) != 0 {
            return Err(Error::Unexpected("read_f32 写出的元素数不是声道数的整数倍"));
        }
        self.eof = written == 0;
        Ok(written)
    }

    /// 定位到第 `frame` 个采样帧，返回 DLL 报告的实际落点（超出末尾时由 DLL 钳制）。
    pub fn seek(&mut self, frame: u64) -> Result<u64, Error> {
        let mut actual = 0u64;
        let rc = unsafe { ffi::audio_decoder_seek(self.ctx.as_ptr(), frame, &mut actual) };
        check(self.ctx, rc)?;
        self.eof = false;
        Ok(actual)
    }

    /// 当前位置（采样帧）。
    pub fn position(&mut self) -> Result<u64, Error> {
        let mut frame = 0u64;
        let rc = unsafe { ffi::audio_decoder_get_position(self.ctx.as_ptr(), &mut frame) };
        check(self.ctx, rc)?;
        Ok(frame)
    }

    /// 关闭并释放解码资源；ABI 保证幂等。
    pub fn close(&mut self) -> Result<(), Error> {
        let rc = unsafe { ffi::audio_decoder_close(self.ctx.as_ptr()) };
        check(self.ctx, rc)?;
        self.eof = false;
        Ok(())
    }
}

impl Drop for AudiodecSource {
    fn drop(&mut self) {
        // audio_decoder_free 内部先 close；这是句柄唯一的释放点，结构体不可 Clone/Copy。
        unsafe { ffi::audio_decoder_free(self.ctx.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    const SR: u32 = 44_100;
    const WAV_FRAMES: usize = 11_025;
    const FLAC_BLOCK: usize = 1_000;
    const FLAC_FRAMES: usize = 2_000;
    // 极小测试夹具：MP3 为 0.4s 44.1kHz 立体声 440Hz 正弦（Windows Media Foundation 编码）；
    // AAC 为 FFmpeg 编码的公开 AAC-LC ADTS 样本前 4 帧（每帧 1024 样本）。
    const MP3_FIXTURE: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/audiodec/sample_44100_stereo.mp3"
    ));
    const AAC_FIXTURE: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/audiodec/sample_44100_stereo.aac"
    ));

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("dm-audiodec-ffi-{}-{tag}-{id}", std::process::id()));
            if path.exists() {
                fs::remove_dir_all(&path).unwrap();
            }
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn normalized(pcm: &[i16]) -> Vec<f32> {
        pcm.iter().map(|&s| f32::from(s) / 32768.0).collect()
    }

    fn wav_pcm() -> Vec<i16> {
        let mut pcm = Vec::with_capacity(WAV_FRAMES * 2);
        for i in 0..WAV_FRAMES {
            let t = i as f64 / SR as f64;
            let l = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.25 * 32767.0;
            let r = (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.10 * 32767.0;
            pcm.push(l.round() as i16);
            pcm.push(r.round() as i16);
        }
        pcm
    }

    fn write_wav(path: &Path) -> Vec<f32> {
        let pcm = wav_pcm();
        let data_len = (pcm.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + pcm.len() * 2);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&2u16.to_le_bytes()); // channels
        out.extend_from_slice(&SR.to_le_bytes());
        out.extend_from_slice(&(SR * 4).to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in &pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, out).unwrap();
        normalized(&pcm)
    }

    fn flac_pcm() -> Vec<i16> {
        let mut pcm = Vec::with_capacity(FLAC_FRAMES * 2);
        for i in 0..FLAC_FRAMES {
            let t = i as f64 / SR as f64;
            let l = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.25 * 32767.0;
            let r = (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.10 * 32767.0;
            pcm.push(l.round() as i16);
            pcm.push(r.round() as i16);
        }
        pcm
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

    /// 手写一个最小合法 FLAC：STREAMINFO + 2 个 VERBATIM 帧，无 MD5（全零表示未计算）。
    fn write_flac(path: &Path) -> Vec<f32> {
        let pcm = flac_pcm();
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        out.extend_from_slice(&[0x80, 0, 0, 34]); // last STREAMINFO, length 34
        out.extend_from_slice(&(FLAC_BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&(FLAC_BLOCK as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]); // min/max frame size unknown
        let packed = (u64::from(SR) << 44)
            | (1u64 << 41) // 2 channels
            | (15u64 << 36) // 16 bits
            | FLAC_FRAMES as u64;
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0u8; 16]); // MD5 unspecified
        for frame_idx in 0..(FLAC_FRAMES / FLAC_BLOCK) {
            let mut hdr = vec![
                0xFF,
                0xF8,
                0x79, // blocksize code 0111, sample rate code 1001 (44.1k)
                0x18, // stereo independent, 16-bit
                frame_idx as u8,
                0x03,
                0xE7, // blocksize - 1 = 999
            ];
            let crc8 = flac_crc8(&hdr);
            hdr.push(crc8);
            let mut frame = hdr;
            let start = frame_idx * FLAC_BLOCK;
            for ch in 0..2 {
                frame.push(0x02); // VERBATIM subframe
                for i in 0..FLAC_BLOCK {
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

    /// 合法 ADTS 头 + 20 字节全零负载：open 成功，read 返回 AAC:read:invalid_data。
    fn write_bad_aac_error_sample(path: &Path) {
        let mut frame = vec![0xFF, 0xF1, 0x50, 0x80, 0x03, 0x7F, 0xFC];
        frame.extend_from_slice(&[0u8; 20]);
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&frame);
        }
        fs::write(path, data).unwrap();
    }

    fn write_fixture(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn assert_f32_eq(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            assert!((a - e).abs() <= 1e-6, "元素 {i}: 实际 {a}，期望 {e}");
        }
    }

    fn read_all(src: &mut AudiodecSource, capacity: usize) -> Vec<f32> {
        let mut all = Vec::new();
        let mut buf = vec![0f32; capacity];
        loop {
            let n = src.read_f32(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
        }
        all
    }

    /// 一次 read 可能只返回一部分（例如 Seek 后先返回一帧），这里循环读满指定帧数。
    fn read_frames(src: &mut AudiodecSource, frames: usize) -> Vec<f32> {
        let channels = usize::from(src.channels());
        let need = frames * channels;
        let mut out = Vec::with_capacity(need);
        let mut buf = vec![0f32; need];
        while out.len() < need {
            let remaining = need - out.len();
            let n = src.read_f32(&mut buf[..remaining]).unwrap();
            assert!(
                n > 0,
                "读取 {frames} 帧时提前遇到 EOF（已得 {} 帧）",
                out.len() / channels
            );
            out.extend_from_slice(&buf[..n]);
        }
        out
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

    #[cfg(windows)]
    fn assert_handles_stable(label: &str, before: u32, after: u32) {
        let delta = after.saturating_sub(before);
        eprintln!("{label}: 句柄数 {before} -> {after}（+{delta}）");
        assert!(
            delta <= 16,
            "{label}: 进程句柄数从 {before} 增到 {after}（+{delta}，允许 +16）"
        );
    }

    #[test]
    fn dll_abi_version_is_1() {
        assert_eq!(ffi::ABI_VERSION, 1);
        assert_eq!(runtime_abi_version(), ffi::ABI_VERSION);
    }

    #[test]
    fn wav_open_read_and_format() {
        let dir = TempDir::new("wav");
        let path = dir.path().join("tone.wav");
        let expected = write_wav(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        assert_eq!(
            src.format(),
            PcmFormat {
                sample_rate: SR,
                channels: 2,
                bits_per_sample: 16,
                valid_bits: 16,
                sample_format: SampleFormat::Int,
                channel_mask: 0,
            }
        );
        assert_eq!(src.sample_rate(), SR);
        assert_eq!(src.channels(), 2);
        assert_eq!(src.total_frames(), Some(WAV_FRAMES as u64));
        assert_eq!(src.state().unwrap(), DecoderState::Opened);
        assert!(!src.is_eof());

        let actual = read_all(&mut src, 4096);
        assert_f32_eq(&actual, &expected);
        assert!(src.is_eof());
        assert_eq!(src.position().unwrap(), WAV_FRAMES as u64);
    }

    #[test]
    fn flac_open_read_and_format() {
        let dir = TempDir::new("flac");
        let path = dir.path().join("tone.flac");
        let expected = write_flac(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        assert_eq!(src.sample_rate(), SR);
        assert_eq!(src.channels(), 2);
        assert_eq!(src.format().bits_per_sample, 16);
        assert_eq!(src.format().valid_bits, 16);
        assert_eq!(src.format().sample_format, SampleFormat::Int);
        assert_eq!(src.total_frames(), Some(FLAC_FRAMES as u64));
        let actual = read_all(&mut src, 4000);
        assert_f32_eq(&actual, &expected);
        assert!(src.is_eof());
        assert_eq!(src.position().unwrap(), FLAC_FRAMES as u64);
    }

    #[test]
    fn mp3_open_read_and_seek() {
        let dir = TempDir::new("mp3");
        let path = write_fixture(&dir, "tone.mp3", MP3_FIXTURE);
        let mut src = AudiodecSource::open(&path).unwrap();
        assert_eq!(src.sample_rate(), SR);
        assert_eq!(src.channels(), 2);
        assert_eq!(src.format().sample_format, SampleFormat::Float);
        assert_eq!(src.format().bits_per_sample, 32);
        assert_eq!(src.format().valid_bits, 32);
        assert_eq!(src.total_frames(), None, "无索引 MP3 的 known 应为 0");

        let actual = read_all(&mut src, 4096);
        assert_eq!(actual.len() % 2, 0);
        let frames = actual.len() / 2;
        assert!(frames > 10_000, "MP3 解码帧数异常：{frames}");
        let peak = actual.iter().fold(0f32, |m, &v| m.max(v.abs()));
        assert!((0.2..0.4).contains(&peak), "MP3 峰值异常：{peak}");
        assert!(src.is_eof());
        assert_eq!(src.position().unwrap(), frames as u64);

        for target in [0u64, 1000, 500, 3000] {
            assert_eq!(src.seek(target).unwrap(), target);
            assert_eq!(src.position().unwrap(), target);
            assert!(!src.is_eof());
            let mut buf = [0f32; 512];
            assert!(src.read_f32(&mut buf).unwrap() > 0);
        }
    }

    #[test]
    fn aac_lc_adts_open_read_and_seek() {
        let dir = TempDir::new("aac");
        let path = write_fixture(&dir, "tone.aac", AAC_FIXTURE);
        let mut src = AudiodecSource::open(&path).unwrap();
        assert_eq!(src.sample_rate(), SR);
        assert_eq!(src.channels(), 2);
        assert_eq!(src.format().sample_format, SampleFormat::Float);
        assert_eq!(src.total_frames(), None, "ADTS AAC 的 known 应为 0");

        let actual = read_all(&mut src, 4096);
        assert_eq!(actual.len() / 2, 4096, "4 个 ADTS 帧应解出 4096 采样帧");
        let peak = actual.iter().fold(0f32, |m, &v| m.max(v.abs()));
        assert!(peak > 0.4, "AAC 峰值异常：{peak}");
        assert!(src.is_eof());
        assert_eq!(src.position().unwrap(), 4096);

        for target in [0u64, 1000, 2048] {
            assert_eq!(src.seek(target).unwrap(), target);
            assert_eq!(src.position().unwrap(), target);
            assert!(!src.is_eof());
            let mut buf = [0f32; 512];
            assert!(src.read_f32(&mut buf).unwrap() > 0);
        }
    }

    #[test]
    fn continuous_read_until_eof_chunk_boundaries() {
        let dir = TempDir::new("eof");
        let path = dir.path().join("tone.wav");
        let expected = write_wav(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        let mut all = Vec::new();
        // 4097 不是声道数 2 的整数倍，验证库只返回整帧、不返半帧。
        let mut buf = vec![0f32; 4097];
        let mut zero_reads = 0;
        for _ in 0..20 {
            let n = src.read_f32(&mut buf).unwrap();
            assert!(n <= buf.len());
            assert_eq!(n % 2, 0);
            if n == 0 {
                zero_reads += 1;
                assert!(src.is_eof());
                assert_eq!(src.read_f32(&mut buf).unwrap(), 0);
                assert!(src.is_eof());
                break;
            }
            assert!(!src.is_eof());
            all.extend_from_slice(&buf[..n]);
        }
        assert_eq!(zero_reads, 1, "EOF 边沿只应出现一次零读取并保持");
        assert_eq!(all.len(), WAV_FRAMES * 2);
        assert_f32_eq(&all, &expected);
        assert_eq!(src.position().unwrap(), WAV_FRAMES as u64);

        // 容量不足一个采样帧时在跨 FFI 前拒绝，且不得改动缓冲区。
        let mut tiny = [123.0f32];
        let err = src.read_f32(&mut tiny).unwrap_err();
        assert_eq!(
            err,
            Error::BufferTooSmall {
                capacity: 1,
                channels: 2
            }
        );
        assert_eq!(tiny[0], 123.0);
        let err = src.read_f32(&mut []).unwrap_err();
        assert_eq!(
            err,
            Error::BufferTooSmall {
                capacity: 0,
                channels: 2
            }
        );
    }

    #[test]
    fn multiple_seeks_return_actual_frames_and_pcm() {
        let dir = TempDir::new("wav-seek");
        let path = dir.path().join("tone.wav");
        let expected = write_wav(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        for target in [5000u64, 100, 11_000, 0, 5000, 777] {
            let actual = src.seek(target).unwrap();
            assert_eq!(actual, target);
            assert_eq!(src.position().unwrap(), target);
            assert!(!src.is_eof());
            let block = read_frames(&mut src, 8);
            let start = target as usize * 2;
            assert_f32_eq(&block, &expected[start..start + 16]);
            assert_eq!(src.position().unwrap(), target + 8);
        }
        // 越界 Seek 被钳到总帧数，随后读取 EOF；再 Seek 回去能重新读出数据。
        assert_eq!(src.seek(999_999).unwrap(), WAV_FRAMES as u64);
        assert_eq!(src.position().unwrap(), WAV_FRAMES as u64);
        let mut buf = [0f32; 8];
        assert_eq!(src.read_f32(&mut buf).unwrap(), 0);
        assert!(src.is_eof());
        assert_eq!(src.seek(0).unwrap(), 0);
        assert!(!src.is_eof());
        let block = read_frames(&mut src, 4);
        assert_f32_eq(&block, &expected[..8]);
    }

    #[test]
    fn flac_multiple_seeks_match_actual_frames_and_pcm() {
        let dir = TempDir::new("flac-seek");
        let path = dir.path().join("tone.flac");
        let expected = write_flac(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        for target in [1500u64, 0, 999, 1000, 1996, 50, 1000] {
            assert_eq!(src.seek(target).unwrap(), target);
            assert_eq!(src.position().unwrap(), target);
            assert!(!src.is_eof());
            let block = read_frames(&mut src, 4);
            let start = target as usize * 2;
            assert_f32_eq(&block, &expected[start..start + 8]);
            assert_eq!(src.position().unwrap(), target + 4);
        }
        assert_eq!(src.seek(50_000).unwrap(), FLAC_FRAMES as u64);
        let mut buf = [0f32; 4];
        assert_eq!(src.read_f32(&mut buf).unwrap(), 0);
        assert!(src.is_eof());
        assert_eq!(src.seek(1000).unwrap(), 1000);
        let block = read_frames(&mut src, 2);
        assert_f32_eq(&block, &expected[2000..2004]);
    }

    #[test]
    fn invalid_inputs_are_rejected_without_fallback() {
        let dir = TempDir::new("invalid");

        let err = AudiodecSource::open(dir.path().join("missing.wav"))
            .err()
            .unwrap();
        assert_eq!(err.code(), Some(ErrorCode::IoError), "{err}");
        assert!(matches!(&err, Error::Api { message, .. } if !message.is_empty()));

        let random_path = dir.path().join("random.bin");
        let random: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        fs::write(&random_path, random).unwrap();
        let err = AudiodecSource::open(&random_path).err().unwrap();
        assert_eq!(err.code(), Some(ErrorCode::Unsupported), "{err}");
        assert!(matches!(&err, Error::Api { message, .. } if message.starts_with("PROBE:")));

        let ogg_path = dir.path().join("fake.ogg");
        let mut fake_ogg = b"OggS".to_vec();
        fake_ogg.resize(128, 0);
        fs::write(&ogg_path, fake_ogg).unwrap();
        let err = AudiodecSource::open(&ogg_path).err().unwrap();
        assert_eq!(err.code(), Some(ErrorCode::Unsupported), "{err}");
        assert!(matches!(&err, Error::Api { message, .. } if message.contains("PROBE:")));

        let empty_path = dir.path().join("empty.wav");
        fs::write(&empty_path, []).unwrap();
        let err = AudiodecSource::open(&empty_path).err().unwrap();
        assert!(
            matches!(
                err.code(),
                Some(ErrorCode::InvalidData | ErrorCode::Unsupported | ErrorCode::IoError)
            ),
            "{err}"
        );

        let nul_path = Path::new("bad\0.wav");
        assert!(matches!(
            AudiodecSource::open(nul_path).err().unwrap(),
            Error::InvalidPath(_)
        ));
    }

    #[test]
    fn close_is_idempotent_and_blocks_further_reads() {
        let dir = TempDir::new("close");
        let path = dir.path().join("tone.wav");
        write_wav(&path);
        let mut src = AudiodecSource::open(&path).unwrap();
        let mut buf = [0f32; 16];
        assert_eq!(src.read_f32(&mut buf).unwrap(), 16);
        src.close().unwrap();
        assert_eq!(src.state().unwrap(), DecoderState::Closed);
        src.close().unwrap();
        assert_eq!(src.state().unwrap(), DecoderState::Closed);

        let err = src.read_f32(&mut buf).unwrap_err();
        assert_eq!(err.code(), Some(ErrorCode::NotOpen), "{err}");
        assert!(matches!(&err, Error::Api { message, .. } if !message.is_empty()));
        let err = src.seek(0).unwrap_err();
        assert_eq!(err.code(), Some(ErrorCode::NotOpen), "{err}");
        let err = src.position().unwrap_err();
        assert_eq!(err.code(), Some(ErrorCode::NotOpen), "{err}");
        assert!(!src.is_eof());
        // 离开作用域后 Drop 调 audio_decoder_free；此前的显式 close 是幂等的。
    }

    #[test]
    fn repeated_open_close_drop_releases_handles() {
        let dir = TempDir::new("repeat");
        let path = dir.path().join("tone.wav");
        write_wav(&path);
        for _ in 0..3 {
            let mut src = AudiodecSource::open(&path).unwrap();
            let mut buf = [0f32; 64];
            src.read_f32(&mut buf).unwrap();
            src.close().unwrap();
        }
        let before = process_handle_count();
        for _ in 0..80 {
            let mut src = AudiodecSource::open(&path).unwrap();
            let mut buf = [0f32; 64];
            assert_eq!(src.read_f32(&mut buf).unwrap(), 64);
            src.close().unwrap();
            src.close().unwrap();
            drop(src);
        }
        let after = process_handle_count();
        assert_handles_stable("重复打开/关闭/释放", before, after);
    }

    #[test]
    fn frequent_context_create_destroy() {
        let dir = TempDir::new("churn");
        let path = dir.path().join("tone.wav");
        write_wav(&path);
        for _ in 0..3 {
            drop(AudiodecSource::open(&path).unwrap());
        }
        let before = process_handle_count();
        for _ in 0..500 {
            let src = AudiodecSource::open(&path).unwrap();
            drop(src);
        }
        let after = process_handle_count();
        assert_handles_stable("频繁创建/销毁上下文", before, after);
    }

    #[test]
    fn decode_error_path_releases_resources() {
        let dir = TempDir::new("decode-err");
        let bad_aac = dir.path().join("bad.aac");
        write_bad_aac_error_sample(&bad_aac);

        let mut src = AudiodecSource::open(&bad_aac).unwrap();
        let mut buf = [0f32; 1024];
        let err = src.read_f32(&mut buf).unwrap_err();
        assert_eq!(err.code(), Some(ErrorCode::InvalidData), "{err}");
        assert!(
            matches!(&err, Error::Api { message, .. } if message.contains("AAC:read:invalid_data"))
        );
        assert!(src.state().is_ok());
        drop(src);

        for _ in 0..3 {
            let mut src = AudiodecSource::open(&bad_aac).unwrap();
            let err = src.read_f32(&mut buf).unwrap_err();
            assert_eq!(err.code(), Some(ErrorCode::InvalidData));
            let _ = AudiodecSource::open(dir.path().join("missing.wav")).err();
        }
        let before = process_handle_count();
        for _ in 0..100 {
            let mut src = AudiodecSource::open(&bad_aac).unwrap();
            let err = src.read_f32(&mut buf).unwrap_err();
            assert_eq!(err.code(), Some(ErrorCode::InvalidData));
            drop(src);
            let err = AudiodecSource::open(dir.path().join("missing.wav"))
                .err()
                .unwrap();
            assert_eq!(err.code(), Some(ErrorCode::IoError));
        }
        let after = process_handle_count();
        assert_handles_stable("解码错误与打开失败路径", before, after);
    }
}
