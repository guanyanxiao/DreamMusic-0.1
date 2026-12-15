using System.IO;
using DreamMusic.Core;

namespace DreamMusic.Modules;

/// <summary>
/// 小型 AI 歌词识别模块：仅在启用实验性 AI 识别且遇到纯文本歌词时唤醒使用
/// </summary>
public sealed class SmartLyricAiModule : ILyricSource, ILifecycleAware
{
    public string ModuleId => "ai.smart_lyric_recognizer";
    public string SourceName => "小型 AI 纯文本歌词识别与对齐";
    public bool IsExperimental => true;
    public bool IsActive { get; private set; }
    public IAudioEnergyAnalyzer? EnergyAnalyzer { get; set; }

    public void OnActivate() => IsActive = true;
    public void OnDeactivate() => IsActive = false;
    public void OnDispose() => IsActive = false;

    public async Task<IReadOnlyList<LyricLine>> LoadLyricsAsync(TrackInfo track, CancellationToken ct = default)
    {
        if (!IsActive || string.IsNullOrWhiteSpace(track.SourcePathOrUri))
            return Array.Empty<LyricLine>();

        string txtPath = Path.ChangeExtension(track.SourcePathOrUri, ".txt");
        if (!File.Exists(txtPath))
            return Array.Empty<LyricLine>();

        string rawText = await File.ReadAllTextAsync(txtPath, ct);
        return await RecognizeFromRawTextAsync(rawText, track, ct);
    }

    public IReadOnlyList<LyricLine> RecognizeFromRawText(string rawText, TimeSpan trackDuration)
    {
        if (!IsActive)
            return Array.Empty<LyricLine>();

        var cleanLines = SmartLyricAiHelper.ExtractCleanLines(rawText);
        return SmartLyricAiHelper.BuildEstimatedTimeline(cleanLines, trackDuration);
    }

    public async Task<IReadOnlyList<LyricLine>> RecognizeFromRawTextAsync(
        string rawText,
        TrackInfo track,
        CancellationToken ct = default)
    {
        if (!IsActive)
            return Array.Empty<LyricLine>();

        var cleanLines = SmartLyricAiHelper.ExtractCleanLines(rawText);
        if (cleanLines.Count == 0)
            return Array.Empty<LyricLine>();

        AudioEnergyProfile? profile = null;
        if (EnergyAnalyzer != null && !string.IsNullOrWhiteSpace(track.SourcePathOrUri))
        {
            profile = await EnergyAnalyzer.AnalyzeEnergyAsync(track.SourcePathOrUri, ct);
        }

        return SmartLyricAiHelper.BuildEstimatedTimeline(
            cleanLines,
            track.Duration,
            energyProfile: profile);
    }
}
