# 梦之音乐・第三方代码与不可商用内容清单

生成日期：2026-12-11（第二版）

适用工程：`src/DreamMusic.Shell`（C# 引擎 + WebView2 界面）

这份清单回答一个问题：**这个项目里有没有 "不能拿去商用" 的东西，具体在哪一行。**

结论：**没有。零行代码、零个色值来自 WaveFlow。** 全部逻辑与配色都是重写的。



***

## 一、结论速览



| 类别              | 数量                     | 商用可行性   | 状态                      |
| --------------- | ---------------------- | ------- | ----------------------- |
| 直接复制的源代码        | 0 处                    | —       | 无                       |
| 搬运的具体数值（配色）     | **0 个**                | ✅ 已清零   | 第一版的 21 个色值已全部替换为公式推导   |
| 借鉴的设计规格         | 布局尺寸、材质分类              | ✅ 可用    | 风格本身不受版权保护              |
| 第三方库            | 4 个                    | ✅ 全部可商用 | 保持许可声明                  |
| 工具侧第三方库         | 1 个（`qrc-decoder`，MIT） | ✅ 可商用   | 仅抓歌词工具用到，不进安装包          |
| 全项目 copyleft 依赖 | **0 个**                | ✅       | TagLibSharp、mutagen 已移除 |
| 字体              | 2 个                    | ✅ 可商用   | SIL OFL 1.1             |
| 图标              | 全部自绘                   | ✅ 可用    | 含自家纸飞机 logo             |

第一版清单里唯一标红的项 ——`themes.css` 中 14 套主题的底色 / 面板色 —— 现在**已经不存在了**。做法见下一节。



***

## 二、底色取值：从 "照搬" 改成 "现算"

### 2.1 第一版的问题

原版 WaveFlow（GPL-3.0）在 `src/lib/themes.ts` 里给每套主题挑了一组 `ambient` / `surfaceDark` / `surfaceDarkElevated` 底色。这些**具体颜色值**是作者的主观挑选，属于受版权保护的表达。第一版 `themes.css` 把它们抄成了 14 组共 21 个 hex 值（`#0b0b0e` / `#0b1020` / `#1a0e08` …）。

### 2.2 现在的做法

`themes.css` 里**一个原版色值都不剩**。每套主题只声明三样东西：



| 声明项                     | 含义          | 来源                    |
| ----------------------- | ----------- | --------------------- |
| `--theme-accent`        | 强调色相（oklch） | Tailwind CSS 官方色板，MIT |
| `--theme-accent-strong` | 强调色加深档      | 同上                    |
| `--tint-bg`             | 染色强度百分比     | 本项目自定                 |

页面底色与三级面板，全部由公式现算：



```
--theme-bg:      color-mix(in oklab, var(--theme-accent) var(--tint-bg), var(--base-0));
--theme-surface: color-mix(in oklab, var(--theme-accent) var(--tint-panel), var(--base-1));
--theme-surface-2: color-mix(in oklab, var(--theme-accent) var(--tint-panel), var(--base-2));
```

其中 `--base-0/1/2`（`#0e0f13` / `#16181d` / `#1d2026`）和浅色纸色 `--paper-0/2`（`#fafafb` / `#eef0f3`）是本项目自己定的中性基色。

**换句话说：底色不再是 "抄来的值"，而是 "用 MIT 色板 × 自己的基色 × 自己的浓度算出来的结果"。**

### 2.3 顺带带来的好处

以前想把品牌色从翡翠绿换成别的，得手调 14 组 hex。现在只改一个 `--theme-accent`，整套底色、面板台阶、光晕、选中态会一起换成同色系。你后期做深度自定义时，这一步会省很多事。

### 2.4 唯一保留的固定色

`body[data-theme="oled"]` 的纯黑 `#000` —— 物理极值，不具备独创性。



***

## 三、第三方库（全部可商用）



| 组件                          | 版本          | 许可                   | 用途             | 商用 | 义务                     |
| --------------------------- | ----------- | -------------------- | -------------- | -- | ---------------------- |
| **NAudio**                  | 2.2.1       | MIT                  | 音频解码、输出、重采样、频谱 | ✅  | 保留版权声明                 |
| **Microsoft.Web.WebView2**  | 1.0.2903.40 | Microsoft 软件许可（可再分发） | 渲染界面           | ✅  | 随应用分发 WebView2 Runtime |
| **.NET 8 (net8.0-windows)** | 8.x         | MIT                  | 运行时            | ✅  | 保留声明                   |
| **Windows Forms**           | 随 .NET      | MIT                  | 窗口、托盘、热键       | ✅  | 保留声明                   |

NAudio 是 MIT，这是本项目能商用的关键 —— 音频引擎没有 GPL 污染。原版用的是 Rust 侧的 rodio/cpal，我们没有引用任何一行。

### WebView2 Runtime 的注意事项

WebView2 本身免费，但**目标机器必须装 WebView2 Runtime**。Windows 11 自带，Windows 10 不一定。

分发方式二选一：



1. 安装包里带 Evergreen Bootstrapper（约 2MB，联网装）—— 推荐

2. 带 Fixed Version Runtime（约 150MB，离线可用）

如果做安装包，别忘了这一步，否则用户装完打不开界面。



***

## 四、字体（全部 OFL，可商用）



| 字体                   | 许可          | 用在哪     | 注意                      |
| -------------------- | ----------- | ------- | ----------------------- |
| **DM Sans**          | SIL OFL 1.1 | 全局正文、界面 | 可嵌入、可改、可商用；不能单独售卖字体文件本身 |
| **Playfair Display** | SIL OFL 1.1 | 问候语斜体衬线 | 同上                      |

OFL 的要求只有一条：**不能把字体文件当商品卖**，以及与其它字体打包时不能改名混淆。嵌在应用里完全没问题。

换字体的入口：`styles.css` 的 `--font` / `--font-editorial`。



***

## 五、图标与图形



| 内容                                  | 来源                             | 状态             |
| ----------------------------------- | ------------------------------ | -------------- |
| 应用图标 `app_icon.ico`                 | 你自己的（深藏青圆角方块 + 白色纸飞机）          | ✅ 自有           |
| 侧栏徽章（`.mark-badge` + `.mark-plane`） | 自绘 SVG 纸飞机                     | ✅ 自有，已替换原版波浪标志 |
| 界面内所有线条图标                           | 手写 path（播放、暂停、上一首、音量、队列、锁、设置…） | ✅ 自绘，无第三方图标库   |
| 示例封面 `assets/covers/hero.png`       | AI 生成的山峦星空，无水印无第三方元素           | ✅ 可替换          |
| 主题卡 / 外观卡小样                         | CSS 渐变现算，无位图                   | ✅ 自绘           |

**没有引入任何图标字体或图标库**（Font Awesome、Lucide 等），所以没有额外署名义务。

已做的品牌清理动作：



* 全站检索 `waveflow` / `instazdll`，HTML、CSS、JS、JSON 零命中

* 窗口标题、任务栏名、exe 元数据统一为「梦之音乐」

* 旧皮肤文件 `skins.css` / `skins-auto.js` 已删除（连同备份文件）



***

## 六、我们自己写的部分（无任何限制）

以下模块 100% 原创，可自由使用、修改、闭源商用：

**C# 引擎层**



* `PlayerBridge.cs` —— 页面与引擎的双向通道、曲库扫描、状态推送

* `ShellWindow.cs` —— 无边框窗口、边框命中测试、托盘与热键接入

* `Tray/TrayHost.cs` —— 托盘菜单、全局快捷键注册

* `Lyric/Lrc.cs` —— LRC 解析（多时间戳、offset、双语合并）

* `Lyric/LyricStyle.cs` —— 桌面歌词样式模型与持久化

* `Lyric/LyricWindow.cs` —— 分层窗口歌词条（PArgb → DIB Section → UpdateLayeredWindow）

* `Lyric/LyricSettingsForm.cs` —— 全自绘设置面板

**界面层**



* `wwwroot/app.js` / `styles.css` —— 全部界面逻辑与样式

* `wwwroot/themes.css` / `themes.js` —— 14 套主题（底色全部公式推导，无外部取值）

* `wwwroot/profiles.css` / `profiles.js` —— 6 套外观 Profile 与双渲染管线

* `wwwroot/lyrics.js` / `lyrics.css` —— 网页歌词页

* `wwwroot/home-lyrics.js` —— 首页中间那几行实时歌词

**音频标签读取（自写，非第三方库）**



* `PlayerBridge.ReadEmbeddedLyric` / `ReadFlacLyric` / `ReadVorbisCommentLyric` —— 直接按 FLAC 规范逐字节走元数据块链（`fLaC` 头 → 4 字节块头 → type 4 VORBIS\_COMMENT），解析 vendor 长度、注释条数、`KEY=value` 列表，取 `LYRICS` / `UNSYNCEDLYRICS` / `SYNCEDLYRICS` / `LYRIC`

* `PlayerBridge.ReadId3Lyric` / `DecodeId3TextFrame` —— ID3v2.3/2.4 帧遍历，读 `USLT` 与描述含 LYRIC 的 `TXXX`，支持 UTF-16 BOM / UTF-16BE / UTF-8 / Latin-1 四种编码

* `lyrics.js` 的 `stripHeadMeta` —— 剥掉内嵌歌词开头带的制作名单（录音 / 发行 / 版权 / 未经许可 / 词曲署名）与「歌名 - 歌手」标题行

这几段的格式依据是 **FLAC 官方格式规范**与 **ID3v2.3/v2.4 规范**（公开标准文档），代码为逐行自写，未复制任何 GPL 工程（包括 WaveFlow 的 Rust 端）。NPOI、taglib-sharp 之类的第三方标签库也没有引入 —— 因此不存在 LGPL/MPL 传染问题。



***

## 六 bis、在线歌词（[lrclib.net](https://lrclib.net)）

本地 `.lrc`、音频内嵌标签都没有时，才发一次请求到 `https://lrclib.net/api/get`，404 再用 `/api/search` 兜一次。抓到就写进 `%APPDATA%\DreamMusic\lyric-cache\`（按音频路径 SHA1 命名），之后永远离线可读。

**代码归属**：请求、JSON 解析、歌名 / 歌手相似度核对、缓存读写全部自写，用 `System.Net.Http` 与 `System.Text.Json`（.NET 自带）。没有引入任何第三方歌词库。

**内容归属（这条要看）**：



* lrclib 是社区众包歌词站，接口公开，但仍应按其公开的使用约定控制频率（本项目一首歌一首只查一次，不批量预抓）。

* **歌词文本的著作权属于原词作者 / 版权方，不属于 lrclib，也不属于本项目。** 程序只在你的机器上运行时临时拉取并缓存到本地，不随安装包分发，因此不改变本清单前面「零行代码、可直接闭源商用」的结论。

* 但如果将来你要把带歌词的曲库整体打包分发、或做云端歌单共享，那就是在再分发歌词内容，需要自己拿到授权。这一条不要省略。



***

## 七、如果要正式发行



1. **改品牌色**（可选）—— 只改 `themes.css` 里的 `--theme-accent` 那一行，整套配色跟着换

2. **确认图标引用一致** —— exe、窗口、托盘三处都用 `app_icon.ico`

3. **确认字体**—— 若不想带 OFL 字体，换成系统自带（`Microsoft YaHei UI` + `Georgia`），改两个 CSS 变量

4. **打包时带 WebView2 Bootstrapper**

5. **在 "关于" 页加第三方声明**（NAudio MIT / WebView2 微软 / 字体 OFL）

第 5 步不是法律强制，是体面做法，也能防止用户质疑。



***

## 八、一句话总结

代码、配色、图标、字体全部干净，**可以直接闭源商用，不需要再做任何替换**。



***

## 九、逐字歌词抓取工具（tools/wordlrc）

`tools/wordlrc/` 是我自己写的一次性工具，不在安装包里，也不参与程序运行。作用是把 QQ 音乐的 QRC 逐字歌词抓下来、转成增强 LRC，落到 `%APPDATA%\DreamMusic\wordlrc\`，播放器读它来按字刷高亮。



| 项                                      | 内容                                                                                                                                                | 许可      | 能不能商用                       |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | --------------------------- |
| `qrc-decoder`（npm 1.0.2）               | QRC 的 3DES + zlib 解密，MIT 授权的第三方 TS 库（作者 apoint123，仓库 [github.com/apoint123/qrc-decoder](https://github.com/apoint123/qrc-decoder)），依赖 `pako`（MIT） | **MIT** | ✅ 闭源商用无义务                   |
| `fetch2.js` / `retry.js` / `probe*.js` | 搜索匹配、解密调用、解析、写文件全是自写                                                                                                                              | 本项目自有   | ✅                           |
| `mutagen`~~（Python）~~                  | **已移除**。原来只用来读标签建索引，是 GPL-2.0+                                                                                                                    | —       | ❌ 已删，改走 `TagWriter --index` |

**必须注意的一条**：QRC 歌词文本的著作权属于词作者和版权方，也属于腾讯的平台数据。这份工具只在你自己的机器上、为你自己的本地曲库拉取并缓存，**不能随安装包分发，也不能做成在线歌词服务对外提供**。要商用发行程序本体没问题（程序里没有一行 QRC 解析代码，只是读一份本地增强 LRC 文本）；但「歌词内容」这部分要么用户自己在本地生成，要么你去拿授权。

建索引现在也不依赖 Python 了：`TagWriter.exe --index` 会用下面第十节那套自写解析器扫一遍曲库，重新生成 `tools/wordlrc/library.json`（首次运行会先把旧文件备份成 `library.json.bak`）。



***

## 十、歌词嵌入工具（tools/TagWriter）

`tools/TagWriter/` 是我自己写的 .NET 控制台工具，作用是**把逐字增强 LRC 直接写进音频文件本身**（FLAC 的 `LYRICS` 字段 / MP3 的 ID3v2 `USLT` 帧），替换掉原来那份没有逐字时间戳的行级歌词。



| 项                       | 内容                                                                       | 许可    | 能不能商用    |
| ----------------------- | ------------------------------------------------------------------------ | ----- | -------- |
| FLAC 元数据块读写             | 按 `fLaC` 头 → 块头（last/type/24 位长度）→ STREAMINFO / VORBIS\_COMMENT 逐字节解析与重写 | 本项目自有 | ✅        |
| MP3 ID3v2 读写            | ID3v2.3/2.4 头与帧遍历、syncsafe 长度、`USLT` 帧的四种文本编码、padding 补齐                 | 本项目自有 | ✅        |
| `Program.cs`（本工具）       | 匹配、备份、写入、四项校验、审计、回滚全为自写                                                  | 本项目自有 | ✅        |
| `TagLibSharp`~~ 2.3.0~~ | **已移除**（原来靠它读写标签，LGPL-2.1）                                               | —     | ❌ 已删，改自写 |

**结论**：这个工具现在**零第三方依赖**，`TagWriter.csproj` 里没有任何 `PackageReference`，编译只需要 .NET SDK 本身。既不用附带别人的 LICENSE，也不存在 “独立进程 / 动态链接 / 可替换 DLL” 这类合规条件要惦记。

**功能与安全**：写入前后做四项校验（读回文本完全一致、时长漂移 < 0.05s、采样率不变、音频帧字节 SHA1 完全一致），任何一项不通过就判失败并在报告里写明原因；原始歌词文本留在 `%APPDATA%\DreamMusic\tagbak\` 作为记录，`TagWriter --restore` 可整库回滚。

**实测**：全库 191 首审计 **179 ok / 12 skipped / 0 failed**（0.9 秒跑完）；在副本上做写入测试，FLAC 与 MP3 的音频帧 SHA1 写入前后完全一致（FLAC 141,825,693 B、MP3 500,424 B，哈希未变）。

**版权提醒**：嵌入文件里的歌词内容版权同上一条 —— 只在你自己的本地文件里用，不随程序分发。
