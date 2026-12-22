//! audiodec v1.8.0（ABI 1）二进制与头文件入库校验。
//!
//! 这一阶段只校验“文件在、哈希对、DLL 能被系统加载并报出 ABI 1”，
//! FFI 封装与解码行为放在后续提交。

use std::path::PathBuf;

use sha2::{Digest, Sha256};

const DLL_SHA256: &str = "05cad00972d3cae873071d42fd82d4f172a15ce559f9d2c276510014c1f48989";
const HEADER_SHA256: &str = "c2b84c239aac3eadf12ea64fdaaf52f80390c15fa98450427437898da834fb15";

fn native_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("native").join("audiodec").join("win-x64")
}

fn sha256_hex(path: &PathBuf) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()));
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn vendored_dll_and_header_match_v1_8_0_release() {
    let dir = native_dir();
    assert_eq!(sha256_hex(&dir.join("audiodec_ffi.dll")), DLL_SHA256);
    assert_eq!(sha256_hex(&dir.join("audio_decoder.h")), HEADER_SHA256);
}

#[test]
fn runtime_reports_abi_1() {
    unsafe extern "C" {
        fn audio_decoder_abi_version() -> i32;
    }
    let abi = unsafe { audio_decoder_abi_version() };
    assert_eq!(abi, 1, "audiodec ABI 版本应为 1，实际 {abi}");
}