using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace DreamMusic.Shell;

/// <summary>
/// 托盘常驻区 + 全局快捷键。
///
/// 边界很明确：这里不做任何播放逻辑，只把"用户按了什么"翻译成
/// PlayerBridge 上已有的公开方法调用。所以托盘坏了也不影响播放。
///
/// 快捷键默认三组，全部带 Ctrl+Alt，避免和系统 / 其它播放器抢键：
///   Ctrl+Alt+Space  播放/暂停
///   Ctrl+Alt+← / →  上一首 / 下一首
///   Ctrl+Alt+L      桌面歌词开关
/// 注册失败（被别的程序占了）时会退化成"只有托盘可用"，并在气泡里说清楚。
/// </summary>
public sealed class TrayHost : IDisposable
{
    public const int HK_TOGGLE = 1;
    public const int HK_PREV = 2;
    public const int HK_NEXT = 3;
    public const int HK_LYRIC = 4;
    public const int HK_MINI = 5;

    private const uint MOD_ALT = 0x0001;
    private const uint MOD_CONTROL = 0x0002;
    private const uint MOD_NOREPEAT = 0x4000;

    private readonly ShellWindow _win;
    private readonly PlayerBridge _bridge;
    private readonly NotifyIcon _icon;
    private readonly ContextMenuStrip _menu;
    private readonly ToolStripMenuItem _miPlay;
    private readonly ToolStripMenuItem _miStop;
    private readonly ToolStripMenuItem _miPrev;
    private readonly ToolStripMenuItem _miNext;
    private readonly ToolStripMenuItem _miLyric;
    private readonly ToolStripMenuItem _miMini;
    private readonly ToolStripMenuItem _miShow;
    private readonly ToolStripMenuItem _miExit;

    private readonly List<int> _hotkeys = new();
    private bool _hintShown;
    private bool _disposed;

    public TrayHost(ShellWindow win, PlayerBridge bridge)
    {
        _win = win;
        _bridge = bridge;

        _menu = new ContextMenuStrip
        {
            BackColor = Color.FromArgb(22, 22, 28),
            ForeColor = Color.FromArgb(238, 236, 231),
            ShowImageMargin = false,
            Font = new Font("Microsoft YaHei UI", 9f),
            Padding = new Padding(4, 6, 4, 6)
        };

        _miShow = Item("显示主界面", () => Restore());
        _miPlay = Item("播放", () => { _bridge.TogglePlay(); Refresh(); });
        _miStop = Item("停止", () => { _bridge.StopPlayback(); Refresh(); });
        _miPrev = Item("上一首", () => { _bridge.PrevTrack(); Refresh(); });
        _miNext = Item("下一首", () => { _bridge.NextTrack(); Refresh(); });
        _miLyric = Item("桌面歌词", () => { _bridge.ToggleDesktopLyric(); Refresh(); });
        _miMini = Item("迷你播放条", () => { _bridge.ToggleMiniBar(); Refresh(); });

        _menu.Items.Add(_miShow);
        _menu.Items.Add(new ToolStripSeparator());
        _menu.Items.Add(_miPlay);
        _menu.Items.Add(_miStop);
        _menu.Items.Add(_miPrev);
        _menu.Items.Add(_miNext);
        _menu.Items.Add(new ToolStripSeparator());
        _menu.Items.Add(_miLyric);
        _menu.Items.Add(_miMini);
        _menu.Items.Add(new ToolStripSeparator());
        _miExit = Item("退出梦之音乐", () => _win.RequestExit());
        _menu.Items.Add(_miExit);

        _menu.Opening += (_, _) => Refresh();

        _icon = new NotifyIcon
        {
            Icon = LoadIcon(),
            Text = "梦之音乐",
            Visible = true,
            ContextMenuStrip = _menu
        };
        _icon.MouseClick += (_, e) => { if (e.Button == MouseButtons.Left) Restore(); };
        _icon.DoubleClick += (_, _) => Restore();

        win.HandleCreated += (_, _) => RegisterAll();
        if (win.IsHandleCreated) RegisterAll();
    }

    private ToolStripMenuItem Item(string text, Action act)
    {
        var mi = new ToolStripMenuItem(text) { ForeColor = Color.FromArgb(238, 236, 231), Padding = new Padding(6, 4, 6, 4) };
        mi.Click += (_, _) => { try { act(); } catch { } };
        return mi;
    }

    private static Icon LoadIcon()
    {
        try
        {
            var ico = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            if (ico != null) return ico;
        }
        catch { }
        return SystemIcons.Application;
    }

    /// <summary>菜单弹出前同步文案：播放/暂停、桌面歌词是否开着。</summary>
    public void Refresh()
    {
        if (_disposed) return;
        try
        {
            _miPlay.Text = _bridge.IsPlaying ? "暂停" : "播放";
            var title = _bridge.NowTitle;
            if (!string.IsNullOrWhiteSpace(title))
                _miPlay.Text = (_bridge.IsPlaying ? "暂停 · " : "播放 · ") + Clip(title, 24);
            _miLyric.Checked = _bridge.HasDesktopLyric;
            _miLyric.CheckOnClick = false;
        }
        catch { }
        _icon.Text = Clip(string.IsNullOrWhiteSpace(_bridge.NowTitle) ? "梦之音乐" : _bridge.NowTitle, 62);
    }

    private static string Clip(string s, int n) => s.Length <= n ? s : s[..(n - 1)] + "…";

    public void Restore()
    {
        if (_win.IsDisposed) return;
        _win.Show();
        if (_win.WindowState == FormWindowState.Minimized) _win.WindowState = FormWindowState.Normal;
        _bridge.SetLiteMode(false);   // 唤回来就把装饰还原（WindowState 没变时也有兜底）
        _win.Activate();
        _win.BringToFront();
    }

    /// <summary>最小化时给一次说明，别让用户以为程序没了。</summary>
    public void NotifyMinimized()
    {
        if (_hintShown) return;
        _hintShown = true;
        try
        {
            _icon.BalloonTipTitle = "梦之音乐还在放";
            _icon.BalloonTipText = "已收进托盘。托盘图标左键唤回，右键有播放控制和退出。";
            _icon.BalloonTipIcon = ToolTipIcon.Info;
            _icon.ShowBalloonTip(2600);
        }
        catch { }
    }

    // ---------------- 全局快捷键 ----------------

    private void RegisterAll()
    {
        if (!_win.IsHandleCreated) return;
        var h = _win.Handle;

        Try(h, HK_TOGGLE, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x20); // Space
        Try(h, HK_PREV, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x25);   // Left
        Try(h, HK_NEXT, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x27);   // Right
        Try(h, HK_LYRIC, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x4C);  // L
        Try(h, HK_MINI, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x4D);   // M

        if (_hotkeys.Count == 0 && !_hintShown)
        {
            _hintShown = true;
            try
            {
                _icon.BalloonTipTitle = "快捷键被占用";
                _icon.BalloonTipText = "Ctrl+Alt+Space / ← → / L 都被别的程序占了，用托盘菜单一样能控制。";
                _icon.ShowBalloonTip(3000);
            }
            catch { }
        }
    }

    private void Try(IntPtr h, int id, uint mods, uint vk)
    {
        if (RegisterHotKey(h, id, mods, vk)) _hotkeys.Add(id);
    }

    /// <summary>由 ShellWindow 的 WndProc 转发 WM_HOTKEY。</summary>
    public void OnHotkey(int id)
    {
        try
        {
            switch (id)
            {
                case HK_TOGGLE: _bridge.TogglePlay(); break;
                case HK_PREV: _bridge.PrevTrack(); break;
                case HK_NEXT: _bridge.NextTrack(); break;
                case HK_LYRIC: _bridge.ToggleDesktopLyric(); break;
                case HK_MINI: _bridge.ToggleMiniBar(); break;
            }
            Refresh();
        }
        catch { }
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        try
        {
            if (_win.IsHandleCreated)
                foreach (var id in _hotkeys) UnregisterHotKey(_win.Handle, id);
        }
        catch { }
        _hotkeys.Clear();
        try { _icon.Visible = false; _icon.Dispose(); } catch { }
        _menu.Dispose();
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool RegisterHotKey(IntPtr hWnd, int id, uint fsModifiers, uint vk);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UnregisterHotKey(IntPtr hWnd, int id);
}