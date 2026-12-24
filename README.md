# 梦之音乐 · DreamMusic

Windows 桌面音乐播放器。宿主是 **Rust + Tauri 2**（窗口、WebView2 承载、前后端通信），
界面层沿用纯前端（HTML/CSS/JS）的 `wwwroot`，原样不改；音频与曲库这一层在 Rust 侧实现。

## 目录

| 路径 | 作用 |
|---|---|
| `src-tauri` | **应用本体**：Rust 宿主（开窗、`chrome.webview` 兼容层、命令分派、系统背景层） |
| `src/DreamMusic.Shell/wwwroot` | 界面层：页面、主题、歌词、频谱、动效（原文件，不改） |
| `installer` | Inno Setup 安装包脚本与许可协议文本 |
| `.github/workflows` | 构建与打包流程 |
| `docs` | 命令对照台帐、变更台帐 |
| `src/DreamMusic.Core`、`src/DreamMusic.Desktop`、`src/DreamMusic.Shell/*.cs`、`src/DreamMusic.UI`、`src/DreamMusic.Android` | **旧 C# 版本**的源码，仅作历史保留，不参与当前构建 |

## 环境

- Rust stable（装好 `rustup` 即可）
- WebView2 运行时（Win11 自带，Win10 可能需要装；安装包在缺失时会调用微软官方引导器安装）
- 不需要 .NET SDK，也不需要 .NET 桌面运行时

## 运行

```
cargo run --manifest-path src-tauri/Cargo.toml
```

## 打包

```
cargo build --release --manifest-path src-tauri/Cargo.toml
```

产物是 `src-tauri/target/release/dreammusic.exe`，以及它旁边的两个运行时 DLL：
`audiodec_ffi.dll`、`WebView2Loader.dll`（`build.rs` 会自动复制）。界面资源在编译期嵌进 exe，
不需要 `wwwroot` 目录；发布时 exe 和这两个 DLL 要放在一起。

安装包用 `installer/DreamMusic.iss` 编译：

```
ISCC /DMyAppVersion=<VERSION> /DMyAppVersionWin=<VERSION>.0 installer\DreamMusic.iss
```

## 版本号

唯一来源是仓库根的 `VERSION` 文件。`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`、
安装包参数都必须与它一致；工作流会先校验，不一致直接失败。
