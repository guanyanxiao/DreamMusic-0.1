namespace DreamMusic.Core;

public enum BackdropMode
{
    CustomImage, // 自定义背景图
    MicaLike,    // 云母 / 半透明质感
    Transparent, // 全透明（仅 Windows）
    AcrylicBlur, // Acrylic 毛玻璃（仅 Windows）
    AlbumColor   // 专辑封面主题色
}

public enum LyricTextColorMode
{
    White,
    Black
}

public enum SpectrumInputSource
{
    SystemOutput,
    CurrentPlayer
}

public enum SpectrumPlacement
{
    Bottom,
    Top,
    Left,
    Right
}

public enum SpectrumDirection
{
    Forward,
    Reverse,
    Symmetric
}

public enum SpectrumColorMode
{
    Custom,
    AlbumColor,
    ThemeColor
}

public enum DistributionChannelMode
{
    LightShellAutoFetch, // 仅下载轻量安装壳，自动拉取并安装
    FullOfflineBundle    // 一次性全部下载安装（适配 GitHub 网页访问不畅或离线场景）
}

/// <summary>
/// 曲目信息。封面改为 byte[]（原来的 WPF ImageSource 无法跨平台）。
/// </summary>
public sealed record TrackInfo(
    string Title,
    string Artist,
    string Album,
    string? SourcePathOrUri,
    TimeSpan Duration,
    byte[]? CoverBytes = null,
    string? EmbeddedLyrics = null
);

public sealed record LyricSyllable(
    TimeSpan StartTime,
    TimeSpan EndTime,
    string Text
);

/// <summary>
/// 歌词时间戳档位：
/// None=无时间戳纯文本（含AI估算），只能整句渐入；
/// Line=只有句首时间戳，只能整句渐入；
/// Word=每个字都带时间戳，逐字点亮与整句渐入可自由切换。
/// </summary>
public enum LyricTimingKind
{
    None,
    Line,
    Word
}

/// <summary>用户偏好的歌词显示样式。Auto=按数据自动选。</summary>
public enum LyricStylePreference
{
    Auto,
    Word,
    Sentence
}

/// <summary>实际生效的渲染样式。</summary>
public enum LyricRenderStyle
{
    Word,
    Sentence
}

/// <summary>
/// 歌词来源：
/// Embedded=音频文件内嵌歌词；Local=同目录同名 .lrc；Online=联网接口（预留，当前返回空）。
/// </summary>
public enum LyricSourceKind
{
    Embedded,
    Local,
    Online
}

public sealed record LyricLine(
    TimeSpan StartTime,
    TimeSpan EndTime,
    string Text,
    IReadOnlyList<LyricSyllable>? Syllables = null,
    // 时间戳档位：Word=逐字真实时间；Line=仅句首时间；None=无时间戳/AI估算
    LyricTimingKind Timing = LyricTimingKind.None
);

public sealed record LyricVisualState(
    double OffsetY,
    double Scale,
    double Opacity,
    double GlowRadius
);

/// <summary>
/// 曲库 / 收藏列表里的一条歌曲记录。只保存信息，不复制、不搬迁源文件；
/// Path 为唯一身份证（同一台电脑路径不变），Title/Artist/Album 仅用于显示。
/// </summary>
public sealed record LibraryEntry(
    string Path,
    string Title,
    string Artist,
    string Album
);

public sealed record AudioEnergyProfile(
    IReadOnlyList<float> Levels,
    TimeSpan WindowLength
);

public sealed record AudioDiagnosticReport(
    string Format,
    int SampleRateHz,
    int ChannelCount,
    double EstimatedBitrateKbps,
    double PeakDbfs,
    double RmsDbfs,
    long ClippedSampleCount,
    long SamplesScanned,
    TimeSpan Duration
);

public interface IAudioSpectrumSource
{
    const int BandCount = 32;
    const int MaxBandCount = 256;

    void SetSpectrumEnabled(bool enabled);
    bool TryGetSpectrum(Span<float> bands);
}

public interface ISystemAudioSpectrumSource : IAudioSpectrumSource, IDisposable
{
    event Action<Exception>? CaptureFailed;
}

public interface IAudioEqualizer
{
    bool TrySetEqualizer(bool enabled, IReadOnlyList<double> bandGainsDb);
}

public interface IAudioDiagnosticsAnalyzer
{
    Task<AudioDiagnosticReport> AnalyzeAsync(
        string localFilePath,
        CancellationToken ct = default);
}

public interface IAudioEnergyAnalyzer
{
    Task<AudioEnergyProfile> AnalyzeEnergyAsync(
        string localFilePath,
        CancellationToken ct = default);
}

public interface IWindowBackdropController
{
    /// <summary>清除窗口的系统背板（Mica/Acrylic 等），让内容层直接透明。</summary>
    bool TryClearSystemBackdrop(nint nativeWindowHandle);

    /// <summary>把窗口系统背板强制设为 Mica。用于全透明模式最小化恢复时，先让 DWM 重新认下材质，再清掉，避免掉回磨砂。</summary>
    bool TrySetSystemBackdropMica(nint nativeWindowHandle);
}

public interface IWindowInputController
{
    bool TrySetHitTestCallback(
        nint nativeWindowHandle,
        Func<double, double, bool> isClientHitTest);
    bool TryRegisterHotKey(
        nint nativeWindowHandle,
        int id,
        uint modifiers,
        uint virtualKey,
        Action callback);
    bool TryRegisterLockToggleHotKey(nint nativeWindowHandle, Action callback);
    bool TrySetClickThrough(nint nativeWindowHandle, bool enabled);
    bool TrySetLocked(nint nativeWindowHandle, bool locked);
    void ReleaseWindow(nint nativeWindowHandle);
}

/// <summary>
/// 所有可唤醒/可休眠组件统一实现：不用即停，用时再启
/// </summary>
public interface ILifecycleAware
{
    string ModuleId { get; }
    bool IsActive { get; }
    void OnActivate();
    void OnDeactivate();
    void OnDispose();
}

/// <summary>
/// 音源接口：默认纯本地，可按需挂载外部/实验性音源
/// </summary>
public interface IAudioSourceProvider
{
    string ProviderName { get; }
    bool IsExperimental { get; }
    Task<TrackInfo?> ResolveAsync(string input, CancellationToken ct = default);
}

/// <summary>
/// 歌词源接口：本地优先，缺失且开启对应模块时按需加载
/// </summary>
public interface ILyricSource
{
    string SourceName { get; }
    bool IsExperimental { get; }
    Task<IReadOnlyList<LyricLine>> LoadLyricsAsync(TrackInfo track, CancellationToken ct = default);
}

/// <summary>
/// 动态歌词交互接口：后续发现更好交互时，直接新增实现类即可
/// </summary>
public interface ILyricInteractionEffect : ILifecycleAware
{
    string EffectName { get; }
    LyricVisualState ComputeState(
        LyricLine line,
        bool isCurrentLine,
        TimeSpan currentPosition,
        double beatEnergy,
        double deltaSeconds
    );
}

/// <summary>
/// 平台播放器接口：Windows 用 NAudio 实现，Android 用 MediaPlayer 实现。
/// 只接受本地文件路径（Android 上由界面层先把选中的文件复制到缓存目录）。
/// </summary>
public interface IAudioPlayer : IDisposable
{
    /// <summary>播放自然结束时触发（可能在非 UI 线程）</summary>
    event EventHandler? Ended;

    void Load(string localFilePath);
    void Play();
    void Pause();
    void Seek(TimeSpan position);

    TimeSpan Position { get; }
    TimeSpan Duration { get; }
    bool IsPlaying { get; }
}
