using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Text.RegularExpressions;

namespace DreamMusic.Shell;

/// <summary>一句歌词。</summary>
public sealed class LrcLine
{
    public int TimeMs { get; init; }
    public string Text { get; init; } = "";
    /// <summary>同一时间戳的第二行（翻译），没有就 null。</summary>
    public string? Translation { get; init; }
}

/// <summary>
/// LRC 解析：跟页面里 lyrics.js 的规则保持一致，桌面歌词窗直接吃同一份 .lrc。
/// 支持 [mm:ss.xx] / [mm:ss.xxx] / 一行多时间戳 / [offset:] / 同时间戳合并为译文。
/// </summary>
public static class Lrc
{
    private static readonly Regex TimeTag =
        new(@"\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]", RegexOptions.Compiled);

    private static readonly Regex MetaTag =
        new(@"^\[(ti|ar|al|by|offset|re|ve):(.*)\]$", RegexOptions.Compiled | RegexOptions.IgnoreCase);

    /// <summary>增强 LRC 的行内逐字时间戳 &lt;mm:ss.xx&gt;，桌面歌词窗不要把它们当字显示。</summary>
    private static readonly Regex WordTag =
        new(@"<\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?>", RegexOptions.Compiled);

    public static List<LrcLine> Parse(string? text)
    {
        var result = new List<LrcLine>();
        if (string.IsNullOrWhiteSpace(text)) return result;

        var offset = 0;

        foreach (var raw in text.Replace("\r\n", "\n").Replace('\r', '\n').Split('\n'))
        {
            var line = raw.Trim();
            if (line.Length == 0) continue;

            var meta = MetaTag.Match(line);
            if (meta.Success)
            {
                if (meta.Groups[1].Value.Equals("offset", StringComparison.OrdinalIgnoreCase) &&
                    int.TryParse(meta.Groups[2].Value.Trim(), out var off))
                    offset = off;
                continue;
            }

            var stamps = TimeTag.Matches(line);
            if (stamps.Count == 0) continue;

            var body = TimeTag.Replace(line, "").Trim();
            if (body.Length == 0) continue;
            // 逐字歌词的行内时间戳对桌面歌词窗没意义，剥掉只留字
            body = WordTag.Replace(body, "").Trim();
            if (body.Length == 0) continue;

            foreach (Match m in stamps)
            {
                var min = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture);
                var sec = int.Parse(m.Groups[2].Value, CultureInfo.InvariantCulture);
                var frac = m.Groups[3].Success ? m.Groups[3].Value : "0";
                var ms = frac.Length switch
                {
                    1 => int.Parse(frac, CultureInfo.InvariantCulture) * 100,
                    3 => int.Parse(frac, CultureInfo.InvariantCulture),
                    _ => (int)Math.Round(double.Parse("0." + frac, CultureInfo.InvariantCulture) * 1000),
                };
                result.Add(new LrcLine { TimeMs = min * 60000 + sec * 1000 + ms - offset, Text = body });
            }
        }

        result.Sort((a, b) => a.TimeMs.CompareTo(b.TimeMs));

        // 同一时间戳的第二行当译文（40ms 内算同一句）
        var merged = new List<LrcLine>();
        foreach (var x in result)
        {
            if (merged.Count > 0 && Math.Abs(merged[^1].TimeMs - x.TimeMs) < 40)
            {
                var last = merged[^1];
                if (last.Translation == null && last.Text != x.Text)
                    merged[^1] = new LrcLine { TimeMs = last.TimeMs, Text = last.Text, Translation = x.Text };
                continue;
            }
            merged.Add(x);
        }

        return merged.Where(l => l.Text.Length > 0).ToList();
    }

    /// <summary>没有时间轴时的兜底：按行均分（每行 4 秒），至少能滚起来。</summary>
    public static List<LrcLine> ParsePlain(string? text)
    {
        var lines = (text ?? "")
            .Replace("\r\n", "\n").Replace('\r', '\n')
            .Split('\n')
            .Select(s => s.Trim())
            .Where(s => s.Length > 0)
            .ToList();

        return lines.Select((s, i) => new LrcLine { TimeMs = i * 4000, Text = s }).ToList();
    }
}