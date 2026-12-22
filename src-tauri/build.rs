use std::path::{Path, PathBuf};

fn main() {
    // 版本号唯一来源是仓库根目录的 VERSION，这里在编译期把它和 Cargo.toml、
    // tauri.conf.json 对一遍，对不上直接编译失败——绝不允许三个地方各写一份。
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("找不到仓库根目录").to_path_buf();

    let ver_file = root.join("VERSION");
    println!("cargo:rerun-if-changed={}", ver_file.display());
    let version = std::fs::read_to_string(&ver_file).map(|s| s.trim().to_string()).unwrap_or_default();
    assert!(!version.is_empty(), "VERSION 文件缺失或为空：{}", ver_file.display());

    let cargo_ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    assert!(version == cargo_ver, "版本号不一致：VERSION={version}，Cargo.toml={cargo_ver}");

    let conf = root.join("src-tauri").join("tauri.conf.json");
    println!("cargo:rerun-if-changed={}", conf.display());
    let conf_txt = std::fs::read_to_string(&conf).unwrap_or_default();
    let conf_ver = conf_txt
        .lines()
        .find_map(|l| l.strip_prefix("  \"version\": ").map(|r| r.trim_end_matches(',').trim_matches('"')));
    assert!(
        conf_ver == Some(version.as_str()),
        "版本号不一致：VERSION={version}，tauri.conf.json={:?}",
        conf_ver
    );

    link_audiodec(&root);

    tauri_build::build()
}

/// audiodec v1.8.0（ABI 1）：唯一的正式解码器。
///
/// 只链接导入库还不够：Windows 运行时按 exe 所在目录找 DLL，而 `cargo run`、
/// release exe、测试可执行文件落在不同目录，所以这里把 DLL 同步到 profile 根、
/// `deps\` 和当前 OUT_DIR。DLL 缺失时链接期就会失败，不会拖到运行时才报错。
fn link_audiodec(root: &Path) {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = root.join("src-tauri").join("native").join("audiodec").join("win-x64");
    let dll = dir.join("audiodec_ffi.dll");
    for watch in [dll.clone(), dir.join("audiodec_ffi.dll.lib"), dir.join("audio_decoder.h")] {
        println!("cargo:rerun-if-changed={}", watch.display());
    }
    assert!(dll.is_file(), "缺少 audiodec DLL：{}", dll.display());

    let out_dir = std::env::var("OUT_DIR").expect("缺少 OUT_DIR");
    // 发布包给的是 `audiodec_ffi.dll.lib`；rustc 的 `link-lib` 只认 `audiodec_ffi.lib`，
    // 所以复制成标准名放进 OUT_DIR，仓库里仍保留发布包原始文件名。
    let link_dir = Path::new(&out_dir).join("audiodec");
    std::fs::create_dir_all(&link_dir).expect("建 audiodec 链接目录失败");
    std::fs::copy(dir.join("audiodec_ffi.dll.lib"), link_dir.join("audiodec_ffi.lib"))
        .expect("准备 audiodec 导入库失败");
    println!("cargo:rustc-link-search=native={}", link_dir.display());
    println!("cargo:rustc-link-lib=dylib=audiodec_ffi");

    let profile_dir = Path::new(&out_dir)
        .ancestors()
        .nth(4)
        .expect("OUT_DIR 结构异常，找不到 target 下的 profile 目录");
    // OUT_DIR：当前 Cargo 会把集成测试可执行文件放到这里；profile 根：直接运行 exe；
    // deps：传统测试/基准产物目录。三处都放一份，保证任何入口都能加载到同版本 DLL。
    for target in [
        profile_dir.to_path_buf(),
        profile_dir.join("deps"),
        PathBuf::from(&out_dir),
    ] {
        let dst = target.join("audiodec_ffi.dll");
        let fresh = std::fs::read(&dll).ok() == std::fs::read(&dst).ok() && dst.is_file();
        if !fresh {
            std::fs::create_dir_all(&target).expect("建输出目录失败");
            std::fs::copy(&dll, &dst).expect("复制 audiodec DLL 失败");
        }
    }
}
