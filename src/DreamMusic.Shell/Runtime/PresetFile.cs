using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows.Forms;

namespace DreamMusic.Shell;

/// <summary>导入回来的内容。</summary>
public sealed class PresetImport
{
    public Dictionary<string, string> Ls { get; } = new(StringComparer.Ordinal);

    public AppPrefs? Prefs { get; set; }

    public string FileName { get; set; } = "";
}

/// <summary>
/// 预设文件：把界面上所有可调的东西（主题、外观、歌词、播放栏开关、歌单、喜欢、
/// 自定义歌词源……）打成一个 .dmpreset 文件，换机器 / 重装以后导回来就是原样。
///
/// 只有一样东西故意不进去：背景图片。那是本地磁盘上的素材，文件不在这个机器上，
/// 路径搬过去也没用，所以导出时直接把 wall 那一项剔掉，导入后由用户重新选图。
/// </summary>
public static class PresetFile
{
    /// <summary>不写进预设的键：背景图存的是本机路径或内联图片，搬走没有意义。</summary>
    public static readonly string[] ExcludedKeys = ["dm.clear.wall"];

    public const string Kind = "dreammusic-preset";

    public static string Export(IWin32Window owner, Dictionary<string, string> ls, AppPrefs prefs)
    {
        using var dlg = new SaveFileDialog
        {
            Title = "导出预设",
            Filter = "梦之音乐预设 (*.dmpreset)|*.dmpreset|JSON 文件 (*.json)|*.json",
            FileName = $"梦之音乐-预设-{DateTime.Now:yyyyMMdd-HHmm}.dmpreset",
            DefaultExt = "dmpreset",
            AddExtension = true,
            OverwritePrompt = true,
        };
        if (dlg.ShowDialog(owner) != DialogResult.OK) return "";

        var clean = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var kv in ls)
            if (!ExcludedKeys.Contains(kv.Key, StringComparer.OrdinalIgnoreCase))
                clean[kv.Key] = kv.Value;

        var payload = new Dictionary<string, object?>
        {
            ["app"] = "梦之音乐",
            ["kind"] = Kind,
            ["version"] = 1,
            ["savedAt"] = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss"),
            ["note"] = "背景图片属于本地素材，不在预设里，换机后请在设置里重新选图",
            ["localStorage"] = clean,
            ["prefs"] = prefs,
        };

        File.WriteAllText(
            dlg.FileName,
            JsonSerializer.Serialize(payload, new JsonSerializerOptions
            {
                WriteIndented = true,
                Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
            }),
            new UTF8Encoding(false));

        return dlg.FileName;
    }

    public static PresetImport? Import(IWin32Window owner)
    {
        using var dlg = new OpenFileDialog
        {
            Title = "导入预设",
            Filter = "梦之音乐预设 (*.dmpreset;*.json)|*.dmpreset;*.json|所有文件 (*.*)|*.*",
            CheckFileExists = true,
        };
        if (dlg.ShowDialog(owner) != DialogResult.OK) return null;

        using var doc = JsonDocument.Parse(File.ReadAllText(dlg.FileName));
        var root = doc.RootElement;

        if (!root.TryGetProperty("localStorage", out var lsEl) || lsEl.ValueKind != JsonValueKind.Object)
            throw new InvalidDataException("这个文件里没有 localStorage 段，不像是梦之音乐导出的预设。");

        var result = new PresetImport { FileName = System.IO.Path.GetFileName(dlg.FileName) };
        foreach (var p in lsEl.EnumerateObject())
            if (p.Value.ValueKind == JsonValueKind.String)
                result.Ls[p.Name] = p.Value.GetString() ?? "";

        if (root.TryGetProperty("prefs", out var pe) && pe.ValueKind == JsonValueKind.Object)
        {
            try { result.Prefs = JsonSerializer.Deserialize<AppPrefs>(pe.GetRawText()); }
            catch (Exception ex) { PlayerBridge.Log("preset prefs: " + ex.Message); }
        }

        return result;
    }
}