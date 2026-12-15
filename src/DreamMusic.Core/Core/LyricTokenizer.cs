using System.Text.RegularExpressions;

namespace DreamMusic.Core;

/// <summary>
/// 把一句歌词切成“逐字”单元：中日韩按单字，英文/数字按整词（连同后面的空格）。
/// 原来按 char 切会把英文单词拆成单个字母，逐字高亮很难看。
/// </summary>
public static class LyricTokenizer
{
    private static readonly Regex TokenRegex = new(@"[A-Za-z0-9'’]+\s*|\S\s*|\s+", RegexOptions.Compiled);

    public static IReadOnlyList<LyricSyllable> Interpolate(string text, TimeSpan start, TimeSpan end)
    {
        var tokens = new List<string>();
        foreach (Match m in TokenRegex.Matches(text))
            tokens.Add(m.Value);

        if (tokens.Count == 0) return Array.Empty<LyricSyllable>();

        double totalMs = Math.Max(120, (end - start).TotalMilliseconds);
        double stepMs = totalMs / tokens.Count;

        var list = new List<LyricSyllable>(tokens.Count);
        for (int i = 0; i < tokens.Count; i++)
        {
            var s = start + TimeSpan.FromMilliseconds(i * stepMs);
            var e = (i == tokens.Count - 1)
                ? start + TimeSpan.FromMilliseconds(totalMs)
                : start + TimeSpan.FromMilliseconds((i + 1) * stepMs);
            list.Add(new LyricSyllable(s, e, tokens[i]));
        }
        return list;
    }
}
