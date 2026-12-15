using System.IO;
using System.Text.Json;

namespace DreamMusic.Shell;

/// <summary>
/// 断点续播：只记「上次听的是哪个文件、听到第几毫秒」。
/// 存 %APPDATA%\DreamMusic\session.json，跟 prefs、歌词缓存放一起。
/// 故意只存一条，不做「每首歌各自记位置」——那样记录会越滚越大，
/// 而用户要的是「关了再开接着听」，不是给每首歌都留书签。
/// </summary>
public sealed class SessionState
{
    public string? Path { get; set; }

    public long PosMs { get; set; }

    public string? Title { get; set; }

    public string? Artist { get; set; }

    public string? SavedAt { get; set; }

    private static readonly object Gate = new();

    public static string FilePath
    {
        get
        {
            var dir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                "DreamMusic");
            Directory.CreateDirectory(dir);
            return System.IO.Path.Combine(dir, "session.json");
        }
    }

    public static SessionState Load()
    {
        try
        {
            var path = FilePath;
            if (!File.Exists(path)) return new SessionState();
            var json = File.ReadAllText(path);
            return JsonSerializer.Deserialize<SessionState>(json) ?? new SessionState();
        }
        catch (Exception ex)
        {
            PlayerBridge.Log("session load: " + ex.Message);
            return new SessionState();
        }
    }

    public void Save()
    {
        lock (Gate)
        {
            try
            {
                SavedAt = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss");
                File.WriteAllText(
                    FilePath,
                    JsonSerializer.Serialize(this, new JsonSerializerOptions { WriteIndented = true }));
            }
            catch (Exception ex)
            {
                PlayerBridge.Log("session save: " + ex.Message);
            }
        }
    }
}