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

### 已接通（6）

| 命令 | 行为 |
| --- | --- |
| `close` | 关窗即退出进程 |
| `min` | 最小化 |
| `max` | 最大化 / 还原（读当前状态切换） |
| `window` | 按 `action` 分派：`min` `mini` `max` `close` |
| `drag` | 标题栏按住 → 系统原生拖动（无边框窗口不加这条拖不动） |
| `backdrop` | 系统背景层：`glass`（透明）/`mica`/`none`，见 `src/backdrop.rs` |

`mini` 语义与 C# 一致：记下原位置尺寸 → 缩到 780×540（最小 520×360）→ 再点一次还原并恢复最小 1120×720。

### 待接通（56）

**播放控制（12）**：`play` `pause` `next` `prev` `seek` `toggle` `track-end` `volume` `speed` `sleep` `session-clear` `clear`

**窗口与外观（5）**：`win-state` `win-assoc` `win-open-defaults` `mini` `mini-bar`

**媒体库（12）**：`ready` `all-tracks` `select` `play-lib` `play-mode` `rescan` `reveal` `reveal-path` `open-files` `open-folder` `open-url` `dupes`

**队列（4）**：`queue` `queue-insert` `queue-sort` `cancel`

**歌词（8）**：`lyric` `lyric-custom` `lyricOffset` `lyric-order` `lyric-src-list` `lyric-src-open` `desktop-lyric` `desktop-lyric-style`

**音效（6）**：`eq` `import-preset` `export-preset` `keep-pitch` `pitch-shift` `ab-loop`

**偏好与杂项（9）**：`prefs` `fonts` `get-cover` `stats` `log` `dbg` `open-notices` `a` `b`

## 三、已知的未实现（不许假装实现）

- 本轮只做到"能开窗、界面渲染出来"。数据（曲库、歌词、封面）尚未回灌，
  因此界面会停在初始态，不是 bug，是还没接。
- `ready` 是前端启动后的第一句，接它之前所有初始化推送都不会发生——这是下一刀的起点。

## 四、验证方式

1. 云主机上写代码，不装任何 .NET / Rust 工具链到你的机器。
2. GitHub Actions 的 windows 机器上 `cargo build --release`，产物 zip 挂到 workflow。
3. 你下载双击，看界面是否与现在一致；不一致就报，我改。
