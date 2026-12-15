# 梦之音乐 · DreamMusic

Windows 桌面音乐播放器。宿主是 WinForms + WebView2，界面层是纯前端（HTML/CSS/JS），音频走 NAudio。

## 目录

| 路径 | 作用 |
|---|---|
| `src/DreamMusic.Shell` | 应用本体：WinForms 宿主、WebView2 桥接、窗口与托盘、播放控制 |
| `src/DreamMusic.Shell/wwwroot` | 界面层：页面、主题、歌词、频谱、动效 |
| `src/DreamMusic.Core` | 共用逻辑：歌词解析、标签与封面读取、设置保存 |
| `src/DreamMusic.Desktop` | NAudio 播放链路，Shell 直接链接其中的源码文件 |
| `installer` | Inno Setup 安装包脚本 |
| `.github/workflows` | 构建与打包流程 |

## 环境

- .NET 8 SDK
- WebView2 运行时（Win11 自带，Win10 需要安装）

## 运行

```
dotnet run --project src/DreamMusic.Shell
```

## 打包

```
dotnet publish src/DreamMusic.Shell/DreamMusic.Shell.csproj -c Release -r win-x64 --self-contained false -o dist/梦之音乐
```

产物在 `dist/梦之音乐`，双击 `梦之音乐.exe` 启动。安装包用 `installer/DreamMusic.iss` 编译。