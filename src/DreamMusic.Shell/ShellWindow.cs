using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using DreamMusic.Shell.Win;

namespace DreamMusic.Shell;

/// <summary>
/// 无边框主窗口：内容全部由 WebView2 里的 wwwroot 页面渲染，
/// 窗口只管拖拽、缩放、最大化和与页面之间的消息通道。
/// </summary>
public sealed class ShellWindow : Form
{
    private const int WM_NCHITTEST = 0x0084;
    private const int WM_HOTKEY = 0x0312;
    private const int WM_COMMAND = 0x0111;
    private const int WM_SETICON = 0x0080;
    private const int WM_CLOSE = 0x0010;
    private const int WM_QUERYENDSESSION = 0x0011;
    private const int WM_ENDSESSION = 0x0016;
    private const int ICON_SMALL = 0, ICON_BIG = 1;
    private const int HTCLIENT = 1;
    private const int HTLEFT = 10, HTRIGHT = 11, HTTOP = 12, HTTOPLEFT = 13,
        HTTOPRIGHT = 14, HTBOTTOM = 15, HTBOTTOMLEFT = 16, HTBOTTOMRIGHT = 17;

    private readonly string[] _startupArgs;
    private readonly PlayerBridge _bridge;
    private readonly SingleInstance? _single;
    private TrayHost? _tray;
    private bool _exiting;
    private bool _sessionEnding;

    // 任务栏 / Alt+Tab / 任务切换器读的是窗口图标句柄，不是 exe 图标。
    // 无边框自绘窗体不会自动带上它，必须自己塞进去，否则系统画默认占位图。
    private Icon? _iconBig;
    private Icon? _iconSmall;

    /// <summary>点关闭（×）主窗口时是否收进托盘。设置在页面里，默认开。</summary>
    public bool CloseToTray { get; set; } = true;

    public ShellWindow(string[] startupArgs, SingleInstance? single = null)
    {
        _startupArgs = startupArgs;
        _single = single;

        Text = "梦之音乐";
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.CenterScreen;
        MinimumSize = new Size(1120, 720);

        var wa = Screen.PrimaryScreen?.WorkingArea ?? new Rectangle(0, 0, 1600, 1000);
        Size = new Size(Math.Min(1600, wa.Width - 60), Math.Min(1000, wa.Height - 60));
        Location = new Point(wa.X + (wa.Width - Width) / 2, wa.Y + (wa.Height - Height) / 2);
        BackColor = Color.Black;   // 交给 DWM 合成：黑色在 backdrop 区域等同透明
        Padding = new Padding(4);
        DoubleBuffered = true;

        // 窗口自己什么都不画，客户区才能露出 DWM 的玻璃层；
        // 否则 OnPaintBackground 会糊一层不透明底色，透明档就永远"透不过去"。
        SetStyle(ControlStyles.Opaque, true);
        SetStyle(ControlStyles.UserPaint, true);
        SetStyle(ControlStyles.AllPaintingInWmPaint, true);
        SetStyle(ControlStyles.OptimizedDoubleBuffer, true);

        _bridge = new PlayerBridge(this, startupArgs);
        Load += (_, _) =>
        {
            _bridge.Start();

            // 第二个实例递过来的文件
            if (_single != null)
            {
                _single.FilesReceived += paths => BeginInvoke(new Action(() => OnExternalOpen(paths)));
                _single.Start();
            }
        };

        // 任务栏缩略图按钮必须等窗口真的在任务栏上有了按钮再挂。
        // 放在 Load 里太早：那时窗口还没显示，ThumbBarAddButtons 不报错但什么也不挂，
        // 表现就是"代码明明写了，悬停任务栏却一个按钮都没有"。
        Shown += (_, _) =>
        {
            ShellIntegration.AddThumbButtons(Handle);
        };

        // 图标要跟着窗口句柄一起给系统，句柄重建后还得再给一次
        HandleCreated += (_, _) => ApplyWindowIcon();

        // 最小化就是普通的"缩到任务栏"：窗口还在，进程还在，音乐照放。
        // 以前这里会顺手藏进托盘，结果最小化和关闭没有任何区别，用户当然要问。
        // 真正"藏起来只留托盘"只发生在关闭窗口的时候，由 CloseToTray 决定。
        Resize += (_, _) =>
        {
            if (_exiting) return;

            if (WindowState == FormWindowState.Minimized)
            {
                // 收起来就进省电档：动画、毛玻璃、模糊、频谱、页面内歌词重排全停，
                // 只留音频解码和独立的桌面歌词窗口继续跑。
                _bridge.SetLiteMode(true);
                return;
            }

            if (WindowState is FormWindowState.Normal or FormWindowState.Maximized)
            {
                _bridge.SetLiteMode(false);   // 回来了，把花活放回去
            }
        };

        FormClosing += (_, e) =>
        {
            // 只有用户自己点关闭才拦；关机、注销、任务管理器结束进程一律放行，
            // 否则会挡住系统关机。任务栏右键「关闭窗口」走的是 WM_CLOSE，
            // 系统给的 CloseReason 是 None，对用户而言同样是点了关闭，一起收进托盘。
            var userAsked =
                e.CloseReason is CloseReason.UserClosing or CloseReason.None or CloseReason.FormOwnerClosing;
            if (!_exiting && CloseToTray && userAsked)
            {
                e.Cancel = true;
                HideToTray();
                return;
            }

            _exiting = true;
            _tray?.Dispose();
            _bridge.Dispose();
            _single?.Dispose();
            ShellIntegration.ReleaseIcons();
        };

        _tray = new TrayHost(this, _bridge);
    }

    /// <summary>收进托盘：藏窗口、进省电档、给一次气泡说明。</summary>
    private void HideToTray()
    {
        _bridge.SetLiteMode(true);
        Hide();
        _tray?.NotifyMinimized();
    }

    /// <summary>把 exe 里嵌的 app_icon.ico 送给窗口：大图标给任务栏/Alt+Tab，小图标给标题栏/托盘悬停。</summary>
    private void ApplyWindowIcon()
    {
        if (!IsHandleCreated) return;

        try
        {
            _iconBig ??= LoadAppIcon(Math.Max(32, SystemInformation.IconSize.Width));
            _iconSmall ??= LoadAppIcon(Math.Max(16, SystemInformation.SmallIconSize.Width));

            if (_iconBig != null)
            {
                Icon = _iconBig;
                SendMessage(Handle, WM_SETICON, (IntPtr)ICON_BIG, _iconBig.Handle);
            }
            if (_iconSmall != null)
                SendMessage(Handle, WM_SETICON, (IntPtr)ICON_SMALL, _iconSmall.Handle);
        }
        catch { }
    }

    private static Icon? LoadAppIcon(int size)
    {
        try
        {
            using var stream = typeof(ShellWindow).Assembly
                .GetManifestResourceStream("DreamMusic.app_icon.ico");
            if (stream != null) return new Icon(stream, size, size);
        }
        catch { }

        try { return Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch { }
        return null;
    }

    /// <summary>托盘菜单里的"退出"：走正常关闭流程。</summary>
    public void RequestExit()
    {
        _exiting = true;
        Close();
    }

    /// <summary>别的实例把文件丢过来了：窗口叫到前面，然后播这个文件。</summary>
    private void OnExternalOpen(string[] paths)
    {
        try
        {
            if (WindowState == FormWindowState.Minimized || !Visible)
            {
                Show();
                WindowState = FormWindowState.Normal;
            }
            Show();
            Activate();
            BringToFront();

            // 从托盘回来时任务栏按钮可能是新做的，缩略图按钮得重新挂一次
            ShellIntegration.AddThumbButtons(Handle);
        }
        catch { }

        if (paths.Length > 0) _bridge.OpenExternalFiles(paths);
    }

    // ---------------- 系统级透明（让窗口真的透出桌面） ----------------
    // WebView2 是独立子窗口，Form.Opacity 管不到它，只能用 DWM 的系统背景层：
    // 把客户区交给 DWM 合成 + 给一个 backdrop 类型，网页再把 html/body 背景设成透明，
    // 桌面才会真正透过来。Win11 22H2 起支持 DWMWA_SYSTEMBACKDROP_TYPE。

    private const int DWMWA_USE_IMMERSIVE_DARK_MODE = 20;
    private const int DWMWA_SYSTEMBACKDROP_TYPE = 38;

    [StructLayout(LayoutKind.Sequential)]
    private struct MARGINS { public int Left, Right, Top, Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    private struct DWM_BLURBEHIND
    {
        public int dwFlags;
        [MarshalAs(UnmanagedType.Bool)] public bool fEnable;
        public IntPtr hRgnBlur;
        [MarshalAs(UnmanagedType.Bool)] public bool fTransitionOnMaximized;
    }

    private const int DWM_BB_ENABLE = 0x1;
    private const int DWM_BB_BLURREGION = 0x2;

    [DllImport("dwmapi.dll")]
    private static extern int DwmExtendFrameIntoClientArea(IntPtr hwnd, ref MARGINS margins);

    [DllImport("dwmapi.dll")]
    private static extern int DwmEnableBlurBehindWindow(IntPtr hwnd, ref DWM_BLURBEHIND bb);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateRectRgn(int l, int t, int r, int b);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteObject(IntPtr o);

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);

    /// <summary>
    /// mode: glass / mica / acrylic / tabbed / none。
    /// glass = 客户区完全交给 DWM、不加任何材质 —— 桌面原样透出来，不模糊。
    /// none  = 撤掉玻璃，客户区还原成实心（其它外观档用这个）。
    /// </summary>
    public void SetBackdrop(string? mode)
    {
        if (!IsHandleCreated) return;

        int dark = 1;
        DwmSetWindowAttribute(Handle, DWMWA_USE_IMMERSIVE_DARK_MODE, ref dark, sizeof(int));

        int rc1, rc2;
        if (string.IsNullOrEmpty(mode) || mode == "none")
        {
            var zero = new MARGINS();
            rc1 = DwmExtendFrameIntoClientArea(Handle, ref zero);
            int off = 1; // DWMSBT_NONE
            rc2 = DwmSetWindowAttribute(Handle, DWMWA_SYSTEMBACKDROP_TYPE, ref off, sizeof(int));
            Log($"backdrop=none extend={rc1} type={rc2}");
            BackColor = Color.FromArgb(11, 11, 14);
            Refresh();
            return;
        }

        // 整个客户区纳入 DWM 合成，backdrop 才有地方画
        var full = new MARGINS { Left = -1, Right = -1, Top = -1, Bottom = -1 };
        rc1 = DwmExtendFrameIntoClientArea(Handle, ref full);

        if (mode == "glass")
        {
            // 关键的一步：DwmEnableBlurBehindWindow + 一个空区域。
            // 这不是"模糊"，而是把窗口的客户区标记成 Aero 玻璃（空区域 = 玻璃里没有任何模糊块），
            // Win10/11 上表现就是客户区彻底透出背后的桌面，不糊、不染色。
            // 只用 DwmExtendFrameIntoClientArea 则会被 DWM 填成纯黑。
            int none = 1; // DWMSBT_NONE，先撤掉可能残留的 mica/acrylic
            DwmSetWindowAttribute(Handle, DWMWA_SYSTEMBACKDROP_TYPE, ref none, sizeof(int));

            var rgn = CreateRectRgn(0, 0, -1, -1);
            var bb = new DWM_BLURBEHIND
            {
                dwFlags = DWM_BB_ENABLE | DWM_BB_BLURREGION,
                fEnable = true,
                hRgnBlur = rgn,
                fTransitionOnMaximized = false
            };
            int rc3 = DwmEnableBlurBehindWindow(Handle, ref bb);
            DeleteObject(rgn);

            var full2 = new MARGINS { Left = -1, Right = -1, Top = -1, Bottom = -1 };
            rc1 = DwmExtendFrameIntoClientArea(Handle, ref full2);
            rc2 = none;
            Log($"backdrop=glass extend={rc1} blurbehind={rc3} type=off");
            BackColor = Color.Black;
            Invalidate();
            return;
        }

        int type = mode switch
        {
            "mica" => 2,      // DWMSBT_MAINWINDOW
            "acrylic" => 3,   // DWMSBT_TRANSIENTWINDOW
            "tabbed" => 4,    // DWMSBT_TABBEDWINDOW
            _ => 3
        };
        rc2 = DwmSetWindowAttribute(Handle, DWMWA_SYSTEMBACKDROP_TYPE, ref type, sizeof(int));
        Log($"backdrop={mode} extend={rc1} type={rc2}");
    }

    /// <summary>客户区一律不画底，交给 DWM。</summary>
    protected override void OnPaintBackground(PaintEventArgs e) { }

    private static void Log(string s)
    {
        try
        {
            var p = System.IO.Path.Combine(System.IO.Path.GetTempPath(), "dm-backdrop.log");
            System.IO.File.AppendAllText(p, $"{DateTime.Now:HH:mm:ss} {s}\n");
        }
        catch { }
    }

    /// <summary>页面里的标题栏按下时调用，交给系统做真正的窗口拖动。</summary>
    public void BeginDrag()
    {
        ReleaseCapture();
        SendMessage(Handle, 0x00A1 /* WM_NCLBUTTONDOWN */, (IntPtr)2 /* HTCAPTION */, IntPtr.Zero);
    }

    protected override void WndProc(ref Message m)
    {
        // 关机/注销先来这一趟，记下来，别把系统的关闭请求也拦成"收进托盘"
        if (m.Msg == WM_QUERYENDSESSION) _sessionEnding = true;
        if (m.Msg == WM_ENDSESSION && m.WParam != IntPtr.Zero) _sessionEnding = true;

        // 关窗统一在这里做：标题栏 ×、Alt+F4、任务栏右键「关闭窗口」发来的都是 WM_CLOSE。
        // 交回基类就一定会退出进程，光靠 FormClosing 拦不住（那条路的 CloseReason 不一定是 UserClosing）。
        if (m.Msg == WM_CLOSE && !_exiting && !_sessionEnding && CloseToTray)
        {
            HideToTray();
            return;
        }

        if (m.Msg == WM_HOTKEY)
        {
            _tray?.OnHotkey(m.WParam.ToInt32());
            return;
        }

        // 任务栏缩略图按钮：低 16 位是按钮 id，高 16 位是 THBN_CLICKED
        if (m.Msg == WM_COMMAND)
        {
            int id = m.WParam.ToInt32() & 0xFFFF;
            if (id == ShellIntegration.ThumbPrev) { _bridge.PrevTrack(); return; }
            if (id == ShellIntegration.ThumbPlay) { _bridge.TogglePlay(); return; }
            if (id == ShellIntegration.ThumbNext) { _bridge.NextTrack(); return; }
        }

        if (m.Msg == WM_NCHITTEST && WindowState == FormWindowState.Normal)
        {
            base.WndProc(ref m);
            if ((int)m.Result == HTCLIENT)
            {
                var screen = new Point(unchecked((short)(long)m.LParam), unchecked((short)((long)m.LParam >> 16)));
                var p = PointToClient(screen);
                const int g = 6;
                bool left = p.X <= g, right = p.X >= ClientSize.Width - g;
                bool top = p.Y <= g, bottom = p.Y >= ClientSize.Height - g;

                if (top && left) { m.Result = HTTOPLEFT; return; }
                if (top && right) { m.Result = HTTOPRIGHT; return; }
                if (bottom && left) { m.Result = HTBOTTOMLEFT; return; }
                if (bottom && right) { m.Result = HTBOTTOMRIGHT; return; }
                if (left) { m.Result = HTLEFT; return; }
                if (right) { m.Result = HTRIGHT; return; }
                if (top) { m.Result = HTTOP; return; }
                if (bottom) { m.Result = HTBOTTOM; return; }
            }
            return;
        }

        base.WndProc(ref m);
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool ReleaseCapture();

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, IntPtr lParam);
}
