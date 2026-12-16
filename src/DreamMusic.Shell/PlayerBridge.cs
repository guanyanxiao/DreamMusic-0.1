using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Windows.Forms;
using DreamMusic.Core;
using DreamMusic.Desktop;
using DreamMusic.Shell.Win;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace DreamMusic.Shell;

/// <summary>
/// 页面与世界之间的唯一通道：
///   JS → C#：window.chrome.webview.postMessage({cmd, ...})
///   C# → JS：PostWebMessageAsJson({type, ...})
/// 计时只在播放时跑，暂停即停，遵守"不常驻后台"。
/// </summary>
public sealed class PlayerBridge : IDisposable
{
    private sealed class Item
    {
        public required string Path { get; init; }
        public required TrackInfo Info { get; init; }
        public string Format { get; init; } = "AUDIO";
        public int SampleRate { get; init; }
        public int Bits { get; init; }
        public int BitrateKbps { get; init; }
        public byte[]? Cover { get; set; }
        /// <summary>列表用的 96px 缩略图（data URI），扫描时在后台线程生成，别让 UI 线程去解大图</summary>
        public string? Thumb { get; init; }
    }

    private static readonly string[] SupportedExtensions =
        [".mp3", ".flac", ".wav", ".m4a", ".aac", ".wma", ".aiff"];

    /// <summary>程序集里的版本号，源头是 csproj 的 &lt;Version&gt;，界面「关于」直接显示它。</summary>
    private static readonly string AppVersion = Application.ProductVersion;

    private readonly ShellWindow _form;
    private readonly string[] _startupArgs;
    private readonly WebView2 _web = new() { Dock = DockStyle.Fill };
    private readonly NAudioPlayer _player = new();
    private readonly System.Windows.Forms.Timer _tick = new() { Interval = 20 };
    /* 设备假死（重建失败、声卡被独占）的等待起点。default = 没在等。
       超过 5 秒还不出声就重试一次，再不行收摊——否则位置推送会一直推同一个值，
       页面时钟冻死、歌词也跟着卡住，看起来就是"拖动之后歌词再也不动"。 */
    private DateTime _stuckSince;
    private readonly SynchronizationContext _ui;

    private readonly List<Item> _items = [];
    private readonly List<Item> _all = [];
    private int _index = -1;
    // 连续打不开的曲目数，用来防止坏文件把队列拖进死循环
    private int _badStreak;

    // 播放模式，和 DreamMusic 旧版（Avalonia）保持同一套语义：
    //   0 顺序循环  1 单曲循环  2 随机  3 倒序  4 播完即停
    private int _playMode;
    // 随机模式下走过的索引，手动「上一首」按它原路退回，而不是再随机一次
    private readonly List<int> _history = [];
    private float _volume = 0.8f;
    // 播放增强：速度 / 保音 / 移调 / 均衡 / A-B / 睡眠；页面只负责显示，真实状态在这
    private float _rate = 1f;
    private bool _keepPitch = true;
    private int _semitones;
    private bool _eqOn;
    private string _eqPreset = "Flat";
    private int _abA = -1;
    private int _abB = -1;
    private DateTime _sleepAt = DateTime.MinValue;
    private bool _sleepTrackEnd;
    private readonly System.Windows.Forms.Timer _sleepTimer = new() { Interval = 1000 };
    // 频谱：45ms 一帧推到页面，暂停/没声音时只推一次 on=false 就停下，不空转
    private readonly System.Windows.Forms.Timer _specTimer = new() { Interval = 45 };
    private readonly float[] _specBands = new float[IAudioSpectrumSource.BandCount];
    private bool _specOn;
    private bool _ready;
    private bool _disposed;

    // 系统级开关：托盘、防睡眠、自启动。前两个存 prefs.json，自启动存注册表
    private AppPrefs _prefs = AppPrefs.Load();
    private bool _sleepBlocked;

    // 断点续播 + 听歌统计：这两样都按机器存，不跟着页面 localStorage 走
    private readonly SessionState _session = SessionState.Load();
    private readonly ListenStats _stats = ListenStats.Load();
    private bool _resumeTried;                  // 一次启动只尝试续播一次
    private DateTime _lastTickUtc = DateTime.UtcNow;
    private DateTime _lastSessionSave = DateTime.MinValue;
    private DateTime _lastStatsSave = DateTime.MinValue;

    // 桌面歌词：C# 侧自己也留一份解析结果，窗口不依赖页面是否开着
    private readonly List<LrcLine> _lyrics = [];
    private LyricWindow? _lyricWindow;

    // 迷你播放条：独立小窗，跟主窗口的最小化状态无关
    private MiniWindow? _mini;
    private LyricStyle _lyricStyle = LyricStyle.Load();

    // 系统媒体控制（SMTC）：把播放状态播报给 Windows，接收系统侧的按键
    private readonly MediaSession _media;

    // 歌词来源顺序，页面可以整条重排。默认：内嵌歌词 → 同目录 LRC → 逐字歌词(SPL) → 网络 → 自定义源
    private List<string> _lyricOrder = ["embed", "lrc", "spl", "web", "custom"];
    private string _customAsked = "";
    private List<string> _lyricResume = [];

    public bool IsPlaying => _player.IsPlaying;

    /* 跳转回执号：页面每提交一次 seek 就带一个新号过来，这里处理完原样回传在每一条位置帧里。
       页面只认"号等于它最后发出去的那个"，既不用猜毫秒窗口，也不用猜宿主会不会自己加号。
       volatile：OnTick 与消息处理要读同一个值，且必须先读号再读位置（见 OnTick）。 */
    private volatile int _sid;

    public int PositionMs => (int)_player.Position.TotalMilliseconds;

    public int LyricOffsetMs => _lyricOffset;

    public IReadOnlyList<LrcLine> Lyrics => _lyrics;

    public string NowTitle =>
        _index >= 0 && _index < _items.Count ? _items[_index].Info.Title : "";

    public string NowArtist =>
        _index >= 0 && _index < _items.Count ? _items[_index].Info.Artist : "";

    /// <summary>当前曲目封面原始字节。迷你条自己解码缩略图，不经过页面。</summary>
    public byte[]? NowCover =>
        _index >= 0 && _index < _items.Count ? EnsureCover(_items[_index]) : null;

    /// <summary>当前曲目总时长（毫秒），迷你条画进度线用。</summary>
    public int DurationMs => (int)_player.Duration.TotalMilliseconds;

    public bool HasDesktopLyric => _lyricWindow is { IsDisposed: false, Visible: true };

    public bool HasMiniBar => _mini is { IsDisposed: false, Visible: true };

    /// <summary>
    /// 迷你播放条：独立置顶小窗。「看得见」才跑表，隐藏就彻底停。
    /// 跟主窗口的最小化/托盘状态无关 —— 主窗收起来，它照样能单独摆在桌面上。
    /// </summary>
    public void ShowMiniBar()
    {
        if (_mini is null || _mini.IsDisposed)
        {
            _mini = new MiniWindow(this);
            _mini.FormClosed += (_, _) => _mini = null;
        }
        _mini.Show();
        _mini.BringToFront();
    }

    public void HideMiniBar()
    {
        if (_mini is { IsDisposed: false }) _mini.Hide();
    }

    public void ToggleMiniBar()
    {
        if (HasMiniBar) HideMiniBar();
        else ShowMiniBar();
    }

    /// <summary>从迷你条/托盘唤回主界面（收在托盘里的也要能出来）。</summary>
    public void ShowMainWindow()
    {
        if (_form.IsDisposed) return;
        _form.Show();
        if (_form.WindowState == FormWindowState.Minimized) _form.WindowState = FormWindowState.Normal;
        SetLiteMode(false);
        _form.Activate();
        _form.BringToFront();
    }

    /// <summary>迷你条右键的「退出梦之音乐」。</summary>
    public void RequestExit() => _form.RequestExit();

    /// <summary>主窗口是否处于「收起省电」状态。页面晚于宿主就绪时，靠它补推一次。</summary>
    private bool _lite;

    /// <summary>页面校准的歌词偏移（含单曲覆盖后的有效值），桌面歌词窗口加同一份。</summary>
    private int _lyricOffset;

    /// <summary>
    /// 省电档开关：主窗口最小化/收进托盘时打开，恢复时关掉。
    /// 只是让页面把装饰（动画、毛玻璃、模糊、频谱、页面内歌词重排）停掉，
    /// 播放、音频解码、桌面歌词窗口（独立的 WinForms 窗口）一律不受影响。
    /// </summary>
    public void SetLiteMode(bool on)
    {
        if (_lite == on) return;
        _lite = on;

        /* 收起来时真正省电的几件事：频谱不再每 45ms 算一次、位置回推从 20ms 放到 200ms。
           桌面歌词窗口有自己的计时器（70ms 直读播放位置），所以歌词不会跟着变慢。 */
        _tick.Interval = on ? 200 : 20;
        if (on)
        {
            if (_specOn) { _specOn = false; _player.SetSpectrumEnabled(false); }
            _specTimer.Stop();
        }
        else if (_player.IsPlaying)
        {
            if (!_specTimer.Enabled) _specTimer.Start();
        }

        Post(new { type = "perf", on });
    }

    /// <summary>托盘「停止」：停声并把进度归零，不切歌、不退出。</summary>
    public void StopPlayback()
    {
        try
        {
            _player.Pause();
            _player.Seek(TimeSpan.Zero);
        }
        catch { }
        SyncTick();
        PushState();
    }

    public PlayerBridge(ShellWindow form, string[] startupArgs)
    {
        _form = form;
        _startupArgs = startupArgs;
        _ui = SynchronizationContext.Current ?? new WindowsFormsSynchronizationContext();
        _form.Controls.Add(_web);
        _form.CloseToTray = _prefs.CloseToTray;
        _player.Ended += (_, _) => _ui.Post(_ => OnEnded(), null);
        _tick.Tick += (_, _) => OnTick();
        _sleepTimer.Tick += (_, _) => CheckSleep();
        _specTimer.Tick += (_, _) => PushSpectrum();

        // 系统媒体控制（音量弹窗里的那块媒体卡、媒体键、蓝牙耳机按键）
        _media = new MediaSession(form, OnSystemMediaCommand);
    }

    /// <summary>系统发来的播放指令，和页面点按钮走同一套出口。</summary>
    private void OnSystemMediaCommand(string cmd, long value)
    {
        switch (cmd)
        {
            case "play":
                if (!_player.IsPlaying) { _player.Play(); SyncTick(); PushState(); }
                break;
            case "pause":
                if (_player.IsPlaying) { _player.Pause(); SyncTick(); PushState(); }
                break;
            case "next": Next(); break;
            case "prev": Prev(); break;
            case "seek": SeekToMs((int)value); break;
        }
    }

    public async void Start()
    {
        LoadLibraryCache();

        try
        {
            var dataDir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "DreamMusicShell", "WebView2");
            Directory.CreateDirectory(dataDir);

            // 开发期禁用 HTTP 缓存，避免改了 wwwroot 里的 css/js 后界面还是旧版；
            // 同时开一个 CDP 端口方便自动截图。发布版这两样都不带。
#if DEBUG
            const string envArgs = "--disable-http-cache --remote-debugging-port=9222";
#else
            const string envArgs = "";
#endif
            var envOptions = new CoreWebView2EnvironmentOptions(envArgs);

            // 上一个实例（尤其是被强制结束的那种）退出得慢，WebView2 的用户目录还占着，
            // 直接初始化会报 0x800700AA「资源被占用」，表现在界面上就是一片黑窗口。
            // 这里退避重试几轮：绝大多数情况 1~2 秒内就自己好了，不必让用户看到报错。
            CoreWebView2Environment? env = null;
            Exception? lastError = null;
            for (var attempt = 0; attempt < 5; attempt++)
            {
                try
                {
                    env = await CoreWebView2Environment.CreateAsync(null, dataDir, envOptions);

                    // 网页背景要能透出来，否则 DWM 的系统背景层会被 WebView2 的白底盖死
                    _web.DefaultBackgroundColor = System.Drawing.Color.Transparent;

                    await _web.EnsureCoreWebView2Async(env);
                    lastError = null;
                    break;
                }
                catch (Exception ex)
                {
                    lastError = ex;
                    if (attempt == 4 || !IsWebViewBusy(ex)) break;
                    Log($"webview2 busy (attempt {attempt + 1}): {ex.Message}");
                    await Task.Delay(400 * (attempt + 1));
                }
            }
            if (lastError != null) throw lastError;
            if (env == null) throw new InvalidOperationException("WebView2 环境创建失败");

            var core = _web.CoreWebView2;
#if DEBUG
            core.Settings.AreDevToolsEnabled = true;
#else
            core.Settings.AreDevToolsEnabled = false;
#endif
            core.Settings.IsStatusBarEnabled = false;
            core.Settings.AreDefaultContextMenusEnabled = false;
            core.Settings.IsZoomControlEnabled = false;

            var wwwroot = System.IO.Path.Combine(AppContext.BaseDirectory, "wwwroot");
            core.SetVirtualHostNameToFolderMapping(
                "dreammusic.local", wwwroot, CoreWebView2HostResourceAccessKind.Allow);

            core.WebMessageReceived += (_, e) => Handle(e.WebMessageAsJson);
            core.Navigate("https://dreammusic.local/index.html");

            // 媒体控制挂在窗口句柄上，句柄此时一定已经建好了
            _media.Init();
        }
        catch (Exception ex)
        {
            if (IsWebViewBusy(ex))
            {
                MessageBox.Show(
                    "界面内核（WebView2）还被上一个进程占着，这次没能启动：\n" + ex.Message +
                    "\n\n通常是上一次没有正常退出。等两三秒再打开一次就好；" +
                    "如果一直这样，请在任务管理器里结束所有 msedgewebview2.exe 再试。",
                    "梦之音乐", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
            else
            {
                MessageBox.Show(
                    "界面内核（WebView2）启动失败：\n" + ex.Message +
                    "\n\nWindows 10 需要单独安装 Microsoft Edge WebView2 Runtime，" +
                    "下载地址：\nhttps://go.microsoft.com/fwlink/p/?LinkId=2124703\n" +
                    "Win11 自带，不用装。",
                    "梦之音乐", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
            Close();
        }
    }

    /// <summary>
    /// 0x800700AA（资源被占用）/ 0x80070020（共享冲突）：几乎都是上一个实例的 WebView2
    /// 还没退干净、用户目录仍被锁着。这种情况重试有意义，装没装 Runtime 反而无关。
    /// </summary>
    private static bool IsWebViewBusy(Exception ex)
    {
        for (Exception? e = ex; e != null; e = e.InnerException)
        {
            if (e is System.Runtime.InteropServices.COMException com &&
                (com.HResult == unchecked((int)0x800700AA) || com.HResult == unchecked((int)0x80070020)))
                return true;

            var m = e.Message;
            if (m.Contains("0x800700AA", StringComparison.OrdinalIgnoreCase) ||
                m.Contains("0x80070020", StringComparison.OrdinalIgnoreCase) ||
                m.Contains("正在使用", StringComparison.Ordinal))
                return true;
        }
        return false;
    }

    private void Close() => _form.Close();

    // ---------------- 页面指令 ----------------

    private void Handle(string json)
    {
        string? cmd = null;
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            cmd = root.TryGetProperty("cmd", out var c) ? c.GetString() : null;

            switch (cmd)
            {
                case "ready":
                    _ready = true;
                    var swReady = System.Diagnostics.Stopwatch.StartNew();
                    PushAll();
                    var tPushAll = swReady.ElapsedMilliseconds;
                    PushPrefs();
                    var tPrefs = swReady.ElapsedMilliseconds;
                    PushFonts();
                    var tFonts = swReady.ElapsedMilliseconds;
                    PushWinState();
                    Post(new { type = "ver", v = AppVersion });
                    Log($"ready: PushAll={tPushAll} prefs={tPrefs - tPushAll} fonts={tFonts - tPrefs} win={swReady.ElapsedMilliseconds - tFonts}");
                    LoadStartupArgs();
                    MaybeAutoRegister();
                    // 页面比宿主晚起来（或者被 WebView2 重载过）时，省电档要补一遍，不然状态对不上
                    if (_lite) Post(new { type = "perf", on = true });
                    break;
                case "open-files":
                    OpenFiles();
                    break;
                case "open-folder":
                    OpenFolder();
                    break;
                case "toggle":
                    if (_player.IsPlaying) _player.Pause(); else _player.Play();
                    SyncTick();
                    PushState();
                    break;
                case "play":
                    _player.Play();
                    SyncTick();
                    PushState();
                    break;
                case "pause":
                    _player.Pause();
                    SyncTick();
                    PushState();
                    break;
                case "next":
                    Next();
                    break;
                case "prev":
                    Prev();
                    break;
                case "play-mode":
                    SetPlayMode((int)ReadNumber(root, "mode"));
                    break;
                case "seek":
                    {
                        var sid = (int)ReadNumber(root, "sid");
                        try
                        {
                            _player.Seek(
                                TimeSpan.FromMilliseconds(ReadNumber(root, "value")),
                                root.TryGetProperty("flush", out var fl) && fl.ValueKind == JsonValueKind.True);
                        }
                        finally
                        {
                            /* 成败都要回执：失败时这条位置就是引擎的真实位置（声音压根没动），
                               页面按它重锚；不回执的话页面会一直等下去，歌词永久冻在落点上。 */
                            _sid = sid;
                            /* 跳转要重建输出链，重建那一瞬间 IsPlaying 会假；OnTick 见到假就停了计时器，
                               而 seek 以前不叫醒它，位置推送从此断掉——页面时钟跟着冻住，
                               表现的正是"拖完进度条歌词永远停在那一句"。这里补一次重启。 */
                            if (_player.WantsPlay && !_tick.Enabled) _tick.Start();
                            PushState();
                        }
                    }
                    break;
                case "dbg":
                    // 仅供调试：读指针与设备已播位置差多少，就是此刻压在声卡队列里的音频量
                    Post(new
                    {
                        type = "dbg",
                        read = _player.DebugReadMs,
                        pos = (int)_player.Position.TotalMilliseconds,
                        dev = _player.DebugDeviceBytes,
                        baseBytes = _player.DebugBaseBytes,
                        baseMs = _player.DebugBaseMs,
                    });
                    break;
                case "volume":
                    SetVolume((float)(ReadNumber(root, "value") / 100.0));
                    PushState();
                    break;
                case "select":
                    PlayAt((int)ReadNumber(root, "value"));
                    break;
                case "queue":
                    SetQueueFromIndices(root);
                    break;
                case "play-lib":
                    // 播放页曲目列表点歌：整库当队列，从这首开始放
                    PlayLibrary((int)ReadNumber(root, "value"));
                    break;
                case "queue-sort":
                    SortQueue(root);
                    break;
                case "queue-insert":
                    InsertIntoQueue((int)ReadNumber(root, "index"));
                    break;
                case "speed":
                    SetSpeed((float)ReadNumber(root, "value"));
                    break;
                case "keep-pitch":
                    SetKeepPitch(ReadNumber(root, "value") != 0);
                    break;
                case "pitch-shift":
                    SetSemitones((int)ReadNumber(root, "value"));
                    break;
                case "eq":
                    SetEqualizer(root);
                    break;
                case "ab-loop":
                    SetAbLoop(root);
                    break;
                case "sleep":
                    SetSleep(root);
                    break;
                case "get-cover":
                    // 列表封面按需拉：191 首一次性下发 base64 会有好几兆，只给滚到眼前的那几行。
                    // size 不传 = 列表行用的小图（96px）；推荐卡、详情面板这些大尺寸位置传 480，
                    // 否则小图被拉到 200~300px 显示就一片糊。
                    PushCoverOnly(
                        (int)ReadNumber(root, "index"),
                        root.TryGetProperty("lib", out var libFlag) && libFlag.ValueKind == JsonValueKind.True,
                        (int)ReadNumber(root, "size"));
                    break;
                case "all-tracks":
                    RestoreFullQueue();
                    break;
                case "drag":
                    _form.BeginDrag();
                    break;
                case "window":
                    WindowAction(root.TryGetProperty("action", out var a) ? a.GetString() : null);
                    break;
                case "mini-bar":
                    // 页面上的「迷你播放条」按钮：开关那条独立小窗
                    ToggleMiniBar();
                    break;
                case "reveal":
                    RevealCurrent();
                    break;
                case "reveal-path":
                    // 详情面板可以对任意曲目"在文件夹中显示"，不必是当前播放的那首
                    RevealPath(root.TryGetProperty("path", out var rp) ? rp.GetString() : null);
                    break;
                case "rescan":
                    RescanLibrary();
                    break;
                case "dupes":
                    FindDuplicates();
                    break;
                case "lyric":
                    // 页面要歌词：按用户排好的来源顺序找，找不到就回空串（页面自己显示空态）
                    _customAsked = "";
                    PushLyric(root.TryGetProperty("path", out var lp) ? lp.GetString() : null);
                    break;
                case "lyric-order":
                    SetLyricOrder(root);
                    break;
                case "lyricOffset":
                    _lyricOffset = (int)ReadNumber(root, "value");
                    break;
                case "log":
                    if (root.TryGetProperty("msg", out var lm)) Log(lm.GetString() ?? "");
                    break;
                case "lyric-custom":
                    // 页面上的自定义歌词源找到了内容（或明确没有），交回宿主走同一条出口
                    OnCustomLyric(root);
                    break;
                case "lyric-src-list":
                    ListLyricScripts();
                    break;
                case "lyric-src-open":
                    OpenLyricScriptFolder();
                    break;
                case "desktop-lyric":
                    ToggleDesktopLyric();
                    break;
                case "desktop-lyric-style":
                    _lyricWindow?.OpenSettings();
                    break;
                case "backdrop":
                    // 页面切到"全透明/系统材质"时通知宿主换 DWM 背景层
                    _form.SetBackdrop(root.TryGetProperty("mode", out var bd) ? bd.GetString() : "none");
                    break;
                case "open-url":
                    OpenUrl(root.TryGetProperty("url", out var ou) ? ou.GetString() : null);
                    break;
                case "open-notices":
                    // 关于页「查看」：打开安装目录里的第三方许可声明
                    OpenNotices();
                    break;
                case "prefs":
                    SetPrefs(root);
                    break;
                case "stats":
                    // 页面进「听歌统计」或首页刷新时来要一次
                    PushStats();
                    break;
                case "fonts":
                    // 播放页歌词想用本机字体：一次性把字体族清单发过去，页面自己做筛选
                    PushFonts();
                    break;
                case "export-preset":
                    ExportPreset(root);
                    break;
                case "import-preset":
                    ImportPreset();
                    break;
                case "session-clear":
                    // 用户不想要下次续播了，把记录抹掉
                    _session.Path = null;
                    _session.PosMs = 0;
                    _session.Save();
                    Post(new { type = "toast", text = "已清掉续播记录" });
                    break;

                // ---------------- Windows 集成 ----------------
                case "win-state":
                    PushWinState();
                    break;
                case "win-assoc":
                    // action: register（登记并翻到系统设置）/ register-quiet（只登记）/ remove
                    var wact = root.TryGetProperty("action", out var wa) ? wa.GetString() : null;
                    if (wact == "remove")
                    {
                        ShellIntegration.Unregister();
                        Post(new { type = "toast", text = "已取消音频文件关联" });
                    }
                    else
                    {
                        var n = ShellIntegration.Register();
                        Post(new { type = "toast", text = n > 0 ? $"已登记 {n} 种音频格式，接下来在系统设置里选梦之音乐" : "登记失败，详见日志" });
                        if (wact != "register-quiet") ShellIntegration.OpenDefaultApps();
                    }
                    PushWinState();
                    break;
                case "win-open-defaults":
                    ShellIntegration.OpenDefaultApps();
                    break;
            }
        }
        catch (Exception ex)
        {
            // 页面消息格式不对不应该拖垮播放器，但要留痕，不然出问题只能靠猜
            Log("handle(" + cmd + "): " + ex);
        }
    }

    /// <summary>排障日志：%TEMP%\dm-shell.log，只追加，不影响功能。</summary>
    internal static void Log(string message)
    {
        try
        {
            System.IO.File.AppendAllText(
                System.IO.Path.Combine(System.IO.Path.GetTempPath(), "dm-shell.log"),
                $"{DateTime.Now:HH:mm:ss.fff} {message}{Environment.NewLine}");
        }
        catch { }
    }

    private static double ReadNumber(JsonElement root, string name) =>
        root.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.Number
            ? v.GetDouble()
            : 0;

    // ---------------- 系统开关：托盘 / 防睡眠 / 开机自启 ----------------

private void PushPrefs()
{
    Post(new
    {
        type = "prefs",
        closeToTray = _prefs.CloseToTray,
        preventSleep = _prefs.PreventSleep,
        scanOnStart = _prefs.ScanOnStart,
        resumeOnStart = _prefs.ResumeOnStart,
        // 自启动以注册表为准：用户拿别的工具改过，这里读到什么就是什么
        autoStart = AutoStart.IsOn
    });
}

private static bool JsonBool(JsonElement obj, string name)
{
    if (!obj.TryGetProperty(name, out var v)) return false;
    return v.ValueKind switch
    {
        JsonValueKind.True => true,
        JsonValueKind.False => false,
        JsonValueKind.Number => v.GetDouble() != 0,
        JsonValueKind.String => v.GetString() is "1" or "true" or "on" or "yes",
        _ => false
    };
}

/// <summary>
/// 页面改开关：{cmd:"prefs", patch:{closeToTray:true}}。
/// 改完一律回推一次真实状态，页面按回推值渲染，不信自己点的那个值。
/// </summary>
private void SetPrefs(JsonElement root)
{
    if (!root.TryGetProperty("patch", out var patch) || patch.ValueKind != JsonValueKind.Object)
    {
        PushPrefs();
        return;
    }

    var changed = false;
    var notes = new List<string>();

    if (patch.TryGetProperty("closeToTray", out _) || patch.TryGetProperty("minimizeToTray", out _))
    {
        var want = patch.TryGetProperty("closeToTray", out _)
            ? JsonBool(patch, "closeToTray")
            : JsonBool(patch, "minimizeToTray");
        _prefs.CloseToTray = want;
        _form.CloseToTray = _prefs.CloseToTray;
        changed = true;
        notes.Add(_prefs.CloseToTray ? "关闭窗口时收进托盘" : "关闭窗口时直接退出程序");
    }

    if (patch.TryGetProperty("preventSleep", out _))
    {
        _prefs.PreventSleep = JsonBool(patch, "preventSleep");
        changed = true;
        ApplySleepBlock();
        notes.Add(_prefs.PreventSleep ? "播放时阻止系统睡眠" : "播放时允许系统睡眠");
    }

    if (patch.TryGetProperty("scanOnStart", out _))
    {
        _prefs.ScanOnStart = JsonBool(patch, "scanOnStart");
        changed = true;
        notes.Add(_prefs.ScanOnStart ? "启动时重新扫描音乐库" : "启动时不再扫描，用上次的曲库");
    }

    if (patch.TryGetProperty("resumeOnStart", out _))
    {
        _prefs.ResumeOnStart = JsonBool(patch, "resumeOnStart");
        changed = true;
        notes.Add(_prefs.ResumeOnStart ? "启动时接着上次那首放" : "启动时不再续播");
    }

    if (patch.TryGetProperty("autoStart", out _))
    {
        var want = JsonBool(patch, "autoStart");
        if (AutoStart.Set(want))
        {
            notes.Add(AutoStart.IsOn ? "已加入开机启动" : "已取消开机启动");
        }
        else
        {
            Post(new { type = "toast", text = "开机启动项写入失败，可能被安全软件拦了" });
        }
    }

    if (changed) _prefs.Save();
    if (notes.Count > 0) Post(new { type = "toast", text = string.Join(" · ", notes) });
    PushPrefs();
}

[Flags]
private enum ExecState : uint
{
    Continuous = 0x80000000,
    SystemRequired = 0x00000001
}

[DllImport("kernel32.dll", SetLastError = true)]
private static extern uint SetThreadExecutionState(ExecState es);

/// <summary>
/// 只在「开着这个开关 + 真在放」时告诉 Windows 别睡，暂停就放开。
/// 不拦关屏（没带 DisplayRequired）：歌在后台放，屏幕该黑还是黑。
/// 状态有变化才调系统 API，免得每 200ms 刷一次。
/// </summary>
private void ApplySleepBlock()
{
    var want = _prefs.PreventSleep && _player.IsPlaying;
    if (want == _sleepBlocked) return;
    _sleepBlocked = want;

    try
    {
        var prev = SetThreadExecutionState(want
            ? ExecState.Continuous | ExecState.SystemRequired
            : ExecState.Continuous);
        // 返回 0 表示这次调用没被系统接受，留条痕方便排查
        if (prev == 0) Log("sleep-block: SetThreadExecutionState 返回 0（want=" + want + "）");
    }
    catch (Exception ex)
    {
        Log("sleep-block: " + ex.Message);
    }
}

private Size? _miniSize;
    private Point? _miniPos;

    private void WindowAction(string? action)
    {
        switch (action)
        {
            case "min":
                _form.WindowState = FormWindowState.Minimized;
                break;
            case "mini":
                // 迷你播放器：先记住原来的大小和位置，再缩成一个紧凑窗口；再点一次还原
                if (_miniSize is null)
                {
                    _miniSize = _form.Size;
                    _miniPos = _form.Location;
                    if (_form.WindowState != FormWindowState.Normal) _form.WindowState = FormWindowState.Normal;
                    _form.MinimumSize = new Size(520, 360);
                    _form.Size = new Size(780, 540);
                }
                else
                {
                    _form.Size = _miniSize.Value;
                    if (_miniPos is Point p) _form.Location = p;
                    _form.MinimumSize = new Size(1120, 720);
                    _miniSize = null;
                    _miniPos = null;
                }
                break;
            case "max":
                _form.WindowState = _form.WindowState == FormWindowState.Maximized
                    ? FormWindowState.Normal
                    : FormWindowState.Maximized;
                break;
            case "close":
                _form.Close();
                break;
        }
    }

    // ---------------- 外链 ----------------

    /// <summary>用系统默认浏览器打开链接；只放行 http/https，别的协议一律不理。</summary>
    private void OpenUrl(string? url)
    {
        if (string.IsNullOrWhiteSpace(url)) return;
        if (!url.StartsWith("https://", StringComparison.OrdinalIgnoreCase) &&
            !url.StartsWith("http://", StringComparison.OrdinalIgnoreCase)) return;
        try
        {
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            Log("open-url: " + ex.Message);
        }
    }

    /// <summary>打开安装目录里的第三方许可声明（关于页「查看」）。文件不在就什么也不做。</summary>
    private void OpenNotices()
    {
        var path = Path.Combine(AppContext.BaseDirectory, "THIRD-PARTY-NOTICES.txt");
        if (!File.Exists(path)) return;
        try
        {
            Process.Start(new ProcessStartInfo(path) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            Log("open-notices: " + ex.Message);
        }
    }

    // ---------------- 曲库 ----------------

    private void OpenFiles()
    {
        using var dlg = new OpenFileDialog
        {
            Title = "打开音频文件",
            Multiselect = true,
            Filter = "音频文件|*.mp3;*.flac;*.wav;*.m4a;*.aac;*.wma;*.aiff|所有文件|*.*"
        };
        if (dlg.ShowDialog(_form) == DialogResult.OK)
            _ = LoadAsync(dlg.FileNames);
    }

    private void OpenFolder()
    {
        using var dlg = new FolderBrowserDialog { Description = "选择音乐文件夹（含子文件夹）" };
        if (dlg.ShowDialog(_form) != DialogResult.OK) return;

        // 扫描放在后台，扫完再回 UI 线程
        var folder = dlg.SelectedPath;
        _folders.Add(folder);
        _ = Task.Run(() =>
        {
            var files = new List<string>();
            try
            {
                foreach (var f in Directory.EnumerateFiles(folder, "*.*", SearchOption.AllDirectories))
                {
                    if (SupportedExtensions.Contains(System.IO.Path.GetExtension(f).ToLowerInvariant()))
                        files.Add(f);
                    if (files.Count >= 20000) break;
                }
            }
            catch { }
            files.Sort(StringComparer.OrdinalIgnoreCase);
            _ui.Post(_ => _ = LoadAsync(files), null);
        });
    }

    private async Task LoadAsync(IReadOnlyList<string> paths)
    {
        if (paths.Count == 0) return;

        // 去掉已经收录过的文件，避免重复添加时曲库出现重复条目
        var seen = new HashSet<string>(_all.Select(i => i.Path), StringComparer.OrdinalIgnoreCase);
        var fresh = paths.Where(p => seen.Add(p)).ToList();
        if (fresh.Count == 0) return;

        var sw = System.Diagnostics.Stopwatch.StartNew();
        var built = await Task.Run(() =>
            fresh.AsParallel()
                 .AsOrdered()
                 .WithDegreeOfParallelism(Math.Clamp(Environment.ProcessorCount, 2, 8))
                 .Select(BuildItem)
                 .Where(i => i != null)
                 .ToList());
        Log($"library: 构建 {built.Count} 首，{sw.ElapsedMilliseconds}ms（缓存 {_metaCache.Count} 条）");

        SaveLibraryCache();

        var wasEmpty = _items.Count == 0;
        _all.AddRange(built!);
        _items.AddRange(built!);
        PushLibrary();
        PushQueue();

        if (wasEmpty && _items.Count > 0)
        {
            // 启动时优先接着上次那首；续播不上才把第一首摆上去
            if (!_resumeTried)
            {
                _resumeTried = true;
                if (TryRestoreSession())
                {
                    _lastTickUtc = DateTime.UtcNow;
                    return;
                }
            }
            // 刚装好、第一次扫出曲库时不要自己出声：把第一首摆上播放条，等用户按播放
            PlayAt(0, autoplay: false);
        }
        else
            PushState();
    }

    private Item? BuildItem(string path)
    {
        var (size, ticks) = FileStamp(path);

        // 文件没动过：直接用上次解析好的结果，一次磁盘标签读取都不做
        if (size > 0)
        {
            lock (_cacheGate)
            {
                if (_metaCache.TryGetValue(path, out var hit) && hit.size == size && hit.ticks == ticks)
                {
                    return new Item
                    {
                        Path = path,
                        Info = new TrackInfo(
                            hit.title, hit.artist, hit.album, path,
                            TimeSpan.FromMilliseconds(hit.durationMs)),
                        Format = hit.format,
                        SampleRate = hit.sampleRate,
                        Bits = hit.bits,
                        BitrateKbps = hit.bitrateKbps,
                        Thumb = hit.thumb
                    };
                }
            }
        }

        try
        {
            var detail = TagReader.ReadDetailed(path);
            var info = detail.Info;

            string format = detail.MimeType.Contains("flac", StringComparison.OrdinalIgnoreCase) ? "FLAC"
                : path.EndsWith(".mp3", StringComparison.OrdinalIgnoreCase) ? "MP3"
                : path.EndsWith(".wav", StringComparison.OrdinalIgnoreCase) ? "WAV"
                : path.EndsWith(".m4a", StringComparison.OrdinalIgnoreCase) ? "M4A"
                : path.EndsWith(".aac", StringComparison.OrdinalIgnoreCase) ? "AAC"
                : System.IO.Path.GetExtension(path).Trim('.').ToUpperInvariant();

            var thumb = MakeThumb(info.CoverBytes, ThumbSmall);

            var entry = new CacheEntry
            {
                path = path,
                size = size,
                ticks = ticks,
                title = info.Title,
                artist = info.Artist,
                album = info.Album,
                durationMs = (long)info.Duration.TotalMilliseconds,
                format = format,
                sampleRate = detail.SampleRate,
                bits = detail.BitsPerSample,
                bitrateKbps = detail.BitrateKbps,
                thumb = thumb
            };
            lock (_cacheGate) _metaCache[path] = entry;
            Interlocked.Exchange(ref _cacheDirty, 1);

            return new Item
            {
                Path = path,
                Info = info,
                Format = format,
                SampleRate = detail.SampleRate,
                Bits = detail.BitsPerSample,
                BitrateKbps = detail.BitrateKbps,
                Cover = info.CoverBytes,
                Thumb = thumb
            };
        }
        catch
        {
            return null;
        }
    }

    private void PlayAt(int index, bool fromHistory = false, bool autoplay = true)
    {
        if (index < 0 || index >= _items.Count) return;
        if (index == _index && _player.Duration > TimeSpan.Zero)
        {
            if (autoplay && !_player.IsPlaying) _player.Play();
            SyncTick();
            PushState();
            return;
        }

        // 随机模式下记住从哪首跳走的，手动「上一首」好退回
        if (_playMode == 2 && !fromHistory && _index >= 0 && _index != index)
            _history.Add(_index);

        _index = index;
        var item = _items[index];
        Log($"play-at {index} mode={_playMode}");
        try
        {
            _player.Load(item.Path);
            if (autoplay) _player.Play();
        }
        catch (Exception ex)
        {
            _ready = true;
            Log($"skip-bad {index}: {ex.Message}");
            // 坏文件别把整条队列卡死：提示一句，然后自己往后跳。
            // 连跳 5 首都打不开就停下（多半是整批都坏了），
            // 免得把 191 首挨个试一遍还一直弹提示
            if (++_badStreak <= 5 && _items.Count > 1)
            {
                Post(new { type = "toast", text = $"跳过无法播放的曲目：{item.Info.Title}" });
                PlayAt((index + 1) % _items.Count);
                return;
            }
            _badStreak = 0;
            Post(new { type = "error", message = $"无法播放：{ex.Message}" });
            return;
        }

        SetVolume(_volume);
        _badStreak = 0;           // 这首放出来了，连续失败计数归零
        if (autoplay) _stats.Touch(item.Path, item.Info.Title, item.Info.Artist);   // 听歌统计：真出声了才算听过
        _lastTickUtc = DateTime.UtcNow;                                // 切歌那一拍别把间隔算进时长
        _lyrics.Clear();          // 先清掉上一首的，免得桌面歌词条闪一下旧词
        if (_abA >= 0 || _abB >= 0) { _abA = -1; _abB = -1; PushFx(); }   // A-B 是按当前这首记的，换歌即作废
        PushTrack();
        PushState();
        SyncTick();
        LoadLyricForCurrent();
    }

    /// 用曲库里的指定索引重建播放队列（歌手、专辑、播放列表、电台都走这里）
    private void SetQueueFromIndices(JsonElement root)
    {
        if (!root.TryGetProperty("indices", out var arr) || arr.ValueKind != JsonValueKind.Array) return;
        var picked = new List<Item>();
        foreach (var e in arr.EnumerateArray())
        {
            if (e.ValueKind != JsonValueKind.Number) continue;
            int i = e.GetInt32();
            if (i >= 0 && i < _all.Count) picked.Add(_all[i]);
        }
        if (picked.Count == 0) return;

        _items.Clear();
        _items.AddRange(picked);
        _index = -1;
        _history.Clear();
        PushQueue();
        PlayAt(0);
    }

    private void PlayLibrary(int index)
    {
        if (index < 0 || index >= _all.Count) return;
        // 队列可能被拖动排序过，索引跟曲库不一定对得上，这里一律按整库重建再定位
        _items.Clear();
        _items.AddRange(_all);
        _index = -1;
        _history.Clear();
        PushQueue();
        PlayAt(index);
    }

    private void RestoreFullQueue()
    {
        if (_all.Count == 0) return;
        _items.Clear();
        _items.AddRange(_all);
        _index = -1;
        _history.Clear();
        PushQueue();
        PlayAt(0);
    }

    /// <summary>
    /// 重排当前播放队列，但不打断播放：记住正在放的那一首，排完再把它指回来。
    /// 只动 _items 的顺序，播放器、进度、歌词一概不碰。
    /// </summary>
    private void SortQueue(JsonElement root)
    {
        if (_items.Count < 2) return;
        var field = root.TryGetProperty("field", out var f) ? f.GetString() : null;
        int dir = root.TryGetProperty("dir", out var d) && d.ValueKind == JsonValueKind.Number && d.GetDouble() < 0 ? -1 : 1;
        if (string.IsNullOrEmpty(field)) return;

        var cur = _index >= 0 && _index < _items.Count ? _items[_index] : null;
        var ordered = field switch
        {
            "none" => _items.OrderBy(i => _all.IndexOf(i)),
            "title" => _items.OrderBy(i => i.Info.Title ?? "", StringComparer.CurrentCulture),
            "artist" => _items.OrderBy(i => i.Info.Artist ?? "", StringComparer.CurrentCulture),
            "album" => _items.OrderBy(i => i.Info.Album ?? "", StringComparer.CurrentCulture),
            "duration" => _items.OrderBy(i => i.Info.Duration),
            "format" => _items.OrderBy(i => i.Format ?? "", StringComparer.OrdinalIgnoreCase),
            _ => _items.OrderBy(i => i.Info.Title ?? "", StringComparer.CurrentCulture)
        };

        var next = ordered.ToList();
        if (dir < 0) next.Reverse();
        _items.Clear();
        _items.AddRange(next);
        _index = cur == null ? -1 : _items.IndexOf(cur);
        PushQueue();
    }

    /// <summary>「推荐到队列」：把某一首插到正在放的那首后面，插完马上能接上。</summary>
    private void InsertIntoQueue(int index)
    {
        if (index < 0 || index >= _all.Count) return;
        var item = _all[index];
        var at = _index >= 0 && _index < _items.Count ? _index + 1 : _items.Count;
        _items.Remove(item);                  // 已经在队列里就先摘掉，避免重复
        if (at > _items.Count) at = _items.Count;
        _items.Insert(at, item);
        if (_index >= 0 && _items.IndexOf(item) <= _index) _index++;
        PushQueue();
        Post(new { type = "toast", text = "已推荐到播放队列" });
    }

    /// <summary>播放模式：0 顺序循环 · 1 单曲循环 · 2 随机 · 3 倒序 · 4 播完即停</summary>
    private void SetPlayMode(int mode)
    {
        int next = mode switch
        {
            1 or 2 or 3 or 4 => mode,
            _ => 0,
        };
        if (next == _playMode) return;

        _playMode = next;
        // 进出随机时历史作废，避免上一首退到不相干的歌
        _history.Clear();
        Log("play-mode=" + _playMode);
        PushState();
    }

    /// <summary>随机抽一首，尽量不抽到正在播的这首。</summary>
    private int RandomIndex()
    {
        int n = _items.Count;
        if (n <= 1) return n == 1 ? 0 : -1;
        int pick;
        do { pick = Random.Shared.Next(n); } while (pick == _index);
        return pick;
    }

    /// <summary>一首播完后的自动续播，按播放模式走。</summary>
    private void OnEnded()
    {
        if (_items.Count == 0) return;
        Log($"ended mode={_playMode} idx={_index}");

        // 「本曲结束后暂停」优先于任何续播模式
        if (_sleepTrackEnd)
        {
            _sleepTrackEnd = false;
            _player.Pause();
            _player.Seek(TimeSpan.Zero);
            SyncTick();
            PushState();
            PushFx();
            Post(new { type = "sleep", text = "已按睡眠定时在本曲结束后暂停" });
            return;
        }

        switch (_playMode)
        {
            case 1: // 单曲循环：原地重播
                _player.Seek(TimeSpan.Zero);
                _player.Play();
                break;

            case 4: // 播完即停：停下并回到开头，等用户自己动
                _player.Pause();
                _player.Seek(TimeSpan.Zero);
                break;

            case 3: // 倒序：往编号小的方向走，走到第一首就停
                if (_index > 0) { PlayAt(_index - 1); return; }
                _player.Pause();
                _player.Seek(TimeSpan.Zero);
                break;

            case 2: // 随机
                PlayAt(RandomIndex());
                return;

            default: // 顺序循环
                PlayAt((_index + 1) % _items.Count);
                return;
        }

        SyncTick();
        PushState();
    }

    private void Next()
    {
        if (_items.Count == 0) return;
        Log($"next mode={_playMode} idx={_index}");

        // 倒序里「下一首」是往编号小的方向走（和上一首方向相反）
        if (_playMode == 3)
        {
            PlayAt((_index - 1 + _items.Count) % _items.Count);
            return;
        }
        if (_playMode == 2)
        {
            PlayAt(RandomIndex());
            return;
        }
        PlayAt((_index + 1) % _items.Count);
    }

    private void Prev()
    {
        if (_items.Count == 0) return;
        Log($"prev mode={_playMode} idx={_index} hist={_history.Count}");

        if (_playMode == 3)
        {
            PlayAt((_index + 1) % _items.Count);
            return;
        }
        // 随机模式：有历史就原路退回，没历史才真的随机
        if (_playMode == 2 && _history.Count > 0)
        {
            int back = _history[^1];
            _history.RemoveAt(_history.Count - 1);
            if (back >= 0 && back < _items.Count) { PlayAt(back, fromHistory: true); return; }
        }
        PlayAt((_index - 1 + _items.Count) % _items.Count);
    }

    private void SetVolume(float v)
    {
        _volume = Math.Clamp(v, 0f, 1f);
        _player.Volume = _volume;
    }

    // ---------------- 播放增强：速度 / 移调 / 均衡 / A-B / 睡眠 ----------------

    private void SetSpeed(float v)
    {
        _rate = Math.Clamp(v, 0.5f, 2f);
        _player.SetPlaybackRate(_rate);
        PushFx();
    }

    private void SetKeepPitch(bool v)
    {
        _keepPitch = v;
        _player.SetKeepPitch(v);
        PushFx();
    }

    private void SetSemitones(int v)
    {
        _semitones = Math.Clamp(v, -12, 12);
        _player.SetSemitones(_semitones);
        PushFx();
    }

    private void SetEqualizer(JsonElement root)
    {
        if (root.TryGetProperty("enabled", out var e) && e.ValueKind == JsonValueKind.Number)
            _eqOn = e.GetDouble() != 0;

        var gains = AudioEqualizerPresets.NormalizeGains(null);
        var presetId = root.TryGetProperty("preset", out var p) ? p.GetString() : null;
        if (!string.IsNullOrEmpty(presetId) && AudioEqualizerPresets.TryGet(presetId, out var def))
        {
            _eqPreset = def.Id;
            gains = AudioEqualizerPresets.NormalizeGains(def.GainsDb);
        }
        else if (AudioEqualizerPresets.TryGet(_eqPreset, out var cur))
        {
            gains = AudioEqualizerPresets.NormalizeGains(cur.GainsDb);
        }

        _player.TrySetEqualizer(_eqOn, gains);
        PushFx();
    }

    private void SetAbLoop(JsonElement root)
    {
        var action = root.TryGetProperty("action", out var a) ? a.GetString() : null;
        switch (action)
        {
            case "a":
                _abA = (int)_player.Position.TotalMilliseconds;
                if (_abB <= _abA) _abB = -1;
                break;
            case "b":
                _abB = (int)_player.Position.TotalMilliseconds;
                if (_abA < 0 || _abB <= _abA + 500)
                {
                    // B 点必须真的在 A 点之后，否则这一段会变成死循环
                    _abB = -1;
                    _abA = -1;
                    Post(new { type = "toast", text = "B 点要落在 A 点之后，已清除" });
                }
                break;
            case "clear":
                _abA = -1;
                _abB = -1;
                break;
        }
        PushFx();
    }

    private void SetSleep(JsonElement root)
    {
        var mode = root.TryGetProperty("mode", out var m) ? m.GetString() : null;
        switch (mode)
        {
            case "cancel":
                _sleepAt = DateTime.MinValue;
                _sleepTrackEnd = false;
                _sleepTimer.Stop();
                Post(new { type = "toast", text = "已取消睡眠定时" });
                break;
            case "track-end":
                _sleepTrackEnd = true;
                _sleepAt = DateTime.MinValue;
                _sleepTimer.Stop();
                Post(new { type = "toast", text = "本曲结束后暂停" });
                break;
            default:
                int minutes = (int)ReadNumber(root, "minutes");
                if (minutes <= 0) return;
                _sleepAt = DateTime.Now.AddMinutes(minutes);
                _sleepTrackEnd = false;
                _sleepTimer.Start();
                Post(new { type = "toast", text = $"{minutes} 分钟后暂停播放" });
                break;
        }
        PushFx();
    }

    private void CheckSleep()
    {
        if (_sleepAt == DateTime.MinValue)
        {
            _sleepTimer.Stop();
            return;
        }
        if (DateTime.Now < _sleepAt) return;

        _sleepAt = DateTime.MinValue;
        _sleepTimer.Stop();
        if (_player.IsPlaying) _player.Pause();
        SyncTick();
        PushState();
        PushFx();
        Post(new { type = "sleep", text = "睡眠定时已到，已暂停播放" });
    }

    /// <summary>播放增强的当前状态，页面据此回显。</summary>
    private void PushFx()
    {
        Post(new
        {
            type = "fx",
            rate = _rate,
            keepPitch = _keepPitch,
            semitones = _semitones,
            eqEnabled = _eqOn,
            eqPreset = _eqPreset,
            abA = _abA,
            abB = _abB,
            sleepLeftMs = _sleepAt == DateTime.MinValue
                ? -1
                : (long)Math.Max(0, (_sleepAt - DateTime.Now).TotalMilliseconds),
            sleepTrackEnd = _sleepTrackEnd
        });
    }


    /// <summary>命令行带路径时直接装载：目录则递归扫描，文件则加入列表；不给就直接装系统「音乐」库。</summary>
    private void LoadStartupArgs()
    {
        if (_startupArgs.Length > 0)
        {
            var dir = _startupArgs.FirstOrDefault(Directory.Exists);
            if (dir != null) { ScanFolder(dir); return; }

            var files = _startupArgs.Where(File.Exists).ToArray();
            if (files.Length > 0) { _ = LoadAsync(files); return; }
        }

        // 双击图标启动、谁也没传路径时，别给用户一个空曲库
        var music = Environment.GetFolderPath(Environment.SpecialFolder.MyMusic);
        if (string.IsNullOrEmpty(music) || !Directory.Exists(music)) return;

        // 设置里关掉「启动时扫描」就不扫：曲库留空，用户手动「重新扫描」还能补回来
        if (!AppPrefs.Load().ScanOnStart)
        {
            Log("startup scan: 已按设置跳过");
            return;
        }
        ScanFolder(music);
    }

    // ---------------- 重新扫描 / 检测重复 ----------------

    /// <summary>扫过的文件夹都记一笔，「重新扫描」时按这张表来，不用再让用户挑一次。</summary>
    private readonly HashSet<string> _folders = new(StringComparer.OrdinalIgnoreCase);

    /// <summary>设置里点「重新扫描音乐库」：把已知文件夹连同系统「音乐」全扫一遍，新文件补进曲库。</summary>
    private void RescanLibrary()
    {
        var folders = _folders.ToList();
        var music = Environment.GetFolderPath(Environment.SpecialFolder.MyMusic);
        if (!string.IsNullOrEmpty(music) && Directory.Exists(music) && !folders.Contains(music))
            folders.Add(music);

        if (folders.Count == 0)
        {
            Post(new { type = "rescan-done", added = 0 });
            return;
        }

        var before = _all.Count;
        _ = Task.Run(async () =>
        {
            var files = new List<string>();
            foreach (var folder in folders)
            {
                try
                {
                    foreach (var f in Directory.EnumerateFiles(folder, "*.*", SearchOption.AllDirectories))
                    {
                        if (SupportedExtensions.Contains(System.IO.Path.GetExtension(f).ToLowerInvariant()))
                            files.Add(f);
                        if (files.Count >= 40000) break;
                    }
                }
                catch { }
            }
            files.Sort(StringComparer.OrdinalIgnoreCase);
            _ui.Post(_ => _ = LoadAsync(files), null);

            // LoadAsync 里读标签要时间，等一拍再报增量；准数前端以 library 推送为准
            await Task.Delay(1500);
            _ui.Post(_ => Post(new { type = "rescan-done", added = _all.Count - before }), null);
        });
    }

    /// <summary>检测重复文件：先按大小分组，再对同一大小的文件算"头尾各 512KB + 长度"的指纹。</summary>
    private void FindDuplicates()
    {
        var snapshot = _all
            .Select(i => new { i.Path, Title = i.Info.Title, Artist = i.Info.Artist })
            .ToList();

        _ = Task.Run(() =>
        {
            var groups = new List<List<object>>();
            try
            {
                var bySize = snapshot
                    .Where(x => File.Exists(x.Path))
                    .Select(x => new { x.Path, x.Title, x.Artist, Size = new FileInfo(x.Path).Length })
                    .Where(x => x.Size > 0)
                    .GroupBy(x => x.Size)
                    .Where(g => g.Count() > 1);

                foreach (var g in bySize)
                {
                    var byHash = new Dictionary<string, List<(string Path, string Title, string Artist, long Size)>>();
                    foreach (var x in g)
                    {
                        var h = QuickHash(x.Path, x.Size);
                        if (h == null) continue;
                        if (!byHash.TryGetValue(h, out var list))
                            byHash[h] = list = new List<(string, string, string, long)>();
                        list.Add((x.Path, x.Title, x.Artist, x.Size));
                    }

                    foreach (var kv in byHash)
                    {
                        if (kv.Value.Count < 2) continue;
                        groups.Add(kv.Value
                            .Select(v => (object)new { path = v.Path, title = v.Title, artist = v.Artist, size = v.Size })
                            .ToList());
                    }
                }
            }
            catch (Exception ex) { Log("dupes: " + ex.Message); }

            // 太多了页面也放不下，先给前 60 组
            Post(new { type = "dupes", groups = groups.Take(60).ToList() });
        });
    }

    private static string? QuickHash(string path, long size)
    {
        try
        {
            const int Chunk = 512 * 1024;
            using var fs = File.OpenRead(path);
            using var sha = System.Security.Cryptography.SHA256.Create();

            var head = new byte[(int)Math.Min(Chunk, size)];
            var n = fs.Read(head, 0, head.Length);
            sha.TransformBlock(head, 0, n, null, 0);

            if (size > head.Length)
            {
                fs.Seek(Math.Max(0, size - Chunk), SeekOrigin.Begin);
                var tail = new byte[(int)Math.Min(Chunk, size)];
                var m = fs.Read(tail, 0, tail.Length);
                sha.TransformBlock(tail, 0, m, null, 0);
            }

            sha.TransformFinalBlock([], 0, 0);
            return Convert.ToHexString(sha.Hash!) + ":" + size;
        }
        catch { return null; }
    }

    // ---------------- 曲库元数据缓存 ----------------
    // 每次启动都拿 TagLib 把所有文件重新解一遍（标签 + 内嵌封面 + 生成缩略图），
    // 曲库一大启动就明显卡。这里按「路径 + 大小 + 修改时间」缓存解析结果：
    // 文件没动就直接用上次的，只有新增 / 改过的文件才真去读。

    private sealed class CacheEntry
    {
        public string path { get; set; } = "";
        public long size { get; set; }
        public long ticks { get; set; }
        public string title { get; set; } = "";
        public string artist { get; set; } = "";
        public string album { get; set; } = "";
        public long durationMs { get; set; }
        public string format { get; set; } = "AUDIO";
        public int sampleRate { get; set; }
        public int bits { get; set; }
        public int bitrateKbps { get; set; }
        public string? thumb { get; set; }
    }

    private readonly Dictionary<string, CacheEntry> _metaCache = new(StringComparer.OrdinalIgnoreCase);
    private readonly object _cacheGate = new();
    private int _cacheDirty;

    private static string AppDataDir
    {
        get
        {
            var dir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "DreamMusic");
            Directory.CreateDirectory(dir);
            return dir;
        }
    }

    private static string LibraryCachePath => Path.Combine(AppDataDir, "library-cache.json");

    private void LoadLibraryCache()
    {
        try
        {
            var path = LibraryCachePath;
            if (!File.Exists(path)) return;
            var list = JsonSerializer.Deserialize<List<CacheEntry>>(File.ReadAllText(path));
            if (list == null) return;

            lock (_cacheGate)
                foreach (var e in list)
                    if (!string.IsNullOrEmpty(e.path)) _metaCache[e.path] = e;

            Log($"library-cache: 读到 {_metaCache.Count} 条");
        }
        catch (Exception ex) { Log("library-cache load: " + ex.Message); }
    }

    private void SaveLibraryCache()
    {
        if (Interlocked.Exchange(ref _cacheDirty, 0) == 0) return;
        try
        {
            List<CacheEntry> snapshot;
            lock (_cacheGate) snapshot = _metaCache.Values.ToList();
            File.WriteAllText(LibraryCachePath, JsonSerializer.Serialize(snapshot));
            Log($"library-cache: 写入 {snapshot.Count} 条");
        }
        catch (Exception ex) { Log("library-cache save: " + ex.Message); }
    }

    private static (long Size, long Ticks) FileStamp(string path)
    {
        try
        {
            var fi = new FileInfo(path);
            return fi.Exists ? (fi.Length, fi.LastWriteTimeUtc.Ticks) : (0, 0);
        }
        catch { return (0, 0); }
    }

    /// <summary>缓存命中的曲目不带封面字节（省启动时读整张图），真要用时现读一次并记住。</summary>
    private static byte[]? EnsureCover(Item item)
    {
        if (item.Cover != null) return item.Cover;
        try
        {
            var cover = TagReader.Read(item.Path).CoverBytes;
            if (cover is { Length: > 0 }) item.Cover = cover;
            return cover;
        }
        catch { return null; }
    }

    private void ScanFolder(string folder)
    {
        _folders.Add(folder);
        _ = Task.Run(() =>
        {
            var sw = System.Diagnostics.Stopwatch.StartNew();
            var files = new List<string>();
            try
            {
                foreach (var f in Directory.EnumerateFiles(folder, "*.*", SearchOption.AllDirectories))
                {
                    if (SupportedExtensions.Contains(System.IO.Path.GetExtension(f).ToLowerInvariant()))
                        files.Add(f);
                    if (files.Count >= 20000) break;
                }
            }
            catch { }
            files.Sort(StringComparer.OrdinalIgnoreCase);
            Log($"scan: {files.Count} 首，遍历 {sw.ElapsedMilliseconds}ms（{folder}）");
            _ui.Post(_ => _ = LoadAsync(files), null);
        });
    }

    private void RevealCurrent()
    {
        if (_index < 0 || _index >= _items.Count) return;
        RevealPath(_items[_index].Path);
    }

    private void RevealPath(string? path)
    {
        if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return;
        try
        {
            Process.Start("explorer.exe", $"/select,\"{path}\"");
        }
        catch { }
    }

    // ---------------- 桌面歌词窗 ----------------

    /// <summary>切歌后主动读一次同名 .lrc：桌面歌词窗不依赖页面有没有请求。</summary>
    private void LoadLyricForCurrent()
    {
        if (_index < 0 || _index >= _items.Count)
        {
            _lyrics.Clear();
            return;
        }
        PushLyric(_items[_index].Path);
    }

    public void ToggleDesktopLyric()
    {
        if (HasDesktopLyric) { HideDesktopLyric(); return; }
        ShowDesktopLyric();
    }

    public void ShowDesktopLyric()
    {
        _lyricStyle ??= LyricStyle.Load();

        if (_lyricWindow is { IsDisposed: false })
        {
            _lyricWindow.Show();
            _lyricWindow.ApplyStyle(_lyricStyle, false);
            _lyricWindow.StartTracking();
            _lyricWindow.Activate();
            Post(new { type = "desktop-lyric", on = true });
            return;
        }

        _lyricWindow = new LyricWindow(this, _lyricStyle);
        _lyricWindow.FormClosed += (_, _) =>
        {
            _lyricWindow = null;
            Post(new { type = "desktop-lyric", on = false });
        };
        _lyricWindow.Show();
        _lyricWindow.StartTracking();
        Post(new { type = "desktop-lyric", on = true });
    }

    public void HideDesktopLyric()
    {
        if (_lyricWindow is { IsDisposed: false })
        {
            _lyricWindow.StopTracking();
            _lyricWindow.Hide();
            _lyricWindow.Close();
        }
        _lyricWindow = null;
        Post(new { type = "desktop-lyric", on = false });
    }

    // 给桌面歌词窗用的播放控制
    public void TogglePlay()
    {
        if (_player.IsPlaying) _player.Pause(); else _player.Play();
        SyncTick();
        PushState();
    }

    public void NextTrack() => Next();

    public void PrevTrack() => Prev();

    public void ChangeVolume(int deltaPercent)
    {
        SetVolume(_volume + deltaPercent / 100f);
        PushState();
    }

    public void SeekToMs(int ms)
    {
        _player.Seek(TimeSpan.FromMilliseconds(ms));
        PushState();
    }

    // ---------------- 断点续播 / 听歌统计 / 预设文件 ----------------

    /// <summary>把「正在放的是哪个文件、放到第几毫秒」写进 session.json。</summary>
    private void SaveSession()
    {
        if (_index < 0 || _index >= _items.Count) return;
        var item = _items[_index];
        _session.Path = item.Path;
        _session.PosMs = (long)_player.Position.TotalMilliseconds;
        _session.Title = item.Info.Title;
        _session.Artist = item.Info.Artist;
        _session.Save();
    }

    /// <summary>
    /// 启动时把上次那首摆回播放条，停在原来的秒数上，**不自动出声**。
    /// 用户按播放才继续，免得半夜开机突然开始放歌。
    /// 记录失效（文件删了、移走了、关掉开关）就返回 false，调用方退回去放第一首。
    /// </summary>
    private bool TryRestoreSession()
    {
        if (!_prefs.ResumeOnStart) { Log("resume: 设置里关掉了续播"); return false; }

        var path = _session.Path;
        if (string.IsNullOrEmpty(path)) { Log("resume: 没有续播记录"); return false; }
        if (!File.Exists(path)) { Log("resume: 上次的文件不在了 " + path); return false; }

        var idx = _all.FindIndex(x => string.Equals(x.Path, path, StringComparison.OrdinalIgnoreCase));
        if (idx < 0) { Log("resume: 不在曲库里 " + path); return false; }

        var item = _all[idx];
        try
        {
            _player.Load(item.Path);
        }
        catch (Exception ex)
        {
            Log("resume: 装载失败 " + ex.Message);
            return false;
        }

        var pos = Math.Max(0, _session.PosMs);
        var durMs = _player.Duration.TotalMilliseconds;
        // 上次已经听到结尾（差不到 2 秒）就从头开始，别一进来就卡在末尾
        if (durMs > 0 && pos > durMs - 2000) pos = 0;
        if (pos > 0)
        {
            try { _player.Seek(TimeSpan.FromMilliseconds(pos)); } catch { pos = 0; }
        }

        _items.Clear();
        _items.AddRange(_all);
        _index = idx;
        _history.Clear();
        SetVolume(_volume);

        PushQueue();
        PushTrack();
        PushState();
        LoadLyricForCurrent();
        Post(new
        {
            type = "resumed",
            title = item.Info.Title,
            artist = item.Info.Artist,
            positionMs = (long)_player.Position.TotalMilliseconds,
            savedAt = _session.SavedAt
        });
        Log($"resume: 续播 {idx} @{pos}ms {item.Info.Title}");
        return true;
    }

    private void PushStats() => Post(_stats.Snapshot());

    /// <summary>把本机已安装的字体族名发一份给页面，歌词字体下拉用它。</summary>
    private void PushFonts()
    {
        var list = new List<string>();
        try
        {
            using var col = new System.Drawing.Text.InstalledFontCollection();
            foreach (var f in col.Families)
            {
                var n = f.Name;
                // "@" 开头的是竖排变体，页面上用不到
                if (!string.IsNullOrWhiteSpace(n) && !n.StartsWith("@", StringComparison.Ordinal))
                    list.Add(n);
            }
        }
        catch (Exception ex)
        {
            Log("fonts: " + ex);
        }
        list.Sort(StringComparer.CurrentCulture);
        Post(new { type = "fonts", list });
    }

    /// <summary>
    /// 别的实例把文件递过来了（在资源管理器里双击音频＝默认播放器的日常用法）。
    /// 先把文件并进曲库，然后直接播第一个。
    /// </summary>
    public async void OpenExternalFiles(IReadOnlyList<string> paths)
    {
        var files = paths.Where(p => File.Exists(p)).ToList();
        if (files.Count == 0)
        {
            // 没有文件：到前面来就行（配合"再点一次图标"的用法）
            Post(new { type = "toast", text = "梦之音乐已经在运行" });
            return;
        }

        try
        {
            await LoadAsync(files);
            var idx = _items.FindIndex(i => string.Equals(i.Path, files[0], StringComparison.OrdinalIgnoreCase));
            if (idx >= 0) PlayAt(idx);
        }
        catch (Exception ex)
        {
            Log("external-open: " + ex);
        }
    }

    /// <summary>
    /// 正式版第一次跑就自己把音频格式登记上——用户说了"要它自己注册成默认"。
    /// 但有两个克制：一是不在 Debug 目录下运行时才做（免得开发期把 HKCU 指到 bin\Debug）；
    /// 二是只登记、不抢默认（Win10 起系统根本不允许程序替用户改默认），登记完提示一句去设置里点一下。
    /// </summary>
    private bool _assocChecked;

    private void MaybeAutoRegister()
    {
        if (_assocChecked) return;
        _assocChecked = true;
        try
        {
            if (Application.ExecutablePath.Contains(@"\bin\Debug\", StringComparison.OrdinalIgnoreCase)) return;
            if (Application.ExecutablePath.Contains(@"\bin\Release\", StringComparison.OrdinalIgnoreCase)) return;

            var (registered, listed, _) = ShellIntegration.State();
            // 换过目录/重装过也要重登记：命令还指着旧的 exe 就等于没登记
            if (registered && listed >= ShellIntegration.Exts.Length && ShellIntegration.PointsAtCurrentExe()) return;

            var n = ShellIntegration.Register();
            if (n > 0)
                Post(new { type = "toast", text = $"已登记 {n} 种音频格式，去「设置 → 默认应用」点一下就能接管双击播放" });
            PushWinState();
        }
        catch { }
    }

    /// <summary>把 Windows 集成的现状告诉页面：注册没注册、关联了几种、媒体控制通不通。</summary>
    private void PushWinState()
    {
        var (registered, listed, defaults) = ShellIntegration.State();
        Post(new
        {
            type = "winstate",
            registered,
            exts = listed,
            defaults,
            total = ShellIntegration.Exts.Length,
            formats = ShellIntegration.Exts,
            media = _media.IsActive,
            exe = Application.ExecutablePath
        });
    }

    /// <summary>导出预设：页面把所有 dm.* 键交上来，宿主办文件对话框写盘。</summary>
    private void ExportPreset(JsonElement root)
    {
        try
        {
            var ls = new Dictionary<string, string>(StringComparer.Ordinal);
            if (root.TryGetProperty("ls", out var lsEl) && lsEl.ValueKind == JsonValueKind.Object)
            {
                foreach (var p in lsEl.EnumerateObject())
                    if (p.Value.ValueKind == JsonValueKind.String)
                        ls[p.Name] = p.Value.GetString() ?? "";
            }
            if (ls.Count == 0)
            {
                Post(new { type = "toast", text = "没有可导出的设置" });
                return;
            }

            var file = PresetFile.Export(_form, ls, _prefs);
            if (string.IsNullOrEmpty(file))
            {
                Post(new { type = "toast", text = "已取消导出" });
                return;
            }
            Log("preset export: " + file + " keys=" + ls.Count);
            Post(new { type = "toast", text = $"预设已导出（{ls.Count} 项）：{System.IO.Path.GetFileName(file)}" });
        }
        catch (Exception ex)
        {
            Log("preset export fail: " + ex);
            Post(new { type = "error", message = "导出预设失败：" + ex.Message });
        }
    }

    /// <summary>导入预设：读文件，把整包设置和系统开关回给页面，页面写进 localStorage 后自己重载。</summary>
    private void ImportPreset()
    {
        try
        {
            var got = PresetFile.Import(_form);
            if (got == null) { Post(new { type = "toast", text = "已取消导入" }); return; }

            if (got.Prefs != null)
            {
                _prefs = got.Prefs;
                _prefs.Save();
                _form.CloseToTray = _prefs.CloseToTray;
                ApplySleepBlock();
            }

            Log($"preset import: {got.FileName} keys={got.Ls.Count}");
            Post(new
            {
                type = "preset-loaded",
                file = got.FileName,
                ls = got.Ls,
                prefs = new
                {
                    closeToTray = _prefs.CloseToTray,
                    preventSleep = _prefs.PreventSleep,
                    scanOnStart = _prefs.ScanOnStart,
                    resumeOnStart = _prefs.ResumeOnStart
                }
            });
        }
        catch (Exception ex)
        {
            Log("preset import fail: " + ex);
            Post(new { type = "error", message = "导入预设失败：" + ex.Message });
        }
    }

    // ---------------- 计时 ----------------

    private void SyncTick()
    {
        ApplySleepBlock();
        if (_player.IsPlaying)
        {
            if (!_tick.Enabled) _tick.Start();
            if (!_lite && !_specTimer.Enabled) _specTimer.Start();   // 省电档不转频谱
        }
        else
        {
            _tick.Stop();
            PushSpectrum();
        }
    }

    /// <summary>把 32 段频谱推给页面。没在播时推一次 on=false 收手，省得空转。</summary>
    private void PushSpectrum()
    {
        if (!_ready) return;

        /* 省电档：窗口收起来了，频谱没人看。别算、别推，音频侧也不必再算 FFT。
           注意桌面歌词是另一个窗口、自己的 70ms 计时器直接读 _player.Position，不经过这里。 */
        if (_lite)
        {
            if (_specOn)
            {
                _specOn = false;
                _player.SetSpectrumEnabled(false);
                Post(new { type = "spectrum", on = false });
            }
            _specTimer.Stop();
            return;
        }

        if (!_player.IsPlaying)
        {
            if (_specOn)
            {
                _specOn = false;
                Post(new { type = "spectrum", on = false });
            }
            _specTimer.Stop();
            return;
        }

        if (!_specOn)
        {
            _specOn = true;
            _player.SetSpectrumEnabled(true);
        }

        if (!_player.TryGetSpectrum(_specBands)) return;

        var copy = new float[_specBands.Length];
        Array.Copy(_specBands, copy, copy.Length);
        Post(new { type = "spectrum", on = true, bands = copy });
    }

    private void OnTick()
    {
        // 播放状态随时会变（暂停、切歌、播完），顺带校一下系统防睡眠标记
        ApplySleepBlock();

        var nowUtc = DateTime.UtcNow;
        var delta = (nowUtc - _lastTickUtc).TotalSeconds;
        _lastTickUtc = nowUtc;

        // 没在播就收工，把位置推送停掉，省得空转
        if (!_player.WantsPlay)
        {
            _tick.Stop();
            _stuckSince = default;
            /* 收工前必须告一次真停：只停推送不说一声，页面那头还按墙钟往前推算，
               表现就是"声音早没了，歌词还在跑"。 */
            PushState();
            return;
        }

        /* 设备刚重建的瞬间 IsPlaying 会短暂为假，这时候不能直接收工，否则位置推送就断在这儿了。
           但也不能无限等：声卡被独占、驱动崩了的时候它永远起不来，那就成了"进度条不动、
           歌词冻在那一句、界面还显示在播"。等满 5 秒先原地重试一次，仍不行就收摊并告知页面。 */
        if (!_player.IsPlaying)
        {
            if (_stuckSince == default) _stuckSince = nowUtc;
            else if ((nowUtc - _stuckSince).TotalSeconds > 5)
            {
                _stuckSince = default;
                if (!_player.RetryPlay())
                {
                    _player.AbortPlayback();
                    _tick.Stop();
                    PushState();
                    Post(new { type = "error", message = "音频设备无响应，已停止播放" });
                }
            }
            return;
        }
        _stuckSince = default;

        // 听歌时长：只累加"真在出声"的这段时间。delta 异常大说明机器睡过去了，跨过它
        if (delta > 0 && delta < 5)
        {
            var cur = _index >= 0 && _index < _items.Count ? _items[_index].Path : null;
            _stats.Add(cur, delta);
        }

        // 每 3 秒落一次续播位置，每 15 秒落一次统计，关机/掉电最多丢十几秒
        if ((nowUtc - _lastSessionSave).TotalSeconds >= 3 && _index >= 0)
        {
            _lastSessionSave = nowUtc;
            SaveSession();
        }
        if ((nowUtc - _lastStatsSave).TotalSeconds >= 15)
        {
            _lastStatsSave = nowUtc;
            _stats.Save();
            PushStats();
        }

        // A-B 循环：tick 是 200ms 粒度，回跳点误差最多 200ms，够用且不折腾解码器
        if (_abA >= 0 && _abB > _abA && _player.Position.TotalMilliseconds >= _abB)
            _player.Seek(TimeSpan.FromMilliseconds(_abA));

        /* 先读回执号、再读位置：读到新号，说明基准已经钉好，后面的位置一定基于新基准；
           反过来只会拿到"旧号 + 新位置"，页面会当残帧丢掉，无害。顺序不能颠倒。 */
        var sid = _sid;
        var posMs = (long)_player.Position.TotalMilliseconds;
        var durMs = (long)_player.Duration.TotalMilliseconds;

        /* 解码器在文件尾之后还会继续吐样本（实测：跳转后从 270s 接着读，能再读满一整首），
           位置被夹在总时长上，于是进度条到顶、歌词放完，声音却还在唱。到点就认结束。 */
        if (durMs > 0 && posMs >= durMs && _player.IsPlaying)
        {
            OnEnded();
            return;
        }
        Post(new
        {
            type = "pos",
            positionMs = posMs,
            sid = sid,
            durationMs = durMs,
            // 状态和倍速跟着位置一起发：页面只靠 pos 这一条就能算对时间，不用等 state
            rate = _player.Rate,
            playing = true
        });

        // 进度也报给系统面板（内部限流到每秒一次）；复用本帧快照，不再重复读声卡位置
        _media.SetPlayback(true, (int)posMs, (int)durMs);
    }

    // ---------------- 下行推送 ----------------

    private void PushAll()
    {
        PushLibrary();
        PushQueue();
        PushTrack();
        PushState();
        PushFx();
    }

    /// 一次性把整个曲库发给前端，前端的音乐库/歌手/播放列表都基于它渲染
    private void PushLibrary()
    {
        Post(new
        {
            type = "library",
            items = _all.Select(i => new
            {
                title = i.Info.Title,
                artist = i.Info.Artist,
                album = i.Info.Album,
                durationMs = (long)i.Info.Duration.TotalMilliseconds,
                // 详情面板要用这些字段，全库一次带过去，省得为每首歌再跑一趟往返
                format = i.Format,
                sampleRate = i.SampleRate,
                bits = i.Bits,
                bitrateKbps = i.BitrateKbps,
                path = i.Path,
                // 缩略图随曲库一起下发：页面渲染完就能直接贴封面，
                // 不用为每一行再发一次 get-cover 往返（那是启动后满屏飞机图标的根因）
                thumb = i.Thumb
            })
        });
    }

    private void PushState()
    {
        var item = _index >= 0 && _index < _items.Count ? _items[_index] : null;
        Post(new
        {
            type = "state",
            playing = _player.IsPlaying,
            positionMs = (long)_player.Position.TotalMilliseconds,
            durationMs = (long)_player.Duration.TotalMilliseconds,
            rate = _player.Rate,
            volume = (int)Math.Round(_volume * 100),
            index = _index,
            count = _items.Count,
            mode = _playMode,
            track = item == null ? null : new
            {
                title = item.Info.Title,
                artist = item.Info.Artist,
                album = item.Info.Album,
                format = item.Format,
                sampleRate = item.SampleRate,
                bits = item.Bits,
                bitrateKbps = item.BitrateKbps,
                path = item.Path
            }
        });

        // 状态同步给系统：媒体键、音量卡片上的播放/暂停图标都看这一份
        _media.SetPlayback(_player.IsPlaying,
            (int)_player.Position.TotalMilliseconds,
            (int)_player.Duration.TotalMilliseconds, force: true);
        ShellIntegration.UpdateThumbPlay(_form.Handle, _player.IsPlaying);
    }

    /// <summary>
    /// 只回一张封面。页面队列按需请求，避免一次推 191 首的 base64 图片。
    /// </summary>
    // 列表缩略图缓存：封面原图动辄 1000px 以上，直接 base64 丢给页面，
    // 一屏十几张解码出来就是几十上百兆位图，滚两下渲染线程就卡死。
    // 列表只显示 40~56px，这里统一缩到 96px 再发，体积从几百 KB 降到几 KB。
    private readonly Dictionary<(Item, int), string?> _thumbCache = new();

    private const int ThumbSmall = 96;   // 列表行只有 40px
    private const int ThumbBig = 1024;   // 推荐卡、详情面板这类 150~300px 的位置，留足放大余量

    private string? ThumbDataUri(Item item, int size)
    {
        if (size <= 0) size = ThumbSmall;
        // 小图扫描时已经缩好了，直接命中
        if (size == ThumbSmall && item.Thumb is { Length: > 0 }) return item.Thumb;
        var key = (item, size);
        if (_thumbCache.TryGetValue(key, out var hit)) return hit;
        // 大图只给推荐卡/详情面板用，一次最多 9 张；给个上限，换几轮推荐也不至于越攒越多
        if (_thumbCache.Count > 240) _thumbCache.Clear();
        var uri = MakeThumb(EnsureCover(item), size);
        _thumbCache[key] = uri;
        return uri;
    }

    private static string? MakeThumb(byte[]? data, int size)
    {
        if (data is not { Length: > 0 }) return null;
        try
        {
            using var src = new MemoryStream(data);
            using var img = Image.FromStream(src, false, false);
            // 原图本来就比缩略图小就不放大了，省一次重编码
            if (img.Width <= size && img.Height <= size) return ToDataUri(data);

            using var bmp = new Bitmap(size, size);
            using (var g = Graphics.FromImage(bmp))
            {
                g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
                g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.HighQuality;
                // 居中裁正方形，别把封面拉变形
                var side = Math.Min(img.Width, img.Height);
                var sx = (img.Width - side) / 2;
                var sy = (img.Height - side) / 2;
                g.DrawImage(img, new Rectangle(0, 0, size, size), new Rectangle(sx, sy, side, side), GraphicsUnit.Pixel);
            }
            using var ms = new MemoryStream();
            var codec = System.Drawing.Imaging.ImageCodecInfo.GetImageEncoders()
                .First(c => c.FormatID == System.Drawing.Imaging.ImageFormat.Jpeg.Guid);
            using var ep = new System.Drawing.Imaging.EncoderParameters(1);
            // 大图给小一点的压缩比，避开大尺寸下的块状噪点
            ep.Param[0] = new System.Drawing.Imaging.EncoderParameter(
                System.Drawing.Imaging.Encoder.Quality, size >= 256 ? 92L : 82L);
            bmp.Save(ms, codec, ep);
            return "data:image/jpeg;base64," + Convert.ToBase64String(ms.ToArray());
        }
        catch
        {
            // 解码失败就退回原图，别让列表空着
            return ToDataUri(data);
        }
    }

    private void PushCoverOnly(int index, bool fromLibrary, int size)
    {
        // lib:true 表示这个下标是「整个曲库」的位置（列表页用），
        // 否则是「当前播放队列」的位置（队列面板用）。队列排序后两者不再重合，必须分开。
        var list = fromLibrary ? _all : _items;
        if (index < 0 || index >= list.Count) return;
        if (size <= 0) size = ThumbSmall;
        Post(new
        {
            type = "cover",
            index,
            lib = fromLibrary,
            size,
            cover = ThumbDataUri(list[index], size)
        });
    }

    private void PushTrack()
    {
        if (_index < 0 || _index >= _items.Count) return;
        var item = _items[_index];
        Post(new
        {
            type = "track",
            index = _index,
            title = item.Info.Title,
            artist = item.Info.Artist,
            album = item.Info.Album,
            cover = ToDataUri(EnsureCover(item)),
            path = item.Path
        });

        // 系统媒体面板里的封面/曲名（音量弹窗、锁屏、蓝牙耳机都读这一份）
        _media.SetTrack(item.Info.Title, item.Info.Artist, item.Info.Album, EnsureCover(item));

    }

    // ---------------- 歌词 ----------------

    /// <summary>
    /// 给当前这首上歌词：内嵌 → 同目录 LRC → 逐字 SPL → 网络 → 自定义源，按用户排的顺序一级一级试。
    /// 传进来的路径不是当前曲目就整条忽略，免得把别的歌的歌词挂到这一首身上。
    /// </summary>
    private void PushLyric(string? audioPath)
    {
        string text = "";
        string? hit = null;

        var item = (_index >= 0 && _index < _items.Count) ? _items[_index] : null;
        var isCur = item != null && !string.IsNullOrWhiteSpace(audioPath)
                    && string.Equals(item.Path, audioPath, StringComparison.OrdinalIgnoreCase);

        // 不是当前这首：直接不理，别把上一次的歌词留在页面上
        if (!string.IsNullOrWhiteSpace(audioPath) && !isCur) return;

        if (!string.IsNullOrWhiteSpace(audioPath))
        {
            // 按用户排好的顺序一级一级往下找；轮到「自定义源」要问页面，等它回话再续后面的几级
            for (int i = 0; i < _lyricOrder.Count; i++)
            {
                var src = _lyricOrder[i];
                if (src == "custom")
                {
                    if (isCur && !string.Equals(_customAsked, item!.Path, StringComparison.OrdinalIgnoreCase))
                    {
                        _lyricResume = _lyricOrder.Skip(i + 1).ToList();
                        AskCustomLyric(item);
                        return;   // 自定义源在等，先不要推空歌词，免得页面上闪一下
                    }
                    continue;     // 这一级已经问过或当前不是这首歌，跳过
                }

                try
                {
                    string? got = src switch
                    {
                        "embed" => ReadEmbeddedLyric(audioPath),
                        "spl" => ReadWordLyricFile(audioPath),
                        "lrc" => ReadSiblingLrc(audioPath),
                        "web" => ReadLyricCache(audioPath),   // 网络源先吃本地存本，真没有再联网
                        _ => null
                    };
                    if (!string.IsNullOrWhiteSpace(got))
                    {
                        text = got!;
                        hit = src;
                        break;
                    }
                }
                catch
                {
                    // 某一级坏了就当这一级没有，接着往下走
                }
            }
        }

        ApplyLyric(audioPath, text, hit);

        // 本地这几级都空：网络这一级开着就去联网要一份
        if (string.IsNullOrWhiteSpace(text) && isCur && _lyricOrder.Contains("web")) FetchOnlineLyric(item!);
    }

    /// <summary>自定义源空手回来：接着试它后面排的那几级，都空就把空歌词推下去</summary>
    private void ResumeAfterCustom(Item item)
    {
        string text = "";
        string? hit = null;

        foreach (var src in _lyricResume)
        {
            if (src == "custom") continue;
            try
            {
                string? got = src switch
                {
                    "embed" => ReadEmbeddedLyric(item.Path),
                    "spl" => ReadWordLyricFile(item.Path),
                    "lrc" => ReadSiblingLrc(item.Path),
                    "web" => ReadLyricCache(item.Path),
                    _ => null
                };
                if (!string.IsNullOrWhiteSpace(got)) { text = got!; hit = src; break; }
            }
            catch { }
        }

        if (!string.IsNullOrWhiteSpace(text)) { ApplyLyric(item.Path, text, hit); return; }
        if (_lyricOrder.Contains("web")) { FetchOnlineLyric(item); return; }
        ApplyLyric(item.Path, "", null);
    }

    /// <summary>逐字歌词这一级：自家 wordlrc 缓存，其次同目录同名 .spl 文件（能按字刷的那种）</summary>
    private static string? ReadWordLyricFile(string audioPath)
    {
        try
        {
            var wf = WordLyricFile(audioPath);
            if (wf.Length > 0 && File.Exists(wf))
            {
                var wtext = ReadTextSmart(wf);
                if (!string.IsNullOrWhiteSpace(wtext)) return wtext;
            }
        }
        catch { }

        try
        {
            var dir = System.IO.Path.GetDirectoryName(audioPath);
            var name = System.IO.Path.GetFileNameWithoutExtension(audioPath);
            if (dir == null || name.Length == 0) return null;
            foreach (var ext in new[] { ".spl", ".SPL", ".Spl" })
            {
                var candidate = System.IO.Path.Combine(dir, name + ext);
                if (File.Exists(candidate))
                {
                    var text = ReadTextSmart(candidate);
                    if (!string.IsNullOrWhiteSpace(text)) return text;
                }
            }
        }
        catch { }
        return null;
    }

    /// <summary>LRC 文件这一级：同目录同名 .lrc/.txt，扫不到再按名字模糊匹配一次</summary>
    private static string? ReadSiblingLrc(string audioPath)
    {
        try
        {
            var dir = System.IO.Path.GetDirectoryName(audioPath);
            var name = System.IO.Path.GetFileNameWithoutExtension(audioPath);
            if (dir == null || name.Length == 0) return null;

            string? hit = null;
            foreach (var ext in new[] { ".lrc", ".LRC", ".Lrc", ".txt" })
            {
                var candidate = System.IO.Path.Combine(dir, name + ext);
                if (File.Exists(candidate)) { hit = candidate; break; }
            }
            if (hit == null)
            {
                // 再扫一遍目录，容忍「歌名 - 歌手.lrc」这类写法
                hit = Directory
                    .EnumerateFiles(dir, "*.lrc", SearchOption.TopDirectoryOnly)
                    .FirstOrDefault(f => System.IO.Path.GetFileNameWithoutExtension(f)
                        .Contains(name, StringComparison.OrdinalIgnoreCase));
            }
            return hit != null ? ReadTextSmart(hit) : null;
        }
        catch { return null; }
    }

    /// <summary>让页面跑用户自己的歌词源（本地脚本 / 接口地址），跑完再回 lyric-custom</summary>
    private void AskCustomLyric(Item item)
    {
        if (string.Equals(_customAsked, item.Path, StringComparison.OrdinalIgnoreCase)) return;
        _customAsked = item.Path;

        Post(new
        {
            type = "lyric-need-custom",
            path = item.Path,
            title = item.Info.Title,
            artist = item.Info.Artist,
            album = item.Info.Album,
            durationMs = (int)(_player.Duration.TotalMilliseconds)
        });
    }

    /// <summary>自定义源的回话：有内容就走统一出口，没内容就落到网络这一级</summary>
    private void OnCustomLyric(JsonElement root)
    {
        var path = root.TryGetProperty("path", out var pe) ? pe.GetString() : null;
        var text = root.TryGetProperty("text", out var te) ? te.GetString() : null;
        var name = root.TryGetProperty("name", out var ne) ? ne.GetString() : "custom";
        if (string.IsNullOrWhiteSpace(path)) return;

        var cur = (_index >= 0 && _index < _items.Count) ? _items[_index] : null;
        var isCur = cur != null && string.Equals(cur.Path, path, StringComparison.OrdinalIgnoreCase);

        if (string.IsNullOrWhiteSpace(text))
        {
            // 自定义源空手而归：接着试它后面排的那几级
            if (isCur) ResumeAfterCustom(cur!);
            return;
        }

        if (!isCur) return;
        if (_lyrics.Count > 0) return;   // 期间已经拿到别的歌词就不覆盖
        ApplyLyric(path, text!, string.IsNullOrWhiteSpace(name) ? "custom" : name);
    }

    /// <summary>页面改了来源顺序：存下来并立刻按新顺序重取当前这首</summary>
    private void SetLyricOrder(JsonElement root)
    {
        if (!root.TryGetProperty("order", out var arr) || arr.ValueKind != JsonValueKind.Array) return;

        var list = new List<string>();
        foreach (var el in arr.EnumerateArray())
        {
            var s = el.GetString();
            if (!string.IsNullOrWhiteSpace(s) && !list.Contains(s!)) list.Add(s!);
        }
        if (list.Count == 0) return;

        _lyricOrder = list;
        _customAsked = "";

        var cur = (_index >= 0 && _index < _items.Count) ? _items[_index] : null;
        if (cur == null) return;
        _lyrics.Clear();
        PushLyric(cur.Path);
    }

    /// <summary>自定义源的脚本目录：%APPDATA%\DreamMusic\lyric-sources</summary>
    private static string LyricScriptDir()
    {
        var dir = System.IO.Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "DreamMusic", "lyric-sources");
        try { Directory.CreateDirectory(dir); } catch { }
        return dir;
    }

    /// <summary>把脚本目录里每个 .js 的源码交给页面，由页面执行；宿主不解释脚本内容</summary>
    private void ListLyricScripts()
    {
        var dir = LyricScriptDir();
        var list = new List<object>();
        try
        {
            foreach (var f in Directory.EnumerateFiles(dir, "*.js", SearchOption.TopDirectoryOnly))
            {
                try
                {
                    list.Add(new { name = System.IO.Path.GetFileNameWithoutExtension(f), code = ReadTextSmart(f) });
                }
                catch { }
            }
        }
        catch { }
        Post(new { type = "lyric-src-list", dir, items = list });
    }

    private void OpenLyricScriptFolder()
    {
        try
        {
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
            {
                FileName = LyricScriptDir(),
                UseShellExecute = true
            });
        }
        catch { }
    }

    /// <summary>把歌词推给页面 + 喂给桌面歌词窗，所有来源共用这一条出口</summary>
    private void ApplyLyric(string? audioPath, string text, string? source)
    {
        Post(new { type = "lyric", path = audioPath, source, text });
        LogLyric(audioPath, source, text?.Length ?? 0);

        _lyrics.Clear();
        var parsed = Lrc.Parse(text);
        if (parsed.Count == 0) parsed = Lrc.ParsePlain(text);
        _lyrics.AddRange(parsed);
    }

    // ---------------- 在线歌词（第三方歌词站） ----------------

    private static readonly HttpClient LyricHttp = CreateLyricHttp();
    private readonly HashSet<string> _onlineTried = new(StringComparer.OrdinalIgnoreCase);

    private static HttpClient CreateLyricHttp()
    {
        var c = new HttpClient { Timeout = TimeSpan.FromSeconds(7) };
        c.DefaultRequestHeaders.UserAgent.ParseAdd("MengZhiYinYue/1.0 (local desktop player)");
        c.DefaultRequestHeaders.Accept.ParseAdd("application/json");
        return c;
    }

    private static string LyricCacheFile(string audioPath)
    {
        try
        {
            var dir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                "DreamMusic", "lyric-cache");
            Directory.CreateDirectory(dir);
            var key = System.Security.Cryptography.SHA1.HashData(
                System.Text.Encoding.UTF8.GetBytes(audioPath.ToLowerInvariant()));
            return System.IO.Path.Combine(dir, Convert.ToHexString(key)[..20] + ".lrc");
        }
        catch
        {
            return "";
        }
    }

    /// <summary>
    /// 逐字歌词的缓存位置：%APPDATA%\DreamMusic\wordlrc\&lt;sha1(小写路径) 前16位&gt;.lrc
    /// 只按这个规则去找现成的增强 LRC，没有就退回同目录 .spl / 内嵌标签。
    /// </summary>
    private static string WordLyricFile(string audioPath)
    {
        try
        {
            var dir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                "DreamMusic", "wordlrc");
            Directory.CreateDirectory(dir);
            var key = System.Security.Cryptography.SHA1.HashData(
                System.Text.Encoding.UTF8.GetBytes(audioPath.ToLowerInvariant()));
            var hex = Convert.ToHexString(key).ToLowerInvariant()[..16];
            return System.IO.Path.Combine(dir, hex + ".lrc");
        }
        catch
        {
            return "";
        }
    }

    private static string? ReadLyricCache(string audioPath)
    {
        try
        {
            var f = LyricCacheFile(audioPath);
            if (f.Length > 0 && File.Exists(f) && new FileInfo(f).Length is > 8 and < 1024 * 1024)
            {
                return ReadTextSmart(f);
            }
        }
        catch { }
        return null;
    }

    private static void WriteLyricCache(string audioPath, string text)
    {
        try
        {
            var f = LyricCacheFile(audioPath);
            if (f.Length > 0) File.WriteAllText(f, text, new System.Text.UTF8Encoding(false));
        }
        catch { }
    }

    /// <summary>
    /// 一次性的在线查询：命中就写缓存、回 UI 线程补推。
    /// 同一首歌一首只问一次；切走之后回来的结果直接丢掉。
    /// </summary>
    private void FetchOnlineLyric(Item item)
    {
        if (!_onlineTried.Add(item.Path)) return;

        var title = item.Info.Title;
        var artist = item.Info.Artist;
        var album = item.Info.Album;

        Task.Run(async () =>
        {
            try
            {
                if (string.IsNullOrWhiteSpace(title)) return;

                var q = new List<string> { "track_name=" + Uri.EscapeDataString(title) };
                if (!string.IsNullOrWhiteSpace(artist)) q.Add("artist_name=" + Uri.EscapeDataString(artist));
                if (!string.IsNullOrWhiteSpace(album)) q.Add("album_name=" + Uri.EscapeDataString(album));

                LogLyric(item.Path, "online-try", 0);

                // 先按精确接口要，404 再用模糊搜索兜一次
                var text = await QueryOnlineLyricAsync(
                    "https://lrclib.net/api/get?" + string.Join("&", q), title, artist).ConfigureAwait(false);

                if (text == null)
                {
                    var q2 = string.Join(' ', new[] { artist, title }.Where(x => !string.IsNullOrWhiteSpace(x)));
                    text = await QueryOnlineLyricAsync(
                        "https://lrclib.net/api/search?q=" + Uri.EscapeDataString(q2), title, artist).ConfigureAwait(false);
                }

                if (string.IsNullOrWhiteSpace(text))
                {
                    // 网络也没找到：如果用户还开了自定义源，就再给它一次机会（同一首只问一次）
                    if (_lyricOrder.Contains("custom")) AskCustomLyric(item);
                    return;
                }

                WriteLyricCache(item.Path, text);

                _ui.Post(_ =>
                {
                    try
                    {
                        var cur = (_index >= 0 && _index < _items.Count) ? _items[_index] : null;
                        if (cur == null || !string.Equals(cur.Path, item.Path, StringComparison.OrdinalIgnoreCase)) return;
                        if (_lyrics.Count > 0) return;   // 期间已经拿到别的歌词就不覆盖
                        ApplyLyric(item.Path, text, "online");
                    }
                    catch { }
                }, null);
            }
            catch
            {
                // 断网、超时、服务挂了一律静默，页面继续显示「暂无歌词」
            }
        });
    }

    /// <summary>
    /// 从音频标签里读内嵌歌词：FLAC 走 VORBIS_COMMENT，MP3 走 ID3v2。
    /// 拿不到返回 null，绝不抛异常。
    /// </summary>
    private static string? ReadEmbeddedLyric(string file)
    {
        try
        {
            var ext = System.IO.Path.GetExtension(file).ToLowerInvariant();
            if (ext == ".flac") return ReadFlacLyric(file);
            if (ext == ".mp3") return ReadId3Lyric(file);
        }
        catch { }
        return null;
    }

    /// <summary>读满 len 字节，读不满就返回 false</summary>
    private static bool ReadFull(System.IO.Stream s, byte[] buf, int len)
    {
        int off = 0;
        while (off < len)
        {
            int n = s.Read(buf, off, len - off);
            if (n <= 0) return false;
            off += n;
        }
        return true;
    }

    /// <summary>FLAC：fLaC + 元数据块链，type 4 是 VORBIS_COMMENT</summary>
    private static string? ReadFlacLyric(string file)
    {
        using var fs = System.IO.File.OpenRead(file);
        var magic = new byte[4];
        if (!ReadFull(fs, magic, 4)) return null;
        if (magic[0] != 0x66 || magic[1] != 0x4C || magic[2] != 0x61 || magic[3] != 0x43) return null; // "fLaC"

        var hdr = new byte[4];
        while (true)
        {
            if (!ReadFull(fs, hdr, 4)) break;
            bool last = (hdr[0] & 0x80) != 0;
            int type = hdr[0] & 0x7F;
            int len = (hdr[1] << 16) | (hdr[2] << 8) | hdr[3];
            if (len < 0) break;

            if (type == 4 && len > 8 && len < 8 * 1024 * 1024)
            {
                var data = new byte[len];
                if (!ReadFull(fs, data, len)) break;
                var found = ReadVorbisCommentLyric(data);
                if (!string.IsNullOrWhiteSpace(found)) return found;
            }
            else if (len > 0)
            {
                fs.Seek(len, System.IO.SeekOrigin.Current);
            }

            if (last) break;
        }
        return null;
    }

    /// <summary>VORBIS_COMMENT：vendor_len + vendor + count + [len + "KEY=value"]*</summary>
    private static string? ReadVorbisCommentLyric(byte[] d)
    {
        if (d.Length < 8) return null;
        int p = 0;
        uint vlen = BitConverter.ToUInt32(d, p); p += 4;
        if (vlen > (uint)(d.Length - p)) return null;
        p += (int)vlen;
        if (p + 4 > d.Length) return null;
        uint cnt = BitConverter.ToUInt32(d, p); p += 4;

        string? best = null;
        for (uint i = 0; i < cnt && p + 4 <= d.Length; i++)
        {
            uint l = BitConverter.ToUInt32(d, p); p += 4;
            if (l == 0 || l > (uint)(d.Length - p)) break;
            var s = System.Text.Encoding.UTF8.GetString(d, p, (int)l);
            p += (int)l;

            int eq = s.IndexOf('=');
            if (eq <= 0) continue;
            var key = s.Substring(0, eq).Trim().ToUpperInvariant().Replace(" ", "");
            if (key != "LYRICS" && key != "UNSYNCEDLYRICS" && key != "SYNCEDLYRICS" && key != "LYRIC") continue;

            var val = s.Substring(eq + 1).Trim();
            if (val.Length == 0) continue;
            // 同一首歌可能既有纯文本又有带时间轴的，优先时间轴
            bool sync = val.Contains("[00:");
            if (best == null || (sync && !best.Contains("[00:"))) best = val;
        }
        return best;
    }

    /// <summary>MP3：ID3v2 的 USLT 帧（或 TXXX 里描述含 LYRIC 的帧）</summary>
    private static string? ReadId3Lyric(string file)
    {
        using var fs = System.IO.File.OpenRead(file);
        var h = new byte[10];
        if (!ReadFull(fs, h, 10)) return null;
        if (h[0] != (byte)'I' || h[1] != (byte)'D' || h[2] != (byte)'3') return null;

        int ver = h[3];
        int flags = h[5];
        int size = ((h[6] & 0x7F) << 21) | ((h[7] & 0x7F) << 14) | ((h[8] & 0x7F) << 7) | (h[9] & 0x7F);
        if (size <= 0 || size > 16 * 1024 * 1024) return null;

        var body = new byte[size];
        if (!ReadFull(fs, body, size)) return null;

        int p = 0;
        if ((flags & 0x40) != 0 && size > 4)
        {
            int esz = (body[0] << 24) | (body[1] << 16) | (body[2] << 8) | body[3];
            if (esz > 0 && esz < size - 4) p = 4 + esz;
        }

        while (p + 10 <= body.Length)
        {
            var id = System.Text.Encoding.ASCII.GetString(body, p, 4);
            if (id == "\0\0\0\0") break;
            int fsz = ver == 4
                ? ((body[p + 4] & 0x7F) << 21) | ((body[p + 5] & 0x7F) << 14) | ((body[p + 6] & 0x7F) << 7) | (body[p + 7] & 0x7F)
                : (body[p + 4] << 24) | (body[p + 5] << 16) | (body[p + 6] << 8) | body[p + 7];
            p += 10;
            if (fsz <= 0 || p + fsz > body.Length) break;

            if (id == "USLT" || id == "TXXX")
            {
                var txt = DecodeId3TextFrame(body, p, fsz, id);
                if (!string.IsNullOrWhiteSpace(txt)) return txt;
            }
            p += fsz;
        }
        return null;
    }

    private static string? DecodeId3TextFrame(byte[] b, int off, int len, string id)
    {
        if (len < 2) return null;
        byte enc = b[off];
        var encd = enc switch
        {
            1 => System.Text.Encoding.Unicode,
            2 => System.Text.Encoding.BigEndianUnicode,
            3 => System.Text.Encoding.UTF8,
            _ => System.Text.Encoding.Latin1,
        };

        int start = off + 1;
        if (id == "USLT") start += 3;    // 3 字节语言码
        int end = off + len;
        if (start >= end) return null;

        // 跳过描述字段（以 0 结尾，UTF-16 是双 0）
        int q = start;
        if (enc == 1 || enc == 2)
        {
            while (q + 1 < end && !(b[q] == 0 && b[q + 1] == 0)) q += 2;
            q += 2;
        }
        else
        {
            while (q < end && b[q] != 0) q++;
            q += 1;
        }
        if (q >= end) return null;

        var text = encd.GetString(b, q, end - q).Trim('\0', '\r', '\n', ' ');

        // TXXX 帧种类太多，只认描述里带 LYRIC 的
        if (id == "TXXX")
        {
            var desc = encd.GetString(b, start, Math.Max(0, q - start - 1)).ToUpperInvariant();
            if (!desc.Contains("LYRIC")) return null;
        }
        return text.Length == 0 ? null : text;
    }

    /// <summary>
    /// 打一次第三方歌词接口。get 返回对象、search 返回数组，两种都吃。
    /// search 的结果必须核对歌名和歌手，否则会配到别的版本，时间轴整首错位。
    /// </summary>
    private static async Task<string?> QueryOnlineLyricAsync(string url, string title, string artist)
    {
        try
        {
            using var resp = await LyricHttp.GetAsync(url).ConfigureAwait(false);
            LogLyric(null, "net-" + (int)resp.StatusCode, 0);
            if (!resp.IsSuccessStatusCode) return null;

            var json = await resp.Content.ReadAsStringAsync().ConfigureAwait(false);
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;

            if (root.ValueKind == JsonValueKind.Object)
            {
                return PickLyric(root, title, artist, trusted: true);
            }
            if (root.ValueKind == JsonValueKind.Array)
            {
                foreach (var el in root.EnumerateArray())
                {
                    var hit = PickLyric(el, title, artist, trusted: false);
                    if (hit != null) return hit;
                }
            }
        }
        catch
        {
            // 断网、超时、返回不是 JSON，都当没查到
        }
        return null;
    }

    private static string? PickLyric(JsonElement el, string title, string artist, bool trusted)
    {
        if (el.ValueKind != JsonValueKind.Object) return null;

        string? lyr = null;
        if (el.TryGetProperty("syncedLyrics", out var s) && s.ValueKind == JsonValueKind.String) lyr = s.GetString();
        if (string.IsNullOrWhiteSpace(lyr)
            && el.TryGetProperty("plainLyrics", out var p) && p.ValueKind == JsonValueKind.String) lyr = p.GetString();
        if (string.IsNullOrWhiteSpace(lyr) || lyr.Trim().Length < 4) return null;

        if (trusted) return lyr;

        var tn = el.TryGetProperty("trackName", out var t) && t.ValueKind == JsonValueKind.String ? t.GetString() : "";
        var an = el.TryGetProperty("artistName", out var a) && a.ValueKind == JsonValueKind.String ? a.GetString() : "";

        if (!SimilarTitle(tn, title)) return null;
        if (!string.IsNullOrWhiteSpace(artist) && !SimilarArtist(an, artist)) return null;
        return lyr;
    }

    /// <summary>去掉括号内容、标点、空格，只留字母数字汉字假名，用来做歌名比对</summary>
    private static string NormKey(string? s)
    {
        if (string.IsNullOrEmpty(s)) return "";
        var sb = new System.Text.StringBuilder(s.Length);
        var skip = false;
        foreach (var ch in s)
        {
            if (ch is '(' or '（' or '[' or '【') { skip = true; continue; }
            if (ch is ')' or '）' or ']' or '】') { skip = false; continue; }
            if (skip) continue;
            if (char.IsLetterOrDigit(ch)) sb.Append(char.ToLowerInvariant(ch));
        }
        return sb.ToString();
    }

    private static string[] SplitArtists(string? s) =>
        string.IsNullOrWhiteSpace(s)
            ? []
            : s.Split(['、', '/', '&', ',', ';', '，', '＋', '+'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);

    private static bool SimilarTitle(string? remote, string local)
    {
        var a = NormKey(remote);
        var b = NormKey(local);
        if (a.Length == 0 || b.Length == 0) return false;
        return a == b || a.Contains(b) || b.Contains(a);
    }

    private static bool SimilarArtist(string? remote, string local)
    {
        var ls = SplitArtists(local).Select(NormKey).Where(x => x.Length >= 2).ToArray();
        var rs = SplitArtists(remote).Select(NormKey).Where(x => x.Length >= 2).ToArray();
        if (ls.Length == 0 || rs.Length == 0) return true;
        foreach (var l in ls)
        {
            foreach (var r in rs)
            {
                if (l.Contains(r) || r.Contains(l)) return true;
            }
        }
        return false;
    }

    /// <summary>排障用：把每次歌词查找结果写一行到 %TEMP%\dm-lyric.log</summary>
    private static void LogLyric(string? audioPath, string? hit, int len)
    {
        try
        {
            var line = $"{DateTime.Now:HH:mm:ss} | in={(audioPath ?? "null")} | hit={(hit ?? "null")} | len={len}{Environment.NewLine}";
            System.IO.File.AppendAllText(
                System.IO.Path.Combine(System.IO.Path.GetTempPath(), "dm-lyric.log"), line);
        }
        catch { }
    }

    private static string ReadTextSmart(string path)
    {
        var bytes = File.ReadAllBytes(path);
        if (bytes.Length == 0) return "";
        try
        {
            var strict = new System.Text.UTF8Encoding(false, true);
            return strict.GetString(bytes).TrimStart('\uFEFF');
        }
        catch
        {
            try
            {
                return System.Text.Encoding.GetEncoding(936).GetString(bytes).TrimStart('\uFEFF');
            }
            catch
            {
                return System.Text.Encoding.UTF8.GetString(bytes).TrimStart('\uFEFF');
            }
        }
    }

    private void PushQueue()
    {
        Post(new
        {
            type = "queue",
            index = _index,
            items = _items.Select(i => new
            {
                title = i.Info.Title,
                artist = i.Info.Artist,
                album = i.Info.Album,
                durationMs = (long)i.Info.Duration.TotalMilliseconds,
                format = i.Format
            }).ToArray()
        });

        // 任务栏图标的右键跳转列表：直接列出当前这批里的前几首
        ShellIntegration.ApplyJumpList(_items.Select(i => (i.Path, i.Info.Title, EnsureCover(i))));
    }

    private static string? ToDataUri(byte[]? data)
    {
        if (data is not { Length: > 0 }) return null;
        var mime = data.Length > 3 && data[0] == 0x89 && data[1] == 0x50 ? "image/png" : "image/jpeg";
        return $"data:{mime};base64,{Convert.ToBase64String(data)}";
    }

    private void Post(object payload)
    {
        if (!_ready) return;
        // 在线歌词是后台线程回来的，必须切回 UI 线程再发消息
        if (_web.InvokeRequired)
        {
            try { _web.BeginInvoke(new Action(() => Post(payload))); } catch { }
            return;
        }
        try
        {
            _web.CoreWebView2?.PostWebMessageAsJson(JsonSerializer.Serialize(payload));
        }
        catch { }
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;

        // 退出这一下也要把"听到哪"和时长写进盘，不然关得干净反而丢记录
        try
        {
            if (_index >= 0 && _index < _items.Count)
            {
                _session.Path = _items[_index].Path;
                _session.PosMs = (long)_player.Position.TotalMilliseconds;
                _session.Title = _items[_index].Info.Title;
                _session.Artist = _items[_index].Info.Artist;
                _session.Save();
            }
            _stats.Save();
        }
        catch { }

        // 退出前把防睡眠标记撤掉，不然系统会一直以为有人在用
        if (_sleepBlocked)
        {
            try { SetThreadExecutionState(ExecState.Continuous); } catch { }
            _sleepBlocked = false;
        }

        try { _mini?.Dispose(); _mini = null; } catch { }

        _tick.Stop();
        _tick.Dispose();
        _sleepTimer.Stop();
        _sleepTimer.Dispose();

        // 先跟系统断开，免得退出后媒体卡片上还挂着一首永远播不完的歌
        _media.Dispose();

        // Close() 会触发 FormClosed，那个回调会把 _lyricWindow 置空，所以先抓本地引用；
        // 另外 Close 本身就会 Dispose 窗体，不用再补一刀
        var lyric = _lyricWindow;
        _lyricWindow = null;
        if (lyric is { IsDisposed: false })
        {
            lyric.StopTracking();
            lyric.Close();
        }

        _player.Dispose();
        _web.Dispose();
    }
}


