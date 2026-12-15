using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using Microsoft.Win32;

namespace DreamMusic.Shell.Win;

/// <summary>
/// 把"梦之音乐"真正装进 Windows 的那一层：
///  · 文件关联 + 默认应用入口（HKCU，全程不需要管理员）
///  · 任务栏缩略图按钮（悬停任务栏图标时出现的 上一首 / 播放 / 下一首）
///  · 跳转列表（右键任务栏图标 → 最近播放）
///  · 独立 AppUserModelID（任务栏不再把它和别的进程混在一起）
/// </summary>
internal static class ShellIntegration
{
    private const string ProgId = "DreamMusic.AudioFile";
    private const string CapKey = @"Software\梦之音乐\Capabilities";
    private const string AppRegName = "梦之音乐";

    /// <summary>认领的音频后缀。都是 NAudio / 现有解码链真能放的，不含放不了的格式。</summary>
    public static readonly string[] Exts =
    {
        ".mp3", ".flac", ".wav", ".m4a", ".aac", ".ogg", ".opus",
        ".wma", ".ape", ".wv", ".aiff", ".aif"
    };

    // ---------------- AppUserModelID ----------------

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SetCurrentProcessExplicitAppUserModelID(string appId);

    [DllImport("shell32.dll")]
    private static extern void SHChangeNotify(uint eventId, uint flags, IntPtr item1, IntPtr item2);

    public const string Aumid = "Guanyanxiao.DreamMusic";

    public static void SetAumid()
    {
        try { SetCurrentProcessExplicitAppUserModelID(Aumid); } catch { }
        // 名字要在系统第一次来问之前就写好，所以跟 AUMID 一起设
        RegisterAumidName();
    }

    /// <summary>
    /// 把 AUMID 跟"梦之音乐"这个名字绑起来。
    /// 系统媒体卡片（音量键弹出那块）标题上写什么，查的就是
    /// HKCU\Software\Classes\AppUserModelId\&lt;AUMID&gt; 里的 DisplayName；
    /// 没这一条，就算 SMTC 里的歌名歌手都对，上面照样写"未知应用"——酷狗能显示名字就是因为它注册过。
    /// 必须在创建 SMTC 之前写好。
    /// </summary>
    public static void RegisterAumidName()
    {
        try
        {
            using var k = Registry.CurrentUser.CreateSubKey(@"Software\Classes\AppUserModelId\" + Aumid);
            if (k == null) return;
            k.SetValue("DisplayName", "梦之音乐", RegistryValueKind.String);
            // 媒体卡片左上角的小图标，指到 exe 自己身上（取它的第 0 个图标）
            k.SetValue("IconUri", ExePath, RegistryValueKind.String);
            k.SetValue("IconBackgroundColor", "0", RegistryValueKind.String);
            Log("aumid: display name registered");
        }
        catch (Exception ex)
        {
            Log("aumid: register failed - " + ex.Message);
        }
    }

    private static string ExePath => Application.ExecutablePath;
    private static string ExeName => System.IO.Path.GetFileName(ExePath);

    // ---------------- 文件关联 ----------------

    /// <summary>写入关联与默认应用能力项。返回写成功的后缀数量。</summary>
    public static int Register()
    {
        int ok = 0;
        try
        {
            using (var classes = Registry.CurrentUser.CreateSubKey(@"Software\Classes"))
            {
                if (classes == null) return 0;

                // ProgID：双击文件时真正被调用的那一条
                using (var prog = classes.CreateSubKey(ProgId))
                {
                    prog?.SetValue("", "梦之音乐 音频文件");
                    using (var icon = prog?.CreateSubKey("DefaultIcon"))
                        icon?.SetValue("", $"\"{ExePath}\",0");
                    using (var cmd = prog?.CreateSubKey(@"shell\open\command"))
                        cmd?.SetValue("", $"\"{ExePath}\" \"%1\"");
                    using (var play = prog?.CreateSubKey(@"shell\play\command"))
                        play?.SetValue("", $"\"{ExePath}\" \"%1\"");
                    prog?.SetValue("FriendlyTypeName", "梦之音乐 音频文件");
                    // 跳转列表（AppendCategory）要求：用了显式 AUMID 的话，文件类型注册里必须写明它，
                    // 否则系统一律回 0x80040F03「找不到本应用的文件类型注册」
                    prog?.SetValue("AppUserModelID", Aumid);
                }

                foreach (var ext in Exts)
                {
                    try
                    {
                        using var e = classes.CreateSubKey(ext);
                        if (e == null) continue;
                        using (var owp = e.CreateSubKey("OpenWithProgids"))
                            owp?.SetValue(ProgId, Array.Empty<byte>(), RegistryValueKind.None);
                        using (var owl = e.CreateSubKey(@"OpenWithList\" + ExeName))
                            owl?.SetValue("", "");
                        ok++;
                    }
                    catch { }
                }

                // 「打开方式」列表里要有它，否则用户右键选不到
                using (var app = classes.CreateSubKey(@"Applications\" + ExeName))
                {
                    using (var icon = app?.CreateSubKey("DefaultIcon"))
                        icon?.SetValue("", $"\"{ExePath}\",0");
                    using (var cmd = app?.CreateSubKey(@"shell\open\command"))
                        cmd?.SetValue("", $"\"{ExePath}\" \"%1\"");
                    using (var types = app?.CreateSubKey("SupportedTypes"))
                        foreach (var ext in Exts) types?.SetValue(ext, "");
                    app?.SetValue("FriendlyAppName", "梦之音乐");
                    app?.SetValue("ApplicationName", "梦之音乐");
                    // 同上：注册里带上 AUMID，系统才认得出这些类型归我们管
                    app?.SetValue("AppUserModelID", Aumid);
                }
            }

            // 默认应用 → 「按应用设置默认值」里出现这一项
            using (var cap = Registry.CurrentUser.CreateSubKey(CapKey))
            {
                cap?.SetValue("ApplicationName", "梦之音乐");
                cap?.SetValue("ApplicationDescription", "梦之音乐 桌面音乐播放器：本地曲库、逐字歌词、透明主题");
                cap?.SetValue("ApplicationIcon", $"\"{ExePath}\",0");
                using (var fa = cap?.CreateSubKey("FileAssociations"))
                    foreach (var ext in Exts) fa?.SetValue(ext, ProgId);
            }
            using (var ra = Registry.CurrentUser.CreateSubKey(@"Software\RegisteredApplications"))
                ra?.SetValue(AppRegName, CapKey, RegistryValueKind.String);

            SHChangeNotify(0x08000000 /* SHCNE_ASSOCCHANGED */, 0x1000 /* SHCNF_IDLIST */, IntPtr.Zero, IntPtr.Zero);
            Log($"assoc: register ok, {ok} exts");
        }
        catch (Exception ex)
        {
            Log("assoc: register failed - " + ex.Message);
        }
        return ok;
    }

    /// <summary>撤掉上面写的所有键（只动我们自己那几项，不碰别的软件）。</summary>
    public static void Unregister()
    {
        try
        {
            using (var classes = Registry.CurrentUser.OpenSubKey(@"Software\Classes", true))
            {
                if (classes != null)
                {
                    foreach (var name in new[] { ProgId, @"Applications\" + ExeName })
                        try { classes.DeleteSubKeyTree(name, false); } catch { }

                    foreach (var ext in Exts)
                    {
                        try { classes.DeleteSubKeyTree($@"{ext}\OpenWithList\{ExeName}", false); } catch { }
                        try
                        {
                            using var owp = classes.OpenSubKey($@"{ext}\OpenWithProgids", true);
                            owp?.DeleteValue(ProgId, false);
                        }
                        catch { }
                    }
                }
            }
            try { Registry.CurrentUser.DeleteSubKeyTree(@"Software\梦之音乐", false); } catch { }
            try
            {
                using var ra = Registry.CurrentUser.OpenSubKey(@"Software\RegisteredApplications", true);
                ra?.DeleteValue(AppRegName, false);
            }
            catch { }

            SHChangeNotify(0x08000000, 0x1000, IntPtr.Zero, IntPtr.Zero);
            Log("assoc: unregister ok");
        }
        catch (Exception ex)
        {
            Log("assoc: unregister failed - " + ex.Message);
        }
    }

    /// <summary>
    /// 当前状态：注册过没有、有几个后缀在「打开方式」里挂了我们、其中几个已经真的默认了我们。
    /// 这三件事必须分开说——Win10 起"挂上"和"默认"是两步，混在一起看会以为没生效。
    /// </summary>
    public static (bool registered, int listed, int defaults) State()
    {
        int listed = 0, def = 0;
        bool reg = false;
        try
        {
            reg = Registry.CurrentUser.OpenSubKey(CapKey) != null;
            using var classes = Registry.CurrentUser.OpenSubKey(@"Software\Classes");
            foreach (var ext in Exts)
            {
                using var e = classes?.OpenSubKey(ext);
                if (e == null) continue;

                if (string.Equals(e.GetValue("") as string, ProgId, StringComparison.OrdinalIgnoreCase)) def++;

                using var owp = e.OpenSubKey("OpenWithProgids");
                if (owp != null && owp.GetValue(ProgId) != null) listed++;
            }
        }
        catch { }
        return (reg, listed, def);
    }

    /// <summary>登记项里的启动命令是不是指向"现在正在跑的这个 exe"（换目录、重装后会不一致）。</summary>
    public static bool PointsAtCurrentExe()
    {
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey($@"Software\Classes\{ProgId}\shell\open\command");
            var cmd = k?.GetValue("") as string ?? "";
            return cmd.IndexOf(ExePath, StringComparison.OrdinalIgnoreCase) >= 0;
        }
        catch { return false; }
    }

    /// <summary>打开 Windows 的默认应用页，让用户自己点一下（Win10 起微软不再允许程序替用户改默认）。</summary>
    public static void OpenDefaultApps()
    {
        try
        {
            // Win11 支持直接定位到本应用；老版本忽略参数，退化成默认应用首页
            Process.Start(new ProcessStartInfo("ms-settings:defaultapps?registeredAppUser=" + Uri.EscapeDataString(AppRegName))
            {
                UseShellExecute = true
            });
        }
        catch
        {
            try { Process.Start(new ProcessStartInfo("ms-settings:defaultapps") { UseShellExecute = true }); } catch { }
        }
    }

    /// <summary>
    /// 右键任务栏图标 →「最近播放」。每行前面的小图标是那首歌的封面，
    /// 没封面的才退回应用图标（纸飞机）。具体怎么落盘交给 JumpListBuilder。
    ///
    /// 但系统只在"本应用就是这些音频文件的默认打开程序"时才允许自定义类别（否则 AppendCategory 回
    /// 0x80040F03）。这台机器上 mp3 的默认程序是酷狗，所以大概率走下面的兜底：
    /// 兜底列表能点、能播，只是每条前面是应用图标而已。
    /// </summary>
    public static void ApplyJumpList(IEnumerable<(string path, string title, byte[]? cover)> recent)
    {
        var list = recent.ToList();
        bool ok;
        try
        {
            ok = JumpListBuilder.Apply(Aumid, list, ExePath);
        }
        catch (Exception ex)
        {
            Log("jumplist: failed - " + ex.Message);
            ok = false;
        }
        if (!ok) ApplyJumpListFallback(list);
    }

    private static async void ApplyJumpListFallback(List<(string path, string title, byte[]? cover)> recent)
    {
        try
        {
            var list = await Windows.UI.StartScreen.JumpList.LoadCurrentAsync();
            list.SystemGroupKind = Windows.UI.StartScreen.JumpListSystemGroupKind.None;
            list.Items.Clear();
            foreach (var (path, title, _) in recent.Take(7))
            {
                if (string.IsNullOrWhiteSpace(path)) continue;
                var item = Windows.UI.StartScreen.JumpListItem.CreateWithArguments("\"" + path + "\"", title);
                item.GroupName = "最近播放";
                list.Items.Add(item);
            }
            await list.SaveAsync();
            Log("jumplist: winrt fallback ok");
        }
        catch (Exception ex)
        {
            Log("jumplist: winrt fallback failed - " + ex.Message);
        }
    }

    internal static void LogPublic(string s) => Log(s);

    // ---------------- 任务栏缩略图按钮 ----------------

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct THUMBBUTTON
    {
        public uint dwMask;
        public uint iId;
        public uint iBitmap;
        public IntPtr hIcon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string szTip;
        public uint dwFlags;
    }

    private const uint THB_FLAGS_ENABLED = 0x0, THB_FLAGS_DISABLED = 0x1;
    private const int THB_ICON = 0x2, THB_TOOLTIP = 0x4, THB_FLAGS = 0x8;

    /// <summary>Host 里收到这些 id 就是用户点了缩略图按钮。</summary>
    public const int ThumbPrev = 0x5041, ThumbPlay = 0x5042, ThumbNext = 0x5043;

    [ComImport, Guid("ea1afb91-9e28-4b86-90e9-9e9f8a5eefaf"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ITaskbarList3
    {
        void HrInit();
        void AddTab(IntPtr hwnd);
        void DeleteTab(IntPtr hwnd);
        void ActivateTab(IntPtr hwnd);
        void SetActiveAlt(IntPtr hwnd);
        void MarkFullscreenWindow(IntPtr hwnd, [MarshalAs(UnmanagedType.Bool)] bool fFullscreen);
        void SetProgressValue(IntPtr hwnd, ulong completed, ulong total);
        void SetProgressState(IntPtr hwnd, int flags);
        void RegisterTab(IntPtr hwndTab, IntPtr hwndMdi);
        void UnregisterTab(IntPtr hwndTab);
        void SetTabOrder(IntPtr hwndTab, IntPtr insertBefore);
        void SetTabActive(IntPtr hwndTab, IntPtr hwndMdi, uint reserved);
        void ThumbBarAddButtons(IntPtr hwnd, uint count, [MarshalAs(UnmanagedType.LPArray)] THUMBBUTTON[] buttons);
        void ThumbBarUpdateButtons(IntPtr hwnd, uint count, [MarshalAs(UnmanagedType.LPArray)] THUMBBUTTON[] buttons);
        void ThumbBarSetImageList(IntPtr hwnd, IntPtr himl);
        void SetOverlayIcon(IntPtr hwnd, IntPtr hIcon, [MarshalAs(UnmanagedType.LPWStr)] string description);
        void SetThumbnailTooltip(IntPtr hwnd, [MarshalAs(UnmanagedType.LPWStr)] string tip);
        void SetThumbnailClip(IntPtr hwnd, IntPtr clip);
    }

    private static ITaskbarList3? _taskbar;
    private static readonly List<IntPtr> _iconHandles = new();

    /// <summary>挂上一首/播放/下一首三个按钮。失败无所谓，不影响主界面。</summary>
    public static bool AddThumbButtons(IntPtr hwnd)
    {
        try
        {
            _taskbar ??= (ITaskbarList3)new TaskbarListCom();
            _taskbar.HrInit();

            var buttons = new[]
            {
                NewButton(ThumbPrev, "上一首", DrawGlyph(GlyphKind.Prev)),
                NewButton(ThumbPlay, "播放 / 暂停", DrawGlyph(GlyphKind.Play)),
                NewButton(ThumbNext, "下一首", DrawGlyph(GlyphKind.Next))
            };
            _taskbar.ThumbBarAddButtons(hwnd, (uint)buttons.Length, buttons);
            Log("thumbbar: added");
            return true;
        }
        catch (Exception ex)
        {
            Log("thumbbar: failed - " + ex.Message);
            return false;
        }
    }

    /// <summary>播放/暂停换了，把中间那个按钮的图标跟提示一起换掉。</summary>
    public static void UpdateThumbPlay(IntPtr hwnd, bool playing)
    {
        try
        {
            if (_taskbar == null) return;
            var b = new[]
            {
                NewButton(ThumbPlay, playing ? "暂停" : "播放", DrawGlyph(playing ? GlyphKind.Pause : GlyphKind.Play))
            };
            _taskbar.ThumbBarUpdateButtons(hwnd, 1, b);
        }
        catch { }
    }

    private static THUMBBUTTON NewButton(int id, string tip, IntPtr icon)
    {
        return new THUMBBUTTON
        {
            dwMask = THB_ICON | THB_TOOLTIP | THB_FLAGS,
            iId = (uint)id,
            iBitmap = 0,
            hIcon = icon,
            szTip = tip,
            dwFlags = THB_FLAGS_ENABLED
        };
    }

    private enum GlyphKind { Prev, Play, Pause, Next }

    /// <summary>自己画 16×16 的白色符号：不依赖任何外部图标资源。</summary>
    private static IntPtr DrawGlyph(GlyphKind kind)
    {
        const int S = 44;
        using var bmp = new Bitmap(S, S);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Color.Transparent);
            using var brush = new SolidBrush(Color.White);
            float mX = S / 2f, mY = S / 2f;
            switch (kind)
            {
                case GlyphKind.Play:
                    g.FillPolygon(brush, new[]
                    {
                        new PointF(mX - 5, mY - 8), new PointF(mX - 5, mY + 8), new PointF(mX + 8, mY)
                    });
                    break;
                case GlyphKind.Pause:
                    g.FillRectangle(brush, mX - 6, mY - 8, 4, 16);
                    g.FillRectangle(brush, mX + 2, mY - 8, 4, 16);
                    break;
                case GlyphKind.Prev:
                    g.FillRectangle(brush, mX - 9, mY - 7, 3, 14);
                    g.FillPolygon(brush, new[]
                    {
                        new PointF(mX + 6, mY - 7), new PointF(mX + 6, mY + 7), new PointF(mX - 5, mY)
                    });
                    break;
                case GlyphKind.Next:
                    g.FillRectangle(brush, mX + 6, mY - 7, 3, 14);
                    g.FillPolygon(brush, new[]
                    {
                        new PointF(mX - 6, mY - 7), new PointF(mX - 6, mY + 7), new PointF(mX + 5, mY)
                    });
                    break;
            }
        }
        var h = bmp.GetHicon();
        _iconHandles.Add(h);
        return h;
    }

    /// <summary>ITaskbarList3 的实例（CLSID 固定）。</summary>
    [ComImport, Guid("56fdf344-fd6d-11d0-958a-006097c9a090"), ClassInterface(ClassInterfaceType.None)]
    private class TaskbarListCom { }

    public static void ReleaseIcons()
    {
        foreach (var h in _iconHandles) { try { DestroyIcon(h); } catch { } }
        _iconHandles.Clear();
    }

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr hIcon);

    private static void Log(string s)
    {
        try
        {
            System.IO.File.AppendAllText(
                System.IO.Path.Combine(System.IO.Path.GetTempPath(), "dm-shell.log"),
                $"{DateTime.Now:HH:mm:ss.fff} {s}{Environment.NewLine}");
        }
        catch { }
    }
}
