using DreamMusic.Modules;

namespace DreamMusic.Core;

/// <summary>
/// 管理默认隐藏的“开发者 / 实验性功能”：未启用时不调用网络、外部源或 AI 识别
/// </summary>
public sealed class ExperimentalRegistry
{
    public bool EnableOnlineLyrics { get; set; } = false;
    public bool EnableExternalAudioSource { get; set; } = false;
    public bool EnableExtraBouncePhysics { get; set; } = false;
    public bool EnableSmartLyricAi { get; set; } = false;
    public bool EnableAudioSpectrum { get; set; } = false;

    public List<ILyricSource> LyricSources { get; } = new();
    public List<IAudioSourceProvider> AudioSources { get; } = new();

    public void ApplySettings(AppSettings s)
    {
        EnableOnlineLyrics = s.EnableOnlineLyrics;
        EnableExternalAudioSource = s.EnableExternalAudioSource;
        EnableExtraBouncePhysics = s.EnableExtraBouncePhysics;
        EnableSmartLyricAi = s.EnableSmartLyricAi;
        EnableAudioSpectrum = s.EnableAudioSpectrum;
        SearchOrder = NormalizeOrder(s.LyricSearchOrder);
    }

    public List<LyricSourceKind> SearchOrder { get; private set; } =
        new() { LyricSourceKind.Embedded, LyricSourceKind.Local, LyricSourceKind.Online };

    /// <summary>
    /// 按用户配置的来源顺序依次尝试，某个来源取不到就跳到下一个；
    /// 全部缺失再走 AI 估算 / 占位提示。网络为预留接口，取不到自然跳过。
    /// </summary>
    public async Task<IReadOnlyList<LyricLine>> ResolveLyricsAsync(
        TrackInfo track,
        bool isLyricFeatureActive,
        CancellationToken ct = default)
    {
        if (!isLyricFeatureActive)
            return Array.Empty<LyricLine>();

        foreach (var kind in SearchOrder)
        {
            IReadOnlyList<LyricLine> lines = kind switch
            {
                LyricSourceKind.Embedded => await TryEmbeddedAsync(track, ct),
                LyricSourceKind.Local => await TryLocalAsync(track),
                LyricSourceKind.Online => await TryOnlineAsync(track, ct),
                _ => Array.Empty<LyricLine>()
            };
            if (lines.Count > 0)
                return lines;
        }

        if (EnableSmartLyricAi)
        {
            foreach (var aiMod in LyricSources.OfType<SmartLyricAiModule>())
            {
                aiMod.OnActivate();
                try
                {
                    var aiLines = await aiMod.LoadLyricsAsync(track, ct);
                    if (aiLines.Count > 0)
                        return aiLines;
                }
                finally
                {
                    aiMod.OnDeactivate(); // 用完立刻休眠（原版唤醒后没有休眠）
                }
            }
        }

        return Placeholder(track);
    }

    /// <summary>
    /// 规整用户保存的顺序：去重、补齐缺失来源；空列表或损坏时回退默认 内嵌 > 本地 > 网络。
    /// </summary>
    private static List<LyricSourceKind> NormalizeOrder(List<LyricSourceKind>? order)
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

    // 内嵌歌词：音频文件内嵌的文本，按 LRC 解析，纯文本走 AI 估算
    private async Task<IReadOnlyList<LyricLine>> TryEmbeddedAsync(TrackInfo track, CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(track.EmbeddedLyrics))
            return Array.Empty<LyricLine>();
        return await ResolveFromTextAsync(track.EmbeddedLyrics, track, ct);
    }

    // 本地歌词：同目录同名 .lrc
    private static Task<IReadOnlyList<LyricLine>> TryLocalAsync(TrackInfo track) =>
        LrcParser.TryLoadSiblingLrcAsync(track.SourcePathOrUri, track.Duration);

    // 联网歌词：预留接口，当前实验源返回空；开启开关后按顺序尝试，取不到自然跳下一个
    private async Task<IReadOnlyList<LyricLine>> TryOnlineAsync(TrackInfo track, CancellationToken ct)
    {
        if (!EnableOnlineLyrics)
            return Array.Empty<LyricLine>();

        foreach (var src in LyricSources.Where(s => s.IsExperimental && s is not SmartLyricAiModule))
        {
            var onlineLines = await src.LoadLyricsAsync(track, ct);
            if (onlineLines.Count > 0)
                return onlineLines;
        }
        return Array.Empty<LyricLine>();
    }

    /// <summary>
    /// 把一段歌词文本（内嵌歌词 / 用户手动选的 .lrc、.txt）解析成歌词行。
    /// 有时间标签直接解析；纯文本需要开启“小型 AI 歌词识别”。解析不出返回空列表。
    /// </summary>
    public IReadOnlyList<LyricLine> ResolveFromText(string text, TrackInfo track)
    {
        if (string.IsNullOrWhiteSpace(text))
            return Array.Empty<LyricLine>();

        if (LrcParser.LooksLikeLrc(text))
        {
            var lines = LrcParser.ParseLrcContent(text, track.Duration);
            if (lines.Count > 0)
                return lines;
        }

        if (EnableSmartLyricAi)
        {
            foreach (var aiMod in LyricSources.OfType<SmartLyricAiModule>())
            {
                aiMod.OnActivate();
                try
                {
                    var aiLines = aiMod.RecognizeFromRawText(text, track.Duration);
                    if (aiLines.Count > 0)
                        return aiLines;
                }
                finally
                {
                    aiMod.OnDeactivate();
                }
            }
        }

        return Array.Empty<LyricLine>();
    }

    public async Task<IReadOnlyList<LyricLine>> ResolveFromTextAsync(
        string text,
        TrackInfo track,
        CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(text))
            return Array.Empty<LyricLine>();

        if (LrcParser.LooksLikeLrc(text))
        {
            var lines = LrcParser.ParseLrcContent(text, track.Duration);
            if (lines.Count > 0)
                return lines;
        }

        if (EnableSmartLyricAi)
        {
            foreach (var aiMod in LyricSources.OfType<SmartLyricAiModule>())
            {
                aiMod.OnActivate();
                try
                {
                    var aiLines = await aiMod.RecognizeFromRawTextAsync(text, track, ct);
                    if (aiLines.Count > 0)
                        return aiLines;
                }
                finally
                {
                    aiMod.OnDeactivate();
                }
            }
        }

        return Array.Empty<LyricLine>();
    }

    private static IReadOnlyList<LyricLine> Placeholder(TrackInfo track) => new[]
    {
        new LyricLine(TimeSpan.Zero, track.Duration > TimeSpan.Zero ? track.Duration : TimeSpan.FromMinutes(5),
            $"{track.Title} - {track.Artist}（暂无歌词）")
    };
}
