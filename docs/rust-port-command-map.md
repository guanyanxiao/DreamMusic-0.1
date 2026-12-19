# Rust 移植：命令对照台帐

> 目的：把 C# 版 `PlayerBridge.cs` 的每一条前端命令，落到 Rust 侧的一个 `match` 分支上，
> 一条都不许漏、也不许凭空多。本文件是这张对照表的唯一出处，随移植进度更新。

## 一、边界：什么不变

| 项 | 处理 |
| --- | --- |
| 界面 `src/DreamMusic.Shell/wwwroot` | **原文件，一行不改** |
| 前端 → 后端 | `chrome.webview.postMessage({cmd, ...})`，19 个调用点 |
| 后端 → 前端 | `PostWebMessageAsJson({type, ...})`，前端 `addEventListener('message')` |
| C# 接收入口 | `PlayerBridge.cs` 唯一一处，对应 Rust `bridge_msg` |

Rust 侧只做一层转接：`{cmd}` 进来，`{type}` 出去。界面不知道后面换了谁，这是"界面不变"能成立的前提。

## 二、命令总量

- C# 侧 `case` 语句：**67 处**
- 去重后唯一命令：**62 条**（`play`/`pause`/`next`/`prev`/`seek` 各出现两次，另有 `a`/`b` 这类单字母别名）
- 全部 62 条如下，按域分组，状态列以本文件为准。

### 已接通（20）

| 命令 | 行为 |
| --- | --- |
| `close` | 关窗即退出进程 |
| `min` | 最小化 |
| `max` | 最大化 / 还原（读当前状态切换） |
| `window` | 按 `action` 分派：`min` `mini` `max` `close` |
| `drag` | 标题栏按住 → 系统原生拖动（无边框窗口不加这条拖不动） |
| `backdrop` | 系统背景层：`glass`（透明）/`mica`/`none`，见 `src/backdrop.rs` |
| `ready` | 回灌版本、音效出厂值、偏好、窗口状态、统计（先给空账本）、曲库 |
| `open-folder` | 系统文件夹选择器 → 递归扫音频 → 替换曲库，并把队列摆成整个曲库 |
| `open-files` | 系统文件多选 → 只换播放队列，不动曲库 |
| `rescan` | 按上次记住的目录重扫 |
| `select` | 点队列第 N 首（`value`），回 `queue` + `track` |
| `queue` | `indices` 是曲库下标，换一队歌并回灌 |
| `play` / `pause` | 设为播放 / 暂停（`set_playing`），暂停保留位置，不是重头 |
| `toggle` | 播放/暂停切换；还没装载过就播当前选中项（`library::play_current`） |
| `next` / `prev` | 队列内前后换一首，到头绕回另一头，装载即开声 |
| `seek` | `value` 毫秒；回一条带 `sid` 的 `state`，之后 `pos` 一律带同一 `sid` |
| `volume` | `value` 0–100，直接给输出链的音量 |
| `prefs` | `patch` 逐键改偏好 → 落 `prefs.json` → 回灌 `prefs`（含运行时现读注册表得到的 `autoStart`）＋中文 toast |
| `stats` | 回灌听歌账本快照（`todaySeconds`/`weekSeconds`/`totalSeconds`/`trackCount`/`days`/`artists`/`tracks`） |

`mini` 语义与 C# 一致：记下原位置尺寸 → 缩到 780×540（最小 520×360）→ 再点一次还原并恢复最小 1120×720。

曲库落盘在 `%APPDATA%\DreamMusic\library.json`（只存扫过的目录）；曲目缓存落 `library-cache.json`，
启动先吃缓存再按 `scanOnStart` 决定是否后台重扫；偏好 `prefs.json`、账本 `stats.json`、续播 `session.json` 同目录。
封面在扫盘时缩成 96px jpeg（data URL）随 `library` 一起送，列表不必逐行往返要封面。

**宿主→界面的事件通道要显式授权**：Tauri 2 的 ACL 默认拒绝 `event|listen`（实测报
`Command plugin:event|listen not allowed by ACL`，表现就是界面收不到任何回灌、像死了一样）。
`src-tauri/capabilities/main.json` 给主窗口开 `core:default` 之后才通。

### 待接通（42）

**播放控制（5）**：`track-end` `speed` `sleep` `session-clear` `clear`

**窗口与外观（5）**：`win-state` `win-assoc` `win-open-defaults` `mini` `mini-bar`

**媒体库（7）**：`all-tracks` `play-lib` `play-mode` `reveal` `reveal-path` `open-url` `dupes`

**队列（3）**：`queue-insert` `queue-sort` `cancel`

**歌词（8）**：`lyric` `lyric-custom` `lyricOffset` `lyric-order` `lyric-src-list` `lyric-src-open` `desktop-lyric` `desktop-lyric-style`

**音效（6）**：`eq` `import-preset` `export-preset` `keep-pitch` `pitch-shift` `ab-loop`

**偏好与杂项（7）**：`fonts` `get-cover` `log` `dbg` `open-notices` `a` `b`

## 三、已知的未实现（不许假装实现）

- 本轮只做到"能开窗、界面渲染出来"。数据（曲库、歌词、封面）尚未回灌，
  因此界面会停在初始态，不是 bug，是还没接。
- `ready` 是前端启动后的第一句，接它之前所有初始化推送都不会发生——这是下一刀的起点。

## 四、验证方式

1. 云主机上写代码，不装任何 .NET / Rust 工具链到你的机器。
2. GitHub Actions 的 windows 机器上 `cargo build --release`，产物 zip 挂到 workflow。
3. 你下载双击，看界面是否与现在一致；不一致就报，我改。
