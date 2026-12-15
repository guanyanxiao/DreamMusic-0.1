using System.Drawing;
using System.Runtime.InteropServices;

namespace DreamMusic.Shell.Win;

/// <summary>
/// 右键任务栏图标 →「最近播放」，每一行前面显示那首歌自己的封面。
///
/// 为什么不用 WinRT 的 JumpList：它是给打包应用（MSIX）设计的，
/// JumpListItem.Logo 只认 ms-appx / ms-appdata 这类包内 URI，
/// 我们这种免安装的 exe 传 file:// 路径，setter 直接抛 E_INVALIDARG（日志里那句"参数错误"）。
///
/// 所以走资源管理器自己那套：ICustomDestinationList + IShellLink。
/// 每首歌生成一个 .lnk，用 IShellLink.SetIconLocation 把图标指到"由封面转出来的 .ico"，
/// Explorer 画跳转列表时就照着链接的图标画——跟酷狗那些播放器是同一个机制。
/// </summary>
internal static class JumpListBuilder
{
    // ---------------- COM 声明 ----------------

    [ComImport, Guid("6332debf-87b5-4670-90c0-5e57b408a49e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ICustomDestinationList
    {
        void SetAppID([MarshalAs(UnmanagedType.LPWStr)] string pszAppID);
        void BeginList(out uint pcMinSlots, ref Guid riid,
            [MarshalAs(UnmanagedType.Interface)] out object ppv);
        void AppendCategory([MarshalAs(UnmanagedType.LPWStr)] string pszCategory,
            [MarshalAs(UnmanagedType.Interface)] IObjectArray poa);
        void AppendKnownCategory(int category);
        void AddUserTasks([MarshalAs(UnmanagedType.Interface)] IObjectArray poa);
        void CommitList();
        void GetRemovedDestinations(ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out object ppv);
        void DeleteList([MarshalAs(UnmanagedType.LPWStr)] string pszAppID);
        void AbortList();
    }

    [ComImport, Guid("92CA9DCD-5622-4bba-A805-5E9F541BD8C9"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IObjectArray
    {
        void GetCount(out uint cObjects);
        void GetAt(uint index, ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out object ppv);
    }

    [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
    private class ShellLinkCoClass { }

    [ComImport, Guid("000214F9-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellLinkW
    {
        void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder pszFile, int cch, IntPtr pfd, uint fFlags);
        void GetIDList(out IntPtr ppidl);
        void SetIDList(IntPtr pidl);
        void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder pszName, int cch);
        void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string pszName);
        void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder pszDir, int cch);
        void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string pszDir);
        void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder pszArgs, int cch);
        void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string pszArgs);
        void GetHotkey(out short pwHotkey);
        void SetHotkey(short wHotkey);
        void GetShowCmd(out int piShowCmd);
        void SetShowCmd(int iShowCmd);
        void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder pszIconPath, int cch, out int piIcon);
        void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string pszIconPath, int iIcon);
        void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string pszPathRel, uint dwReserved);
        void Resolve(IntPtr hwnd, uint fFlags);
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string pszFile);
    }

    [ComImport, Guid("0000010b-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IPersistFile
    {
        void GetClassID(out Guid pClassID);
        [PreserveSig] int IsDirty();
        void Load([MarshalAs(UnmanagedType.LPWStr)] string pszFileName, uint dwMode);
        void Save([MarshalAs(UnmanagedType.LPWStr)] string pszFileName,
            [MarshalAs(UnmanagedType.Bool)] bool fRemember);
        void SaveCompleted([MarshalAs(UnmanagedType.LPWStr)] string pszFileName);
        void GetCurFile([MarshalAs(UnmanagedType.LPWStr)] out string ppszFileName);
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHCreateItemFromParsingName(string pszPath, IntPtr pbc, ref Guid riid,
        [MarshalAs(UnmanagedType.Interface)] out object ppv);

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHParseDisplayName(string pszName, IntPtr pbc, out IntPtr ppidl,
        uint sfgaoIn, out uint psfgaoOut);

    [DllImport("shell32.dll")]
    private static extern int SHCreateShellItemArrayFromIDLists(uint cidl,
        [MarshalAs(UnmanagedType.LPArray)] IntPtr[] rgpidl,
        [MarshalAs(UnmanagedType.Interface)] out IObjectArray ppsiItemArray);

    [DllImport("ole32.dll")]
    private static extern void CoTaskMemFree(IntPtr pv);

    private static readonly Guid IID_IObjectArray = new("92CA9DCD-5622-4bba-A805-5E9F541BD8C9");
    private static readonly Guid IID_IShellItem = new("43826d1e-e718-42ee-bc55-a1e261c37bfe");

    /// <summary>
    /// 重建整条「最近播放」。cover 为 null 的条目就不设图标，
    /// Explorer 会用链接的默认图标（也就是我们自己的纸飞机）。
    /// </summary>
    public static bool Apply(string aumid, IEnumerable<(string path, string title, byte[]? cover)> recent, string exePath)
    {
        var dir = System.IO.Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "DreamMusic", "jumplist");
        System.IO.Directory.CreateDirectory(dir);

        var links = new List<(string lnk, string target)>();
        foreach (var (path, title, cover) in recent.Take(7))
        {
            if (string.IsNullOrWhiteSpace(path)) continue;
            try
            {
                var lnk = MakeLink(dir, path, title, cover, exePath);
                if (lnk != null) links.Add((lnk, path));
            }
            catch (Exception ex)
            {
                Log("jumplist: link failed - " + ex.Message);
            }
        }

        var list = (ICustomDestinationList)new DestinationListCoClass();
        var stage = "new";
        try
        {
            stage = "SetAppID"; list.SetAppID(aumid);
            stage = "DeleteList"; list.DeleteList(aumid);

            stage = "BeginList";
            var iid = IID_IObjectArray;
            list.BeginList(out var minSlots, ref iid, out var arrayObj);
            if (links.Count == 0)
            {
                list.AbortList();
                Log("jumplist: 0 items");
                return false;
            }

            stage = "parse";
            var shells = new List<object>();
            foreach (var (lnk, target) in links)
            {
                // 快捷方式的图标已经指向"由封面转出来的 .ico"，Explorer 照着它画
                if (ShellItemFromPath(lnk, out var si)) shells.Add(si);
                else Log("jumplist: parse fail " + lnk);
            }

            stage = "AppendCategory";
            if (shells.Count > 0)
                list.AppendCategory("最近播放", new ObjectArray(shells));
            else
                Log("jumplist: array fail");

            stage = "CommitList";
            list.CommitList();
            Log($"jumplist: committed {shells.Count}");
            return true;
        }
        catch (Exception ex)
        {
            try { list.AbortList(); } catch { }
            Log($"jumplist: failed at {stage} - {ex.Message} (0x{ex.HResult:X8})");
            return false;
        }
        finally
        {
            try { Marshal.ReleaseComObject(list); } catch { }
        }
    }

    [ComImport, Guid("77f10cf0-3db5-4966-b520-b7c54fd35ed6")]
    private class DestinationListCoClass { }

    // ref Guid 参数不能直接内联，给个可复用的字段
    private static Guid UnsafeGuid(Guid g) => g;

    /// <summary>
    /// 用一个自己实现的 IObjectArray 把各条 IShellItem 装进去。
    /// 之前拿 SHCreateShellItemArrayFromIDLists 凑数组，AppendCategory 一律回 0x80040F03，
    /// 换成手写数组（跟 Windows API Code Pack 一个路子）资源管理器才认。
    /// </summary>
    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    private sealed class ObjectArray : IObjectArray
    {
        private readonly object[] _items;
        public ObjectArray(IEnumerable<object> items) => _items = items.ToArray();

        public void GetCount(out uint cObjects) => cObjects = (uint)_items.Length;

        public void GetAt(uint index, ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out object ppv)
        {
            ppv = index < _items.Length ? _items[index] : null!;
        }
    }

    private static bool ShellItemFromPath(string path, out object item)
    {
        var iid = IID_IShellItem;
        var hr = SHCreateItemFromParsingName(path, IntPtr.Zero, ref iid, out item);
        return hr == 0 && item != null;
    }

    private static string? MakeLink(string dir, string target, string title, byte[]? cover, string exePath)
    {
        var hash = 17;
        foreach (var c in target) hash = unchecked(hash * 31 + c);
        var key = (hash & 0x7FFFFFFF).ToString();

        var lnk = System.IO.Path.Combine(dir, key + ".lnk");
        string? ico = null;

        if (cover is { Length: > 0 })
        {
            ico = System.IO.Path.Combine(dir, key + ".ico");
            if (!System.IO.File.Exists(ico)) WriteIco(cover, ico);
        }

        var link = (IShellLinkW)new ShellLinkCoClass();
        try
        {
            link.SetPath(exePath);
            link.SetArguments($"\"{target}\"");
            link.SetDescription(title);
            if (ico != null) link.SetIconLocation(ico, 0);

            var pf = (IPersistFile)link;
            pf.Save(lnk, true);
            return lnk;
        }
        finally
        {
            try { Marshal.ReleaseComObject(link); } catch { }
        }
    }

    /// <summary>封面 → 32×32 的 .ico。跳转列表本来只画 16~32px，不需要原图。</summary>
    private static void WriteIco(byte[] cover, string icoPath)
    {
        using var ms = new System.IO.MemoryStream(cover);
        using var img = Image.FromStream(ms, false, false);

        const int S = 32;
        using var bmp = new Bitmap(S, S);
        using (var g = Graphics.FromImage(bmp))
        {
            g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
            var side = Math.Min(img.Width, img.Height);
            var sx = (img.Width - side) / 2;
            var sy = (img.Height - side) / 2;
            g.DrawImage(img, new Rectangle(0, 0, S, S), new Rectangle(sx, sy, side, side), GraphicsUnit.Pixel);
        }

        var h = bmp.GetHicon();
        try
        {
            using var icon = Icon.FromHandle(h);
            using var fs = System.IO.File.Create(icoPath);
            icon.Save(fs);
        }
        finally
        {
            DestroyIcon(h);
        }
    }

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr hIcon);

    private static void Log(string s) => ShellIntegration.LogPublic(s);
}