using System.Text.RegularExpressions;

namespace DreamMusic.Core;

public static class SmartLyricAiHelper
{
    private static readonly Regex NoiseHeaderRegex = new(
        @"^(作词|作曲|编曲|混音|母带|制作人|演唱|歌手|专辑|歌词|词|曲)\s*[:：].*$",
        RegexOptions.Compiled | RegexOptions.IgnoreCase);

    private static readonly Regex BracketTagRegex = new(
        @"^\[[^\]]+\]$",
        RegexOptions.Compiled);

    /// <summary>
    /// 清洗纯文本歌词并切分为单句，去除作词/作曲等杂项与空行
    /// </summary>
    public static IReadOnlyList<string> ExtractCleanLines(string rawText)
    {
        if (string.IsNullOrWhiteSpace(rawText))
            return Array.Empty<string>();

        var lines = new List<string>();
        var normalized = rawText.Replace("\r\n", "\n").Replace('\r', '\n');

        foreach (var rawLine in normalized.Split('\n'))
        {
            string s = rawLine.Trim();
            if (string.IsNullOrWhiteSpace(s)) continue;
            if (BracketTagRegex.IsMatch(s)) continue;
            if (NoiseHeaderRegex.IsMatch(s)) continue;

            if (s.Length > 28)
            {
                var parts = Regex.Split(s, @"(?<=[，。！？；,.!?])\s*")
                    .Select(p => p.Trim())
                    .Where(p => p.Length > 0);
                lines.AddRange(parts);
            }
            else
            {
                lines.Add(s);
            }
        }

        return lines;
    }

    /// <summary>
    /// 按句长与停顿权重生成估算时间轴及逐字切片，让纯文本歌词也能联动跳动
    /// </summary>
    public static IReadOnlyList<LyricLine> BuildEstimatedTimeline(
        IReadOnlyList<string> cleanLines,
        TimeSpan totalDuration,
        TimeSpan startOffset = default,
        AudioEnergyProfile? energyProfile = null)
    {
        if (cleanLines.Count == 0)
            return Array.Empty<LyricLine>();

        TimeSpan effectiveDuration = totalDuration > TimeSpan.FromSeconds(10)
            ? totalDuration
            : TimeSpan.FromSeconds(Math.Max(30, cleanLines.Count * 4));

        TimeSpan baseStart = startOffset > TimeSpan.Zero ? startOffset : TimeSpan.FromSeconds(1);
        double usableSeconds = Math.Max(5.0, (effectiveDuration - baseStart).TotalSeconds);

        double[] weights = new double[cleanLines.Count];
        double totalWeight = 0;

        for (int i = 0; i < cleanLines.Count; i++)
        {
            int charCount = Math.Max(1, cleanLines[i].Length);
            bool endsWithPause = cleanLines[i].EndsWith("。") || cleanLines[i].EndsWith("！") ||
                                 cleanLines[i].EndsWith("？") || cleanLines[i].EndsWith("…");
            double w = charCount + (endsWithPause ? 1.8 : 0.6);
            weights[i] = w;
            totalWeight += w;
        }

        double[] boundaries = new double[cleanLines.Count + 1];
        boundaries[0] = baseStart.TotalSeconds;

        for (int i = 0; i < cleanLines.Count; i++)
        {
            double segSec = Math.Max(0.8, (weights[i] / totalWeight) * usableSeconds);
            boundaries[i + 1] = boundaries[i] + segSec;
        }

        if (energyProfile is { Levels.Count: > 0 } profile &&
            profile.WindowLength > TimeSpan.Zero)
        {
            for (int i = 1; i < cleanLines.Count; i++)
            {
                double minimum = boundaries[i - 1] + 0.8;
                double maximum = boundaries[^1] - ((cleanLines.Count - i) * 0.8);
                if (minimum <= maximum)
                    boundaries[i] = SnapToQuietBoundary(
                        boundaries[i],
                        minimum,
                        maximum,
                        profile);
            }
        }

        var result = new List<LyricLine>(cleanLines.Count);
        for (int i = 0; i < cleanLines.Count; i++)
        {
            var start = TimeSpan.FromSeconds(boundaries[i]);
            var end = TimeSpan.FromSeconds(boundaries[i + 1]);
            var syllables = LyricTokenizer.Interpolate(cleanLines[i], start, end);
            result.Add(new LyricLine(start, end, cleanLines[i], syllables, LyricTimingKind.None));
        }

        return result;
    }

    private static double SnapToQuietBoundary(
        double targetSeconds,
        double minimumSeconds,
        double maximumSeconds,
        AudioEnergyProfile profile)
    {
        double interval = profile.WindowLength.TotalSeconds;
        int center = (int)Math.Round(targetSeconds / interval);
        int radius = (int)Math.Ceiling(1.2 / interval);
        int first = Math.Max(0, center - radius);
        int last = Math.Min(profile.Levels.Count - 1, center + radius);
        double bestTime = targetSeconds;
        double bestScore = double.PositiveInfinity;

        for (int i = first; i <= last; i++)
        {
            double time = i * interval;
            if (time < minimumSeconds || time > maximumSeconds) continue;

            float level = profile.Levels[i];
            if (!float.IsFinite(level)) continue;

            double score = Math.Clamp(level, 0, 1) +
                           (Math.Abs(time - targetSeconds) * 0.18);
            if (score < bestScore)
            {
                bestScore = score;
                bestTime = time;
            }
        }

        return bestTime;
    }
}
