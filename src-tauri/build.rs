use std::path::Path;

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

    tauri_build::build()
}
