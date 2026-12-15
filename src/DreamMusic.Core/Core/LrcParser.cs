using System.IO;
using System.Text.RegularExpressions;

namespace DreamMusic.Core;

public static class LrcParser
{
    // 行时间标签 [mm:ss.xx]
    private static readonly Regex LineTimeTag = new(@"\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?\]", RegexOptions.Compiled);
    // 增强型 LRC 的逐字时间标签 <mm:ss.xx>
    private static readonly Regex WordTimeTag = new(@"<(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?>", RegexOptions.Compiled);

    public static bool LooksLikeLrc(string text) => LineTimeTag.IsMatch(text);

    public static IReadOnlyList<LyricLine> ParseLrcContent(string lrcText, TimeSpan totalDuration)
    {
        var rawItems = new List<(TimeSpan Time, string Body)>();

        var normalized = lrcText.Replace("\r\n", "\n").Replace('\r', '\n');
        foreach (var rawLine in normalized.Split('\n'))
        {
            var line = rawLine.Trim();
            if (line.Length == 0) continue;

            var matches = LineTimeTag.Matches(line);
            if (matches.Count == 0) continue;

            string body = LineTimeTag.Replace(line, string.Empty).Trim();
            if (WordTimeTag.Replace(body, string.Empty).Trim().Length == 0) continue;

            foreach (Match m in matches)
                rawItems.Add((ToTime(m), body));
        }

        var ordered = rawItems.OrderBy(x => x.Time).ToList();
        var result = new List<LyricLine>(ordered.Count);

        for (int i = 0; i < ordered.Count; i++)
        {
            var start = ordered[i].Time;
            var end = (i + 1 < ordered.Count)
                ? ordered[i + 1].Time
                : (totalDuration > start ? totalDuration : start + TimeSpan.FromSeconds(5));

            string body = ordered[i].Body;
            string plain = WordTimeTag.Replace(body, string.Empty).Trim();

            bool hasWordTag = WordTimeTag.IsMatch(body);
            IReadOnlyList<LyricSyllable> syllables = hasWordTag
                ? ParseWordLevel(body, end)
                : LyricTokenizer.Interpolate(plain, start, end);

            var timing = LyricTimingKind.Line;
            if (syllables.Count == 0)
            {
                syllables = LyricTokenizer.Interpolate(plain, start, end);
                timing = LyricTimingKind.Line;
            }
            else if (hasWordTag)
            {
                timing = LyricTimingKind.Word;
            }

            result.Add(new LyricLine(start, end, plain, syllables, timing));
        }

        return result;
    }

    private static IReadOnlyList<LyricSyllable> ParseWordLevel(string body, TimeSpan lineEnd)
    {
        var tags = WordTimeTag.Matches(body);
        var list = new List<LyricSyllable>(tags.Count);
        string lead = body[..tags[0].Index];

        for (int i = 0; i < tags.Count; i++)
        {
            var t = ToTime(tags[i]);
            int textStart = tags[i].Index + tags[i].Length;
            int textEnd = (i + 1 < tags.Count) ? tags[i + 1].Index : body.Length;
            string text = body[textStart..textEnd];
            if (i == 0 && lead.Length > 0) text = lead + text;

            var endT = (i + 1 < tags.Count) ? ToTime(tags[i + 1]) : lineEnd;
            if (endT < t) endT = t;

            if (text.Length == 0) continue; // 纯“结束标记”标签
            list.Add(new LyricSyllable(t, endT, text));
        }
        return list;
    }

    private static TimeSpan ToTime(Match m)
    {
        int min = int.Parse(m.Groups[1].Value);
        int sec = int.Parse(m.Groups[2].Value);
        int ms = 0;
        if (m.Groups[3].Success)
        {
            string frac = m.Groups[3].Value.PadRight(3, '0');
            ms = int.Parse(frac[..3]);
        }
        return new TimeSpan(0, 0, min, sec, ms);
    }

    public static async Task<IReadOnlyList<LyricLine>> TryLoadSiblingLrcAsync(string? audioFilePath, TimeSpan duration)
    {
        if (string.IsNullOrWhiteSpace(audioFilePath) || !File.Exists(audioFilePath))
            return Array.Empty<LyricLine>();

        string lrcPath = Path.ChangeExtension(audioFilePath, ".lrc");
        if (!File.Exists(lrcPath))
            return Array.Empty<LyricLine>();

        byte[] bytes = await File.ReadAllBytesAsync(lrcPath);
        return ParseLrcContent(TextFileDecoder.Decode(bytes), duration);
    }
}
