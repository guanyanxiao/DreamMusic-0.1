using System;
using System.Drawing;
using System.IO;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace DreamMusic.Shell;

/// <summary>
/// 桌面歌词条的全部可调项。存到 %APPDATA%\DreamMusic\lyric-style.json，
/// 下次启动原样还原（位置、锁定、字号、三色、透明度都在里面）。
/// </summary>
public sealed class LyricStyle
{
    public string FontFamily { get; set; } = "Microsoft YaHei UI";
    public float FontSize { get; set; } = 30f;
    public bool Bold { get; set; } = true;
    public bool Italic { get; set; }

    /// <summary>1 = 单行，2 = 双行。</summary>
    public int LineCount { get; set; } = 2;

    /// <summary>双行时第二行显示什么：next = 下一句，prev = 上一句。</summary>
    public string TwoLineLayout { get; set; } = "next";

    /// <summary>已播（上一句）颜色。</summary>
    public int ColorPast { get; set; } = unchecked((int)0x8CFFFFFF);

    /// <summary>当前句颜色。</summary>
    public int ColorCurrent { get; set; } = unchecked((int)0xFFFFFFFF);

    /// <summary>未播（下一句）颜色。</summary>
    public int ColorFuture { get; set; } = unchecked((int)0x9EFFFFFF);

    /// <summary>整条透明度 0.15~1。</summary>
    public double Opacity { get; set; } = 0.96;

    /// <summary>锁定后整窗鼠标穿透（点得到底下的东西）。</summary>
    public bool Locked { get; set; }

    /// <summary>竖排（中式混排：汉字正立逐字向下，连续英文侧倒横嵌）。</summary>
    public bool Vertical { get; set; }

    /// <summary>条宽占屏幕比例（竖排时不用）。</summary>
    public double WidthRatio { get; set; } = 0.50;

    /// <summary>窗口位置；-1 表示还没定过，用默认（贴顶居中）。</summary>
    public int Left { get; set; } = -1;
    public int Top { get; set; } = -1;

    public bool ShowTranslation { get; set; } = true;

    /// <summary>逐字高亮：只认真实字级时间戳，只有整句戳的歌词照样整句亮。</summary>
    public bool WordHighlight { get; set; } = true;

    /// <summary>逐字高亮里已经唱到的那截；默认跟当前句色一致。</summary>
    public int ColorWordSung { get; set; } = unchecked((int)0xFFFFFFFF);

    /// <summary>逐字高亮里还没唱到的那截；默认跟未播色一致。</summary>
    public int ColorWordUnsung { get; set; } = unchecked((int)0x9EFFFFFF);

    /// <summary>文字描边宽度，0 = 不描边。</summary>
    public float StrokeWidth { get; set; } = 2.6f;
    public int ColorStroke { get; set; } = unchecked((int)0xCC000000);

    /// <summary>悬停才浮出控制条。</summary>
    public bool BarAutoHide { get; set; } = true;

    /// <summary>文字后面那层暗色胶囊底。</summary>
    public bool ShowBackdrop { get; set; } = true;

    [JsonIgnore]
    public Color PastColor => Color.FromArgb(ColorPast);

    [JsonIgnore]
    public Color CurrentColor => Color.FromArgb(ColorCurrent);

    [JsonIgnore]
    public Color FutureColor => Color.FromArgb(ColorFuture);

    [JsonIgnore]
    public Color StrokeColor => Color.FromArgb(ColorStroke);

    [JsonIgnore]
    public Color WordSungColor => Color.FromArgb(ColorWordSung);

    [JsonIgnore]
    public Color WordUnsungColor => Color.FromArgb(ColorWordUnsung);

    public LyricStyle Clone() => (LyricStyle)MemberwiseClone();

    // ---------------- 持久化 ----------------

    private static string FilePath => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "DreamMusic", "lyric-style.json");

    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        WriteIndented = true,
    };

    public static LyricStyle Load()
    {
        try
        {
            if (!File.Exists(FilePath)) return new LyricStyle();
            var json = File.ReadAllText(FilePath);
            return JsonSerializer.Deserialize<LyricStyle>(json, JsonOpts) ?? new LyricStyle();
        }
        catch
        {
            return new LyricStyle();
        }
    }

    public void Save()
    {
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(FilePath)!);
            File.WriteAllText(FilePath, JsonSerializer.Serialize(this, JsonOpts));
        }
        catch
        {
            // 存不了就算了，不能因为设置文件影响播放
        }
    }
}