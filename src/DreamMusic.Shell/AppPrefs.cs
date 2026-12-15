using System.IO;
using System.Text.Json;

namespace DreamMusic.Shell;

/// <summary>
/// 系统级偏好（不是播放状态，播放状态在页面 localStorage 里）。
/// 存 %APPDATA%\DreamMusic\prefs.json。
/// 三个开关的默认值按产品要求定：托盘开、防睡眠开、自启动关。
/// </summary>
public sealed class AppPrefs
{
    /// <summary>
    /// 点关闭（×）主窗口时：true 收进托盘继续放，false 直接退出程序。
    /// 跟最小化无关——最小化永远是收进任务栏。默认开。
    /// </summary>
    public bool CloseToTray { get; set; } = true;

    /// <summary>播放时告诉系统别进入睡眠。默认开。</summary>
    public bool PreventSleep { get; set; } = true;

    /// <summary>启动时重新扫描音乐库。默认开；关掉启动更快，曲库以上次的为准（手动「重新扫描」仍可用）。</summary>
    public bool ScanOnStart { get; set; } = true;

    /// <summary>
    /// 启动时接着上次那首、从上次那秒放（暂停状态，用户按播放才出声）。
    /// 默认开；关掉就跟以前一样，一进来就把第一首摆上去。
    /// </summary>
    public bool ResumeOnStart { get; set; } = true;

    private static readonly object Gate = new();

    public static string FilePath
    {
        get
        {
            var dir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                "DreamMusic");
            Directory.CreateDirectory(dir);
            return Path.Combine(dir, "prefs.json");
        }
    }

    public static AppPrefs Load()
    {
        try
        {
            var path = FilePath;
            if (!File.Exists(path)) return new AppPrefs();
            var json = File.ReadAllText(path);
            var prefs = JsonSerializer.Deserialize<AppPrefs>(json);
            return prefs ?? new AppPrefs();
        }
        catch (Exception ex)
        {
            PlayerBridge.Log("prefs load: " + ex.Message);
            return new AppPrefs();
        }
    }

    public void Save()
    {
        lock (Gate)
        {
            try
            {
                File.WriteAllText(
                    FilePath,
                    JsonSerializer.Serialize(this, new JsonSerializerOptions { WriteIndented = true }));
            }
            catch (Exception ex)
            {
                PlayerBridge.Log("prefs save: " + ex.Message);
            }
        }
    }
}