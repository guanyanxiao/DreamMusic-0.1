using System;
using System.IO;
using System.Linq;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Avalonia.Animation;
using Avalonia;
using Avalonia.Controls;
using Avalonia.Controls.Primitives;
using Avalonia.Interactivity;
using Avalonia.Media;
using Avalonia.Media.Imaging;
using Avalonia.Platform;
using Avalonia.Platform.Storage;
using Avalonia.Threading;
using DreamMusic.Core;
using DreamMusic.Modules;

namespace DreamMusic.Views;

/// <summary>
/// 主界面。Windows 里被 MainWindow 包着，Android 里直接作为整个应用的主视图。
/// 红线：只有“正在播放且界面可见”时才运行 33ms 渲染计时器；暂停/最小化/切后台/关窗立即停止。
/// </summary>
public partial class MainView : UserControl
{
    private const int RestoreInterfaceHotKeyId = 0x4D52;
    private const uint ModAlt = 0x0001;
    private const uint ModControl = 0x0002;
    private const uint VkR = 0x52;

    private static readonly FilePickerFileType AudioType = new("音频文件")
    {
        Patterns = new[] { "*.mp3", "*.flac", "*.wav", "*.m4a", "*.aac", "*.ogg" },
        MimeTypes = new[] { "audio/*" }
    };

    private static readonly HashSet<string> ScannableAudioExtensions = new(
        new[] { ".mp3", ".flac", ".wav", ".m4a", ".aac", ".ogg" },
        StringComparer.OrdinalIgnoreCase);

    private static readonly FilePickerFileType ImageType = new("图片")
    {
        Patterns = new[] { "*.png", "*.jpg", "*.jpeg", "*.webp", "*.bmp" },
        MimeTypes = new[] { "image/*" }
    };

    // .lrc 在安卓上常被识别成 application/octet-stream，所以直接放开所有类型
    private static readonly FilePickerFileType LyricType = new("歌词文件")
    {
        Patterns = new[] { "*.lrc", "*.txt" },
        MimeTypes = new[] { "*/*" }
    };

    private readonly LifecycleController _lifecycle;
    private readonly ExperimentalRegistry _experimental;
    private readonly AppSettings _settings;
    private readonly SponsorConfig _sponsor = new();
    private readonly LocalAudioSource _localAudio = new();
    private readonly SmartLyricAiModule _smartLyricAi = new();
    private readonly DispatcherTimer _timer;
    private readonly DispatcherTimer _transparencyRefreshTimer;
    private readonly DispatcherTimer _transparencyVerifyTimer;
    // 透明踢一脚的阶段：0=未开始，1=已先设 Mica，等待第二步清除切回
    private int _transparencyKickStage;
    // 踢完后的复查重试次数，避免 DWM 在窗口刚恢复时把材质贴回导致停在磨砂
    private int _transparencyVerifyRetries;
    // 播放控制按钮的基准尺寸（设置值），窄窗口时按可用宽度等比收缩
    private double _baseButtonSize;
    private double _baseIconSize;
    private double[]? _baseButtonWidths;
    private double _baseCornerRadius;
    private readonly List<IStorageFile> _playlist = new();
    private readonly TranslateTransform _playbackControlsTransform = new(0, 0);
    private readonly Slider[] _equalizerSliders;

    // 歌词获取顺序（内嵌/本地/网络），设置面板里用 ↑↓ 调换先后，保存时写回 _settings
    private List<LyricSourceKind> _searchOrder =
        new() { LyricSourceKind.Embedded, LyricSourceKind.Local, LyricSourceKind.Online };

    private IAudioPlayer? _player;
    private IAudioSpectrumSource? _spectrumSource;
    private ISystemAudioSpectrumSource? _systemSpectrumSource;
    private float[]? _spectrumValues;
    private LyricOverlayWindow? _overlay;
    private TrackInfo? _track;
    private IReadOnlyList<LyricLine> _lines = Array.Empty<LyricLine>();
    private Bitmap? _coverBitmap;
    private Bitmap? _backgroundBitmap;
    private ISystemAudioSpectrumSource? _subscribedSystemSpectrumSource;
    private TopLevel? _transparencyTopLevel;
    private string? _activeAudioCachePath;
    private Color _activeLyricColor = Color.Parse("#FF72C7FF");
    private Color _activeAlbumColor = Color.Parse("#FF1C1E24");
    private int _playlistIndex = -1;
    // 播放模式：0=顺序(列表循环) 1=单曲循环 2=随机 3=倒序 4=播完即停
    private int _playModeIndex = 0;

    // ===== 一次性待播队列（＋添加到播放列表）=====
    // 与旧 _playlist（文件多选/扫描建立的持久队列）分离。
    // _upNext 是“加到下一首”的一次性队列：播一次弹出一首，吃完后回到当前源（曲库/收藏）顺序。
    private readonly List<IStorageFile> _upNext = new();
    // 当前播放源：0=曲库(Library)，1=收藏(Favorites)。上一首/下一首/续播都在当前源内切。
    private int _sourceKind = 0;
    // 记录最后一首入列曲在当前源列表中的位置：列表吃完后从它后面继续顺序播。
    private int _lastQueuedLibraryIndex = -1;
    private static readonly string[] PlayModeGlyphs = { "⟳", "🔂", "🔀", "⇣", "■" };
    private static readonly string[] PlayModeNames =
    {
        "顺序循环", "单曲循环", "随机播放", "倒序播放", "播完即停"
    };
    private CancellationTokenSource? _audioDiagnosticsCts;
    private string? _transparencyWarning;

    private long _lastTick;
    private double _phase;
    private bool _attached;
    private bool _renderSuspended;
    private bool _updatingSlider;
    private bool _loadingUi;
    private bool _controlsVisible = true;
    private bool _lyricsVisible = true;
    private bool _playbackControlsVisible = true;
    private bool _updatingColorControls;

    public MainView()
    {
        InitializeComponent();
        _equalizerSliders = new[]
        {
            Eq31Slider, Eq62Slider, Eq125Slider, Eq250Slider, Eq500Slider,
            Eq1000Slider, Eq2000Slider, Eq4000Slider, Eq8000Slider, Eq16000Slider
        };
        _playbackControlsTransform.Transitions = new Transitions
        {
            new DoubleTransition
            {
                Property = TranslateTransform.YProperty,
                Duration = TimeSpan.FromMilliseconds(240)
            }
        };
        PlaybackControls.RenderTransform = _playbackControlsTransform;

        _lifecycle = App.Lifecycle;
        _experimental = App.Experimental;
        _settings = App.Settings;

        InlineLyric.ModuleId = "view.lyric_inline";
        _experimental.LyricSources.Add(new ExperimentalOnlineLyricSource());
        _experimental.LyricSources.Add(_smartLyricAi);
        _experimental.AudioSources.Add(new ExperimentalExternalAudioSource());
        _experimental.ApplySettings(_settings);

        _lifecycle.Register(InlineLyric);
        _lifecycle.Register(_smartLyricAi);
        InlineLyric.SeekRequested += SeekToPosition;
        InlineLyric.WordStyleUnsupported += OnWordStyleUnsupported;

        _timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(33) };
        _timer.Tick += OnTick;
        _transparencyRefreshTimer = new DispatcherTimer
        {
            Interval = TimeSpan.FromMilliseconds(50)
        };
        _transparencyRefreshTimer.Tick += (_, _) =>
        {
            _transparencyRefreshTimer.Stop();
            if (!_attached || _settings.Backdrop != BackdropMode.Transparent)
                return;

            // 「魔法打败魔法」：最小化恢复后 DWM 会把残留材质贴回，导致全透明掉成磨砂。
            // 分两步踢：第一步先真把系统背板设成 Mica，让 DWM 重新认下材质；
            // 第二步（再隔 50ms）清掉系统背板并把 hint 切回 Transparent，逼 DWM 重新走全透明。
            if (_transparencyKickStage == 0)
            {
                _transparencyKickStage = 1;
                ApplyTransparentKickToMica();
                _transparencyRefreshTimer.Start();
                return;
            }

            _transparencyKickStage = 0;
            ApplyThemeAndBackdrop(forceReapply: true);
            LogTransparencyState("delayed refresh");
            ScheduleTransparencyVerify();
        };
        // 踢完稍等 DWM 稳定，复查是否真的回到全透明；DWM 可能在窗口刚恢复后较晚才把材质贴回，
        // 所以按递增间隔多轮复查，未达透明就再踢一轮（最多重试几次）。
        _transparencyVerifyTimer = new DispatcherTimer();
        _transparencyVerifyTimer.Tick += (_, _) =>
        {
            _transparencyVerifyTimer.Stop();
            if (!_attached || _settings.Backdrop != BackdropMode.Transparent)
                return;

            if (_transparencyTopLevel is not Window window || !window.IsVisible ||
                window.WindowState == WindowState.Minimized)
                return;

            if (window.ActualTransparencyLevel == WindowTransparencyLevel.Transparent)
            {
                _transparencyVerifyRetries = 0;
                return;
            }

            if (_transparencyVerifyRetries >= 3)
            {
                _transparencyVerifyRetries = 0;
                return;
            }

            _transparencyVerifyRetries++;
            // 先补踢一脚，再按递增间隔排下一轮复查。
            ScheduleTransparentRefresh();
            _transparencyVerifyTimer.Interval = TimeSpan.FromMilliseconds(
                250 + _transparencyVerifyRetries * 250);
            _transparencyVerifyTimer.Start();
        };
        ConfigureSpectrum();

        if (OperatingSystem.IsAndroid())
        {
            // 手机没有“全透明桌面”和悬浮歌词窗
            RemoveBackdropOption(BackdropMode.AcrylicBlur);
            RemoveBackdropOption(BackdropMode.Transparent);
            var micaOption = BackdropCombo.Items
                .OfType<ComboBoxItem>()
                .FirstOrDefault(item => item.Tag as string == nameof(BackdropMode.MicaLike));
            if (micaOption != null)
                micaOption.Content = "深色背景";
            ToggleOverlayBtn.IsVisible = false;
            GearMenuBtn.Opacity = 1;
            if (_settings.Backdrop is BackdropMode.Transparent or BackdropMode.AcrylicBlur)
                _settings.Backdrop = BackdropMode.MicaLike;
        }

        WireEvents();
        LoadSettingsToUi();
        UpdateLyricAppearance();
        ApplyControlAppearance();
        UpdateLyricsLayout();
        ApplyThemeAndBackdrop();
        UpdatePlayButton();
        UpdatePlayModeButton();
        PlayerLayout.SizeChanged += (_, _) => UpdatePlayerLayout();
        MainScrollViewer.SizeChanged += (_, _) => UpdatePlayerLayout();
        PlaybackControls.SizeChanged += (_, _) =>
            Dispatcher.UIThread.Post(FitPlaybackButtonsToWidth, DispatcherPriority.Background);

        AttachedToVisualTree += OnAttached;
        DetachedFromVisualTree += OnDetached;
    }

    // ------------------------------------------------------------------ 生命周期

    private void OnAttached(object? sender, VisualTreeAttachmentEventArgs e)
    {
        _attached = true;
        App.SuspendRequested += OnSuspendRequested;
        if (OperatingSystem.IsWindows() && TopLevel.GetTopLevel(this) is { } top)
        {
            _transparencyTopLevel = top;
            top.PropertyChanged += OnTopLevelPropertyChanged;
            if (top is Window window)
            {
                window.Opened += OnMainWindowOpened;
                window.Activated += OnMainWindowActivated;
            }
        }
        ApplyThemeAndBackdrop(
            forceReapply: _settings.Backdrop == BackdropMode.Transparent);
    }

    private void OnDetached(object? sender, VisualTreeAttachmentEventArgs e)
    {
        _attached = false;
        _transparencyRefreshTimer.Stop();
        _transparencyVerifyTimer.Stop();
        App.SuspendRequested -= OnSuspendRequested;
        if (_transparencyTopLevel != null)
        {
            _transparencyTopLevel.PropertyChanged -= OnTopLevelPropertyChanged;
            if (_transparencyTopLevel is Window window)
            {
                window.Opened -= OnMainWindowOpened;
                window.Activated -= OnMainWindowActivated;
                if (window.TryGetPlatformHandle() is { } handle)
                    App.WindowInputController?.ReleaseWindow(handle.Handle);
            }
            _transparencyTopLevel = null;
        }
        Shutdown();
    }

    private void OnTopLevelPropertyChanged(object? sender, AvaloniaPropertyChangedEventArgs e)
    {
        if (sender is not TopLevel top)
            return;

        if (e.Property.Name == nameof(Window.WindowState))
        {
            LogTransparencyState(
                $"WindowState {e.OldValue ?? "(null)"} -> {e.NewValue ?? "(null)"}");
            if (e.OldValue is WindowState.Minimized &&
                e.NewValue is WindowState state &&
                state != WindowState.Minimized)
                ScheduleTransparentRefresh();
        }
        else if (e.Property.Name == nameof(TopLevel.ActualTransparencyLevel))
        {
            LogTransparencyState("ActualTransparencyLevel changed");
            UpdateTransparencyStatus(top);
        }
    }

    private void OnMainWindowOpened(object? sender, EventArgs e)
    {
        if (sender is TopLevel top)
        {
            LogTransparencyState("Opened");
            if (_settings.Backdrop == BackdropMode.Transparent)
                ScheduleTransparentRefresh();
            else
                ApplyThemeAndBackdrop();
            RegisterRestoreInterfaceHotKey(top);
        }
    }

    private void OnMainWindowActivated(object? sender, EventArgs e)
    {
        LogTransparencyState("Activated");
        if (_settings.Backdrop == BackdropMode.Transparent)
            ScheduleTransparentRefresh();
    }

    private void ScheduleTransparentRefresh()
    {
        if (_settings.Backdrop != BackdropMode.Transparent)
            return;

        _transparencyKickStage = 0;
        _transparencyVerifyTimer.Stop();
        _transparencyRefreshTimer.Stop();
        _transparencyRefreshTimer.Start();
    }

    /// <summary>踢完后延迟复查：DWM 可能在窗口刚恢复时把材质贴回，未达透明就自动补踢。
    /// 只负责排首次复查；补踢后的递增轮次由复查回调自己重排。</summary>
    private void ScheduleTransparencyVerify()
    {
        if (_settings.Backdrop != BackdropMode.Transparent)
            return;
        if (_transparencyVerifyRetries > 0)
            return;

        _transparencyVerifyTimer.Interval = TimeSpan.FromMilliseconds(250);
        _transparencyVerifyTimer.Stop();
        _transparencyVerifyTimer.Start();
    }

    private void LogTransparencyState(string source)
    {
        if (_transparencyTopLevel is not Window window)
            return;

        Trace.TraceInformation(
            "[MainWindow transparency] {0}: WindowState={1}, ActualTransparencyLevel={2}",
            source,
            window.WindowState,
            window.ActualTransparencyLevel);
    }

    private void RegisterRestoreInterfaceHotKey(TopLevel top)
    {
        if (top is not Window window ||
            window.TryGetPlatformHandle() is not { } handle)
            return;

        bool registered = App.WindowInputController?.TryRegisterHotKey(
            handle.Handle,
            RestoreInterfaceHotKeyId,
            ModControl | ModAlt,
            VkR,
            () => Dispatcher.UIThread.Post(RestoreDefaultInterface)) == true;
        if (!registered)
            SetStatus("全局快捷键 Ctrl+Alt+R 注册失败，可右键窗口选择“恢复默认界面”。");
    }

    private void OnSuspendRequested()
    {
        Dispatcher.UIThread.Post(() =>
        {
            _player?.Pause();
            UpdatePlayButton();
            RefreshTimer();
        });
    }

    public void SetRenderingSuspended(bool suspended)
    {
        _renderSuspended = suspended;
        RefreshTimer();
    }

    /// <summary>关窗 / 退出：停计时器、释放播放器、关悬浮歌词窗、清缓存</summary>
    public void Shutdown()
    {
        _timer.Stop();
        _transparencyRefreshTimer.Stop();
        _transparencyVerifyTimer.Stop();
        _systemSpectrumSource?.SetSpectrumEnabled(false);
        if (_subscribedSystemSpectrumSource != null)
        {
            _subscribedSystemSpectrumSource.CaptureFailed -= OnSystemSpectrumCaptureFailed;
            _subscribedSystemSpectrumSource = null;
        }
        _audioDiagnosticsCts?.Cancel();
        _lifecycle.Sleep(InlineLyric.ModuleId);

        if (_player != null)
        {
            _player.Ended -= OnPlayerEnded;
            _player.Dispose();
            _player = null;
        }
        _spectrumSource = null;
        _spectrumValues = null;
        InlineSpectrum.IsVisible = false;

        var overlay = _overlay;
        _overlay = null;
        overlay?.Close();

        foreach (var file in _playlist)
            file.Dispose();
        _playlist.Clear();
        _backgroundBitmap?.Dispose();
        _backgroundBitmap = null;
        CleanAudioCache();
        _activeAudioCachePath = null;
    }

    /// <summary>
    /// 唯一决定“计时器要不要跑”的地方。
    /// 条件：正在播放 && 界面已显示 && （没最小化 || 悬浮歌词窗可见）
    /// </summary>
    private void RefreshTimer()
    {
        bool overlayVisible = _overlay?.IsVisible == true;
        bool inlineLyricsVisible = !_renderSuspended && LyricsHost.IsVisible && _lyricsVisible;
        bool playerRendering = _player?.IsPlaying == true &&
                               _attached &&
                               (!_renderSuspended || overlayVisible);
        bool spectrumRendering = IsInAppSpectrumVisible && IsMainWindowVisible;
        bool shouldRun = playerRendering || spectrumRendering;
        UpdateSpectrumCapture();

        if (playerRendering)
        {
            if (inlineLyricsVisible) _lifecycle.WakeUp(InlineLyric.ModuleId);
            else _lifecycle.Sleep(InlineLyric.ModuleId);
            if (overlayVisible) _lifecycle.WakeUp(_overlay!.Lyric.ModuleId);
            else if (_overlay != null) _lifecycle.Sleep(_overlay.Lyric.ModuleId);
        }
        else
        {
            _lifecycle.Sleep(InlineLyric.ModuleId);
            if (_overlay != null) _lifecycle.Sleep(_overlay.Lyric.ModuleId);
        }

        if (shouldRun && !_timer.IsEnabled)
        {
            _lastTick = Stopwatch.GetTimestamp();
            _timer.Start();
        }
        else if (!shouldRun)
            _timer.Stop();
    }

    private bool IsInAppSpectrumVisible =>
        OperatingSystem.IsWindows() &&
        _settings.ShowInAppSpectrum &&
        !IsTransparentMinimalMode;

    private bool IsMainWindowVisible =>
        _attached &&
        !_renderSuspended &&
        TopLevel.GetTopLevel(this) is Window window &&
        window.IsVisible &&
        window.WindowState != WindowState.Minimized;

    private void UpdateSpectrumCapture()
    {
        bool mainVisible = IsMainWindowVisible;
        bool showSpectrum = IsInAppSpectrumVisible && mainVisible;
        var playerSource = _player as IAudioSpectrumSource;
        bool playerCapture = OperatingSystem.IsWindows() &&
                             (_settings.EnableAudioSpectrum ||
                              (showSpectrum &&
                               _settings.SpectrumInputSource == SpectrumInputSource.CurrentPlayer));
        playerSource?.SetSpectrumEnabled(playerCapture);

        if (_systemSpectrumSource != null)
        {
            bool systemCapture = showSpectrum &&
                                 _settings.SpectrumInputSource == SpectrumInputSource.SystemOutput;
            try
            {
                _systemSpectrumSource.SetSpectrumEnabled(systemCapture);
            }
            catch (Exception ex)
            {
                Trace.TraceError("Could not update system spectrum capture: {0}", ex);
                SetStatus("系统输出频谱采集失败：" + ex.Message);
                InlineSpectrum.IsVisible = false;
            }
        }
    }

    // ------------------------------------------------------------------ 事件绑定

    private void WireEvents()
    {
        OpenAudioBtn.Click += OpenAudio_Click;
        ScanAudioFolderBtn.Click += ScanAudioFolder_Click;
        PlayPauseBtn.Click += PlayPause_Click;
        PlayModeBtn.Click += PlayModeBtn_Click;
        PreviousTrackBtn.Click += (_, _) => NavigatePlaylistAsync(-1);
        NextTrackBtn.Click += (_, _) => NavigatePlaylistAsync(1);
        BackTenBtn.Click += (_, _) => SeekBy(-10);
        ForwardTenBtn.Click += (_, _) => SeekBy(10);
        PickLyricBtn.Click += PickLyric_Click;
        TogglePlaybackControlsBtn.Click += (_, _) => TogglePlaybackControls();
        ToggleLyricsBtn.Click += (_, _) => ToggleLyrics();
        GearMenuBtn.Click += (_, _) => GearMenuPanel.IsVisible = !GearMenuPanel.IsVisible;
        ToggleControlsBtn.Click += (_, _) => ToggleControls();
        OpenModulesSettingsBtn.Click += (_, _) => OpenLyricSettings();
        ContextOpenSettingsItem.Click += (_, _) => OpenLyricSettings();
        ContextRestoreLayoutItem.Click += (_, _) => RestoreDefaultInterface();
        LyricSettingsBtn.Click += (_, _) => OpenLyricSettings();
        LyricSettingsCloseBtn.Click += (_, _) => CloseLyricSettings();
        LyricSettingsSaveBtn.Click += (_, _) => SaveLyricSettings();
        PlayerButtonSizeSlider.PropertyChanged += (_, e) =>
        {
            if (e.Property == RangeBase.ValueProperty)
                PlayerButtonSizeText.Text = $"{PlayerButtonSizeSlider.Value:0} px";
        };
        PlayerIconSizeSlider.PropertyChanged += (_, e) =>
        {
            if (e.Property == RangeBase.ValueProperty)
                PlayerIconSizeText.Text = $"{PlayerIconSizeSlider.Value:0} px";
        };
        ProgressThicknessSlider.PropertyChanged += (_, e) =>
        {
            if (e.Property == RangeBase.ValueProperty)
                ProgressThicknessText.Text = $"{ProgressThicknessSlider.Value:0} px";
        };
        LyricBounceIntensitySlider.PropertyChanged += (_, e) =>
        {
            if (e.Property == RangeBase.ValueProperty)
                LyricBounceIntensityText.Text = $"{LyricBounceIntensitySlider.Value:0}%";
        };
        LyricFontSizeSlider.PropertyChanged += (_, e) =>
        {
            if (e.Property == RangeBase.ValueProperty)
                LyricFontSizeText.Text = $"{LyricFontSizeSlider.Value:0} px";
        };
        LyricRedSlider.PropertyChanged += ColorSlider_PropertyChanged;
        LyricGreenSlider.PropertyChanged += ColorSlider_PropertyChanged;
        LyricBlueSlider.PropertyChanged += ColorSlider_PropertyChanged;
        LyricColorInput.TextChanged += (_, _) =>
        {
            if (!_updatingColorControls &&
                Color.TryParse(LyricColorInput.Text, out var color))
                SetColorControls(color);
        };
        ToggleOverlayBtn.Click += ToggleOverlay_Click;
        PickBgBtn.Click += PickBg_Click;
        BackdropCombo.SelectionChanged += BackdropCombo_SelectionChanged;
        ShowAlbumCoverCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowTrackInfoCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowProgressTimelineCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowPlaybackButtonsCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowInlineLyricsCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowBottomActionBarCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        AutoHideDecorationsCheck.Click += (_, _) => ApplyModuleSettingsFromUi();
        ShowInAppSpectrumCheck.Click += (_, _) => ApplyModuleSettingsFromUi();

        ExperimentalBtn.Click += (_, _) => OpenExperimentalPanel();
        ExpCloseBtn.Click += (_, _) => CancelExperimentalChanges();
        ExpSaveBtn.Click += ExpSave_Click;
        AudioEqualizerPresetCombo.SelectionChanged += AudioEqualizerPreset_SelectionChanged;
        AudioEqualizerEnabledCheck.Click += (_, _) => ApplyAudioEqualizerFromUi();
        AudioDiagnosticsBtn.Click += AnalyzeAudio_Click;
        FavoriteBtn.Click += FavoriteBtn_Click;
        QueueBtn.Click += (_, _) => { RefreshQueueList(); QueuePanel.IsVisible = true; };
        QueueCloseBtn.Click += (_, _) => QueuePanel.IsVisible = false;
        TrackInfoBtn.Click += (_, _) => { FillTrackInfo(); TrackInfoPanelPopup.IsVisible = true; };
        TrackInfoCloseBtn.Click += (_, _) => TrackInfoPanelPopup.IsVisible = false;
        EqualizerToggleBtn.Click += EqualizerToggleBtn_Click;
        FavoritesCloseBtn.Click += (_, _) => FavoritesPanel.IsVisible = false;
        LibraryCloseBtn.Click += (_, _) => LibraryPanel.IsVisible = false;
        LibraryScanBtn.Click += ScanAudioFolder_Click;
        OpenFavoritesBtn.Click += (_, _) => { RefreshFavoritesList(); FavoritesPanel.IsVisible = true; };
        OpenLibraryBtn.Click += (_, _) => { RefreshLibraryList(); LibraryPanel.IsVisible = true; };
        foreach (var slider in _equalizerSliders)
            slider.PropertyChanged += EqualizerSlider_PropertyChanged;
        ExpPreviewSponsorBtn.Click += (_, _) => ShowSponsorPanel();
        SponsorBtn.Click += (_, _) => ShowSponsorPanel();
        SponsorCloseBtn.Click += (_, _) => SponsorPanel.IsVisible = false;

        // 拖动进度条跳转：只有“用户拖动”（与当前播放位置差 >0.8s）才触发 Seek
        ProgressSlider.PropertyChanged += (_, e) =>
        {
            if (e.Property != RangeBase.ValueProperty || _updatingSlider) return;
            if (_player == null || _track == null) return;

            var target = TimeSpan.FromSeconds(ProgressSlider.Value);
            if (Math.Abs((target - _player.Position).TotalSeconds) > 0.8)
            {
                _player.Seek(target);
                RenderFrame(0.016);
            }
        };

        RefreshEqualizerToggleIcon();
    }

    private void RefreshEqualizerToggleIcon()
    {
        EqualizerToggleBtn.Content = _settings.EnableAudioEqualizer ? "♫" : "♪";
        EqualizerToggleBtn.Foreground = _settings.EnableAudioEqualizer
            ? new SolidColorBrush(Color.Parse("#FF7EC8FF"))
            : Brushes.White;
    }

    // ------------------------------------------------------------------ 打开音频 / 播放

    private async void OpenAudio_Click(object? sender, RoutedEventArgs e)
    {
        try
        {
            var top = TopLevel.GetTopLevel(this);
            if (top == null) return;

            var files = await top.StorageProvider.OpenFilePickerAsync(new FilePickerOpenOptions
            {
                Title = "选择歌曲（可多选建立播放列表）",
                AllowMultiple = true,
                FileTypeFilter = new[] { AudioType }
            });
            if (files.Count == 0) return;

            foreach (var previousFile in _playlist)
                previousFile.Dispose();
            _playlist.Clear();
            _playlist.AddRange(files);
            await LoadPlaylistTrackAsync(0);
        }
        catch (Exception ex)
        {
            SetStatus("打开失败：" + ex.Message);
        }
    }

    private async void ScanAudioFolder_Click(object? sender, RoutedEventArgs e)
    {
        var foundFiles = new List<IStorageFile>();
        try
        {
            var top = TopLevel.GetTopLevel(this);
            if (top == null) return;
            if (!top.StorageProvider.CanPickFolder)
            {
                SetStatus("当前平台不支持选择文件夹");
                return;
            }

            var folders = await top.StorageProvider.OpenFolderPickerAsync(
                new FolderPickerOpenOptions
                {
                    Title = "选择要扫描的音乐文件夹",
                    AllowMultiple = true
                });
            if (folders.Count == 0) return;

            SetStatus("正在扫描所选文件夹…");
            foreach (var folder in folders)
            {
                try
                {
                    await CollectAudioFilesAsync(folder, foundFiles);
                }
                finally
                {
                    folder.Dispose();
                }
            }

            var existingPaths = new HashSet<string>(
                _playlist.Select(file => file.Path?.AbsoluteUri ?? file.Name),
                StringComparer.OrdinalIgnoreCase);
            int added = 0;
            foreach (var file in foundFiles.OrderBy(
                         item => item.Path?.AbsoluteUri ?? item.Name,
                         StringComparer.OrdinalIgnoreCase))
            {
                string path = file.Path?.AbsoluteUri ?? file.Name;
                if (existingPaths.Add(path))
                {
                    _playlist.Add(file);
                    added++;
                }
                else
                {
                    file.Dispose();
                }
            }

            if (added == 0)
            {
                SetStatus("所选文件夹中没有新的可扫描音频文件");
                return;
            }

            QueueText.Text = $"播放列表  {Math.Max(1, _playlistIndex + 1)} / {_playlist.Count}";

            // 持久化曲库：仅记录歌曲信息（路径/歌名/歌手/专辑），不复制、不移动源文件
            int libAdded = 0;
            foreach (var file in foundFiles)
            {
                string? localPath = file.TryGetLocalPath();
                if (string.IsNullOrWhiteSpace(localPath)) continue;
                string key = localPath;
                if (_settings.Library.Any(e => string.Equals(e.Path, key, StringComparison.OrdinalIgnoreCase)))
                    continue;

                string title = Path.GetFileNameWithoutExtension(localPath);
                string artist = "未知";
                string album = "未知";
                try
                {
                    var info = await _localAudio.ResolveAsync(localPath);
                    if (info != null)
                    {
                        title = string.IsNullOrWhiteSpace(info.Title) ? title : info.Title;
                        artist = string.IsNullOrWhiteSpace(info.Artist) ? artist : info.Artist!;
                        album = string.IsNullOrWhiteSpace(info.Album) ? album : info.Album!;
                    }
                }
                catch { /* 读标签失败就用文件名兜底 */ }

                _settings.Library.Add(new LibraryEntry(localPath, title, artist, album));
                libAdded++;
            }
            if (libAdded > 0) _settings.Save();

            if (_track == null)
            {
                _playlistIndex = 0;
                await LoadPlaylistTrackAsync(_playlistIndex);
            }
            SetStatus($"扫描完成，新增 {added} 首音频（曲库记录 {libAdded} 条）");
        }
        catch (Exception ex)
        {
            foreach (var file in foundFiles)
            {
                if (!_playlist.Contains(file))
                    file.Dispose();
            }
            SetStatus("扫描音频文件失败：" + ex.Message);
        }
    }

    private static async Task CollectAudioFilesAsync(
        IStorageFolder folder,
        List<IStorageFile> results)
    {
        await foreach (var item in folder.GetItemsAsync())
        {
            if (item is IStorageFile file)
            {
                string extension = Path.GetExtension(file.Name);
                if (ScannableAudioExtensions.Contains(extension) &&
                    !(OperatingSystem.IsWindows() &&
                      extension.Equals(".ogg", StringComparison.OrdinalIgnoreCase)))
                {
                    results.Add(file);
                }
                else
                {
                    file.Dispose();
                }
            }
            else if (item is IStorageFolder childFolder)
            {
                try
                {
                    await CollectAudioFilesAsync(childFolder, results);
                }
                finally
                {
                    childFolder.Dispose();
                }
            }
            else
            {
                item.Dispose();
            }
        }
    }

    private async Task LoadPlaylistTrackAsync(int index)
    {
        if (index < 0 || index >= _playlist.Count) return;
        var file = _playlist[index];

        // Windows：能拿到真实路径；Android：只有 content:// 地址，先复制到缓存目录再用
        string? path = file.TryGetLocalPath();
        path ??= await CopyToAudioCacheAsync(file);

        await PlayFromPathAsync(path, index);
    }

    /// <summary>
    /// 按一个本地真实路径直接加载并播放（曲库 / 收藏列表点歌即播用）。
    /// 不依赖 IStorageFile；Windows 路径直接可用。playlistIndex 仅用于更新队列计数，
    /// 传 -1 表示来自曲库 / 收藏：默认自动把这首歌登记进播放队列，使下一首 / 自动切歌可用。
    /// autoRegister=false 时不登记进队列（用于队列空时按曲库顺序相邻切歌，保持队列为空）。
    /// </summary>
    private async Task PlayFromPathAsync(string path, int playlistIndex = -1, bool autoRegister = true)
    {
        SetStatus("正在读取…");

        var track = await _localAudio.ResolveAsync(path)
                    ?? throw new InvalidOperationException("无法读取音频信息");

        _player ??= CreatePlayer();
        _player.Load(path);
        ApplyAudioEqualizerToPlayer();
        ConfigureSpectrum();
        RefreshTimer();
        _activeAudioCachePath = IsAudioCachePath(path) ? path : null;
        CleanAudioCache(_activeAudioCachePath);

        // 来自曲库 / 收藏的直接播放：自动把本曲登记进队列并定位到它，
        // 这样点下一首、播完自动切歌都有队列可走，无需先手动“＋”。
        if (playlistIndex < 0 && autoRegister)
        {
            playlistIndex = await RegisterPathInQueueAsync(path);
        }
        _playlistIndex = playlistIndex;

        if (track.Duration <= TimeSpan.Zero)
            track = track with { Duration = _player.Duration };

        _track = track;
        ApplyTrackToUi(track);
        // 底部计数：叠加队列模式显示待播剩余；当前源模式显示源名；旧持久队列模式显示队列位置。
        if (playlistIndex >= 0)
            QueueText.Text = $"播放列表  {playlistIndex + 1} / {_playlist.Count}";
        else
            QueueText.Text = _upNext.Count > 0
                ? $"待播 {_upNext.Count} 首"
                : (_sourceKind == 1 ? "收藏播放" : "曲库播放");

        _lines = await _experimental.ResolveLyricsAsync(track, true);
        PushLyricsToPanels();

        _player.Play();
        UpdatePlayButton();
        RefreshTimer();
        RenderFrame(0.016);
        SetStatus(string.Empty);
    }

    /// <summary>
    /// 把一个本地路径登记进播放队列：已在队列则返回其索引，否则追加到末尾并返回新索引。
    /// 仅记录引用，不复制 / 搬迁源文件。
    /// </summary>
    private async Task<int> RegisterPathInQueueAsync(string path)
    {
        var top = TopLevel.GetTopLevel(this);
        // 先按路径在现有队列里找，避免重复登记
        for (int i = 0; i < _playlist.Count; i++)
        {
            string? existing = _playlist[i].TryGetLocalPath();
            if (string.Equals(existing, path, StringComparison.OrdinalIgnoreCase))
                return i;
        }

        if (top != null)
        {
            try
            {
                var file = await top.StorageProvider.TryGetFileFromPathAsync(new Uri(path));
                if (file != null)
                {
                    _playlist.Add(file);
                    RefreshQueueList();
                    return _playlist.Count - 1;
                }
            }
            catch { /* 取不到 IStorageFile 也不影响播放，队列仅用于切歌序号 */ }
        }
        return 0; // 取不到文件时退回首项序号，不阻断播放
    }

    private IAudioPlayer CreatePlayer()
    {
        var p = App.PlayerFactory();
        p.Ended += OnPlayerEnded;
        return p;
    }

    private void OnPlayerEnded(object? sender, EventArgs e)
    {
        // 可能在音频线程触发，切回 UI 线程处理
        Dispatcher.UIThread.Post(() =>
        {
            if (_player == null || !ReferenceEquals(sender, _player)) return;

            // 一次性待播队列（＋加到下一首）非空：优先弹出队首播放，播一次吃掉一首。
            // 列表一旦有内容，随机/单曲循环/播完即停等模式键一律不再生效，只按队列顺序播。
            if (_upNext.Count > 0)
            {
                _ = PlayUpNextHeadAsync();
                return;
            }

            // 单曲循环：播完原地重播
            if (_playModeIndex == 1)
            {
                _player.Seek(TimeSpan.Zero);
                _player.Play();
                UpdatePlayButton();
                RefreshTimer();
                RenderFrame(0.016);
                return;
            }

            // 播完即停：播完当前这首就停，不自动切
            if (_playModeIndex == 4)
            {
                _player.Pause();
                _player.Seek(TimeSpan.Zero);
                UpdatePlayButton();
                RefreshTimer();
                RenderFrame(0.016);
                SetStatus("播完即停：已停止");
                return;
            }

            // 旧持久队列（文件多选/扫描建立）有内容：在队列内自动切。
            if (_playlist.Count > 0 && _playlistIndex >= 0)
            {
                if (_playlist.Count == 1)
                {
                    _player.Seek(TimeSpan.Zero);
                    _player.Play();
                    UpdatePlayButton();
                    RefreshTimer();
                    RenderFrame(0.016);
                    return;
                }

                int next = ResolveAutoNextIndex();
                if (next < 0)
                {
                    _player.Pause();
                    _player.Seek(TimeSpan.Zero);
                    UpdatePlayButton();
                    RefreshTimer();
                    RenderFrame(0.016);
                    SetStatus("倒序播放：已到列表开头");
                    return;
                }
                _ = PlayEndedQueueTrackAsync(next);
                return;
            }

            // 待播队列与持久队列都空：按曲库顺序自动切。
            _ = PlayLibraryNeighborAsync(1);
        });
    }

    /// <summary>
    /// 弹出 _upNext 队首播放并从队列移除（一次性，播一次吃掉一首）。
    /// </summary>
    private async Task PlayUpNextHeadAsync()
    {
        if (_upNext.Count == 0) return;
        var file = _upNext[0];
        _upNext.RemoveAt(0);
        RefreshUpNextList();
        try
        {
            string? path = file.TryGetLocalPath();
            path ??= await CopyToAudioCacheAsync(file);
            await PlayFromPathAsync(path, -1, autoRegister: false);
        }
        catch (Exception ex)
        {
            SetStatus("切换待播队列失败：" + ex.Message);
            _player?.Pause();
            UpdatePlayButton();
            RefreshTimer();
        }
    }

    // 自动切歌：返回下一首索引；倒序走到头返回 -1
    private int ResolveAutoNextIndex()
    {
        int len = _playlist.Count;
        if (len == 0) return -1;

        // 队列存在时随机不生效：随机仅在队列空、面对整个曲库时由 PlayLibraryNeighborAsync 处理。
        switch (_playModeIndex)
        {
            case 3: // 倒序：往编号小的方向走，到头停
                return _playlistIndex > 0 ? _playlistIndex - 1 : -1;
            default: // 顺序(列表循环)：往下走，到尾回开头
                return (_playlistIndex + 1) % len;
        }
    }

    private async Task PlayEndedQueueTrackAsync(int index)
    {
        try
        {
            await LoadPlaylistTrackAsync(index);
        }
        catch (Exception ex)
        {
            SetStatus("切换下一首失败：" + ex.Message);
            _player?.Pause();
            UpdatePlayButton();
            RefreshTimer();
        }
    }

    private async void NavigatePlaylistAsync(int offset)
    {
        // 上一首(-1)：永远回曲库当前曲的上一首，不消费待播队列。
        if (offset < 0)
        {
            await PlayLibraryNeighborAsync(-1);
            return;
        }

        // 下一首(+1)：待播队列非空 → 弹出队首播放并吃掉；
        if (_upNext.Count > 0)
        {
            await PlayUpNextHeadAsync();
            return;
        }

        // 旧持久队列（文件多选/扫描）有内容：在队列内切歌。
        if (_playlist.Count > 0 && _playlistIndex >= 0)
        {
            if (_playlist.Count == 1)
            {
                _player?.Seek(TimeSpan.Zero);
                _player?.Play();
                UpdatePlayButton();
                RefreshTimer();
                RenderFrame(0.016);
                return;
            }

            int nextIndex = ResolveManualIndex(offset);
            try
            {
                await LoadPlaylistTrackAsync(nextIndex);
            }
            catch (Exception ex)
            {
                _player?.Pause();
                UpdatePlayButton();
                RefreshTimer();
                SetStatus("切歌失败：" + ex.Message);
            }
            return;
        }

        // 都空：回落到曲库，按曲库显示顺序循环切。
        await PlayLibraryNeighborAsync(offset);
    }

    /// <summary>当前播放源列表：0=曲库，1=收藏。上一首/下一首/续播都在当前源内切。</summary>
    private List<LibraryEntry> CurrentSourceList() =>
        _sourceKind == 1 ? _settings.Favorites : _settings.Library;

    /// <summary>
    /// 队列为空时的切歌：以当前在播曲在当前源（曲库/收藏）列表中的位置为基准，
    /// 顺序按 offset 相邻循环切；随机模式从整个源随机抽一首（不重复当前）。
    /// 仅记录引用，不复制 / 搬迁源文件。
    /// </summary>
    private async Task PlayLibraryNeighborAsync(int offset)
    {
        var lib = CurrentSourceList();
        if (lib.Count == 0)
        {
            SetStatus(_sourceKind == 1 ? "收藏列表为空，先收藏歌曲" : "曲库为空，先扫描文件夹添加歌曲");
            return;
        }

        string? cur = CurrentTrackPath;
        int curIdx = -1;
        if (!string.IsNullOrWhiteSpace(cur))
        {
            for (int i = 0; i < lib.Count; i++)
            {
                if (string.Equals(lib[i].Path, cur, StringComparison.OrdinalIgnoreCase))
                {
                    curIdx = i;
                    break;
                }
            }
        }

        int target;
        // 待播队列刚吃完：从“最后入列曲在曲库的位置”之后继续顺序播。
        // 仅在下一首(+1)且记录有效时使用；上一首(-1)仍按当前曲回退。
        if (offset > 0 && _upNext.Count == 0 && _lastQueuedLibraryIndex >= 0)
        {
            int baseIdx = _lastQueuedLibraryIndex;
            target = ((baseIdx + offset) % lib.Count + lib.Count) % lib.Count;
            // 接完一次后清除锚点，避免下次又从这里跳
            _lastQueuedLibraryIndex = -1;
        }
        else if (_playModeIndex == 2 && lib.Count > 1) // 随机：仅曲库模式生效
        {
            do { target = Random.Shared.Next(lib.Count); } while (target == curIdx);
        }
        else
        {
            if (curIdx < 0) curIdx = 0; // 当前不在曲库（外部文件）：从开头顺序播
            target = ((curIdx + offset) % lib.Count + lib.Count) % lib.Count;
        }

        try
        {
            await PlayFromPathAsync(lib[target].Path, -1, autoRegister: false);
        }
        catch (Exception ex)
        {
            _player?.Pause();
            UpdatePlayButton();
            RefreshTimer();
            SetStatus("切歌失败：" + ex.Message);
        }
    }

    // 手动点上一首(-1)/下一首(1)：按当前模式决定目标索引
    private int ResolveManualIndex(int offset)
    {
        int len = _playlist.Count;

        // 队列存在时随机不生效：随机仅在队列空、面对整个曲库时由 PlayLibraryNeighborAsync 处理。
        // 倒序：下一首=往编号小的方向，上一首=往编号大的方向，均循环
        if (_playModeIndex == 3)
        {
            int dir = -offset; // 倒序里“下一首”是往小走
            return (_playlistIndex + dir + len) % len;
        }

        // 顺序循环 / 单曲循环 / 随机(队列内不随机) / 播完即停：手动按方向正常循环切
        return (_playlistIndex + offset + len) % len;
    }

    private void PlayModeBtn_Click(object? sender, RoutedEventArgs e)
    {
        _playModeIndex = (_playModeIndex + 1) % PlayModeGlyphs.Length;
        UpdatePlayModeButton();
        SetStatus($"播放模式：{PlayModeNames[_playModeIndex]}");
    }

    private void UpdatePlayModeButton()
    {
        PlayModeBtn.Content = PlayModeGlyphs[_playModeIndex];
        ToolTip.SetTip(PlayModeBtn, $"播放模式：{PlayModeNames[_playModeIndex]}");
    }

    private void PlayPause_Click(object? sender, RoutedEventArgs e)
    {
        if (_player == null || _track == null)
        {
            SetStatus("请先点“打开音频”");
            return;
        }

        if (_player.IsPlaying) _player.Pause();
        else _player.Play();

        UpdatePlayButton();
        RefreshTimer();
        RenderFrame(0.016);
    }

    private void UpdatePlayButton()
    {
        bool isPlaying = _player?.IsPlaying == true;
        UpdatePlaybackGlyphs(isPlaying);
        ToolTip.SetTip(PlayPauseBtn, isPlaying ? "暂停" : "播放");
        PreviousTrackBtn.IsEnabled = _playlist.Count > 0;
        NextTrackBtn.IsEnabled = _playlist.Count > 0;
    }

    private void SeekBy(double seconds)
    {
        if (_player == null || _track == null) return;

        double target = Math.Clamp(
            (_player.Position + TimeSpan.FromSeconds(seconds)).TotalSeconds,
            0,
            _player.Duration.TotalSeconds);
        _player.Seek(TimeSpan.FromSeconds(target));
        RenderFrame(0.016);
    }

    private void ToggleControls()
    {
        _controlsVisible = !_controlsVisible;
        if (_controlsVisible)
            _playbackControlsVisible = true;
        ToggleControlsBtn.Content = _controlsVisible ? "隐藏按钮" : "显示按钮";
        GearMenuPanel.IsVisible = false;
        UpdateLyricsLayout(true);
    }

    private void TogglePlaybackControls()
    {
        _playbackControlsVisible = !_playbackControlsVisible;
        UpdateLyricsLayout(true);
    }

    private void ToggleLyrics()
    {
        _lyricsVisible = !_lyricsVisible;
        UpdateLyricsLayout(true);
    }

    private void UpdateLyricsLayout(bool animatePlaybackMovement = false)
    {
        Point? previousPosition = animatePlaybackMovement && PlaybackControls.IsVisible
            ? PlaybackControls.TranslatePoint(new Point(0, 0), PlayerDetailsPanel)
            : null;

        bool showLyrics = _lyricsVisible && _settings.ShowInlineLyrics;
        CenterContent.RowDefinitions = showLyrics
            ? new RowDefinitions("*,Auto")
            : new RowDefinitions("Auto,*");
        ApplyModuleVisibility();
        InlineLyric.SetExpandedMode(!_controlsVisible);

        // 始终显示“词”，不再使用“词×”；隐藏时变黑并降低透明度（灰色观感），显示时恢复图标色
        ToggleLyricsBtn.Content = "词";
        if (!_lyricsVisible)
        {
            ToggleLyricsBtn.Foreground = Brushes.Black;
            ToggleLyricsBtn.Opacity = 0.6;
        }
        else
        {
            ToggleLyricsBtn.Opacity = 1.0;
            if (Color.TryParse(_settings.PlayerIconColor, out var iconColor))
                ToggleLyricsBtn.Foreground = new SolidColorBrush(iconColor);
            else
                ToggleLyricsBtn.Foreground = Brushes.White;
        }

        ToolTip.SetTip(ToggleLyricsBtn, _lyricsVisible ? "隐藏歌词" : "显示歌词");
        ToolTip.SetTip(
            TogglePlaybackControlsBtn,
            _playbackControlsVisible ? "隐藏时间轴和播放按钮" : "显示时间轴和播放按钮");

        if (previousPosition is { } position && PlaybackControls.IsVisible)
            AnimatePlaybackControlsFrom(position);

        PlayerDetailsPanel.InvalidateMeasure();
        RefreshTimer();
        RenderFrame(0.016);
    }

    private bool IsTransparentMinimalMode =>
        _settings.Backdrop == BackdropMode.Transparent &&
        _settings.AutoHideDecorationsInTransparent;

    private void ApplyModuleVisibility()
    {
        bool minimal = IsTransparentMinimalMode;
        bool showCover = _settings.ShowAlbumCover && !minimal;
        bool showTrackInfo = _settings.ShowTrackInfo && !minimal;
        bool showProgress = _settings.ShowProgressTimeline && !minimal;
        bool showPlaybackButtons = _settings.ShowPlaybackButtons && !minimal;

        CoverBorder.IsVisible = showCover;
        TrackInfoPanel.IsVisible = showTrackInfo;
        TrackPanel.IsVisible = showCover || showTrackInfo;
        InlineSpectrum.IsVisible = IsInAppSpectrumVisible && _spectrumSource != null;
        LyricsHost.IsVisible = _lyricsVisible && _settings.ShowInlineLyrics;
        PlaybackProgressRow.IsVisible = showProgress;
        PlaybackButtonsPanel.IsVisible = showPlaybackButtons;
        PlaybackControls.IsVisible =
            _controlsVisible &&
            _playbackControlsVisible &&
            (showProgress || showPlaybackButtons);
        PlaybackVisibilityTools.IsVisible =
            !minimal && (showProgress || showPlaybackButtons);
        BottomControlsPanel.IsVisible =
            _controlsVisible && _settings.ShowBottomActionBar && !minimal;
        LyricActionButtons.IsVisible =
            _controlsVisible && _settings.ShowBottomActionBar && !minimal;
        GearHost.IsVisible = _settings.ShowBottomActionBar && !minimal;
        GearMenuActions.IsVisible = _controlsVisible && !minimal;
        SponsorBtn.IsVisible =
            _controlsVisible && _settings.ShowBottomActionBar && !minimal &&
            _settings.SponsorVisible;
    }

    private void ApplyModuleSettingsFromUi()
    {
        if (_loadingUi)
            return;

        _settings.ShowAlbumCover = ShowAlbumCoverCheck.IsChecked == true;
        _settings.ShowTrackInfo = ShowTrackInfoCheck.IsChecked == true;
        _settings.ShowProgressTimeline = ShowProgressTimelineCheck.IsChecked == true;
        _settings.ShowPlaybackButtons = ShowPlaybackButtonsCheck.IsChecked == true;
        _settings.ShowInlineLyrics = ShowInlineLyricsCheck.IsChecked == true;
        _settings.ShowBottomActionBar = ShowBottomActionBarCheck.IsChecked == true;
        _settings.AutoHideDecorationsInTransparent =
            AutoHideDecorationsCheck.IsChecked == true;
        _settings.ShowInAppSpectrum = ShowInAppSpectrumCheck.IsChecked == true;
        _settings.Save();
        UpdateLyricsLayout();
        ConfigureSpectrum();
    }

    private void RestoreDefaultInterface()
    {
        _settings.ShowAlbumCover = true;
        _settings.ShowTrackInfo = true;
        _settings.ShowProgressTimeline = true;
        _settings.ShowPlaybackButtons = true;
        _settings.ShowInlineLyrics = true;
        _settings.ShowBottomActionBar = true;
        _settings.AutoHideDecorationsInTransparent = false;
        _settings.ShowInAppSpectrum = false;
        _controlsVisible = true;
        _playbackControlsVisible = true;
        _lyricsVisible = true;
        ToggleControlsBtn.Content = "隐藏按钮";
        _loadingUi = true;
        LoadModuleSettingsToUi();
        _loadingUi = false;
        _settings.Save();
        UpdateLyricsLayout();
        ConfigureSpectrum();
        SetStatus("已恢复默认界面布局。");
    }

    private void AnimatePlaybackControlsFrom(Point previousPosition)
    {
        EventHandler? onLayoutUpdated = null;
        onLayoutUpdated = (_, _) =>
        {
            PlayerDetailsPanel.LayoutUpdated -= onLayoutUpdated;
            if (!PlaybackControls.IsVisible) return;

            var currentPosition = PlaybackControls.TranslatePoint(
                new Point(0, 0),
                PlayerDetailsPanel);
            if (currentPosition is not { } current) return;

            double offset = previousPosition.Y - current.Y;
            if (Math.Abs(offset) < 1) return;

            var transitions = _playbackControlsTransform.Transitions;
            _playbackControlsTransform.Transitions = null;
            _playbackControlsTransform.Y = offset;
            _playbackControlsTransform.Transitions = transitions;
            _playbackControlsTransform.Y = 0;
        };
        PlayerDetailsPanel.LayoutUpdated += onLayoutUpdated;
    }

    private void SeekToPosition(TimeSpan position)
    {
        if (_player == null || _track == null) return;

        double duration = _player.Duration.TotalSeconds;
        if (duration <= 0) duration = _track.Duration.TotalSeconds;
        var target = TimeSpan.FromSeconds(Math.Clamp(position.TotalSeconds, 0, duration));

        _player.Seek(target);
        if (!_player.IsPlaying) _player.Play();

        UpdatePlayButton();
        RefreshTimer();
        RenderFrame(0.016);
    }

    private void OpenLyricSettings()
    {
        LoadModuleSettingsToUi();
        LyricFontSizeSlider.Value = _settings.LyricFontSize;
        LyricFontSizeText.Text = $"{_settings.LyricFontSize:0} px";
        SelectComboByTag(LyricFontCombo, _settings.LyricFontFamily);
        AutoLyricColorCheck.IsChecked = _settings.LyricAutoColor;
        LyricBounceCheck.IsChecked = _settings.LyricBounceEnabled;
        SelectComboByTag(LyricStyleCombo, _settings.LyricStyle.ToString());
        _searchOrder = NormalizeSearchOrder(_settings.LyricSearchOrder);
        RenderSearchOrderRows();
        PlayerButtonSizeSlider.Value = _settings.PlayerButtonSize;
        PlayerButtonSizeText.Text = $"{_settings.PlayerButtonSize:0} px";
        PlayerIconSizeSlider.Value = _settings.PlayerIconSize;
        PlayerIconSizeText.Text = $"{_settings.PlayerIconSize:0} px";
        SelectComboByTag(PlayerControlPresetCombo, _settings.PlayerControlPreset);
        PlayerIconColorInput.Text = _settings.PlayerIconColor;
        ProgressThicknessSlider.Value = _settings.ProgressThickness;
        ProgressThicknessText.Text = $"{_settings.ProgressThickness:0} px";
        ProgressColorInput.Text = _settings.ProgressColor;
        LyricBounceIntensitySlider.Value = _settings.LyricBounceIntensity * 100;
        LyricBounceIntensityText.Text = $"{LyricBounceIntensitySlider.Value:0}%";
        if (Color.TryParse(_settings.LyricCustomColor, out var color))
            SetColorControls(color);
        LyricSettingsPanel.IsVisible = true;
    }

    private void SaveLyricSettings()
    {
        if (!Color.TryParse(LyricColorInput.Text, out var selectedColor))
        {
            SetStatus("颜色格式无效，请输入 #RRGGBB 或 #AARRGGBB");
            return;
        }
        if (!Color.TryParse(PlayerIconColorInput.Text, out var iconColor) ||
            !Color.TryParse(ProgressColorInput.Text, out var progressColor) ||
            !Color.TryParse(SpectrumColorInput.Text, out _))
        {
            SetStatus("图标、时间轴或频谱颜色格式无效，请输入 #RRGGBB 或 #AARRGGBB");
            return;
        }

        _settings.LyricFontSize = LyricFontSizeSlider.Value;
        _settings.LyricFontFamily =
            (LyricFontCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "Default";
        _settings.LyricAutoColor = AutoLyricColorCheck.IsChecked == true;
        _settings.LyricBounceEnabled = LyricBounceCheck.IsChecked == true;
        _settings.LyricStyle = ReadComboTag<LyricStylePreference>(LyricStyleCombo, LyricStylePreference.Auto);
        _settings.LyricSearchOrder = new List<LyricSourceKind>(_searchOrder);
        _settings.LyricCustomColor = selectedColor.ToString();
        _settings.LyricBounceIntensity = LyricBounceIntensitySlider.Value / 100;
        _settings.PlayerButtonSize = PlayerButtonSizeSlider.Value;
        _settings.PlayerIconSize = PlayerIconSizeSlider.Value;
        _settings.PlayerControlPreset =
            (PlayerControlPresetCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "Glass";
        _settings.PlayerIconColor = iconColor.ToString();
        _settings.ProgressThickness = ProgressThicknessSlider.Value;
        _settings.ProgressColor = progressColor.ToString();
        _settings.ShowAlbumCover = ShowAlbumCoverCheck.IsChecked == true;
        _settings.ShowTrackInfo = ShowTrackInfoCheck.IsChecked == true;
        _settings.ShowProgressTimeline = ShowProgressTimelineCheck.IsChecked == true;
        _settings.ShowPlaybackButtons = ShowPlaybackButtonsCheck.IsChecked == true;
        _settings.ShowInlineLyrics = ShowInlineLyricsCheck.IsChecked == true;
        _settings.ShowBottomActionBar = ShowBottomActionBarCheck.IsChecked == true;
        _settings.AutoHideDecorationsInTransparent =
            AutoHideDecorationsCheck.IsChecked == true;
        _settings.ShowInAppSpectrum = ShowInAppSpectrumCheck.IsChecked == true;
        _settings.SpectrumInputSource = ReadComboTag<SpectrumInputSource>(
            SpectrumInputCombo,
            SpectrumInputSource.CurrentPlayer);
        _settings.SpectrumPlacement = ReadComboTag<SpectrumPlacement>(
            SpectrumPlacementCombo,
            SpectrumPlacement.Bottom);
        _settings.SpectrumDirection = ReadComboTag<SpectrumDirection>(
            SpectrumDirectionCombo,
            SpectrumDirection.Forward);
        _settings.SpectrumColorMode = ReadComboTag<SpectrumColorMode>(
            SpectrumColorModeCombo,
            SpectrumColorMode.ThemeColor);
        _settings.SpectrumColor = Color.Parse(SpectrumColorInput.Text!).ToString();
        _settings.SpectrumBarCount = (int)Math.Round(SpectrumBarCountSlider.Value);
        _settings.SpectrumBarWidth = SpectrumBarWidthSlider.Value;
        _settings.SpectrumBarLength = SpectrumBarLengthSlider.Value;
        _settings.SpectrumSpacing = SpectrumSpacingSlider.Value;
        _settings.SpectrumXOffset = (int)(SpectrumXOffsetInput.Value ?? 0);
        _settings.SpectrumYOffset = (int)(SpectrumYOffsetInput.Value ?? 0);
        _settings.Save();
        _experimental.ApplySettings(_settings);
        UpdateLyricAppearance();
        ApplyControlAppearance();
        UpdateLyricsLayout();
        ConfigureSpectrum();
        LyricSettingsPanel.IsVisible = false;
        SetStatus("显示设置已应用");
    }

    private void CloseLyricSettings()
    {
        LyricSettingsPanel.IsVisible = false;
    }

    private void ColorSlider_PropertyChanged(object? sender, AvaloniaPropertyChangedEventArgs e)
    {
        if (e.Property == RangeBase.ValueProperty && !_updatingColorControls)
            UpdateColorFromSliders();
    }

    private void UpdateColorFromSliders()
    {
        var color = Color.FromRgb(
            (byte)LyricRedSlider.Value,
            (byte)LyricGreenSlider.Value,
            (byte)LyricBlueSlider.Value);
        SetColorControls(color);
    }

    private void SetColorControls(Color color)
    {
        _updatingColorControls = true;
        LyricRedSlider.Value = color.R;
        LyricGreenSlider.Value = color.G;
        LyricBlueSlider.Value = color.B;
        LyricColorInput.Text = color.ToString();
        LyricColorPreview.Background = new SolidColorBrush(color);
        _updatingColorControls = false;
    }

    private void UpdateLyricAppearance()
    {
        Color albumColor = default;
        Color lyricAccentColor = default;
        bool hasAlbumColor = _coverBitmap != null &&
                             TryGetAlbumColors(_coverBitmap, out albumColor, out lyricAccentColor);
        _activeAlbumColor = hasAlbumColor
            ? albumColor
            : Color.Parse("#FF1C1E24");

        if (!_settings.LyricAutoColor || !hasAlbumColor)
        {
            if (!Color.TryParse(_settings.LyricCustomColor, out _activeLyricColor))
                _activeLyricColor = Color.Parse("#FF72C7FF");
        }
        else
        {
            _activeLyricColor = lyricAccentColor;
        }

        InlineLyric.SetFontSizes(_settings.LyricFontSize, _settings.LyricFontSize * 0.55);
        InlineLyric.SetFontFamily(_settings.LyricFontFamily);
        InlineLyric.SetBounceEnabled(_settings.LyricBounceEnabled);
        InlineLyric.SetBounceIntensity(_settings.LyricBounceIntensity);
        InlineLyric.SetStylePreference(_settings.LyricStyle);
        InlineLyric.ApplyStyle(_activeLyricColor);
        _overlay?.Lyric.SetStylePreference(_settings.LyricStyle);
        _overlay?.ApplyStyle(
            _activeLyricColor,
            _settings.LyricFontSize,
            _settings.LyricFontFamily,
            _settings.LyricBounceEnabled,
            _settings.LyricBounceIntensity);
        UpdateSpectrumAppearance();
    }

    private void ConfigureSpectrum()
    {
        bool windows = OperatingSystem.IsWindows();
        var playerSource = _player as IAudioSpectrumSource;
        _smartLyricAi.EnergyAnalyzer =
            windows && _settings.EnableAudioSpectrum
                ? _player as IAudioEnergyAnalyzer
                : null;

        _spectrumSource = null;
        InlineSpectrum.IsVisible = false;
        if (windows && _settings.ShowInAppSpectrum)
        {
            if (_settings.SpectrumInputSource == SpectrumInputSource.CurrentPlayer)
            {
                _spectrumSource = playerSource;
                if (_spectrumSource == null)
                    SetStatus("播放当前播放器音频时，内嵌频谱才有可用信号。");
            }
            else
            {
                _systemSpectrumSource = GetSystemSpectrumSource();
                _spectrumSource = _systemSpectrumSource;
            }

            if (_spectrumSource != null)
            {
                _spectrumValues ??= new float[IAudioSpectrumSource.MaxBandCount];
                ConfigureInlineSpectrum();
                InlineSpectrum.IsVisible = IsInAppSpectrumVisible;
            }
        }
        else
        {
            _spectrumValues = null;
        }

        var playerCapture = windows &&
                            (_settings.EnableAudioSpectrum ||
                             (IsInAppSpectrumVisible &&
                              _settings.SpectrumInputSource == SpectrumInputSource.CurrentPlayer));
        playerSource?.SetSpectrumEnabled(playerCapture);
        UpdateSpectrumCapture();
        RefreshTimer();
    }

    private void UpdateSpectrumAppearance()
    {
        ConfigureInlineSpectrum();
    }

    private void ConfigureInlineSpectrum()
    {
        InlineSpectrum.Configure(
            _settings.SpectrumPlacement,
            _settings.SpectrumDirection,
            _settings.SpectrumBarWidth,
            _settings.SpectrumBarLength,
            _settings.SpectrumSpacing,
            _settings.SpectrumXOffset,
            _settings.SpectrumYOffset,
            GetSpectrumColor(),
            _settings.SpectrumBarCount);
    }

    private ISystemAudioSpectrumSource? GetSystemSpectrumSource()
    {
        try
        {
            App.SystemAudioSpectrumSource ??= App.SystemAudioSpectrumSourceFactory?.Invoke();
            if (App.SystemAudioSpectrumSource == null)
            {
                SetStatus("系统回环音频采集服务未注册，无法显示内嵌频谱。");
                return null;
            }

            if (!ReferenceEquals(_subscribedSystemSpectrumSource, App.SystemAudioSpectrumSource))
            {
                if (_subscribedSystemSpectrumSource != null)
                    _subscribedSystemSpectrumSource.CaptureFailed -= OnSystemSpectrumCaptureFailed;
                _subscribedSystemSpectrumSource = App.SystemAudioSpectrumSource;
                _subscribedSystemSpectrumSource.CaptureFailed += OnSystemSpectrumCaptureFailed;
            }

            return App.SystemAudioSpectrumSource;
        }
        catch (Exception ex)
        {
            Trace.TraceError("Could not create system spectrum source: {0}", ex);
            SetStatus("初始化系统输出频谱失败：" + ex.Message);
            return null;
        }
    }

    private Color GetSpectrumColor()
    {
        if (_settings.SpectrumColorMode == SpectrumColorMode.AlbumColor)
            return _activeAlbumColor;
        if (_settings.SpectrumColorMode == SpectrumColorMode.ThemeColor)
            return _activeLyricColor;
        return Color.TryParse(_settings.SpectrumColor, out var color)
            ? color
            : Color.Parse("#B3FF72C7");
    }

    private void UpdateSpectrumFrame(double elapsedSeconds)
    {
        if (_spectrumSource == null || _spectrumValues == null ||
            _spectrumSource.TryGetSpectrum(_spectrumValues) != true)
        {
            if (_spectrumValues != null)
                Array.Clear(_spectrumValues);
        }

        InlineSpectrum.SetSpectrum(_spectrumValues ?? Array.Empty<float>(), elapsedSeconds);
    }

    private void OnSystemSpectrumCaptureFailed(Exception exception)
    {
        Dispatcher.UIThread.Post(() =>
        {
            Trace.TraceError("System audio spectrum capture failed: {0}", exception);
            SetStatus("系统输出频谱采集失败：" + exception.Message);
        });
    }

    private void ApplyControlAppearance()
    {
        if (!Color.TryParse(_settings.PlayerIconColor, out var iconColor))
            iconColor = Color.Parse("#FFF4F6F8");
        if (!Color.TryParse(_settings.ProgressColor, out var progressColor))
            progressColor = Color.Parse("#FF168BFF");

        double buttonSize = Math.Clamp(_settings.PlayerButtonSize, 40, 64);
        double iconSize = Math.Clamp(_settings.PlayerIconSize, 14, 32);
        double cornerRadius = _settings.PlayerControlPreset switch
        {
            "Circle" => buttonSize / 2,
            "Square" => 5,
            _ => 14
        };

        _baseButtonSize = buttonSize;
        _baseIconSize = iconSize;
        _baseCornerRadius = cornerRadius;

        var buttons = new[]
        {
            PlayModeBtn, PreviousTrackBtn, BackTenBtn, PlayPauseBtn, ForwardTenBtn, NextTrackBtn
        };
        _baseButtonWidths = new[]
        {
            buttonSize, buttonSize, buttonSize * 1.8, buttonSize * 1.2, buttonSize * 1.8, buttonSize
        };

        for (int i = 0; i < buttons.Length; i++)
        {
            buttons[i].Width = _baseButtonWidths[i];
            buttons[i].MinWidth = _baseButtonWidths[i];
            buttons[i].MinHeight = buttonSize;
            buttons[i].FontSize = i == 3 ? iconSize + 2 : iconSize;
            buttons[i].CornerRadius = new CornerRadius(cornerRadius);
            buttons[i].Foreground = new SolidColorBrush(iconColor);
        }

        FitPlaybackButtonsToWidth();

        ProgressSlider.Foreground = new SolidColorBrush(progressColor);
        double thickness = Math.Clamp(_settings.ProgressThickness, 2, 8);
        ProgressSlider.Resources["SliderTrackThemeHeight"] = thickness;
        ProgressSlider.Height = 44;
        ProgressSlider.MinHeight = 44;

        var actionBrush = new SolidColorBrush(iconColor);
        TogglePlaybackControlsBtn.Foreground = actionBrush;
        ToggleLyricsBtn.Foreground = actionBrush;
        LyricSettingsBtn.Foreground = actionBrush;
        ToggleOverlayBtn.Foreground = actionBrush;

        UpdatePlaybackGlyphs(_player?.IsPlaying == true);
    }

    /// <summary>
    /// 窗口变窄、按钮面板可用宽度不足时，等比缩小按钮宽高与字号，并收紧按钮间距，
    /// 保证六个控制按钮全部可见、不被右边缘裁掉，也不重叠。
    /// </summary>
    private void FitPlaybackButtonsToWidth()
    {
        if (_baseButtonWidths == null || _baseButtonWidths.Length == 0)
            return;

        var buttons = new[]
        {
            PlayModeBtn, PreviousTrackBtn, BackTenBtn, PlayPauseBtn, ForwardTenBtn, NextTrackBtn
        };

        // 用拉伸的父容器宽度作为可用宽度；按钮面板自身是居中收缩的，不能拿它自己的宽度。
        double available = PlaybackControls.Bounds.Width;
        // 容器尚未完成布局时 Bounds 为 0，跳过本次，等尺寸变化回调再算。
        if (available <= 0)
            return;

        const double baseSpacing = 12;
        double baseTotal = 0;
        foreach (var w in _baseButtonWidths) baseTotal += w;
        baseTotal += baseSpacing * (buttons.Length - 1);

        // 留一点安全边距，避免贴边。
        available -= 16;
        double scale = baseTotal > 0 ? available / baseTotal : 1;
        if (scale > 1) scale = 1;
        // 单行能放下就等比缩小；放不下时 WrapPanel 会自动换行，按钮始终完整可见、不被切。
        // 这里只负责单行收缩，下限保留可点尺寸，换行由 WrapPanel 兜底。
        scale = Math.Max(scale, 0.55);

        for (int i = 0; i < buttons.Length; i++)
        {
            double w = _baseButtonWidths[i] * scale;
            buttons[i].Width = w;
            buttons[i].MinWidth = w;
            buttons[i].MinHeight = _baseButtonSize * scale;
            double icon = (i == 3 ? _baseIconSize + 2 : _baseIconSize) * scale;
            buttons[i].FontSize = icon;
            buttons[i].CornerRadius = new CornerRadius(_baseCornerRadius * scale);
        }

        // 间距随宽度一起收紧，但不小于 4px，保证可分辨。
        // WrapPanel 没有 Spacing，间距通过每个按钮的右边距控制（最后一个按钮除外）。
        double gap = Math.Max(4, baseSpacing * scale);
        for (int i = 0; i < buttons.Length; i++)
        {
            double right = (i == buttons.Length - 1) ? 0 : gap;
            buttons[i].Margin = new Thickness(0, 0, right, 0);
        }
    }

    private void UpdatePlaybackGlyphs(bool isPlaying)
    {
        string preset = _settings.PlayerControlPreset;
        if (preset == "Circle")
        {
            PreviousTrackBtn.Content = "⏮";
            BackTenBtn.Content = "↶ 10";
            PlayPauseBtn.Content = isPlaying ? "⏸" : "▶";
            ForwardTenBtn.Content = "10 ↷";
            NextTrackBtn.Content = "⏭";
        }
        else if (preset == "Square")
        {
            PreviousTrackBtn.Content = "◁|";
            BackTenBtn.Content = "⟲ 10";
            PlayPauseBtn.Content = isPlaying ? "❚❚" : "▶";
            ForwardTenBtn.Content = "10 ⟳";
            NextTrackBtn.Content = "|▷";
        }
        else
        {
            PreviousTrackBtn.Content = "|◀";
            BackTenBtn.Content = "↶ 10";
            PlayPauseBtn.Content = isPlaying ? "❚❚" : "▶";
            ForwardTenBtn.Content = "10 ↷";
            NextTrackBtn.Content = "▶|";
        }
    }

    private static bool TryGetAlbumColors(
        Bitmap bitmap,
        out Color albumColor,
        out Color lyricAccentColor)
    {
        using var sample = bitmap.CreateScaledBitmap(
            new PixelSize(1, 1),
            BitmapInterpolationMode.HighQuality);
        using var pixel = new WriteableBitmap(
            new PixelSize(1, 1),
            new Vector(96, 96),
            PixelFormat.Rgba8888,
            AlphaFormat.Unpremul);
        using var framebuffer = pixel.Lock();
        sample.CopyPixels(framebuffer, AlphaFormat.Unpremul);

        var rgba = new byte[4];
        Marshal.Copy(framebuffer.Address, rgba, 0, rgba.Length);
        if (rgba[3] < 16)
        {
            albumColor = default;
            lyricAccentColor = default;
            return false;
        }

        const double albumBackgroundBrightness = 0.28;
        albumColor = Color.FromArgb(
            255,
            (byte)(rgba[0] * albumBackgroundBrightness),
            (byte)(rgba[1] * albumBackgroundBrightness),
            (byte)(rgba[2] * albumBackgroundBrightness));
        double luminance = (rgba[0] * 0.299 + rgba[1] * 0.587 + rgba[2] * 0.114) / 255;
        double adjustment = luminance < 0.38 ? 0.65 : luminance > 0.82 ? 0.65 : 1;
        double lift = luminance < 0.38 ? 95 : 0;
        lyricAccentColor = Color.FromArgb(
            255,
            (byte)Math.Clamp(rgba[0] * adjustment + lift, 0, 255),
            (byte)Math.Clamp(rgba[1] * adjustment + lift, 0, 255),
            (byte)Math.Clamp(rgba[2] * adjustment + lift, 0, 255));
        return true;
    }

    private void UpdatePlayerLayout()
    {
        double width = PlayerLayout.Bounds.Width;
        if (width <= 0) return;

        bool compact = width < 760;
        if (compact)
        {
            PlayerLayout.MinHeight = 620;
            PlayerLayout.ColumnDefinitions = new ColumnDefinitions("*");
            PlayerLayout.RowDefinitions = new RowDefinitions("Auto,Auto");
            Grid.SetColumn(TrackPanel, 0);
            Grid.SetRow(TrackPanel, 0);
            Grid.SetColumn(PlayerDetailsPanel, 0);
            Grid.SetRow(PlayerDetailsPanel, 1);

            double coverSize = Math.Clamp(width * 0.62, 170, 300);
            CoverBorder.Width = coverSize;
            CoverBorder.Height = coverSize;
            TrackInfoPanel.Width = coverSize;
            TrackPanel.Margin = new Thickness(8, 8, 8, 16);
            PlayerDetailsPanel.Margin = new Thickness(8, 8, 8, 16);
            TitleText.TextAlignment = TextAlignment.Center;
            ArtistText.TextAlignment = TextAlignment.Center;
            QueueText.TextAlignment = TextAlignment.Center;
        }
        else
        {
            PlayerLayout.MinHeight = Math.Max(540, MainScrollViewer.Bounds.Height);
            PlayerLayout.ColumnDefinitions = new ColumnDefinitions("*,*");
            PlayerLayout.RowDefinitions = new RowDefinitions("*");
            Grid.SetColumn(TrackPanel, 0);
            Grid.SetRow(TrackPanel, 0);
            Grid.SetColumn(PlayerDetailsPanel, 1);
            Grid.SetRow(PlayerDetailsPanel, 0);

            double coverSize = Math.Clamp(
                Math.Min(MainScrollViewer.Bounds.Height * 0.68, width * 0.38),
                220,
                380);
            CoverBorder.Width = coverSize;
            CoverBorder.Height = coverSize;
            TrackInfoPanel.Width = coverSize;
            TrackPanel.Margin = new Thickness(12, 8, 12, 8);
            PlayerDetailsPanel.Margin = new Thickness(28, 12, 12, 12);
            TitleText.TextAlignment = TextAlignment.Left;
            ArtistText.TextAlignment = TextAlignment.Left;
            QueueText.TextAlignment = TextAlignment.Left;
        }

        // 布局切换后面板宽度变化，延迟一帧按新可用宽度重排按钮尺寸。
        Dispatcher.UIThread.Post(FitPlaybackButtonsToWidth, DispatcherPriority.Background);
    }

    // ------------------------------------------------------------------ 渲染循环

    private void OnTick(object? sender, EventArgs e)
    {
        long now = Stopwatch.GetTimestamp();
        double dt = Stopwatch.GetElapsedTime(_lastTick, now).TotalSeconds;
        _lastTick = now;
        RenderFrame(dt);
    }

    private void RenderFrame(double dt)
    {
        UpdateSpectrumFrame(dt);
        if (_player == null || !_player.IsPlaying) return;

        var pos = _player.Position;
        UpdateSlider(pos);
        if (_lines.Count == 0) return;

        // 歌词弹跳仍使用模拟节奏；FFT 仅驱动主界面内嵌频谱。
        _phase += dt * 7.5;
        double beat = Math.Pow(Math.Max(0, Math.Sin(_phase)), 4);
        if (_experimental.EnableExtraBouncePhysics)
            beat = Math.Min(1.0, beat * 1.6);

        if (!_renderSuspended && LyricsHost.IsVisible && _lyricsVisible)
            InlineLyric.Tick(pos, dt, beat);
        if (_overlay?.IsVisible == true)
            _overlay.Lyric.Tick(pos, dt, beat);
    }

    private void UpdateSlider(TimeSpan pos)
    {
        _updatingSlider = true;
        ProgressSlider.Value = Math.Min(pos.TotalSeconds, ProgressSlider.Maximum);
        _updatingSlider = false;
        TimeCurText.Text = Fmt(pos);
    }

    private static string Fmt(TimeSpan t) => $"{(int)t.TotalMinutes}:{t.Seconds:D2}";

    // ------------------------------------------------------------------ 曲目 / 歌词 / 封面

    private void ApplyTrackToUi(TrackInfo track)
    {
        TitleText.Text = track.Title;
        ArtistText.Text = $"{track.Artist} · {track.Album}";

        _updatingSlider = true;
        ProgressSlider.Maximum = Math.Max(1, track.Duration.TotalSeconds);
        ProgressSlider.Value = 0;
        _updatingSlider = false;
        TimeCurText.Text = "0:00";
        TimeTotalText.Text = Fmt(track.Duration);

        CoverImage.Source = null;
        _coverBitmap?.Dispose();
        _coverBitmap = null;
        if (track.CoverBytes is { Length: > 0 })
        {
            try
            {
                _coverBitmap = new Bitmap(new MemoryStream(track.CoverBytes));
                CoverImage.Source = _coverBitmap;
            }
            catch
            {
                // 封面格式异常时忽略，显示默认的 ♪
            }
        }

        UpdateLyricAppearance();
        ApplyThemeAndBackdrop();
        RefreshFavoriteHeart();
    }

    // ===== 收藏（纯记录，不搬文件）=====

    private string? CurrentTrackPath => _track?.SourcePathOrUri;

    private bool IsFavorited(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return false;
        return _settings.Favorites.Any(e =>
            string.Equals(e.Path, path, StringComparison.OrdinalIgnoreCase));
    }

    private void RefreshFavoriteHeart()
    {
        bool fav = IsFavorited(CurrentTrackPath);
        FavoriteBtn.Content = fav ? "♥" : "♡";
        FavoriteBtn.Foreground = fav
            ? new SolidColorBrush(Color.Parse("#FFFF5A76"))
            : new SolidColorBrush(Color.Parse("#FFB03A4E"));
    }

    private void FavoriteBtn_Click(object? sender, RoutedEventArgs e)
    {
        if (_track == null || string.IsNullOrWhiteSpace(CurrentTrackPath))
        {
            SetStatus("请先打开一首音频再收藏");
            return;
        }

        string path = CurrentTrackPath!;
        ToggleFavoriteByPath(path, _track.Title, _track.Artist, _track.Album);
        RefreshFavoriteHeart();
    }

    /// <summary>按文件路径切换收藏（曲库/收藏列表行内心按钮复用），仅记录不搬文件。</summary>
    private void ToggleFavoriteByPath(string path, string? title, string? artist, string? album)
    {
        var existing = _settings.Favorites.FirstOrDefault(e =>
            string.Equals(e.Path, path, StringComparison.OrdinalIgnoreCase));
        if (existing != null)
        {
            _settings.Favorites.Remove(existing);
            SetStatus("已取消收藏");
        }
        else
        {
            _settings.Favorites.Add(new LibraryEntry(path, title, artist, album));
            SetStatus("已收藏");
        }
        _settings.Save();
    }

    // 播放列表面板渲染一次性待播队列 _upNext（＋加到下一首）。
    private void RefreshQueueList() => RefreshUpNextList();

    private void RefreshUpNextList()
    {
        QueueList.Items.Clear();
        QueueSummaryText.Text = _upNext.Count == 0
            ? "当前没有待播歌曲"
            : $"待播 {_upNext.Count} 首，按顺序播放，播完自动回到{( _sourceKind == 1 ? "收藏" : "曲库")}续播";

        for (int i = 0; i < _upNext.Count; i++)
        {
            int idx = i;
            var file = _upNext[i];

            var row = new Grid { Margin = new Thickness(0, 2) };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            var nameBlock = new TextBlock
            {
                Text = file.Name,
                Foreground = Brushes.White,
                TextWrapping = TextWrapping.Wrap,
                VerticalAlignment = Avalonia.Layout.VerticalAlignment.Center,
                Margin = new Thickness(4, 4)
            };
            // 点列表里的某首：仅跳转播放，不移除队列（播完仍按一次性队列顺序弹出）。
            var playBtn = new Button { Content = "▶", Classes = { "playerControl" }, MinWidth = 40 };
            playBtn.Click += async (_, _) =>
            {
                try
                {
                    string? path = file.TryGetLocalPath();
                    path ??= await CopyToAudioCacheAsync(file);
                    await PlayFromPathAsync(path, -1, autoRegister: false);
                }
                catch (Exception ex) { SetStatus("切歌失败：" + ex.Message); }
            };
            Grid.SetColumn(nameBlock, 0);
            Grid.SetColumn(playBtn, 1);
            row.Children.Add(nameBlock);
            row.Children.Add(playBtn);
            QueueList.Items.Add(row);
        }
    }

    // ===== 歌曲信息弹窗 =====

    private void FillTrackInfo()
    {
        if (_track == null)
        {
            InfoTitleText.Text = "暂无正在播放的歌曲";
            InfoArtistText.Text = string.Empty;
            InfoAlbumText.Text = string.Empty;
            InfoDurationText.Text = string.Empty;
            InfoPathText.Text = string.Empty;
            return;
        }

        InfoTitleText.Text = _track.Title;
        InfoArtistText.Text = "歌手：" + (_track.Artist ?? "未知");
        InfoAlbumText.Text = "专辑：" + (_track.Album ?? "未知");
        InfoDurationText.Text = "时长：" + (_track.Duration > TimeSpan.Zero ? Fmt(_track.Duration) : "未知");
        InfoPathText.Text = "路径：" + (_track.SourcePathOrUri ?? "未知");
    }

    // ===== 音效（均衡器）开关 =====

    private void EqualizerToggleBtn_Click(object? sender, RoutedEventArgs e)
    {
        _settings.EnableAudioEqualizer = !_settings.EnableAudioEqualizer;
        ApplyAudioEqualizerToPlayer();
        _settings.Save();
        RefreshEqualizerToggleIcon();
        SetStatus(_settings.EnableAudioEqualizer ? "音效（均衡器）已开启" : "音效（均衡器）已关闭");
    }

    // ===== 收藏列表面板 =====

    private void RefreshFavoritesList()
    {
        FavoritesList.Items.Clear();
        if (_settings.Favorites.Count == 0)
        {
            FavoritesList.Items.Add(new TextBlock
            {
                Text = "还没有收藏，点歌名旁的 ♡ 收藏当前歌曲",
                Opacity = 0.7, Foreground = Brushes.White, Margin = new Thickness(4, 8)
            });
            return;
        }

        foreach (var entry in _settings.Favorites.ToList())
        {
            var row = new Grid { Margin = new Thickness(0, 2) };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            var nameBlock = new TextBlock
            {
                Text = string.IsNullOrWhiteSpace(entry.Title) ? entry.Path : $"{entry.Title} — {entry.Artist}",
                Foreground = Brushes.White,
                TextWrapping = TextWrapping.Wrap,
                VerticalAlignment = Avalonia.Layout.VerticalAlignment.Center,
                Margin = new Thickness(4, 4)
            };
            var playBtn = new Button { Content = "▶", Classes = { "playerControl" }, MinWidth = 40 };
            playBtn.Click += async (_, _) =>
            {
                try
                {
                    _sourceKind = 1; // 收藏是独立源：上一首/下一首在收藏列表内切
                    await PlayFromPathAsync(entry.Path, -1, autoRegister: false);
                }
                catch (Exception ex) { SetStatus("播放失败：" + ex.Message); }
            };
            var unfavBtn = new Button
            {
                Content = "♥",
                Classes = { "playerControl" },
                MinWidth = 40,
                Foreground = new SolidColorBrush(Color.Parse("#FFFF5A76"))
            };
            ToolTip.SetTip(unfavBtn, "取消收藏");
            unfavBtn.Click += (_, _) =>
            {
                _settings.Favorites.RemoveAll(x => string.Equals(x.Path, entry.Path, StringComparison.OrdinalIgnoreCase));
                _settings.Save();
                RefreshFavoriteHeart();
                RefreshFavoritesList();
                SetStatus("已取消收藏");
            };
            Grid.SetColumn(nameBlock, 0);
            Grid.SetColumn(playBtn, 1);
            Grid.SetColumn(unfavBtn, 2);
            row.Children.Add(nameBlock);
            row.Children.Add(playBtn);
            row.Children.Add(unfavBtn);
            FavoritesList.Items.Add(row);
        }
    }

    // ===== 曲库面板 =====

    private void RefreshLibraryList()
    {
        LibraryList.Items.Clear();
        if (_settings.Library.Count == 0)
        {
            LibraryList.Items.Add(new TextBlock
            {
                Text = "曲库为空，点右上角“扫描文件夹”添加",
                Opacity = 0.7, Foreground = Brushes.White, Margin = new Thickness(4, 8)
            });
            return;
        }

        foreach (var entry in _settings.Library.ToList())
        {
            var row = new Grid { Margin = new Thickness(0, 2) };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            var nameBlock = new TextBlock
            {
                Text = string.IsNullOrWhiteSpace(entry.Title) ? entry.Path : $"{entry.Title} — {entry.Artist}",
                Foreground = Brushes.White,
                TextWrapping = TextWrapping.Wrap,
                VerticalAlignment = Avalonia.Layout.VerticalAlignment.Center,
                Margin = new Thickness(4, 4)
            };
            var playBtn = new Button { Content = "▶", Classes = { "playerControl" }, MinWidth = 40 };
            ToolTip.SetTip(playBtn, "立即播放");
            playBtn.Click += async (_, _) =>
            {
                try
                {
                    _sourceKind = 0; // 曲库源
                    await PlayFromPathAsync(entry.Path, -1, autoRegister: false);
                }
                catch (Exception ex) { SetStatus("播放失败：" + ex.Message); }
            };
            var addQueueBtn = new Button { Content = "＋", Classes = { "playerControl" }, MinWidth = 40 };
            ToolTip.SetTip(addQueueBtn, "加入当前播放队列");
            addQueueBtn.Click += (_, _) =>
            {
                AddPathToPlaylist(entry.Path);
                SetStatus("已加入播放队列");
            };
            bool fav = IsFavorited(entry.Path);
            var favBtn = new Button
            {
                Content = fav ? "♥" : "♡",
                Classes = { "playerControl" },
                MinWidth = 40,
                Foreground = new SolidColorBrush(Color.Parse(fav ? "#FFFF5A76" : "#FFB03A4E"))
            };
            ToolTip.SetTip(favBtn, fav ? "取消收藏" : "收藏");
            favBtn.Click += (_, _) =>
            {
                ToggleFavoriteByPath(entry.Path, entry.Title, entry.Artist, entry.Album);
                bool nowFav = IsFavorited(entry.Path);
                favBtn.Content = nowFav ? "♥" : "♡";
                favBtn.Foreground = new SolidColorBrush(Color.Parse(nowFav ? "#FFFF5A76" : "#FFB03A4E"));
                ToolTip.SetTip(favBtn, nowFav ? "取消收藏" : "收藏");
                RefreshFavoriteHeart();
            };
            Grid.SetColumn(nameBlock, 0);
            Grid.SetColumn(playBtn, 1);
            Grid.SetColumn(addQueueBtn, 2);
            Grid.SetColumn(favBtn, 3);
            row.Children.Add(nameBlock);
            row.Children.Add(playBtn);
            row.Children.Add(addQueueBtn);
            row.Children.Add(favBtn);
            LibraryList.Items.Add(row);
        }
    }

    /// <summary>把一个本地文件路径加入当前播放队列末尾（仅记录，不搬文件）。</summary>
    private async void AddPathToPlaylist(string path)
    {
        try
        {
            var top = TopLevel.GetTopLevel(this);
            if (top == null) return;
            var file = await top.StorageProvider.TryGetFileFromPathAsync(new Uri(path));
            if (file == null)
            {
                SetStatus("无法定位该文件，未加入队列");
                return;
            }

            // 酷狗式“加到下一首”：不去重，点一次加一次；新插入的排到队首（紧跟当前曲之后），
            // 已排队的往后顺延。即第二次添加会排在上次添加的前面，上次的被挤到后面播。
            // 一次性队列：播一次弹出一首，吃完后回到当前源（曲库/收藏），从叠加前在播曲后面续播。
            bool wasEmpty = _upNext.Count == 0;
            _upNext.Insert(0, file);

            // 首次叠加（队列由空变非空）：记录叠加前在播曲在当前源的位置，
            // 吃完后从它后面继续顺序播；后续再叠加不覆盖此锚点。
            if (wasEmpty)
            {
                _lastQueuedLibraryIndex = -1;
                string? cur = CurrentTrackPath;
                var src = CurrentSourceList();
                if (!string.IsNullOrWhiteSpace(cur))
                {
                    for (int i = 0; i < src.Count; i++)
                    {
                        if (string.Equals(src[i].Path, cur, StringComparison.OrdinalIgnoreCase))
                        {
                            _lastQueuedLibraryIndex = i;
                            break;
                        }
                    }
                }
            }

            RefreshUpNextList();
            SetStatus($"已加入待播队列（共 {_upNext.Count} 首）");
        }
        catch (Exception ex)
        {
            SetStatus("加入队列失败：" + ex.Message);
        }
    }

    private void PushLyricsToPanels()
    {
        InlineLyric.SetLyrics(_lines);
        _overlay?.Lyric.SetLyrics(_lines);
    }

    private async void PickLyric_Click(object? sender, RoutedEventArgs e)
    {
        try
        {
            if (_track == null)
            {
                SetStatus("请先打开一首音频，再选歌词文件");
                return;
            }

            var top = TopLevel.GetTopLevel(this);
            if (top == null) return;

            var files = await top.StorageProvider.OpenFilePickerAsync(new FilePickerOpenOptions
            {
                Title = "选择歌词文件（.lrc / .txt）",
                AllowMultiple = false,
                FileTypeFilter = new[] { LyricType }
            });
            if (files.Count == 0) return;

            await using var stream = await files[0].OpenReadAsync();
            using var ms = new MemoryStream();
            await stream.CopyToAsync(ms);
            string text = TextFileDecoder.Decode(ms.ToArray());

            ConfigureSpectrum();
            var lines = await _experimental.ResolveFromTextAsync(text, _track);
            if (lines.Count == 0)
            {
                SetStatus("没能解析出歌词。纯文本歌词（无时间轴）请先在“⋯ 扩展”里开启小型 AI 歌词识别。");
                return;
            }

            _lines = lines;
            PushLyricsToPanels();
            RenderFrame(0.016);
            SetStatus("已载入歌词");
        }
        catch (Exception ex)
        {
            SetStatus("读取歌词失败：" + ex.Message);
        }
    }

    private async Task ReloadLyricsAsync()
    {
        if (_track == null) return;
        ConfigureSpectrum();
        _lines = await _experimental.ResolveLyricsAsync(_track, true);
        PushLyricsToPanels();
        RenderFrame(0.016);
    }

    // ------------------------------------------------------------------ 悬浮歌词窗（仅电脑）

    private void ToggleOverlay_Click(object? sender, RoutedEventArgs e)
    {
        if (_overlay == null)
        {
            _overlay = new LyricOverlayWindow();
            _overlay.Lyric.ModuleId = "view.lyric_overlay";
            _overlay.Lyric.SeekRequested += SeekToPosition;
            _overlay.Lyric.WordStyleUnsupported += OnWordStyleUnsupported;
            _overlay.TransparencySetupFailed += () =>
                SetStatus("Windows 未能清除桌面歌词窗口的系统背板，请检查系统透明效果设置。");
            _overlay.InputSetupFailed += () =>
                SetStatus("无法切换桌面歌词锁定状态，请检查 Windows 窗口输入设置。");
            _overlay.LockHotKeySetupFailed += () =>
                SetStatus("全局快捷键 Ctrl+Alt+L 不可用，仍可使用悬浮窗上的锁形按钮。");
            _overlay.SettingsRequested += OpenOverlayLyricSettings;
            _lifecycle.Register(_overlay.Lyric);
            _overlay.Closed += (_, _) =>
            {
                _overlay = null;
                ApplyThemeAndBackdrop();
                RefreshTimer();
            };
        }

        if (_overlay.IsVisible)
        {
            _overlay.Hide();
        }
        else
        {
            _overlay.ApplyStyle(
                _activeLyricColor,
                _settings.LyricFontSize,
                _settings.LyricFontFamily,
                _settings.LyricBounceEnabled,
                _settings.LyricBounceIntensity);
            _overlay.Lyric.SetLyrics(_lines);
            _overlay.Show();
        }

        ApplyThemeAndBackdrop();
        RefreshTimer();
        if (_overlay?.IsVisible == true && _player?.IsPlaying == true)
            _lifecycle.WakeUp(_overlay.Lyric.ModuleId);
        RenderFrame(0.016);
    }

    private void OpenOverlayLyricSettings()
    {
        OpenLyricSettings();
        if (TopLevel.GetTopLevel(this) is Window window)
            window.Activate();
    }

    public void OpenSettingsFromTray() => OpenLyricSettings();

    public void UnlockOverlayFromTray()
    {
        if (_overlay?.IsLocked != true)
            return;

        if (!_overlay.SetLocked(false))
            SetStatus("无法从托盘解锁桌面歌词，请检查 Windows 窗口输入设置。");
    }

    // ------------------------------------------------------------------ 外观

    private void LoadSettingsToUi()
    {
        _loadingUi = true;
        if (!SelectComboByTag(BackdropCombo, _settings.Backdrop.ToString()))
            SelectComboByTag(BackdropCombo, nameof(BackdropMode.MicaLike));
        LoadModuleSettingsToUi();
        LoadBackgroundImage();
        _loadingUi = false;
    }

    private void LoadModuleSettingsToUi()
    {
        ShowAlbumCoverCheck.IsChecked = _settings.ShowAlbumCover;
        ShowTrackInfoCheck.IsChecked = _settings.ShowTrackInfo;
        ShowProgressTimelineCheck.IsChecked = _settings.ShowProgressTimeline;
        ShowPlaybackButtonsCheck.IsChecked = _settings.ShowPlaybackButtons;
        ShowInlineLyricsCheck.IsChecked = _settings.ShowInlineLyrics;
        ShowBottomActionBarCheck.IsChecked = _settings.ShowBottomActionBar;
        AutoHideDecorationsCheck.IsChecked =
            _settings.AutoHideDecorationsInTransparent;
        ShowInAppSpectrumCheck.IsChecked = _settings.ShowInAppSpectrum;
        ShowInAppSpectrumCheck.IsEnabled = OperatingSystem.IsWindows();
        SelectComboByTag(SpectrumInputCombo, _settings.SpectrumInputSource.ToString());
        SpectrumInputCombo.IsEnabled = OperatingSystem.IsWindows();
        SelectComboByTag(SpectrumPlacementCombo, _settings.SpectrumPlacement.ToString());
        SelectComboByTag(SpectrumDirectionCombo, _settings.SpectrumDirection.ToString());
        SelectComboByTag(SpectrumColorModeCombo, _settings.SpectrumColorMode.ToString());
        SpectrumColorInput.Text = _settings.SpectrumColor;
        SpectrumBarCountSlider.Value = Math.Clamp(_settings.SpectrumBarCount, 32, 256);
        SpectrumBarWidthSlider.Value = Math.Clamp(_settings.SpectrumBarWidth, 1, 12);
        SpectrumBarLengthSlider.Value = Math.Clamp(_settings.SpectrumBarLength, 20, 300);
        SpectrumSpacingSlider.Value = Math.Clamp(_settings.SpectrumSpacing, 0, 12);
        SpectrumXOffsetInput.Value = _settings.SpectrumXOffset;
        SpectrumYOffsetInput.Value = _settings.SpectrumYOffset;
    }

    private static T ReadComboTag<T>(ComboBox combo, T fallback) where T : struct, Enum =>
        combo.SelectedItem is ComboBoxItem { Tag: string tag } &&
        Enum.TryParse(tag, out T parsed)
            ? parsed
            : fallback;

    // ===== 歌词获取顺序：上移/下移自由排序 =====

    private static List<LyricSourceKind> NormalizeSearchOrder(List<LyricSourceKind>? order)
    {
        var result = new List<LyricSourceKind>();
        if (order != null)
        {
            foreach (var k in order)
                if (Enum.IsDefined(typeof(LyricSourceKind), k) && !result.Contains(k))
                    result.Add(k);
        }
        foreach (var k in new[] { LyricSourceKind.Embedded, LyricSourceKind.Local, LyricSourceKind.Online })
            if (!result.Contains(k))
                result.Add(k);
        return result;
    }

    private StackPanel SearchRowFor(LyricSourceKind kind) => kind switch
    {
        LyricSourceKind.Local => SearchRowLocal,
        LyricSourceKind.Online => SearchRowOnline,
        _ => SearchRowEmbedded
    };

    private void RenderSearchOrderRows()
    {
        if (SearchOrderRows == null) return;
        SearchOrderRows.Children.Clear();
        for (var i = 0; i < _searchOrder.Count; i++)
        {
            var row = SearchRowFor(_searchOrder[i]);
            SearchOrderRows.Children.Add(row);
            if (row.Children.FirstOrDefault() is TextBlock label)
                label.Text = (i + 1) switch
                {
                    1 => "①",
                    2 => "②",
                    _ => "③"
                } + " " + SearchSourceName(_searchOrder[i]);
        }
    }

    private static string SearchSourceName(LyricSourceKind kind) => kind switch
    {
        LyricSourceKind.Local => "同目录同名 .lrc",
        LyricSourceKind.Online => "网络歌词（预留接口）",
        _ => "音频内嵌歌词"
    };

    private void SearchMoveUp_Click(object? sender, RoutedEventArgs e) =>
        MoveSearchSource(sender, up: true);

    private void SearchMoveDown_Click(object? sender, RoutedEventArgs e) =>
        MoveSearchSource(sender, up: false);

    private void MoveSearchSource(object? sender, bool up)
    {
        if (sender is not Button { Tag: string tag }) return;
        if (!Enum.TryParse<LyricSourceKind>(tag, out var kind)) return;
        var idx = _searchOrder.IndexOf(kind);
        if (idx < 0) return;
        var target = up ? idx - 1 : idx + 1;
        if (target < 0 || target >= _searchOrder.Count) return;
        (_searchOrder[idx], _searchOrder[target]) = (_searchOrder[target], _searchOrder[idx]);
        RenderSearchOrderRows();
    }

    private void RemoveBackdropOption(BackdropMode mode)
    {
        var option = BackdropCombo.Items
            .OfType<ComboBoxItem>()
            .FirstOrDefault(item => item.Tag as string == mode.ToString());
        if (option != null)
            BackdropCombo.Items.Remove(option);
    }

    private static bool SelectComboByTag(ComboBox combo, string tag)
    {
        foreach (var o in combo.Items)
        {
            if (o is ComboBoxItem item && item.Tag is string t && t == tag)
            {
                combo.SelectedItem = item;
                return true;
            }
        }

        return false;
    }

    private void BackdropCombo_SelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (_loadingUi) return;
        if (BackdropCombo.SelectedItem is ComboBoxItem item && item.Tag is string tag &&
            Enum.TryParse<BackdropMode>(tag, out var parsed))
        {
            _settings.Backdrop = parsed;

            // 全透明模式默认黑字（可随时手动改回白字）；离开全透明则回到白字
            var wantText = parsed == BackdropMode.Transparent ? LyricTextColorMode.Black : LyricTextColorMode.White;
            if (_settings.TextColor != wantText)
                _settings.TextColor = wantText;

            _settings.Save();
            ApplyThemeAndBackdrop(forceReapply: parsed == BackdropMode.Transparent);
        }
    }

    private async void PickBg_Click(object? sender, RoutedEventArgs e)
    {
        try
        {
            var top = TopLevel.GetTopLevel(this);
            if (top == null) return;

            var files = await top.StorageProvider.OpenFilePickerAsync(new FilePickerOpenOptions
            {
                Title = "选择背景图",
                AllowMultiple = false,
                FileTypeFilter = new[] { ImageType }
            });
            if (files.Count == 0) return;

            string ext = Path.GetExtension(files[0].Name);
            if (string.IsNullOrWhiteSpace(ext)) ext = ".png";
            string dest = Path.Combine(AppSettings.DataDirectory, "background" + ext.ToLowerInvariant());

            await using (var src = await files[0].OpenReadAsync())
            await using (var dst = File.Create(dest))
            {
                await src.CopyToAsync(dst);
            }

            _settings.BackgroundImagePath = dest;
            _settings.Backdrop = BackdropMode.CustomImage;
            _settings.Save();

            LoadBackgroundImage();
            _loadingUi = true;
            SelectComboByTag(BackdropCombo, nameof(BackdropMode.CustomImage));
            _loadingUi = false;
            ApplyThemeAndBackdrop();
        }
        catch (Exception ex)
        {
            SetStatus("设置背景失败：" + ex.Message);
        }
    }

    private void LoadBackgroundImage()
    {
        _backgroundBitmap?.Dispose();
        _backgroundBitmap = null;

        string? p = _settings.BackgroundImagePath;
        if (!string.IsNullOrWhiteSpace(p) && File.Exists(p))
        {
            try
            {
                _backgroundBitmap = new Bitmap(p);
            }
            catch (Exception ex)
            {
                SetStatus("背景图读取失败：" + ex.Message);
            }
        }
    }

    private void ApplyThemeAndBackdrop(bool forceReapply = false)
    {
        bool android = OperatingSystem.IsAndroid();
        var mode = _settings.Backdrop;

        switch (mode)
        {
            case BackdropMode.CustomImage:
                RootGrid.Background = _backgroundBitmap == null
                    ? new SolidColorBrush(Color.Parse("#FF15161A"))
                    : new ImageBrush
                    {
                        Source = _backgroundBitmap,
                        Stretch = Stretch.UniformToFill
                    };
                BgOverlay.IsVisible = true;
                break;

            case BackdropMode.Transparent:
                RootGrid.Background = Brushes.Transparent;
                BgOverlay.IsVisible = false;
                break;

            case BackdropMode.AlbumColor:
                RootGrid.Background = new SolidColorBrush(_activeAlbumColor);
                BgOverlay.IsVisible = false;
                break;

            case BackdropMode.MicaLike:
            case BackdropMode.AcrylicBlur:
                // Windows 上保持内容层透明，让系统材质透出；其他平台使用不透明深色兜底。
                RootGrid.Background = android
                    ? new SolidColorBrush(Color.Parse("#FF1C1E24"))
                    : Brushes.Transparent;
                BgOverlay.IsVisible = false;
                break;

            default:
                RootGrid.Background = new SolidColorBrush(Color.Parse("#FF1C1E24"));
                BgOverlay.IsVisible = false;
                break;
        }

        if (OperatingSystem.IsWindows() && TopLevel.GetTopLevel(this) is { } top)
            ApplyWindowBackdrop(top, forceReapply);

        var fg = mode switch
        {
            BackdropMode.Transparent => Brushes.Black,
            BackdropMode.AlbumColor => GetContrastingForeground(_activeAlbumColor),
            _ => _settings.TextColor == LyricTextColorMode.Black ? Brushes.Black : Brushes.White
        };
        TitleText.Foreground = fg;
        ArtistText.Foreground = fg;
        TimeCurText.Foreground = fg;
        TimeTotalText.Foreground = fg;
        StatusText.Foreground = fg;
        ApplyModuleVisibility();
        RefreshTimer();
    }

    /// <summary>
    /// 踢一脚第一步：真把系统背板设成 Mica 并把 hint 切到 Mica，让 DWM 重新认下材质。
    /// 紧接着由定时器第二步清除背板、切回 Transparent。
    /// </summary>
    private void ApplyTransparentKickToMica()
    {
        if (_transparencyTopLevel is not Window window)
            return;

        RootGrid.Background = Brushes.Transparent;
        BgOverlay.IsVisible = false;
        window.Background = Brushes.Transparent;
        window.TransparencyBackgroundFallback = Brushes.Transparent;
        window.TransparencyLevelHint = GetTransparencyLevelHints(BackdropMode.MicaLike);

        if (window.TryGetPlatformHandle() is { } handle)
            App.WindowBackdropController?.TrySetSystemBackdropMica(handle.Handle);

        LogTransparencyState("kick to mica");
    }

    private void ApplyWindowBackdrop(TopLevel top, bool forceReapply = false)
    {
        var mode = _settings.Backdrop;
        bool usesSystemMaterial = mode is BackdropMode.MicaLike or BackdropMode.AcrylicBlur;
        bool usesTransparentFallback = usesSystemMaterial || mode == BackdropMode.Transparent;

        top.TransparencyBackgroundFallback = usesTransparentFallback
            ? Brushes.Transparent
            : RootGrid.Background ?? Brushes.Transparent;
        var targetHints = GetTransparencyLevelHints(mode);

        if (top is Window mainWindow)
            mainWindow.Background = usesTransparentFallback
                ? Brushes.Transparent
                : RootGrid.Background ?? Brushes.Transparent;

        // 全透明强制重刷（第二步）：清掉系统背板，hint 交给下面统一设回 Transparent。
        if (mode == BackdropMode.Transparent && forceReapply &&
            top is Window transparentWindow &&
            transparentWindow.TryGetPlatformHandle() is { } transparentHandle &&
            App.WindowBackdropController?.TryClearSystemBackdrop(transparentHandle.Handle) != true)
            SetStatus("Windows 未能清除主窗口系统背板，透明效果可能显示异常。");

        top.TransparencyLevelHint = targetHints;

        if (!usesSystemMaterial &&
            top is Window window &&
            window.TryGetPlatformHandle() is { } handle &&
            App.WindowBackdropController?.TryClearSystemBackdrop(handle.Handle) != true)
        {
            SetStatus("Windows 未能清除主窗口系统背板，透明或自定义背景可能显示异常。");
        }

        UpdateTransparencyStatus(top);
    }

    private static WindowTransparencyLevel[] GetTransparencyLevelHints(BackdropMode mode)
    {
        return mode switch
        {
            BackdropMode.Transparent => new[] { WindowTransparencyLevel.Transparent },
            BackdropMode.AcrylicBlur => new[]
            {
                WindowTransparencyLevel.AcrylicBlur,
                WindowTransparencyLevel.Blur
            },
            BackdropMode.MicaLike when OperatingSystem.IsWindowsVersionAtLeast(10, 0, 22000) => new[]
            {
                WindowTransparencyLevel.Mica,
                WindowTransparencyLevel.AcrylicBlur,
                WindowTransparencyLevel.Blur
            },
            BackdropMode.MicaLike => new[]
            {
                WindowTransparencyLevel.AcrylicBlur,
                WindowTransparencyLevel.Blur
            },
            _ => new[] { WindowTransparencyLevel.None }
        };
    }

    private void UpdateTransparencyStatus(TopLevel top)
    {
        if (top is Window window && !window.IsVisible)
            return;

        WindowTransparencyLevel actual = top.ActualTransparencyLevel;
        string? warning = _settings.Backdrop switch
        {
            BackdropMode.MicaLike when actual == WindowTransparencyLevel.Mica => null,
            BackdropMode.MicaLike when actual == WindowTransparencyLevel.AcrylicBlur
                || actual == WindowTransparencyLevel.Blur =>
                $"Mica 不可用，当前系统材质已回退为 {actual}。",
            BackdropMode.MicaLike =>
                "当前系统未提供 Mica/Acrylic/Blur 材质；内容背景保持透明。",
            BackdropMode.AcrylicBlur when actual == WindowTransparencyLevel.AcrylicBlur => null,
            BackdropMode.AcrylicBlur when actual == WindowTransparencyLevel.Blur =>
                "Acrylic 不可用，当前系统材质已回退为 Blur。",
            BackdropMode.AcrylicBlur =>
                "当前系统未提供 Acrylic/Blur 材质；内容背景保持透明。",
            BackdropMode.Transparent when actual == WindowTransparencyLevel.Transparent => null,
            BackdropMode.Transparent =>
                "当前系统未能提供全透明效果；未使用不透明背景覆盖。",
            _ => null
        };

        if (warning == _transparencyWarning)
            return;

        if (_transparencyWarning != null && StatusText.Text == _transparencyWarning)
            SetStatus(string.Empty);
        _transparencyWarning = warning;
        if (warning != null)
            SetStatus(warning);
    }

    private static IBrush GetContrastingForeground(Color background)
    {
        double luminance =
            (background.R * 0.299 + background.G * 0.587 + background.B * 0.114) / 255;
        return luminance > 0.52 ? Brushes.Black : Brushes.White;
    }

    // ------------------------------------------------------------------ 实验性扩展 / 赞赏

    private void OpenExperimentalPanel()
    {
        OnlineLyricsCheck.IsChecked = _settings.EnableOnlineLyrics;
        ExternalAudioCheck.IsChecked = _settings.EnableExternalAudioSource;
        SmartLyricAiCheck.IsChecked = _settings.EnableSmartLyricAi;
        AudioSpectrumCheck.IsChecked = _settings.EnableAudioSpectrum;
        AudioSpectrumCheck.IsEnabled = OperatingSystem.IsWindows();
        AudioEqualizerEnabledCheck.IsChecked = _settings.EnableAudioEqualizer;
        AudioDiagnosticsBtn.IsEnabled =
            OperatingSystem.IsWindows() &&
            _player is IAudioDiagnosticsAnalyzer &&
            _track?.SourcePathOrUri is { } path &&
            File.Exists(path);
        _loadingUi = true;
        if (!SelectComboByTag(AudioEqualizerPresetCombo, _settings.AudioEqualizerPreset))
            SelectComboByTag(AudioEqualizerPresetCombo, "Custom");
        double[] gains = AudioEqualizerPresets.NormalizeGains(_settings.AudioEqualizerBandGainsDb);
        for (int i = 0; i < _equalizerSliders.Length; i++)
            _equalizerSliders[i].Value = gains[i];
        UpdateEqualizerGainText(gains);
        _loadingUi = false;
        ExtraBounceCheck.IsChecked = _settings.EnableExtraBouncePhysics;
        SponsorVisibleCheck.IsChecked = _settings.SponsorVisible;
        ExperimentalPanel.IsVisible = true;
    }

    private async void ExpSave_Click(object? sender, RoutedEventArgs e)
    {
        _settings.EnableOnlineLyrics = OnlineLyricsCheck.IsChecked == true;
        _settings.EnableExternalAudioSource = ExternalAudioCheck.IsChecked == true;
        _settings.EnableSmartLyricAi = SmartLyricAiCheck.IsChecked == true;
        _settings.EnableAudioSpectrum = OperatingSystem.IsWindows() &&
                                        AudioSpectrumCheck.IsChecked == true;
        _settings.EnableAudioEqualizer = AudioEqualizerEnabledCheck.IsChecked == true;
        _settings.AudioEqualizerPreset =
            (AudioEqualizerPresetCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "Custom";
        _settings.AudioEqualizerBandGainsDb =
            AudioEqualizerPresets.NormalizeGains(GetEqualizerGainsFromUi());
        _settings.EnableExtraBouncePhysics = ExtraBounceCheck.IsChecked == true;
        _settings.SponsorVisible = SponsorVisibleCheck.IsChecked == true;
        _settings.Save();

        ApplyAudioEqualizerToPlayer();
        _experimental.ApplySettings(_settings);
        ConfigureSpectrum();
        SponsorBtn.IsVisible = _controlsVisible && _settings.SponsorVisible;
        ExperimentalPanel.IsVisible = false;

        try { await ReloadLyricsAsync(); }
        catch (Exception ex) { SetStatus("重新载入歌词失败：" + ex.Message); }
    }

    private void AudioEqualizerPreset_SelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (_loadingUi) return;

        string? presetId = (AudioEqualizerPresetCombo.SelectedItem as ComboBoxItem)?.Tag as string;
        if (presetId != null &&
            AudioEqualizerPresets.TryGet(presetId, out var preset) &&
            preset.Id != "Custom")
        {
            _loadingUi = true;
            for (int i = 0; i < _equalizerSliders.Length; i++)
                _equalizerSliders[i].Value = preset.GainsDb[i];
            _loadingUi = false;
        }

        UpdateEqualizerGainText(GetEqualizerGainsFromUi());
        ApplyAudioEqualizerFromUi();
    }

    private void EqualizerSlider_PropertyChanged(object? sender, AvaloniaPropertyChangedEventArgs e)
    {
        if (e.Property != RangeBase.ValueProperty) return;

        double[] gains = GetEqualizerGainsFromUi();
        UpdateEqualizerGainText(gains);
        if (_loadingUi) return;

        SelectComboByTag(AudioEqualizerPresetCombo, "Custom");
        ApplyAudioEqualizerFromUi();
    }

    private double[] GetEqualizerGainsFromUi() =>
        _equalizerSliders.Select(slider => slider.Value).ToArray();

    private void UpdateEqualizerGainText(IReadOnlyList<double> gains)
    {
        AudioEqualizerGainText.Text = string.Join(
            "   ",
            AudioEqualizerPresets.FrequenciesHz.Select((frequency, index) =>
                $"{frequency:0} Hz {gains[index]:+0;-0;0} dB"));
    }

    private void ApplyAudioEqualizerFromUi()
    {
        if (_player is not IAudioEqualizer equalizer) return;
        if (!equalizer.TrySetEqualizer(
                AudioEqualizerEnabledCheck.IsChecked == true,
                GetEqualizerGainsFromUi()))
            SetStatus("当前音频后端无法应用均衡器设置。");
    }

    private void ApplyAudioEqualizerToPlayer()
    {
        if (_player is not IAudioEqualizer equalizer) return;

        double[] gains = AudioEqualizerPresets.NormalizeGains(_settings.AudioEqualizerBandGainsDb);
        if (!equalizer.TrySetEqualizer(_settings.EnableAudioEqualizer, gains))
            SetStatus("当前音频后端不支持均衡器效果。");
    }

    private void CancelExperimentalChanges()
    {
        ExperimentalPanel.IsVisible = false;
        ApplyAudioEqualizerToPlayer();
    }

    private async void AnalyzeAudio_Click(object? sender, RoutedEventArgs e)
    {
        if (_audioDiagnosticsCts != null)
        {
            _audioDiagnosticsCts.Cancel();
            AudioDiagnosticsText.Text = "正在取消音频扫描…";
            return;
        }

        if (_player is not IAudioDiagnosticsAnalyzer analyzer ||
            _track?.SourcePathOrUri is not { } path ||
            !File.Exists(path))
        {
            AudioDiagnosticsText.Text = "请先载入可诊断的本地音频文件。";
            return;
        }

        var cts = new CancellationTokenSource();
        _audioDiagnosticsCts = cts;
        AudioDiagnosticsBtn.Content = "取消扫描";
        AudioDiagnosticsText.Text = "正在解码并扫描当前曲目…";

        try
        {
            AudioDiagnosticReport report = await analyzer.AnalyzeAsync(path, cts.Token);
            string clipping = report.ClippedSampleCount == 0
                ? "未发现明显削波"
                : $"检测到 {report.ClippedSampleCount:N0} 个接近满幅的样本";
            AudioDiagnosticsText.Text =
                $"{report.Format} · {report.SampleRateHz / 1000d:0.0} kHz · {report.ChannelCount} 声道 · " +
                $"估算文件平均码率 {report.EstimatedBitrateKbps:0} kbps\n" +
                $"峰值 {report.PeakDbfs:0.0} dBFS · RMS {report.RmsDbfs:0.0} dBFS · {clipping}\n" +
                $"扫描 {report.SamplesScanned:N0} 个样本 · 时长 {report.Duration:mm\\:ss}";
        }
        catch (OperationCanceledException)
        {
            AudioDiagnosticsText.Text = "音频扫描已取消。";
        }
        catch (Exception ex)
        {
            AudioDiagnosticsText.Text = "音频诊断失败：" + ex.Message;
        }
        finally
        {
            if (ReferenceEquals(_audioDiagnosticsCts, cts))
            {
                _audioDiagnosticsCts = null;
                AudioDiagnosticsBtn.Content = "扫描当前曲目音频";
                AudioDiagnosticsBtn.IsEnabled =
                    OperatingSystem.IsWindows() && _player is IAudioDiagnosticsAnalyzer;
            }
            cts.Dispose();
        }
    }

    private void ShowSponsorPanel()
    {
        SponsorTitleText.Text = _sponsor.SponsorTitle;
        (SponsorQrImage.Source as IDisposable)?.Dispose();
        SponsorQrImage.Source = null;

        try
        {
            string? custom = _sponsor.ResolveQrImagePath();
            if (custom != null)
            {
                SponsorQrImage.Source = new Bitmap(custom);
                SponsorHintText.Text = "感谢支持《梦之音乐》开源项目";
            }
            else
            {
                using var s = AssetLoader.Open(new Uri("avares://DreamMusic.UI/Assets/SponsorQrPlaceholder.png"));
                SponsorQrImage.Source = new Bitmap(s);
                SponsorHintText.Text = "把收款码图片命名为 sponsor_qr.png，放进应用数据目录即可替换这里";
            }
        }
        catch
        {
            SponsorHintText.Text = "收款码图片读取失败";
        }

        SponsorPanel.IsVisible = true;
    }

    // ------------------------------------------------------------------ 杂项

    private void SetStatus(string text) => StatusText.Text = text;

    /// <summary>用户选了逐字但当前歌词没有逐字时间戳：提示并弹回自动（整句渐入）。</summary>
    private void OnWordStyleUnsupported()
    {
        SetStatus("当前歌词没有逐字时间戳，不支持逐字点亮，已切回整句渐入。");
        _settings.LyricStyle = LyricStylePreference.Auto;
        _settings.Save();
        SelectComboByTag(LyricStyleCombo, LyricStylePreference.Auto.ToString());
        InlineLyric.SetStylePreference(LyricStylePreference.Auto);
        _overlay?.Lyric.SetStylePreference(LyricStylePreference.Auto);
    }

    private static async Task<string> CopyToAudioCacheAsync(IStorageFile file)
    {
        string dir = AudioCacheDir();
        Directory.CreateDirectory(dir);

        string name = file.Name;
        foreach (char c in Path.GetInvalidFileNameChars())
            name = name.Replace(c, '_');

        string dest = Path.Combine(dir, $"{Guid.NewGuid():N}_{name}");
        await using var src = await file.OpenReadAsync();
        await using var dst = File.Create(dest);
        await src.CopyToAsync(dst);
        return dest;
    }

    private static string AudioCacheDir() => Path.Combine(Path.GetTempPath(), "dreammusic_audio");

    private static bool IsAudioCachePath(string path)
    {
        string cacheDirectory = Path.GetFullPath(AudioCacheDir()) + Path.DirectorySeparatorChar;
        return Path.GetFullPath(path).StartsWith(cacheDirectory, StringComparison.OrdinalIgnoreCase);
    }

    private static void CleanAudioCache(string? keepPath = null)
    {
        try
        {
            string dir = AudioCacheDir();
            if (!Directory.Exists(dir)) return;
            string? keepFullPath = keepPath == null ? null : Path.GetFullPath(keepPath);
            foreach (var f in Directory.GetFiles(dir))
            {
                if (keepFullPath != null &&
                    string.Equals(Path.GetFullPath(f), keepFullPath, StringComparison.OrdinalIgnoreCase))
                    continue;

                try { File.Delete(f); } catch { /* 正在使用的文件删不掉就算了 */ }
            }
        }
        catch
        {
            // 清缓存失败不影响使用
        }
    }
}
