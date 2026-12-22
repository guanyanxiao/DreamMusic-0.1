//! audiodec v1.8.0（ABI 1）的原始 C 声明。
//!
//! 逐项对照 `native/audiodec/win-x64/audio_decoder.h` 手写，不使用 bindgen。
//! 本模块只声明 ABI，不负责资源管理；安全封装见上层 `audiodec` 模块。
#![allow(dead_code)] // open_memory / open_stream / read_i16 / read_i32 保留 ABI 完整声明

use std::ffi::{c_char, c_void};

/// `AUDIO_DECODER_ABI_VERSION`
pub const ABI_VERSION: i32 = 1;

/// 返回码：0 表示成功；EOF 不是错误。
pub const OK: i32 = 0;
pub const INVALID_DATA: i32 = -1;
pub const UNSUPPORTED: i32 = -2;
pub const IO_ERROR: i32 = -3;
pub const OUT_OF_MEMORY: i32 = -4;
pub const NULL_PTR: i32 = -5;
pub const NOT_OPEN: i32 = -6;
pub const INVALID_ARG: i32 = -7;
pub const LIMIT_EXCEEDED: i32 = -8;
pub const INTERNAL: i32 = -9;

/// `audio_decoder_get_state` 返回值。
pub const STATE_CLOSED: i32 = 0;
pub const STATE_OPENED: i32 = 1;
pub const STATE_POISONED: i32 = 2;

/// `audio_decoder_get_pcm_format` 的 sample_format 取值。
pub const SAMPLE_FORMAT_INT: u8 = 0;
pub const SAMPLE_FORMAT_FLOAT: u8 = 1;

/// 不透明句柄；布局由 DLL 内部管理。
#[repr(C)]
pub struct AudioDecoderContext {
    _private: [u8; 0],
}

/// 流式读回调；仅 `audio_decoder_open_stream` 使用。
pub type AudioDecoderReadFn =
    Option<unsafe extern "C" fn(user: *mut c_void, buf: *mut u8, len: usize) -> usize>;

unsafe extern "C" {
    pub fn audio_decoder_new() -> *mut AudioDecoderContext;
    pub fn audio_decoder_free(ctx: *mut AudioDecoderContext);

    pub fn audio_decoder_open_file(ctx: *mut AudioDecoderContext, path_utf8: *const c_char) -> i32;
    pub fn audio_decoder_open_memory(
        ctx: *mut AudioDecoderContext,
        data: *const u8,
        len: usize,
    ) -> i32;
    pub fn audio_decoder_open_stream(
        ctx: *mut AudioDecoderContext,
        read_fn: AudioDecoderReadFn,
        user: *mut c_void,
    ) -> i32;

    pub fn audio_decoder_close(ctx: *mut AudioDecoderContext) -> i32;

    pub fn audio_decoder_read(
        ctx: *mut AudioDecoderContext,
        buffer: *mut i16,
        buffer_capacity_elems: usize,
        elems_written: *mut usize,
    ) -> i32;
    pub fn audio_decoder_read_i32(
        ctx: *mut AudioDecoderContext,
        buffer: *mut i32,
        buffer_capacity_elems: usize,
        elems_written: *mut usize,
    ) -> i32;
    pub fn audio_decoder_read_f32(
        ctx: *mut AudioDecoderContext,
        buffer: *mut f32,
        buffer_capacity_elems: usize,
        elems_written: *mut usize,
    ) -> i32;

    pub fn audio_decoder_seek(
        ctx: *mut AudioDecoderContext,
        frame: u64,
        actual_frame: *mut u64,
    ) -> i32;
    pub fn audio_decoder_get_position(ctx: *mut AudioDecoderContext, frame: *mut u64) -> i32;
    pub fn audio_decoder_get_total_frames(
        ctx: *mut AudioDecoderContext,
        frames: *mut u64,
        known: *mut i32,
    ) -> i32;
    pub fn audio_decoder_get_pcm_format(
        ctx: *mut AudioDecoderContext,
        sample_rate: *mut u32,
        channels: *mut u8,
        bits_per_sample: *mut u8,
        valid_bits: *mut u8,
        sample_format: *mut u8,
        channel_mask: *mut u32,
    ) -> i32;

    pub fn audio_decoder_get_state(ctx: *mut AudioDecoderContext) -> i32;
    pub fn audio_decoder_last_error(ctx: *mut AudioDecoderContext) -> *const c_char;
    pub fn audio_decoder_abi_version() -> i32;
}
