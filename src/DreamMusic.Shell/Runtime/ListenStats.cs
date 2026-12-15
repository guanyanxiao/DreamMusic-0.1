using System.IO;
using System.Text.Json;

namespace DreamMusic.Shell;

/// <summary>单曲的累计数据：听了多久、开过几次。</summary>
public sealed class TrackStat
{
    public string Title { get; set; } = "";

    public string Artist { get; set; } = "";

    public double Seconds { get; set; }

    public int Plays { get; set; }
}

/// <summary>
/// 听歌时长统计。存 %APPDATA%\DreamMusic\stats.json。
/// 只统计「真的在出声」的时间：播放器一暂停、一切歌就停表，
/// 所以拉进度条、挂着窗口不说话的那几个小时都不会被算进去。
/// 日表只留最近 400 天，单曲表只留最常听的 600 首，文件不会无限长。
/// </summary>
public sealed class ListenStats
{
    public double TotalSeconds { get; set; }

    /// <summary>日期（yyyy-MM-dd）→ 当天秒数。</summary>
    public Dictionary<string, double> Days { get; set; } = new();

    /// <summary>小写全路径 → 单曲数据。</summary>
    public Dictionary<string, TrackStat> Tracks { get; set; } = new();

    public string? UpdatedAt { get; set; }

    private static readonly object Gate = new();

    public static string FilePath
    {
        get
        {
            var dir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                "DreamMusic");
            Directory.CreateDirectory(dir);
            return System.IO.Path.Combine(dir, "stats.json");
        }
    }

    public static ListenStats Load()
    {
        try
        {
            var path = FilePath;
            if (!File.Exists(path)) return new ListenStats();
            var json = File.ReadAllText(path);
            var s = JsonSerializer.Deserialize<ListenStats>(json) ?? new ListenStats();
            s.Days ??= new Dictionary<string, double>();
            s.Tracks ??= new Dictionary<string, TrackStat>();
            return s;
        }
        catch (Exception ex)
        {
            PlayerBridge.Log("stats load: " + ex.Message);
            return new ListenStats();
        }
    }

    /// <summary>累加一段播放时长（秒）。path 为空时只记总量和日表。</summary>
    public void Add(string? path, double seconds)
    {
        if (seconds <= 0 || seconds > 30) return;   // 超过 30 秒的间隔多半是休眠/卡住，别把它算成听歌
        TotalSeconds += seconds;

        var day = DateTime.Now.ToString("yyyy-MM-dd");
        Days[day] = (Days.TryGetValue(day, out var v) ? v : 0) + seconds;

        if (!string.IsNullOrEmpty(path))
        {
            var key = path.ToLowerInvariant();
            if (!Tracks.TryGetValue(key, out var t)) Tracks[key] = t = new TrackStat();
            t.Seconds += seconds;
        }
    }

    /// <summary>一首歌开始播：次数 +1，顺手把标题艺人刷新一遍（标签可能改过）。</summary>
    public void Touch(string path, string title, string artist)
    {
        var key = path.ToLowerInvariant();
        if (!Tracks.TryGetValue(key, out var t)) Tracks[key] = t = new TrackStat();
        t.Title = title;
        t.Artist = artist;
        t.Plays++;
        Trim();
    }

    private void Trim()
    {
        if (Days.Count > 400)
        {
            foreach (var k in Days.Keys.OrderBy(x => x, StringComparer.Ordinal).Take(Days.Count - 400).ToList())
                Days.Remove(k);
        }
        if (Tracks.Count > 600)
        {
            foreach (var k in Tracks.OrderBy(x => x.Value.Seconds).Take(Tracks.Count - 600).Select(x => x.Key).ToList())
                Tracks.Remove(k);
        }
    }

    /// <summary>给页面用的一份快照：今日 / 近 7 天 / 累计 / 常听艺人 / 常听单曲。</summary>
    public object Snapshot()
    {
        var todayKey = DateTime.Now.ToString("yyyy-MM-dd");

        var days = new List<object>();
        double weekSum = 0;
        for (int i = 6; i >= 0; i--)
        {
            var d = DateTime.Now.AddDays(-i);
            var key = d.ToString("yyyy-MM-dd");
            var sec = Days.TryGetValue(key, out var s) ? s : 0;
            weekSum += sec;
            days.Add(new
            {
                date = key,
                label = $"{d.Month}/{d.Day}",
                weekday = d.DayOfWeek switch
                {
                    DayOfWeek.Monday => "一",
                    DayOfWeek.Tuesday => "二",
                    DayOfWeek.Wednesday => "三",
                    DayOfWeek.Thursday => "四",
                    DayOfWeek.Friday => "五",
                    DayOfWeek.Saturday => "六",
                    _ => "日",
                },
                seconds = (long)Math.Round(sec)
            });
        }

        var artists = Tracks.Values
            .GroupBy(t => string.IsNullOrWhiteSpace(t.Artist) ? "未知艺人" : t.Artist)
            .Select(g => new
            {
                artist = g.Key,
                seconds = (long)Math.Round(g.Sum(x => x.Seconds)),
                plays = g.Sum(x => x.Plays)
            })
            .OrderByDescending(x => x.seconds)
            .Take(6)
            .ToList();

        var tracks = Tracks.Values
            .OrderByDescending(t => t.Seconds)
            .Take(8)
            .Select(t => new
            {
                title = t.Title,
                artist = t.Artist,
                seconds = (long)Math.Round(t.Seconds),
                plays = t.Plays
            })
            .ToList();

        return new
        {
            type = "stats",
            totalSeconds = (long)Math.Round(TotalSeconds),
            todaySeconds = (long)Math.Round(Days.TryGetValue(todayKey, out var ts) ? ts : 0),
            weekSeconds = (long)Math.Round(weekSum),
            // 听够 20 秒才算「听过一首」，避免点到就切走也被算进曲目数
            trackCount = Tracks.Count(x => x.Value.Seconds >= 20),
            days,
            artists,
            tracks
        };
    }

    public void Save()
    {
        lock (Gate)
        {
            try
            {
                UpdatedAt = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss");
                File.WriteAllText(
                    FilePath,
                    JsonSerializer.Serialize(this, new JsonSerializerOptions { WriteIndented = false }));
            }
            catch (Exception ex)
            {
                PlayerBridge.Log("stats save: " + ex.Message);
            }
        }
    }
}