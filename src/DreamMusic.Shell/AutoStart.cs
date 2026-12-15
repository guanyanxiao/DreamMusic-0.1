namespace DreamMusic.Shell;

/// <summary>
/// 开机自启动：写 HKCU 的 Run 键，不碰计划任务、不需要管理员权限。
/// 状态一律以注册表为准（每次现读），这样用户在外面删了也能对上。
/// </summary>
public static class AutoStart
{
    private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string ValueName = "DreamMusic";

    /// <summary>当前 exe 的完整路径：开发期是 bin 下的 exe，发布后是安装位置。</summary>
    private static string ExePath => Environment.ProcessPath ?? "";

    public static bool IsOn
    {
        get
        {
            try
            {
                var exe = ExePath;
                if (string.IsNullOrWhiteSpace(exe)) return false;

                using var key = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(RunKey, false);
                var saved = key?.GetValue(ValueName) as string;
                if (string.IsNullOrWhiteSpace(saved)) return false;

                // 存的是带引号的完整路径，比的时候去掉引号
                var raw = saved.Trim().Trim('"');
                return string.Equals(raw, exe, StringComparison.OrdinalIgnoreCase);
            }
            catch (Exception ex)
            {
                PlayerBridge.Log("autostart read: " + ex.Message);
                return false;
            }
        }
    }

    /// <summary>开启或关闭，成功返回 true；真实状态请用 IsOn 复查。</summary>
    public static bool Set(bool on)
    {
        try
        {
            // 用 CreateSubKey：Run 键被某些精简系统删掉时，OpenSubKey 会拿不到句柄、开关直接失败
            using var key = Microsoft.Win32.Registry.CurrentUser.CreateSubKey(RunKey);
            if (key == null) return false;

            if (on)
            {
                key.SetValue(ValueName, $"\"{ExePath}\"", Microsoft.Win32.RegistryValueKind.String);
            }
            else if (key.GetValue(ValueName) != null)
            {
                key.DeleteValue(ValueName, false);
            }

            return true;
        }
        catch (Exception ex)
        {
            PlayerBridge.Log("autostart write: " + ex.Message);
            return false;
        }
    }
}